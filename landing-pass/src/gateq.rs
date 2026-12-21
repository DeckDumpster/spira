//! The gate queue under `$SPIRA_RUN/gate-worker/`: the seam between the pass, which
//! enqueues a branch needing a local verdict, and `gate-worker`, which gates them (one at a
//! time per worker, up to N workers at once) and files each result. Same idiom as the
//! broker: inbox → claimed → done, refused for what cannot be read.
//!
//! `claimed/` is partitioned by worker slot (`claimed/<slot>/`): each slot's own flock
//! (`gate-worker`'s `worker.lock[.N]`) is the only thing that may hold a job there, so
//! `recover` — "a dead worker's claim goes back to the inbox" — can safely scope itself to
//! one slot's subdirectory without disturbing another slot's live, in-flight claim. `claim`
//! itself races safely with any number of slots regardless of partitioning: it is a single
//! `rename(2)` of the inbox file into the destination, and a rename only ever succeeds once
//! for a given source path — a second worker's rename of the same already-moved path fails
//! and that worker moves on to the next job.
//!
//! The files are the queue's durable record; each move of a job is also said, retained, on
//! `gate/<repo>/<bead>` by whoever makes it ([`Say`]), which is what wakes its consumers.

use crate::model::{GateRun, DIED_TWICE};
use crate::util::{atomic_write, branch_key};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

/// Says one move of a job: its topic and payload.
pub type Say = Arc<dyn Fn(&str, &Value) + Send + Sync>;

/// A [`Say`] on the broker `make` names, connected at its first use. A move the broker does not
/// take is logged and changes nothing in the queue.
pub fn say_on(
    make: impl Fn() -> Result<spira_pub::Publisher, spira_pub::PubError> + Send + Sync + 'static,
) -> Say {
    let publisher: OnceLock<Option<spira_pub::Publisher>> = OnceLock::new();
    Arc::new(move |topic, payload| {
        let made = publisher.get_or_init(|| {
            make()
                .map_err(|e| eprintln!("gate queue: no move is published: {e}"))
                .ok()
        });
        if let Some(p) = made {
            // The publisher logs its own refusals; flushed, since the process may leave by `exit`.
            if p.publish(spira_pub::Class::State, topic, payload).is_ok() {
                let _ = p.flush(spira_pub::CONNECT_DEADLINE);
            }
        }
    })
}

/// The phases a job's topic says.
pub const QUEUED: &str = "queued";
pub const CLAIMED: &str = "claimed";
pub const VERDICT: &str = "verdict";
/// The job left the queue without a verdict: withdrawn, or its branch moved.
pub const DROPPED: &str = "dropped";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Job {
    pub repo: String,
    pub branch: String,
    pub bead: String,
    pub tip: String,
    /// A base-fix branch is gated before everything else queued.
    pub fix: bool,
    /// Nanoseconds since the epoch at enqueue: the order jobs are taken in.
    pub queued: u128,
    /// The bead's priority, lower first; a job queued without one sorts last.
    #[serde(default = "no_priority")]
    pub priority: i64,
    /// An express bead outranks every non-fix job whatever its priority number.
    #[serde(default)]
    pub express: bool,
    /// The tip changes the gate's own files, so no round takes it until its gate passes it.
    #[serde(default)]
    pub gate_owned: bool,
    /// The repository's rounds never take the host round slot.
    #[serde(default)]
    pub rounds_off_host: bool,
    /// Gate runs of this tip that died at the cap, each as its `ran=` and `phases=` evidence.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub deaths: Vec<String>,
    /// When the item entered SUBMITTED, epoch seconds; 0 when not known.
    #[serde(default)]
    pub submitted_at: u64,
}

fn no_priority() -> i64 {
    9999
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Done {
    pub job: Job,
    pub run: GateRun,
    pub started_ms: u64,
    pub finished_ms: u64,
    /// The release whose gate filed this verdict; `complete` stamps it. A verdict filed by
    /// any other gate is not this gate's to replay.
    #[serde(default)]
    pub gate: String,
}

/// The hold a tip earns by ending without a verdict twice.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Hold {
    pub bead: String,
    pub reason: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Settled {
    Filed,
    Requeued,
    /// Filed, and the bead is to be held: this tip has now ended without a verdict twice.
    Held(Hold),
}

pub const BUILD_STALL: &str = "build-stall";
pub use gate::machine::HOST_ROUND;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Where {
    Inbox,
    Claimed,
    Done,
}

const RETAINED_OUTPUTS: usize = 300;

pub struct GateQueue {
    root: PathBuf,
    gate: String,
    say: Option<Say>,
}

/// The release this process runs, canonical; empty when none is named.
pub fn release_id() -> String {
    std::env::var_os(spira_config::RELEASE_ENV)
        .and_then(|r| fs::canonicalize(r).ok())
        .map(|p| p.display().to_string())
        .unwrap_or_default()
}

fn nanos() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0)
}

type PickKey = (bool, bool, i64, usize, u128);

fn pick_key(j: &Job, running: &std::collections::HashMap<String, usize>) -> PickKey {
    order_key(
        j.fix,
        j.express,
        j.priority,
        running.get(&j.repo).copied().unwrap_or(0),
        j.queued,
    )
}

/// The order jobs are taken in, smallest first: base fixes, then express, then the lowest
/// priority number. Only among jobs of that rank does the repository running the fewest
/// go first, then the oldest.
pub fn order_key(
    fix: bool,
    express: bool,
    priority: i64,
    running_in_repo: usize,
    queued: u128,
) -> PickKey {
    (!fix, !express, priority, running_in_repo, queued)
}

impl Job {
    fn prefix(&self) -> String {
        format!("{}.{}.", branch_key(&self.repo), branch_key(&self.branch))
    }
    fn file(&self) -> String {
        format!("{}{}.json", self.prefix(), branch_key(&self.tip))
    }
    pub fn new(repo: &str, branch: &str, bead: &str, tip: &str, fix: bool) -> Job {
        Job {
            repo: repo.into(),
            branch: branch.into(),
            bead: bead.into(),
            tip: tip.into(),
            fix,
            queued: nanos(),
            priority: no_priority(),
            express: false,
            gate_owned: false,
            rounds_off_host: false,
            deaths: Vec::new(),
            submitted_at: 0,
        }
    }
    pub fn with_submitted_at(mut self, at: u64) -> Job {
        self.submitted_at = at;
        self
    }
    pub fn with_priority(mut self, priority: i64) -> Job {
        self.priority = priority;
        self
    }
    pub fn with_express(mut self, express: bool) -> Job {
        self.express = express;
        self
    }
    pub fn with_gate_owned(mut self, gate_owned: bool) -> Job {
        self.gate_owned = gate_owned;
        self
    }
    pub fn with_rounds_off_host(mut self, rounds_off_host: bool) -> Job {
        self.rounds_off_host = rounds_off_host;
        self
    }
    /// Whether the gate worker claims it, and leaves it running, while a host round is open: it
    /// is express or gate-owned, or its repository's rounds never take the host.
    pub fn keeps_host(&self) -> bool {
        self.express || self.gate_owned || self.rounds_off_host
    }
}

impl GateQueue {
    pub fn new(run: &Path) -> GateQueue {
        GateQueue {
            root: run.join("gate-worker"),
            gate: release_id(),
            say: None,
        }
    }
    /// The queue as one that moves jobs, saying each move.
    pub fn announcing(mut self, say: Say) -> GateQueue {
        self.say = Some(say);
        self
    }
    fn said(&self, job: &Job, phase: &str, mut payload: Value) {
        let Some(say) = self.say.as_ref().filter(|_| !job.bead.is_empty()) else {
            return;
        };
        payload["phase"] = json!(phase);
        payload["branch"] = json!(job.branch);
        payload["tip"] = json!(job.tip);
        say(&format!("gate/{}/{}", job.repo, job.bead), &payload);
    }
    pub fn with_gate(mut self, gate: &str) -> GateQueue {
        self.gate = gate.to_string();
        self
    }
    fn current(&self, d: &Done) -> bool {
        self.gate.is_empty() || d.gate == self.gate
    }
    fn read_done(&self, repo: &str, branch: &str, tip: &str) -> Option<(PathBuf, Done)> {
        let p = self
            .dir(Where::Done)
            .join(Job::new(repo, branch, "", tip, false).file());
        let d: Done = serde_json::from_str(&fs::read_to_string(&p).ok()?).ok()?;
        self.current(&d).then_some((p, d))
    }
    /// Delete the verdict filed for this branch at this tip, whichever gate filed it.
    pub fn forget_done(&self, repo: &str, branch: &str, tip: &str) -> bool {
        fs::remove_file(
            self.dir(Where::Done)
                .join(Job::new(repo, branch, "", tip, false).file()),
        )
        .is_ok()
    }
    fn dir(&self, w: Where) -> PathBuf {
        self.root.join(match w {
            Where::Inbox => "inbox",
            Where::Claimed => "claimed",
            Where::Done => "done",
        })
    }
    fn refused(&self) -> PathBuf {
        self.root.join("refused")
    }

    /// One worker slot's own claimed jobs. Only the flock that slot's `gate-worker` holds
    /// may ever rename a file into or out of this directory (sp-kbjv6 "wave N concurrent
    /// drains"): that is what makes `recover(slot)` safe to call without coordinating with
    /// any other live slot.
    fn claimed_slot(&self, slot: usize) -> PathBuf {
        self.dir(Where::Claimed).join(slot.to_string())
    }

    /// Any slot's claimed directory that currently exists on disk, for `find` — which
    /// answers "is this job claimed by anyone" without knowing how many slots there are.
    fn claimed_dirs(&self) -> Vec<PathBuf> {
        let Ok(rd) = fs::read_dir(self.dir(Where::Claimed)) else {
            return Vec::new();
        };
        rd.flatten()
            .filter(|e| e.file_type().map(|t| t.is_dir()).unwrap_or(false))
            .map(|e| e.path())
            .collect()
    }

    pub fn find(&self, repo: &str, branch: &str, tip: &str) -> Option<Where> {
        let f = Job::new(repo, branch, "", tip, false).file();
        if self.read_done(repo, branch, tip).is_some() {
            return Some(Where::Done);
        }
        // A slot's own subdirectory, or — the pre-N-worker layout, until slot 0's recover
        // sweeps it — a flat file straight under claimed/ (sp-kbjv6 "wave N concurrent
        // drains", the deploy migration).
        if self.dir(Where::Claimed).join(&f).exists()
            || self.claimed_dirs().iter().any(|d| d.join(&f).exists())
        {
            return Some(Where::Claimed);
        }
        if self.dir(Where::Inbox).join(&f).exists() {
            return Some(Where::Inbox);
        }
        None
    }

    /// Queue a job. Ok(false): this branch at this tip is already queued, claimed or done, and a
    /// queued one takes the job's gate-owned and off-host marks. A job or verdict for the same branch at another tip is dropped: the tree it judged
    /// no longer exists.
    pub fn enqueue(&self, job: &Job) -> std::io::Result<bool> {
        if let Some(at) = self.find(&job.repo, &job.branch, &job.tip) {
            if at == Where::Inbox {
                self.remark(job)?;
            }
            return Ok(false);
        }
        for w in [Where::Inbox, Where::Done] {
            if let Ok(rd) = fs::read_dir(self.dir(w)) {
                for e in rd.flatten() {
                    let n = e.file_name().to_string_lossy().into_owned();
                    if n.starts_with(&job.prefix()) {
                        let _ = fs::remove_file(e.path());
                    }
                }
            }
        }
        let body = serde_json::to_string(job).map_err(std::io::Error::other)?;
        atomic_write(&self.dir(Where::Inbox).join(job.file()), &body)?;
        self.said(job, QUEUED, json!({}));
        Ok(true)
    }

    /// Out of the inbox while it is rewritten, so a claim meanwhile is refused and never leaves
    /// a second copy queued.
    fn remark(&self, job: &Job) -> std::io::Result<()> {
        let path = self.dir(Where::Inbox).join(job.file());
        let queued = fs::read_to_string(&path)
            .ok()
            .and_then(|t| serde_json::from_str::<Job>(&t).ok());
        let marks = |j: &Job| (j.gate_owned, j.rounds_off_host);
        let Some(queued) = queued.filter(|q| marks(q) != marks(job)) else {
            return Ok(());
        };
        let taken = path.with_extension("marking");
        if fs::rename(&path, &taken).is_err() {
            return Ok(());
        }
        let marked = queued
            .with_gate_owned(job.gate_owned)
            .with_rounds_off_host(job.rounds_off_host);
        let body = serde_json::to_string(&marked).map_err(std::io::Error::other)?;
        match atomic_write(&path, &body) {
            Ok(()) => fs::remove_file(&taken),
            Err(e) => fs::rename(&taken, &path).and(Err(e)),
        }
    }

    /// Drop this tip's job from the inbox; a claimed job is the worker's, cancelled by `gate cancel`.
    pub fn withdraw(&self, repo: &str, branch: &str, tip: &str) -> bool {
        let p = self
            .dir(Where::Inbox)
            .join(Job::new(repo, branch, "", tip, false).file());
        let job: Option<Job> = fs::read_to_string(&p)
            .ok()
            .and_then(|t| serde_json::from_str(&t).ok());
        let gone = fs::remove_file(p).is_ok();
        if let Some(job) = job.filter(|_| gone) {
            self.said(&job, DROPPED, json!({}));
        }
        gone
    }

    /// Take a bead's gate out of the queue: its queued jobs are dropped, and a claimed one is
    /// asked to end `NO_VERDICT cancelled`. `Err` when a claimed job cannot be cancelled yet.
    pub fn withdraw_bead(&self, bead: &str, why: &str) -> Result<String, String> {
        let held: Vec<(Where, Job)> = self
            .pending()
            .into_iter()
            .filter(|(_, j)| j.bead == bead)
            .collect();
        let dropped = held
            .iter()
            .filter(|(w, j)| *w == Where::Inbox && self.withdraw(&j.repo, &j.branch, &j.tip))
            .count();
        if !held.iter().any(|(w, _)| *w == Where::Claimed) {
            return Ok(format!("{dropped} queued job(s) dropped, none running"));
        }
        let run = self.root.parent().unwrap_or(&self.root);
        gate::machine::request_cancel(run, &gate::machine::id_for(bead, ""), why)
            .map(|said| format!("{dropped} dropped; {said}"))
    }

    /// The verdict for this branch at this tip, left in place for the pass that will judge it.
    pub fn peek_done(&self, repo: &str, branch: &str, tip: &str) -> Option<Done> {
        self.read_done(repo, branch, tip).map(|(_, d)| d)
    }

    /// Where the recorded verdict for this branch at this tip failed ([`GateRun::red_at`]), if it
    /// is a red that names a place.
    pub fn failing_at(&self, repo: &str, branch: &str, tip: &str) -> Option<String> {
        let (step, line) = self.peek_done(repo, branch, tip)?.run.red_at();
        match (step.as_str(), line.as_str()) {
            ("", "") => None,
            ("", l) => Some(format!("failing line: {l}")),
            (s, "") => Some(format!("failing step: {s}")),
            (s, l) => Some(format!("failing step: {s}; failing line: {l}")),
        }
    }

    /// The verdict for this branch at this tip, consumed.
    pub fn take_done(&self, repo: &str, branch: &str, tip: &str) -> Option<Done> {
        let (p, d) = self.read_done(repo, branch, tip)?;
        let _ = fs::remove_file(&p);
        Some(d)
    }

    fn read_dir_jobs(&self, dir: &Path) -> Vec<(PathBuf, Job)> {
        let mut v = Vec::new();
        let Ok(rd) = fs::read_dir(dir) else { return v };
        for e in rd.flatten() {
            let p = e.path();
            if p.extension().and_then(|x| x.to_str()) != Some("json") {
                continue;
            }
            match fs::read_to_string(&p)
                .ok()
                .and_then(|t| serde_json::from_str::<Job>(&t).ok())
            {
                Some(j) => v.push((p, j)),
                None => {
                    let _ = fs::create_dir_all(self.refused());
                    let _ = fs::rename(&p, self.refused().join(e.file_name()));
                }
            }
        }
        v
    }

    pub fn queued(&self) -> Vec<Job> {
        let mut v: Vec<Job> = self
            .read_dir_jobs(&self.dir(Where::Inbox))
            .into_iter()
            .map(|(_, j)| j)
            .collect();
        let running = self.running_by_repo();
        v.sort_by_key(|j| pick_key(j, &running));
        v
    }

    /// Every job waiting in the inbox or held by a worker, for a reader that only looks:
    /// a file that cannot be parsed is skipped and left where it is.
    pub fn pending(&self) -> Vec<(Where, Job)> {
        let read = |dir: &Path| -> Vec<Job> {
            let Ok(rd) = fs::read_dir(dir) else {
                return Vec::new();
            };
            rd.flatten()
                .filter(|e| e.path().extension().and_then(|x| x.to_str()) == Some("json"))
                .filter_map(|e| {
                    fs::read_to_string(e.path())
                        .ok()
                        .and_then(|t| serde_json::from_str::<Job>(&t).ok())
                })
                .collect()
        };
        let mut out: Vec<(Where, Job)> = read(&self.dir(Where::Inbox))
            .into_iter()
            .map(|j| (Where::Inbox, j))
            .collect();
        out.extend(
            read(&self.dir(Where::Claimed))
                .into_iter()
                .map(|j| (Where::Claimed, j)),
        );
        for d in self.claimed_dirs() {
            out.extend(read(&d).into_iter().map(|j| (Where::Claimed, j)));
        }
        out
    }

    /// Jobs currently claimed by any slot, counted per repository. Read-only: a claimed
    /// file that cannot be parsed is not this call's to refuse.
    pub fn running_by_repo(&self) -> std::collections::HashMap<String, usize> {
        let mut m = std::collections::HashMap::new();
        for d in self.claimed_dirs() {
            let Ok(rd) = fs::read_dir(d) else { continue };
            for e in rd.flatten() {
                if let Some(j) = fs::read_to_string(e.path())
                    .ok()
                    .and_then(|t| serde_json::from_str::<Job>(&t).ok())
                {
                    *m.entry(j.repo).or_insert(0) += 1;
                }
            }
        }
        m
    }

    /// Return jobs left claimed in this slot to the inbox. Safe to call unconditionally at
    /// the start of a slot's drain: this slot's own flock (held before `recover` ever runs)
    /// guarantees mutual exclusion on `claimed/<slot>/`, so anything sitting there now was
    /// left by a previous holder of *this same slot* that died before finishing — never by
    /// another slot's worker still live and gating (that worker owns its own subdirectory).
    ///
    /// Slot 0 additionally recovers any flat `claimed/<job>.json` — the pre-N-worker
    /// layout's own claim directory, before `claimed/` held per-slot subdirectories. Slot
    /// 0's lock is the pre-existing `worker.lock` name, the same one the single-worker
    /// design used, so a flat claim is only ever live under that same flock: a deploy
    /// cutover (or any claim an old release left behind) is recovered exactly once, by the
    /// one slot mutually exclusive with whoever could have left it. Slots 1.. never touch
    /// a flat claim — only slot 0 may, so two slots can never race to recover the same one.
    pub fn recover(&self, slot: usize) {
        let mut held = self.read_dir_jobs(&self.claimed_slot(slot));
        if slot == 0 {
            held.extend(self.read_dir_jobs(&self.dir(Where::Claimed)));
        }
        for (p, j) in held {
            self.return_to_inbox(&p, &j);
        }
    }

    /// Return one job this slot holds to the inbox, recorded as queued.
    pub fn release(&self, slot: usize, repo: &str, branch: &str, tip: &str) -> Option<Job> {
        let job = self.claimed_job(slot, repo, branch, tip)?;
        self.return_to_inbox(&self.claimed_slot(slot).join(job.file()), &job)
            .then_some(job)
    }

    fn return_to_inbox(&self, from: &Path, job: &Job) -> bool {
        let _ = fs::create_dir_all(self.dir(Where::Inbox));
        let moved = fs::rename(from, self.dir(Where::Inbox).join(job.file())).is_ok();
        if moved {
            self.said(job, QUEUED, json!({}));
        }
        moved
    }

    /// Take the next job for this slot: base fixes first, then express, then lowest
    /// priority number, then the repository holding the fewest running slots, then oldest. The move into
    /// `claimed/<slot>/` is a single `rename(2)` of the inbox file: whichever slot's rename
    /// lands first wins the job, and every other slot's rename of that same (now-gone)
    /// source path fails and falls through to the next candidate — no two slots can ever
    /// come away from `claim` with the same job.
    pub fn claim(&self, slot: usize) -> Option<Job> {
        let dest = self.claimed_slot(slot);
        let _ = fs::create_dir_all(&dest);
        let mut v = self.read_dir_jobs(&self.dir(Where::Inbox));
        let running = self.running_by_repo();
        v.sort_by_key(|(_, j)| pick_key(j, &running));
        for (p, j) in v {
            if fs::rename(&p, dest.join(j.file())).is_ok() {
                self.said(&j, CLAIMED, json!({}));
                return Some(j);
            }
        }
        None
    }

    /// Claim one chosen job for this slot: the same single `rename(2)` as [`GateQueue::claim`],
    /// so a job already claimed (or gone) is refused. Returns the job as queued.
    pub fn claim_job(&self, slot: usize, repo: &str, branch: &str, tip: &str) -> Option<Job> {
        let file = Job::new(repo, branch, "", tip, false).file();
        let dest = self.claimed_slot(slot);
        let _ = fs::create_dir_all(&dest);
        fs::rename(self.dir(Where::Inbox).join(&file), dest.join(&file)).ok()?;
        let job: Job = serde_json::from_str(&fs::read_to_string(dest.join(&file)).ok()?).ok()?;
        self.said(&job, CLAIMED, json!({}));
        Some(job)
    }

    /// The job this slot holds for this branch at this tip, if it holds it.
    pub fn claimed_job(&self, slot: usize, repo: &str, branch: &str, tip: &str) -> Option<Job> {
        let p = self
            .claimed_slot(slot)
            .join(Job::new(repo, branch, "", tip, false).file());
        serde_json::from_str(&fs::read_to_string(p).ok()?).ok()
    }

    /// Every job this slot holds.
    pub fn claimed(&self, slot: usize) -> Vec<Job> {
        let mut v: Vec<Job> = self
            .read_dir_jobs(&self.claimed_slot(slot))
            .into_iter()
            .map(|(_, j)| j)
            .collect();
        v.sort_by_key(Job::file);
        v
    }

    /// The slots that hold a claimed directory, by number.
    pub fn claimed_slots(&self) -> Vec<usize> {
        let mut v: Vec<usize> = self
            .claimed_dirs()
            .iter()
            .filter_map(|d| d.file_name()?.to_str()?.parse().ok())
            .collect();
        v.sort();
        v
    }

    /// Drop a job this slot claimed that will not be gated.
    pub fn discard(&self, slot: usize, job: &Job) {
        if fs::remove_file(self.claimed_slot(slot).join(job.file())).is_ok() {
            self.said(job, DROPPED, json!({}));
        }
    }

    /// Keeps the gate's whole output for a verdict that is not a pass, so a fault can be read
    /// after the verdict has been taken. Returns where it went.
    pub fn retain_output(&self, job: &Job, out: &str) -> std::io::Result<PathBuf> {
        let dir = self.root.join("output");
        fs::create_dir_all(&dir)?;
        let path = dir.join(job.file().replace(".json", ".out"));
        atomic_write(&path, out)?;
        let mut kept: Vec<_> = fs::read_dir(&dir)?
            .flatten()
            .filter_map(|e| Some((e.metadata().ok()?.modified().ok()?, e.path())))
            .collect();
        kept.sort();
        let excess = kept.len().saturating_sub(RETAINED_OUTPUTS);
        for (_, old) in kept.into_iter().take(excess) {
            let _ = fs::remove_file(old);
        }
        Ok(path)
    }

    /// Ask a bead's running gate to give the host to a round; `Err` when it cannot be asked yet.
    pub fn yield_to_round(&self, bead: &str, branch: &str) -> Result<String, String> {
        let run = self.root.parent().unwrap_or(&self.root);
        gate::machine::request_host_round_cancel(run, &gate::machine::id_for(bead, branch))
    }

    /// File a finished run. A run cancelled for a host round files nothing: its job goes back to
    /// the inbox as it was claimed. A run that ended without a verdict (a death at the cap, a build
    /// stall) goes back to the inbox only while nothing else is gating; a second such run of
    /// the tip is filed and the bead held, so the same tip is never run blind a third time.
    pub fn settle(&self, slot: usize, d: &Done) -> std::io::Result<Settled> {
        let reason = d.run.reason_or("unspecified");
        if d.run.outcome == crate::model::GateOutcome::NoVerdict && reason == HOST_ROUND {
            let claimed = self.claimed_slot(slot).join(d.job.file());
            if !self.return_to_inbox(&claimed, &d.job) {
                return Err(std::io::Error::other(format!(
                    "{} could not be queued again",
                    d.job.tip
                )));
            }
            return Ok(Settled::Requeued);
        }
        let blind = d.run.cap_death()
            || (d.run.outcome == crate::model::GateOutcome::NoVerdict && reason == BUILD_STALL);
        if !blind {
            self.complete(slot, d)?;
            return Ok(Settled::Filed);
        }
        let mut job = d.job.clone();
        job.deaths.push(self.death_evidence(&job, d));
        if job.deaths.len() < 2 {
            if self.another_gate_runs(slot) {
                self.complete(slot, d)?;
                return Ok(Settled::Filed);
            }
            job.queued = nanos();
            job.priority = no_priority();
            let body = serde_json::to_string(&job).map_err(std::io::Error::other)?;
            atomic_write(&self.dir(Where::Inbox).join(job.file()), &body)?;
            let _ = fs::remove_file(self.claimed_slot(slot).join(job.file()));
            self.said(&job, QUEUED, json!({}));
            return Ok(Settled::Requeued);
        }
        let hold = Hold {
            bead: job.bead.clone(),
            reason: format!("gate: no verdict twice on {} ({reason})", job.tip),
        };
        let filed = if reason == BUILD_STALL {
            Done {
                job,
                gate: String::new(),
                ..d.clone()
            }
        } else {
            let out = format!(
                "{}\ngate: VERDICT=NO_VERDICT reason={} branch={} repo={} suite=-\ngate-worker: the gate died at its cap on {} runs of {}: {}\n",
                d.run.out,
                DIED_TWICE,
                job.branch,
                job.repo,
                job.deaths.len(),
                job.tip,
                job.deaths.join("; ")
            );
            let run = GateRun::parse(crate::model::GATE_NOVERDICT, out);
            Done {
                job,
                run,
                started_ms: d.started_ms,
                finished_ms: d.finished_ms,
                gate: String::new(),
            }
        };
        self.complete(slot, &filed)?;
        Ok(Settled::Held(hold))
    }

    fn another_gate_runs(&self, slot: usize) -> bool {
        self.claimed_slots()
            .into_iter()
            .any(|s| s != slot && !self.claimed(s).is_empty())
    }

    fn death_evidence(&self, job: &Job, d: &Done) -> String {
        let log = self
            .root
            .parent()
            .map(|r| r.join("gate.log"))
            .and_then(|p| fs::read_to_string(p).ok())
            .unwrap_or_default();
        let mark = format!(" {} ", job.branch);
        let line = log
            .lines()
            .rev()
            .find(|l| l.contains(&mark) && l.contains(" phases="));
        match line.and_then(|l| l.find(" ran=").map(|i| l[i..].trim().to_string())) {
            Some(t) => t,
            None => format!(
                "ran={}ms (no phase timings in gate.log)",
                d.finished_ms.saturating_sub(d.started_ms)
            ),
        }
    }

    /// What the gate's own run record says the lifecycle held of this job's tip. A record with
    /// none for that tip is a gate that died before it said, whose write may have applied.
    fn recording_of(&self, job: &Job) -> gate::recording::Recording {
        self.root
            .parent()
            .and_then(|run| gate::machine::load(run, &gate::machine::id_for(&job.bead, "")).ok())
            .flatten()
            .and_then(|r| r.recording)
            .filter(|r| r.tip == job.tip)
            .unwrap_or_else(|| {
                gate::recording::Recording::unavailable(
                    &job.tip,
                    &format!(
                        "the gate recorded no outcome for {}; whether its write applied is not known",
                        job.tip
                    ),
                )
            })
    }

    pub fn complete(&self, slot: usize, d: &Done) -> std::io::Result<()> {
        let d = &Done {
            gate: self.gate.clone(),
            ..d.clone()
        };
        let body = serde_json::to_string(d).map_err(std::io::Error::other)?;
        atomic_write(&self.dir(Where::Done).join(d.job.file()), &body)?;
        let _ = fs::remove_file(self.claimed_slot(slot).join(d.job.file()));
        self.said(
            &d.job,
            VERDICT,
            verdict_payload(d, &self.recording_of(&d.job)),
        );
        Ok(())
    }
}

/// The fields the gate's own trial publishes on this topic, from the run being filed.
fn verdict_payload(d: &Done, recording: &gate::recording::Recording) -> Value {
    let run = gate::telemetry::GateRun {
        status: d.run.outcome.word().to_string(),
        rc: d.run.rc,
        reason: d.run.reason.clone().unwrap_or_default(),
        ..Default::default()
    };
    gate::publish::gate_payload_recorded(
        &run,
        gate::stopped::Stopped::in_verdict(&d.run.out).as_ref(),
        Some(recording),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::tmpdir;

    const CAP: &str = "gate: VERDICT=NO_VERDICT reason=died branch=b repo=r suite=-\ngate: VERDICT=FAIL reason=over-cap branch=b repo=r suite=-\n";

    fn dead(job: &Job) -> Done {
        Done {
            job: job.clone(),
            run: GateRun::parse(1, CAP.into()),
            started_ms: 1,
            finished_ms: 2001,
            gate: String::new(),
        }
    }

    type Heard = std::sync::Arc<std::sync::Mutex<Vec<(String, Value)>>>;

    fn heard(q: GateQueue) -> (GateQueue, Heard) {
        let said = Heard::default();
        let into = said.clone();
        (
            q.announcing(std::sync::Arc::new(move |t, p| {
                into.lock().unwrap().push((t.to_string(), p.clone()))
            })),
            said,
        )
    }

    fn recorded_run(run: &Path, bead: &str) {
        let mut r = gate::machine::Run::new(bead, "spira/x", "spira");
        r.record(gate::machine::GateState::Queued, "q", 1).unwrap();
        gate::machine::save(run, &r).unwrap();
    }

    #[test_id(tn0mjoe)]
    #[test]
    fn withdrawing_a_bead_drops_its_queued_job_and_says_so_and_leaves_other_beads_alone() {
        let d = tmpdir("withdraw-queued");
        let (q, said) = heard(GateQueue::new(&d).with_gate(""));
        q.enqueue(&Job::new("r", "spira/sp-a", "sp-a", "t1", false))
            .unwrap();
        q.enqueue(&Job::new("r", "spira/sp-b", "sp-b", "t1", false))
            .unwrap();
        q.withdraw_bead("sp-a", "sent back").unwrap();
        let left: Vec<String> = q.queued().into_iter().map(|j| j.bead).collect();
        assert_eq!(left, ["sp-b"]);
        let dropped = said
            .lock()
            .unwrap()
            .iter()
            .filter(|(t, p)| t == "gate/r/sp-a" && p["phase"] == "dropped")
            .count();
        assert_eq!(dropped, 1);
    }

    #[test_id(tj9q59y)]
    #[test]
    fn withdrawing_a_bead_whose_job_is_claimed_asks_its_gate_to_cancel_and_one_not_yet_running_is_refused(
    ) {
        let d = tmpdir("withdraw-claimed");
        let q = GateQueue::new(&d).with_gate("");
        q.enqueue(&Job::new("r", "spira/sp-a", "sp-a", "t1", false))
            .unwrap();
        q.claim(0).unwrap();
        let early = q.withdraw_bead("sp-a", "sent back").unwrap_err();
        assert!(early.contains("no gate run"), "{early}");
        assert!(!gate::machine::cancel_requested(&d, "sp-a"));
        recorded_run(&d, "sp-a");
        q.withdraw_bead("sp-a", "sent back").unwrap();
        assert!(gate::machine::cancel_requested(&d, "sp-a"));
    }

    #[test_id(tqzddao)]
    #[test]
    fn each_move_of_a_job_is_said_as_its_phase_and_a_verdict_keeps_the_trials_fields() {
        let d = tmpdir("said");
        let (q, said) = heard(GateQueue::new(&d).with_gate(""));
        let job = Job::new("r", "spira/sp-a", "sp-a", "t1", false);
        q.enqueue(&job).unwrap();
        q.claim_job(0, "r", "spira/sp-a", "t1").unwrap();
        q.recover(0);
        q.claim(0).unwrap();
        let red = "gate: VERDICT=FAIL reason=branch-red branch=spira/sp-a repo=r suite=-\n";
        q.settle(
            0,
            &Done {
                job: job.clone(),
                run: GateRun::parse(1, red.into()),
                started_ms: 1,
                finished_ms: 2,
                gate: String::new(),
            },
        )
        .unwrap();
        let moved = Job::new("r", "spira/sp-a", "sp-a", "t2", false);
        q.enqueue(&moved).unwrap();
        assert!(q.withdraw("r", "spira/sp-a", "t2"));
        let said = said.lock().unwrap().clone();
        assert!(said.iter().all(|(t, _)| t == "gate/r/sp-a"), "{said:?}");
        let phases: Vec<&str> = said
            .iter()
            .map(|(_, p)| p["phase"].as_str().unwrap())
            .collect();
        assert_eq!(
            phases,
            ["queued", "claimed", "queued", "claimed", "verdict", "queued", "dropped"]
        );
        let verdict = &said[4].1;
        assert_eq!(
            *verdict,
            json!({"status": "FAIL", "rc": 1, "reason": "branch-red", "over_cap": false, "killed_by": null, "recording": {"outcome": "unavailable", "tip": "t1", "evidence": "the gate recorded no outcome for t1; whether its write applied is not known"}, "phase": "verdict", "branch": "spira/sp-a", "tip": "t1"})
        );
    }

    fn verdict_said(d: &Path, tip: &str) -> Value {
        let (q, said) = heard(GateQueue::new(d).with_gate(""));
        let job = Job::new("r", "spira/sp-a", "sp-a", tip, false);
        q.enqueue(&job).unwrap();
        q.claim(0).unwrap();
        let ok = "gate: VERDICT=PASS reason=- branch=spira/sp-a repo=r suite=-\n";
        q.settle(
            0,
            &Done {
                job,
                run: GateRun::parse(0, ok.into()),
                started_ms: 1,
                finished_ms: 2,
                gate: String::new(),
            },
        )
        .unwrap();
        let said = said.lock().unwrap();
        let (_, v) = said.iter().find(|(_, p)| p["phase"] == "verdict").unwrap();
        v.clone()
    }

    #[test_id(tbalp8s)]
    #[test]
    fn a_verdict_carries_the_recording_the_gates_own_record_holds_for_that_tip() {
        let d = tmpdir("said-recording");
        let held = gate::recording::Recording {
            outcome: gate::recording::Outcome::Refused,
            tip: "t1".into(),
            held: Some("t2".into()),
            evidence: Some("tip mismatch".into()),
            why: None,
            cause: None,
        };
        let mut r = gate::machine::Run::new("sp-a", "spira/sp-a", "r");
        r.record(gate::machine::GateState::Queued, "q", 1).unwrap();
        r.recording = Some(held.clone());
        gate::machine::save(&d, &r).unwrap();
        assert_eq!(verdict_said(&d, "t1")["recording"], held.to_json());
    }

    #[test_id(tjkuf9m)]
    #[test]
    fn a_verdict_whose_gate_recorded_nothing_for_its_tip_says_unavailable_not_not_attempted() {
        let d = tmpdir("said-no-recording");
        let said = verdict_said(&d, "t1");
        assert_eq!(said["recording"]["outcome"], "unavailable");
        assert!(said["recording"]["evidence"]
            .as_str()
            .unwrap()
            .contains("recorded no outcome for t1"));
        let mut r = gate::machine::Run::new("sp-a", "spira/sp-a", "r");
        r.record(gate::machine::GateState::Queued, "q", 1).unwrap();
        r.recording = Some(gate::recording::Recording::not_attempted("t0", "no tip"));
        gate::machine::save(&d, &r).unwrap();
        assert_eq!(
            verdict_said(&d, "t3")["recording"]["outcome"],
            "unavailable",
            "another tip's record is not this tip's"
        );
    }

    #[test_id(tatzn97)]
    #[test]
    fn a_run_that_died_alone_says_it_is_queued_again() {
        let d = tmpdir("said-requeue");
        let (q, said) = heard(GateQueue::new(&d));
        let job = Job::new("r", "spira/sp-a", "sp-a", "t1", false);
        q.enqueue(&job).unwrap();
        let claimed = q.claim(0).unwrap();
        assert_eq!(q.settle(0, &dead(&claimed)).unwrap(), Settled::Requeued);
        let phases: Vec<Value> = said
            .lock()
            .unwrap()
            .iter()
            .map(|(_, p)| p["phase"].clone())
            .collect();
        assert_eq!(phases, [json!("queued"), json!("claimed"), json!("queued")]);
    }

    #[test_id(tdj6dxf)]
    #[test]
    fn pending_lists_inbox_and_slot_claims_and_leaves_an_unparsable_file_in_place() {
        let d = tmpdir("pending");
        let q = GateQueue::new(&d);
        q.enqueue(&Job::new("r", "spira/sp-a", "sp-a", "t1", false).with_priority(0))
            .unwrap();
        q.enqueue(&Job::new("r", "spira/sp-b", "sp-b", "t2", false).with_priority(1))
            .unwrap();
        let claimed = q.claim(1).unwrap();
        let junk = d.join("gate-worker/inbox/x.json");
        fs::write(&junk, "not json").unwrap();
        let mut got: Vec<(Where, String)> =
            q.pending().into_iter().map(|(w, j)| (w, j.bead)).collect();
        got.sort_by(|a, b| a.1.cmp(&b.1));
        let want = if claimed.bead == "sp-a" {
            [(Where::Claimed, "sp-a"), (Where::Inbox, "sp-b")]
        } else {
            [(Where::Inbox, "sp-a"), (Where::Claimed, "sp-b")]
        };
        assert_eq!(got, want.map(|(w, b)| (w, b.to_string())));
        assert!(junk.exists(), "a read-only listing must not move a file");
        assert!(!d.join("gate-worker/refused").exists());
    }

    #[test_id(tsg7zxm)]
    #[test]
    fn a_recorded_red_verdict_gives_the_failing_step_and_line_and_an_absent_one_gives_none() {
        let d = tmpdir("failing-at");
        let q = GateQueue::new(&d).with_gate("");
        let job = Job::new("r", "spira/b", "b", "t1", false);
        let out = "error: callers.rs:726 retires x_secs\ngate: VERDICT=FAIL reason=suites-failed branch=b repo=r suite=test-a.sh\n";
        q.complete(
            0,
            &Done {
                job: job.clone(),
                run: GateRun::parse(1, out.into()),
                started_ms: 1,
                finished_ms: 2,
                gate: String::new(),
            },
        )
        .unwrap();
        assert_eq!(
            q.failing_at("r", "spira/b", "t1").unwrap(),
            "failing step: test-a.sh; failing line: error: callers.rs:726 retires x_secs"
        );
        assert_eq!(q.failing_at("r", "spira/b", "other-tip"), None);
    }

    #[test_id(to5q861)]
    #[test]
    fn a_first_cap_death_goes_back_to_the_inbox_behind_every_other_job() {
        let d = tmpdir("settle-first");
        let q = GateQueue::new(&d);
        let job = Job::new("r", "spira/sp-a", "sp-a", "t1", false).with_priority(0);
        q.enqueue(&job).unwrap();
        let other = Job::new("r", "spira/sp-b", "sp-b", "t2", false).with_priority(3);
        q.enqueue(&other).unwrap();
        let claimed = q.claim(0).unwrap();
        assert_eq!(claimed.branch, "spira/sp-a");
        assert_eq!(q.settle(0, &dead(&claimed)).unwrap(), Settled::Requeued);
        assert_eq!(q.find("r", "spira/sp-a", "t1"), Some(Where::Inbox));
        assert_eq!(
            q.queued()
                .iter()
                .map(|j| j.branch.as_str())
                .collect::<Vec<_>>(),
            ["spira/sp-b", "spira/sp-a"]
        );
        assert_eq!(
            q.queued()[1].deaths,
            ["ran=2000ms (no phase timings in gate.log)"]
        );
    }

    const STALL: &str = "gate: VERDICT=NO_VERDICT reason=build-stall branch=b repo=r suite=-\n";

    fn stalled(job: &Job) -> Done {
        Done {
            job: job.clone(),
            run: GateRun::parse(75, STALL.into()),
            started_ms: 1,
            finished_ms: 2001,
            gate: String::new(),
        }
    }

    #[test_id(t40spe9)]
    #[test]
    fn a_death_at_an_unchanged_tip_while_another_gate_runs_is_filed_not_queued() {
        let d = tmpdir("settle-busy");
        let q = GateQueue::new(&d);
        q.enqueue(&Job::new("r", "spira/sp-a", "sp-a", "t1", false))
            .unwrap();
        q.enqueue(&Job::new("r", "spira/sp-b", "sp-b", "t2", false))
            .unwrap();
        let a = q.claim(0).unwrap();
        let _b = q.claim(1).unwrap();
        assert_eq!(q.settle(0, &dead(&a)).unwrap(), Settled::Filed);
        assert_eq!(q.find("r", "spira/sp-a", "t1"), Some(Where::Done));
    }

    #[test_id(tcbmewt)]
    #[test]
    fn a_build_stall_alone_is_queued_again_once() {
        let d = tmpdir("settle-stall");
        let q = GateQueue::new(&d);
        q.enqueue(&Job::new("r", "spira/sp-a", "sp-a", "t1", false))
            .unwrap();
        let a = q.claim(0).unwrap();
        assert_eq!(q.settle(0, &stalled(&a)).unwrap(), Settled::Requeued);
        assert_eq!(q.find("r", "spira/sp-a", "t1"), Some(Where::Inbox));
    }

    #[test_id(t5ozr2h)]
    #[test]
    fn a_second_verdictless_run_of_one_tip_holds_the_bead_naming_tip_and_reason() {
        let d = tmpdir("settle-hold");
        let q = GateQueue::new(&d);
        let mut job = Job::new("r", "spira/sp-a", "sp-a", "t1", false);
        job.deaths = vec!["ran=297s rc=75 died phases=build:200".into()];
        q.enqueue(&job).unwrap();
        let claimed = q.claim(0).unwrap();
        let Settled::Held(h) = q.settle(0, &stalled(&claimed)).unwrap() else {
            panic!("not held")
        };
        assert_eq!(h.bead, "sp-a");
        assert_eq!(h.reason, "gate: no verdict twice on t1 (build-stall)");
        assert_eq!(q.find("r", "spira/sp-a", "t1"), Some(Where::Done));
    }

    #[test_id(tma2aks)]
    #[test]
    fn a_gate_cancelled_twice_at_one_tip_is_filed_both_times_and_never_holds_the_bead() {
        let d = tmpdir("settle-cancelled");
        let q = GateQueue::new(&d);
        let out = "gate: VERDICT=NO_VERDICT reason=cancelled branch=spira/sp-a repo=r suite=-\n";
        for _ in 0..3 {
            q.enqueue(&Job::new("r", "spira/sp-a", "sp-a", "t1", false))
                .unwrap();
            let claimed = q.claim(0).unwrap();
            let cancelled = Done {
                job: claimed,
                run: GateRun::parse(crate::model::GATE_NOVERDICT, out.into()),
                started_ms: 1,
                finished_ms: 2,
                gate: String::new(),
            };
            assert!(matches!(q.settle(0, &cancelled).unwrap(), Settled::Filed));
            assert!(q.take_done("r", "spira/sp-a", "t1").is_some());
        }
    }

    #[test_id(tg4blt7)]
    #[test]
    fn a_deadline_or_phase_cap_no_verdict_is_filed_never_queued_again() {
        let d = tmpdir("settle-deadline");
        let q = GateQueue::new(&d);
        for (i, reason) in ["deadline", "phase-cap"].iter().enumerate() {
            let tip = format!("t{i}");
            q.enqueue(&Job::new("r", "spira/sp-a", "sp-a", &tip, false))
                .unwrap();
            let job = q.claim(0).unwrap();
            let out = format!("gate: VERDICT=NO_VERDICT reason={reason} branch=b repo=r suite=-\n");
            let done = Done {
                job,
                run: GateRun::parse(75, out),
                started_ms: 1,
                finished_ms: 2,
                gate: String::new(),
            };
            assert_eq!(q.settle(0, &done).unwrap(), Settled::Filed, "{reason}");
            assert_eq!(q.find("r", "spira/sp-a", &tip), Some(Where::Done));
        }
    }

    #[test_id(ts6ofdd)]
    #[test]
    fn a_second_cap_death_is_filed_naming_both_runs_and_a_pass_is_filed_as_it_is() {
        let d = tmpdir("settle-second");
        let q = GateQueue::new(&d);
        let mut job = Job::new("r", "spira/sp-a", "sp-a", "t1", false);
        job.deaths = vec!["ran=297s phases=build:200".into()];
        q.enqueue(&job).unwrap();
        let claimed = q.claim(0).unwrap();
        assert!(matches!(
            q.settle(0, &dead(&claimed)).unwrap(),
            Settled::Held(_)
        ));
        let run = q.take_done("r", "spira/sp-a", "t1").unwrap().run;
        assert_eq!(run.reason.as_deref(), Some(DIED_TWICE));
        assert!(
            run.out.contains("ran=297s phases=build:200; ran=2000ms"),
            "{}",
            run.out
        );

        q.enqueue(&Job::new("r", "spira/sp-c", "sp-c", "t3", false))
            .unwrap();
        let c = q.claim(0).unwrap();
        let pass = Done {
            job: c,
            run: GateRun::parse(0, "gate: VERDICT=PASS reason=ok".into()),
            started_ms: 1,
            finished_ms: 2,
            gate: String::new(),
        };
        assert_eq!(q.settle(0, &pass).unwrap(), Settled::Filed);
        assert!(q.take_done("r", "spira/sp-c", "t3").is_some());
    }

    fn done(job: &Job) -> Done {
        Done {
            job: job.clone(),
            run: GateRun::parse(0, "ok".into()),
            started_ms: 1,
            finished_ms: 2,
            gate: String::new(),
        }
    }

    #[test_id(tny65ng)]
    #[test]
    fn a_verdict_filed_by_another_gate_is_not_this_gates_to_replay_and_the_tip_is_queued_again() {
        let dir = tmpdir("gq-gate");
        let old = GateQueue::new(&dir).with_gate("release-a");
        let job = Job::new("r", "spira/sp-1", "sp-1", "t1", false);
        old.enqueue(&job).unwrap();
        let claimed = old.claim(0).unwrap();
        old.complete(0, &done(&claimed)).unwrap();
        assert!(old.peek_done("r", "spira/sp-1", "t1").is_some());
        let new = GateQueue::new(&dir).with_gate("release-b");
        assert!(new.peek_done("r", "spira/sp-1", "t1").is_none());
        assert!(new.take_done("r", "spira/sp-1", "t1").is_none());
        assert!(new.enqueue(&job).unwrap(), "judged afresh");
        assert!(new.peek_done("r", "spira/sp-1", "t1").is_none());
    }

    #[test_id(t0c2gig)]
    #[test]
    fn forgetting_a_done_verdict_lets_the_same_tip_be_queued() {
        let dir = tmpdir("gq-gate");
        let q = GateQueue::new(&dir).with_gate("g");
        let job = Job::new("r", "spira/sp-1", "sp-1", "t1", false);
        q.enqueue(&job).unwrap();
        let c = q.claim(0).unwrap();
        q.complete(0, &done(&c)).unwrap();
        assert!(!q.enqueue(&job).unwrap());
        assert!(q.forget_done("r", "spira/sp-1", "t1"));
        assert!(q.enqueue(&job).unwrap());
    }

    #[test_id(tyrecrl)]
    #[test]
    fn enqueue_is_idempotent_per_tip_and_replaces_a_moved_tip() {
        let d = tmpdir("gq1");
        let q = GateQueue::new(&d);
        let a = Job::new("r", "spira/sp-a", "sp-a", "aaa", false);
        assert!(q.enqueue(&a).unwrap());
        assert!(!q.enqueue(&a).unwrap());
        let moved = Job::new("r", "spira/sp-a", "sp-a", "bbb", false);
        assert!(q.enqueue(&moved).unwrap());
        assert_eq!(
            q.queued()
                .iter()
                .map(|j| j.tip.as_str())
                .collect::<Vec<_>>(),
            vec!["bbb"]
        );
    }

    #[test_id(txw9lli)]
    #[test]
    fn a_p0_queued_after_a_p2_is_claimed_first() {
        let d = tmpdir("gq-pri");
        let q = GateQueue::new(&d);
        q.enqueue(&Job::new("r", "spira/sp-p2", "sp-p2", "t1", false).with_priority(2))
            .unwrap();
        q.enqueue(&Job::new("r", "spira/sp-p0", "sp-p0", "t2", false).with_priority(0))
            .unwrap();
        assert_eq!(q.claim(0).unwrap().bead, "sp-p0");
    }

    #[test_id(tfdurdc)]
    #[test]
    fn an_express_job_is_claimed_before_an_older_lower_priority_number() {
        let d = tmpdir("gq-express");
        let q = GateQueue::new(&d);
        q.enqueue(&Job::new("r", "spira/sp-p0", "sp-p0", "t1", false).with_priority(0))
            .unwrap();
        q.enqueue(
            &Job::new("r", "spira/sp-x", "sp-x", "t2", false)
                .with_priority(1)
                .with_express(true),
        )
        .unwrap();
        assert_eq!(q.claim(0).unwrap().bead, "sp-x");
    }

    #[test_id(tuwn4k3)]
    #[test]
    fn a_base_fix_still_ranks_above_an_express_job() {
        let d = tmpdir("gq-fix-express");
        let q = GateQueue::new(&d);
        q.enqueue(
            &Job::new("r", "spira/sp-x", "sp-x", "t1", false)
                .with_priority(0)
                .with_express(true),
        )
        .unwrap();
        q.enqueue(&Job::new("r", "spira/sp-f", "sp-f", "t2", true).with_priority(3))
            .unwrap();
        assert_eq!(q.claim(0).unwrap().bead, "sp-f");
    }

    #[test_id(t7zqxi9)]
    #[test]
    fn a_job_file_without_express_still_parses() {
        let j = Job::new("r", "spira/sp-a", "sp-a", "t", false);
        let mut v = serde_json::to_value(&j).unwrap();
        v.as_object_mut().unwrap().remove("express");
        assert!(!serde_json::from_value::<Job>(v).unwrap().express);
    }

    #[test_id(t35znuh)]
    #[test]
    fn a_p0_in_a_busy_repo_is_claimed_before_a_p2_in_an_idle_repo() {
        let d = tmpdir("gq-busy-p0");
        let q = GateQueue::new(&d);
        q.enqueue(&Job::new("A", "spira/a1", "a1", "t1", false).with_priority(2))
            .unwrap();
        assert_eq!(q.claim(0).unwrap().repo, "A");
        q.enqueue(&Job::new("A", "spira/a2", "a2", "t2", false).with_priority(0))
            .unwrap();
        q.enqueue(&Job::new("B", "spira/b", "b", "tb", false).with_priority(2))
            .unwrap();
        assert_eq!(q.claim(1).unwrap().bead, "a2");
    }

    #[test_id(tt2kobk)]
    #[test]
    fn a_free_slot_goes_to_the_repo_holding_fewest_even_behind_older_jobs() {
        let d = tmpdir("gq-fair");
        let q = GateQueue::new(&d);
        for (i, b) in ["a1", "a2", "a3", "a4"].iter().enumerate() {
            q.enqueue(
                &Job::new("A", &format!("spira/{b}"), b, &format!("t{i}"), false).with_priority(2),
            )
            .unwrap();
        }
        q.enqueue(&Job::new("B", "spira/b1", "b1", "tb", false).with_priority(2))
            .unwrap();
        assert_eq!(q.claim(0).unwrap().repo, "A");
        assert_eq!(q.claim(1).unwrap().repo, "B");
        assert_eq!(q.claim(2).unwrap().repo, "A");
    }

    #[test_id(tq17r2l)]
    #[test]
    fn all_slots_held_by_a_repo_still_yield_to_a_queued_other_repo() {
        let d = tmpdir("gq-fair2");
        let q = GateQueue::new(&d);
        for i in 0..3 {
            q.enqueue(
                &Job::new("A", &format!("spira/a{i}"), "a", &format!("t{i}"), false)
                    .with_priority(4),
            )
            .unwrap();
        }
        assert_eq!(q.claim(0).unwrap().repo, "A");
        assert_eq!(q.claim(1).unwrap().repo, "A");
        q.enqueue(&Job::new("B", "spira/b", "b", "tb", false).with_priority(4))
            .unwrap();
        assert_eq!(q.claim(2).unwrap().repo, "B");
    }

    #[test_id(tql3jlk)]
    #[test]
    fn claim_takes_base_fixes_first_then_oldest_and_a_verdict_is_taken_once() {
        let d = tmpdir("gq2");
        let q = GateQueue::new(&d);
        let first = Job::new("r", "spira/sp-1", "sp-1", "t1", false);
        let second = Job::new("r", "spira/sp-2", "sp-2", "t2", false);
        let fix = Job::new("r", "spira/sp-3", "sp-3", "t3", true);
        for j in [&first, &second, &fix] {
            q.enqueue(j).unwrap();
        }
        let order: Vec<String> = std::iter::from_fn(|| q.claim(0)).map(|j| j.bead).collect();
        assert_eq!(order, ["sp-3", "sp-1", "sp-2"]);
        assert_eq!(q.find("r", "spira/sp-1", "t1"), Some(Where::Claimed));
        q.complete(0, &done(&first)).unwrap();
        assert_eq!(q.find("r", "spira/sp-1", "t1"), Some(Where::Done));
        assert!(q.take_done("r", "spira/sp-1", "other").is_none());
        assert!(q.take_done("r", "spira/sp-1", "t1").is_some());
        assert!(q.take_done("r", "spira/sp-1", "t1").is_none());
    }

    #[test_id(to34626)]
    #[test]
    fn recover_returns_a_dead_workers_claim_and_garbage_is_refused() {
        let d = tmpdir("gq3");
        let q = GateQueue::new(&d);
        q.enqueue(&Job::new("r", "spira/sp-1", "sp-1", "t1", false))
            .unwrap();
        q.claim(0).unwrap();
        assert!(q.queued().is_empty());
        q.recover(0);
        assert_eq!(q.queued().len(), 1);
        fs::write(d.join("gate-worker/inbox/junk.json"), "{").unwrap();
        assert_eq!(q.queued().len(), 1);
        assert!(d.join("gate-worker/refused/junk.json").exists());
    }

    #[test_id(tj0whp1)]
    #[test]
    fn releasing_one_claimed_job_returns_it_and_leaves_the_slots_other_claim() {
        let d = tmpdir("gq-release");
        let q = GateQueue::new(&d);
        q.enqueue(&Job::new("r", "spira/sp-1", "sp-1", "t1", false))
            .unwrap();
        q.enqueue(&Job::new("s", "spira/sp-2", "sp-2", "t2", false))
            .unwrap();
        q.claim_job(0, "r", "spira/sp-1", "t1").unwrap();
        q.claim_job(0, "s", "spira/sp-2", "t2").unwrap();
        assert!(q.release(0, "s", "spira/sp-2", "t2").is_some());
        assert_eq!(q.find("s", "spira/sp-2", "t2"), Some(Where::Inbox));
        assert_eq!(q.find("r", "spira/sp-1", "t1"), Some(Where::Claimed));
        assert_eq!(q.running_by_repo().get("s"), None);
        assert!(q.release(0, "s", "spira/sp-2", "t2").is_none());
    }

    #[test_id(tcmzwp9)]
    #[test]
    fn two_slots_claim_the_same_job_only_once() {
        let d = tmpdir("gq4");
        let q = GateQueue::new(&d);
        q.enqueue(&Job::new("r", "spira/sp-1", "sp-1", "t1", false))
            .unwrap();
        // Both slots see the same inbox listing before either renames; only one rename of
        // the shared source path can succeed (sp-kbjv6 "wave N concurrent drains").
        assert!(q.claim(0).is_some());
        assert!(q.claim(1).is_none());
    }

    #[test_id(trpsf7y)]
    #[test]
    fn a_live_slots_claim_survives_another_slots_recover() {
        let d = tmpdir("gq5");
        let q = GateQueue::new(&d);
        q.enqueue(&Job::new("r", "spira/sp-1", "sp-1", "t1", false))
            .unwrap();
        let job = q.claim(1).unwrap();
        // A fresh worker starting up on slot 0 sweeps its own (empty) claimed/0, never
        // slot 1's still-live claim — the bug this partitioning fixes.
        q.recover(0);
        assert_eq!(
            q.find("r", "spira/sp-1", "t1"),
            Some(Where::Claimed),
            "slot 1's live claim must not be swept back to inbox by slot 0's recover"
        );
        assert!(q.queued().is_empty());
        q.complete(1, &done(&job)).unwrap();
        assert_eq!(q.find("r", "spira/sp-1", "t1"), Some(Where::Done));
    }

    #[test_id(tr30o4q)]
    #[test]
    fn a_flat_legacy_claim_is_recovered_by_slot_0_and_not_by_slot_1() {
        let d = tmpdir("gq6");
        let q = GateQueue::new(&d);
        // The pre-N-worker layout: a job claimed straight under claimed/, no slot
        // subdirectory — left behind by the single-worker release, or still live in an
        // old-release worker caught mid-deploy.
        let job = Job::new("r", "spira/sp-1", "sp-1", "t1", false);
        fs::create_dir_all(d.join("gate-worker/claimed")).unwrap();
        fs::write(
            d.join("gate-worker/claimed").join(job.file()),
            serde_json::to_string(&job).unwrap(),
        )
        .unwrap();
        assert_eq!(q.find("r", "spira/sp-1", "t1"), Some(Where::Claimed));

        // Slot 1 never touches a flat claim — only slot 0 (the pre-existing worker.lock
        // name, mutually exclusive with whoever could have left it) may recover one.
        q.recover(1);
        assert_eq!(
            q.find("r", "spira/sp-1", "t1"),
            Some(Where::Claimed),
            "slot 1 must not recover a flat legacy claim"
        );
        assert!(q.queued().is_empty());

        q.recover(0);
        assert_eq!(
            q.find("r", "spira/sp-1", "t1"),
            Some(Where::Inbox),
            "slot 0 returns the flat legacy claim to the inbox"
        );
        assert_eq!(q.queued().len(), 1);
    }
}
