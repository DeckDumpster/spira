//! The per-repo pacing a round scheduler owes its operator: hold on a red, back off on a
//! harness fault, page an orphaned open round. State lives in files under
//! `<run>/rounds-pace/<repo>/` so one repo's hold never touches another's; a person sets and
//! lifts one with `batcher pause-set` and `batcher pause-lift`, which record who did.

use spira_pub::report::{Bus, Reporter};
use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use spira_config::scoped_stop;

pub const PACE_OWNER: &str = "batcher";

pub const STOP_AFTER: u32 = 2;
pub const NO_VM_STOP_AFTER: u32 = 3;
pub const REFUSAL_WINDOW_SECS: u64 = 1800;
pub const REFUSAL_STOP_AFTER: u32 = 2;
pub const PAUSE_LIFTS_MAX: u32 = 1;

#[derive(Default, Clone, PartialEq, Debug)]
pub struct State {
    pub infra: u32,
    pub no_vm: u32,
    pub paged_open: String,
    pub orphan: String,
    pub orphan_since: u64,
    pub redriven: String,
    pub pause_lifts: u32,
}

/// Why a cut failed, decided where the failure is produced; the pacing reads the kind and never
/// the message.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum CutKind {
    /// The harness produced no verdict (VM lost, over cap, certify environment fault).
    Infra,
    /// Any other failure: fails the pass, never pauses or backs off.
    Other,
}

#[derive(Clone, PartialEq, Debug)]
pub struct CutError {
    pub kind: CutKind,
    pub msg: String,
}

impl CutError {
    pub fn new(kind: CutKind, msg: impl Into<String>) -> CutError {
        CutError {
            kind,
            msg: msg.into(),
        }
    }
}

impl std::fmt::Display for CutError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.msg)
    }
}

impl From<String> for CutError {
    fn from(msg: String) -> CutError {
        CutError::new(CutKind::Other, msg)
    }
}

impl From<&str> for CutError {
    fn from(msg: &str) -> CutError {
        CutError::new(CutKind::Other, msg)
    }
}

#[derive(PartialEq, Debug)]
pub enum Outcome {
    Quiet,
    Red,
    Infra,
    /// The round's red was not judged: it is abandoned uncharged and the pace is unchanged.
    AttributionFaulted,
    /// A green round's landing was refused: the round stays open and a person is told.
    LandRefused,
    NoVm,
    OpenFailed,
}

#[derive(PartialEq, Debug)]
pub enum Hold {
    Paused,
    CutHeld,
    Stopped,
}

#[derive(Default, PartialEq, Debug)]
pub struct Effects {
    pub pause: bool,
    pub stop: bool,
}

/// The cut's result and the repo's local verdict (`verdict`, `at`) as written during the pass.
/// A cut that admitted nothing is `Quiet` whatever its wording: only a round that ran and did
/// not land is red.
pub fn classify(
    result: &Result<(), CutError>,
    verdict: Option<(&str, u64)>,
    pass_start: u64,
) -> Outcome {
    match result.as_ref().err().map(|e| e.kind) {
        Some(CutKind::Infra) => Outcome::Infra,
        Some(CutKind::Other) => Outcome::Quiet,
        None if matches!(verdict, Some(("red", at)) if at >= pass_start) => Outcome::Red,
        None => Outcome::Quiet,
    }
}

/// Whether a pause that has stood `held_for` seconds is the owner's to lift: past its bound, and
/// not already lifted once without a green cut in between.
pub fn pause_expired(st: &State, held_for: u64, lift_after: u64) -> bool {
    held_for >= lift_after && st.pause_lifts < PAUSE_LIFTS_MAX
}

pub fn hold(paused: bool, stopped: bool, cut_held: bool) -> Option<Hold> {
    if stopped {
        Some(Hold::Stopped)
    } else if cut_held {
        Some(Hold::CutHeld)
    } else if paused {
        Some(Hold::Paused)
    } else {
        None
    }
}

pub fn advance(st: &State, outcome: &Outcome) -> (State, Effects) {
    let mut next = st.clone();
    let mut fx = Effects::default();
    match outcome {
        Outcome::Quiet => {
            next.infra = 0;
            next.no_vm = 0;
            next.pause_lifts = 0;
        }
        Outcome::Red => {
            next.infra = 0;
            next.no_vm = 0;
            fx.pause = true;
        }
        Outcome::AttributionFaulted | Outcome::LandRefused | Outcome::OpenFailed => {}
        Outcome::NoVm => {
            next.no_vm += 1;
            fx.stop = next.no_vm >= NO_VM_STOP_AFTER;
        }
        Outcome::Infra => {
            next.infra += 1;
            fx.stop = next.infra >= STOP_AFTER;
        }
    }
    (next, fx)
}

/// What an open round with no driver is owed this pass.
#[derive(PartialEq, Debug)]
pub enum Orphan {
    /// Seen undriven for less than the configured wait.
    Wait,
    /// Undriven long enough, and its worktree still stands at its head: certify can drive it.
    Redrive,
    /// Cannot be driven by certify, or was re-driven once and is undriven again: a person decides.
    Incident(String),
}

/// Tracks how long `open_id` has gone undriven and decides what it is owed. `fit` is `Err(why)`
/// when certify would refuse the round at once, so a re-drive would change nothing.
pub fn orphan_step(
    st: &State,
    open_id: &str,
    now: u64,
    wait: u64,
    fit: Result<(), String>,
) -> (State, Orphan) {
    let mut next = st.clone();
    if next.orphan != open_id {
        next.orphan = open_id.to_string();
        next.orphan_since = now;
    }
    let since = next.orphan_since;
    let verdict = if now.saturating_sub(since) < wait {
        Orphan::Wait
    } else if let Err(why) = fit {
        Orphan::Incident(format!("it cannot be re-driven: {why}"))
    } else if next.redriven == open_id {
        Orphan::Incident("it was re-driven once and has no driver again".to_string())
    } else {
        next.redriven = open_id.to_string();
        next.orphan_since = now;
        Orphan::Redrive
    };
    (next, verdict)
}

/// The open round's own ways out, run by the rounds loop; each is a seam so the loop is testable.
pub struct Orphans<'a> {
    pub fit: &'a dyn Fn(&str) -> Result<(), String>,
    pub redrive: &'a dyn Fn(&str) -> Result<(), String>,
    pub incident: &'a dyn Fn(&str, &str) -> Result<String, String>,
    pub opened: &'a dyn Fn(&str) -> bool,
    /// Why the open round's own progress shows its pass stopped, when it does.
    pub stalled: &'a dyn Fn(&str) -> Option<String>,
    /// Abandons the round and clears its progress; true when the round is gone.
    pub abandon: &'a dyn Fn(&str, &str) -> bool,
}

const RECUT_FILE: &str = "recut-";

/// One override of the refusal to cut an unjudged round again.
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Recut {
    /// The latest round that ended unjudged on the identity.
    pub batch: String,
    pub by: String,
    /// What changed since.
    pub reason: String,
    pub at: u64,
}

pub struct Files {
    bus: Bus,
    run: PathBuf,
    repo: String,
    dir: PathBuf,
}

impl Files {
    pub fn new(run: &Path, repo: &str) -> Files {
        Files {
            bus: Bus::Configured,
            run: run.to_path_buf(),
            repo: repo.to_string(),
            dir: run.join("rounds-pace").join(repo),
        }
    }
    /// Publishing on `bus` instead of the configured broker.
    pub fn on(self, bus: Bus) -> Files {
        Files { bus, ..self }
    }
    pub fn pause_file(&self) -> PathBuf {
        self.dir.join("pause")
    }
    /// When the pause was set: the stamp it carries, else (a hand-made file) its mtime.
    /// A `hold:` pause is a person's decision and has no age the batcher acts on.
    pub fn pause_since(&self) -> Option<u64> {
        if fs::read_to_string(self.pause_file())
            .unwrap_or_default()
            .starts_with("hold:")
        {
            return None;
        }
        self.pause_set_at()
    }
    pub fn pause_text(&self) -> Option<String> {
        fs::read_to_string(self.pause_file()).ok()
    }
    pub fn pause_set_at(&self) -> Option<u64> {
        let p = self.pause_file();
        let meta = fs::metadata(&p).ok()?;
        let text = fs::read_to_string(&p).unwrap_or_default();
        let stamped = text
            .trim()
            .strip_prefix("red:")
            .and_then(|t| t.parse().ok());
        stamped.or_else(|| {
            meta.modified()
                .ok()?
                .duration_since(std::time::UNIX_EPOCH)
                .ok()
                .map(|d| d.as_secs())
        })
    }
    fn record_event(
        &self,
        line: String,
        kind: &str,
        by: &str,
        fields: Vec<(&str, String)>,
        now: u64,
    ) {
        if let Ok(mut f) = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.run.join("landing.log"))
        {
            let _ = writeln!(f, "{line}");
        }
        spira_otel::rounds::emit(
            &self.run,
            "batcher",
            kind,
            &self.repo,
            "",
            by,
            &fields,
            std::time::UNIX_EPOCH + std::time::Duration::from_secs(now),
        );
    }
    /// Writes the pause file and records who set it and why.
    pub fn set_pause(&self, text: &str, by: &str, reason: &str, now: u64) -> Result<(), String> {
        let p = self.pause_file();
        fs::create_dir_all(&self.dir)
            .and_then(|_| fs::write(&p, text))
            .map_err(|e| format!("{}: {e}", p.display()))?;
        let kind = if text.starts_with("hold:") {
            "hold"
        } else {
            "red"
        };
        let reason = one_line(reason);
        self.record_event(
            format!(
                "QUEUE ROUND-PAUSE {now} repo={} by={by} kind={kind} reason={reason}",
                self.repo
            ),
            "pause",
            by,
            vec![("pause_kind", kind.to_string()), ("reason", reason)],
            now,
        );
        Ok(())
    }
    /// Removes the pause file, a `hold:` too, and records who lifted it, why and how long it stood.
    /// `None`, and nothing written, when there is no pause.
    pub fn lift_pause(&self, by: &str, reason: &str, now: u64) -> Result<Option<u64>, String> {
        let Some(since) = self.pause_set_at() else {
            return Ok(None);
        };
        let p = self.pause_file();
        fs::remove_file(&p).map_err(|e| format!("{}: {e}", p.display()))?;
        let held = now.saturating_sub(since);
        let reason = one_line(reason);
        self.record_event(
            format!(
                "QUEUE ROUND-PAUSE-LIFT {now} repo={} by={by} held_s={held} reason={reason}",
                self.repo
            ),
            "pause-lift",
            by,
            vec![
                ("held_s", held.to_string()),
                ("pause_since", since.to_string()),
                ("reason", reason),
            ],
            now,
        );
        Ok(Some(held))
    }
    /// A person's leave to cut once more the identity round `batch` ended unjudged on.
    pub fn allow_recut(&self, batch: &str, by: &str, reason: &str, now: u64) -> Result<(), String> {
        let plain = |c: char| c.is_ascii_alphanumeric() || "._-:".contains(c);
        if batch.is_empty() || !batch.chars().all(plain) {
            return Err(format!("{batch:?} is not a round id"));
        }
        let reason = one_line(reason);
        let record = Recut {
            batch: batch.to_string(),
            by: by.to_string(),
            reason: reason.clone(),
            at: now,
        };
        let p = self.dir.join(format!("{RECUT_FILE}{batch}"));
        let body = serde_json::to_string(&record).map_err(|e| e.to_string())?;
        fs::create_dir_all(&self.dir)
            .and_then(|_| fs::write(&p, body))
            .map_err(|e| format!("{}: {e}", p.display()))?;
        self.record_event(
            format!(
                "QUEUE ROUND-RECUT {now} repo={} by={by} batch={batch} reason={reason}",
                self.repo
            ),
            "recut",
            by,
            vec![("batch", batch.to_string()), ("reason", reason)],
            now,
        );
        Ok(())
    }
    /// Removes each override `usable` refuses: spent, overtaken by a landing, or naming no
    /// round that can take it.
    pub fn prune_recuts(&self, usable: impl Fn(&Recut) -> bool) {
        for r in self.recuts().iter().filter(|r| !usable(r)) {
            let p = self.dir.join(format!("{RECUT_FILE}{}", r.batch));
            if let Err(e) = fs::remove_file(&p) {
                eprintln!("batcher: {}: {e}", p.display());
            }
        }
    }
    /// What a person said changed, on the record of the cut or of the cleared condition.
    pub fn record_recut_use(&self, what: &str, batch: &str, value: &str, now: u64) {
        self.record_event(
            format!(
                "QUEUE ROUND-RECUT-{} {now} repo={} batch={batch} {}",
                what.to_uppercase(),
                self.repo,
                one_line(value)
            ),
            &format!("recut-{what}"),
            PACE_OWNER,
            vec![("batch", batch.to_string()), ("reason", one_line(value))],
            now,
        );
    }
    /// Every override given for the repo; one that does not parse allows nothing.
    pub fn recuts(&self) -> Vec<Recut> {
        let mut out: Vec<Recut> = fs::read_dir(&self.dir)
            .into_iter()
            .flatten()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().starts_with(RECUT_FILE))
            .filter_map(|e| serde_json::from_str(&fs::read_to_string(e.path()).ok()?).ok())
            .collect();
        out.sort_by(|a, b| (a.at, &a.batch).cmp(&(b.at, &b.batch)));
        out
    }
    pub fn load(&self) -> State {
        let kv: BTreeMap<String, String> = fs::read_to_string(self.dir.join("state"))
            .unwrap_or_default()
            .lines()
            .filter_map(|l| l.split_once('='))
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        State {
            infra: kv.get("infra").and_then(|v| v.parse().ok()).unwrap_or(0),
            no_vm: kv.get("no_vm").and_then(|v| v.parse().ok()).unwrap_or(0),
            paged_open: kv.get("paged_open").cloned().unwrap_or_default(),
            orphan: kv.get("orphan").cloned().unwrap_or_default(),
            orphan_since: kv
                .get("orphan_since")
                .and_then(|v| v.parse().ok())
                .unwrap_or(0),
            redriven: kv.get("redriven").cloned().unwrap_or_default(),
            pause_lifts: kv
                .get("pause_lifts")
                .and_then(|v| v.parse().ok())
                .unwrap_or(0),
        }
    }
    pub fn save(&self, st: &State) -> Result<(), String> {
        fs::create_dir_all(&self.dir).map_err(|e| format!("{}: {e}", self.dir.display()))?;
        let body = format!(
            "infra={}\nno_vm={}\npaged_open={}\norphan={}\norphan_since={}\nredriven={}\npause_lifts={}\n",
            st.infra, st.no_vm, st.paged_open, st.orphan, st.orphan_since, st.redriven, st.pause_lifts
        );
        fs::write(self.dir.join("state"), body).map_err(|e| format!("rounds-pace state: {e}"))
    }
    fn stamp_pause(&self, now: u64) -> Result<(), String> {
        self.set_pause(&format!("red:{now}\n"), PACE_OWNER, "a red round", now)
    }
}

pub fn one_line(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[derive(Default, Clone, PartialEq, Debug)]
pub struct Refusals {
    pub key: String,
    pub at: u64,
    pub count: u32,
}

/// A refusal's text with the per-round tokens (batch id, object ids) removed, so the same
/// refusal on a fresh round compares equal.
pub fn refusal_key(msg: &str, batch: &str) -> String {
    msg.split_whitespace()
        .filter(|t| {
            !(t.len() >= 40 && t.chars().all(|c| c.is_ascii_hexdigit())) && !t.contains(batch)
        })
        .collect::<Vec<_>>()
        .join(" ")
}

pub fn note_refusal(prev: &Refusals, key: &str, now: u64) -> Refusals {
    let repeat = prev.key == key && now.saturating_sub(prev.at) <= REFUSAL_WINDOW_SECS;
    Refusals {
        key: key.to_string(),
        at: now,
        count: if repeat { prev.count + 1 } else { 1 },
    }
}

impl Files {
    fn refusals_path(&self) -> PathBuf {
        self.dir.join("refusals")
    }
    pub fn load_refusals(&self) -> Refusals {
        let text = fs::read_to_string(self.refusals_path()).unwrap_or_default();
        let mut lines = text.lines();
        let (at, count) = (lines.next().unwrap_or(""), lines.next().unwrap_or(""));
        Refusals {
            at: at.parse().unwrap_or(0),
            count: count.parse().unwrap_or(0),
            key: lines.collect::<Vec<_>>().join(" "),
        }
    }
    pub fn clear_refusals(&self) {
        let _ = fs::remove_file(self.refusals_path());
    }
    /// Records a refusal; at the second like it inside the window the repo is stopped and the
    /// text to page is returned.
    pub fn record_refusal(
        &self,
        repo: &str,
        key: &str,
        now: u64,
    ) -> Result<Option<String>, String> {
        let next = note_refusal(&self.load_refusals(), key, now);
        fs::create_dir_all(&self.dir).map_err(|e| format!("{}: {e}", self.dir.display()))?;
        fs::write(
            self.refusals_path(),
            format!("{}\n{}\n{}\n", next.at, next.count, next.key),
        )
        .map_err(|e| format!("rounds-pace refusals: {e}"))?;
        if next.count < REFUSAL_STOP_AFTER {
            return Ok(None);
        }
        let why = format!(
            "{} consecutive rounds refused for the same reason ({key})",
            next.count
        );
        self.stop_rounds(&why, now)?;
        Ok(Some(format!("ROUNDS STOPPED {repo}: {why} — look before lifting: world.sh unpause --repo {repo} --lanes rounds")))
    }
    pub fn stop_rounds(&self, why: &str, now: u64) -> Result<(), String> {
        let until = format!(
            "the fault is fixed; then world.sh unpause --repo {} --lanes rounds",
            self.repo
        );
        let stopped = scoped_stop::pause_repo(
            &self.run,
            &self.repo,
            &["rounds".to_string()],
            PACE_OWNER,
            why,
            &until,
            now,
        );
        let to = Reporter {
            bus: self.bus.clone(),
            name: "batcher-cut".into(),
        };
        spira_pub::standing::repo_stop(&to, &self.run, &self.repo);
        stopped.map(|_| ())
    }
    fn abandon_refused_path(&self) -> PathBuf {
        self.dir.join("abandon-refused")
    }
    /// Remembers a round whose abandon the queue refused: batch, cause, then the reason.
    pub fn record_abandon_refused(
        &self,
        batch: &str,
        cause: &str,
        why: &str,
    ) -> Result<(), String> {
        fs::create_dir_all(&self.dir).map_err(|e| format!("{}: {e}", self.dir.display()))?;
        let why = why.split_whitespace().collect::<Vec<_>>().join(" ");
        fs::write(
            self.abandon_refused_path(),
            format!("{batch}\n{cause}\n{why}\n"),
        )
        .map_err(|e| format!("rounds-pace abandon-refused: {e}"))
    }
    /// The round (batch, cause, reason) whose abandon was refused and has not since succeeded.
    pub fn abandon_refused(&self) -> Option<(String, String, String)> {
        let text = fs::read_to_string(self.abandon_refused_path()).ok()?;
        let mut lines = text.lines();
        let batch = lines.next().filter(|b| !b.is_empty())?.to_string();
        let cause = lines.next().unwrap_or("").to_string();
        Some((batch, cause, lines.collect::<Vec<_>>().join(" ")))
    }
    pub fn clear_abandon_refused(&self) {
        let _ = fs::remove_file(self.abandon_refused_path());
    }
    pub fn stopped(&self) -> bool {
        scoped_stop::stop_for(&self.run, &self.repo, "rounds").is_some()
    }
}

pub struct Seams<'a> {
    pub repo: &'a str,
    pub now: u64,
    pub redrive_after: u64,
    pub pause_lift_after: u64,
}

/// A round refused the same way again is said once.
pub fn stop_on_repeat(run: &Path, repo: &str, batch: &str, msg: &str, now: u64) {
    let files = Files::new(run, repo);
    match files.record_refusal(repo, &refusal_key(msg, batch), now) {
        Ok(Some(said)) => println!("batcher {repo}: {said}"),
        Ok(None) => {}
        Err(e) => println!("batcher {repo}: could not record the refusal: {e}"),
    }
}

/// One repo's paced cut. Returns the cut's own result so a failure still fails the pass.
pub fn paced(
    files: &Files,
    sm: &Seams,
    open_round: impl FnOnce() -> Result<Option<String>, String>,
    driven: impl FnOnce(&str) -> bool,
    verdict: impl FnOnce() -> Option<(String, u64)>,
    orphans: &Orphans,
    cut: impl FnOnce() -> Result<(), CutError>,
) -> Result<(), CutError> {
    let mut st = files.load();
    if let Some(since) = files.pause_since() {
        if pause_expired(&st, sm.now.saturating_sub(since), sm.pause_lift_after) {
            files.lift_pause(
                PACE_OWNER,
                &format!("held past its {}s bound", sm.pause_lift_after),
                sm.now,
            )?;
            st.pause_lifts += 1;
            files.save(&st)?;
            println!(
                "batcher rounds: {}: pause held {}s past its {}s bound — lifted, cutting",
                sm.repo,
                sm.now.saturating_sub(since),
                sm.pause_lift_after
            );
        }
    }
    if let Some(h) = hold(files.pause_file().exists(), files.stopped(), false) {
        println!("batcher rounds: {}: held ({h:?}) — no cut", sm.repo);
        return Ok(());
    }
    if let Some(id) = open_round()? {
        if let Some(why) = (orphans.stalled)(&id) {
            if (orphans.abandon)(&id, &why) {
                println!("batcher rounds: {}: round {id} stalled ({why}) — abandoned; the next cut proceeds", sm.repo);
                files.save(&State {
                    orphan: String::new(),
                    orphan_since: 0,
                    ..st
                })?;
                return Ok(());
            }
            println!(
                "batcher rounds: {}: round {id} stalled ({why}) — the abandon was refused",
                sm.repo
            );
        }
        if driven(&id) {
            println!(
                "batcher rounds: {}: round {id} is open and being certified — not re-cut",
                sm.repo
            );
            if !st.orphan.is_empty() {
                files.save(&State {
                    orphan: String::new(),
                    orphan_since: 0,
                    ..st
                })?;
            }
            return Ok(());
        }
        let wait = if st.redriven != id && (orphans.opened)(&id) {
            0
        } else {
            sm.redrive_after
        };
        let (mut next, step) = orphan_step(&st, &id, sm.now, wait, (orphans.fit)(&id));
        match step {
            Orphan::Wait => println!(
                "batcher rounds: {}: round {id} is open with no driver — not re-cut",
                sm.repo
            ),
            Orphan::Redrive => match (orphans.redrive)(&id) {
                Ok(()) => println!(
                    "batcher rounds: {}: round {id} had no driver; re-driving it once",
                    sm.repo
                ),
                Err(e) => println!(
                    "batcher rounds: {}: round {id} had no driver; the re-drive did not start: {e}",
                    sm.repo
                ),
            },
            Orphan::Incident(why) => {
                if next.paged_open != id {
                    match (orphans.incident)(&id, &why) {
                        Ok(inc) => {
                            println!("batcher rounds: {}: round {id} is stranded ({why}) — filed {inc}", sm.repo);
                            next.paged_open = id.clone();
                        }
                        Err(e) => println!("batcher rounds: {}: round {id} is stranded ({why}) — could not file the incident: {e}", sm.repo),
                    }
                }
            }
        }
        files.save(&next)?;
        return Ok(());
    }
    let res = cut();
    let v = verdict();
    let outcome = classify(&res, v.as_ref().map(|(s, at)| (s.as_str(), *at)), sm.now);
    let detail = res
        .as_ref()
        .err()
        .map(|e| e.msg.clone())
        .unwrap_or_default();
    let (next, fx) = advance(&st, &outcome);
    st = next;
    if fx.pause {
        files.stamp_pause(sm.now)?;
    }
    if fx.stop {
        files.stop_rounds(
            &format!(
                "{} consecutive rounds produced no verdicts ({detail})",
                st.infra
            ),
            sm.now,
        )?;
    }
    files.save(&st)?;
    res
}

