//! Where the watchers' snapshots come from: files under the run directory and the lifecycle
//! store through spira-lc's socket. No process is launched here; the wiki's git is `wiki_git`.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use runtime::ports::{Proc, SysProc};
use serde_json::Value;
use spira_config::nonwork::{status_args, Kind, Which};

use crate::forge::{self, slug, Forge};
use crate::forge::{
    acceptance_failure_lines_from, acceptance_run_from, deploy_run_from, failure_lines_from, Get,
};
use crate::hunk;
use crate::watchers::asks;
use crate::watchers::bead_sweep::{self, Bead, Repair, Repaired, Reservation, Row, Stop};
use crate::watchers::brain_dirty;
use crate::watchers::cr_cadence;
use crate::watchers::deploy_verdict::{self, DeployRun, RepoObs};
use crate::watchers::design_asks::{self, Page};
use crate::watchers::halt::Halt;
use crate::watchers::publish_backlog::{self, Read};
use crate::watchers::reconciler_flow::{
    FlowSnapshot, Params, RepoVelocity, Slots, Stage, Statuses,
};
use crate::watchers::supersede_duty::{self, Act, Held, Reading, Verb};
use crate::watchers::view;
use crate::watchers::{claim_count, wake_audit};
use crate::wiki_git::{exporter_run, git, git_ok_with, overrides_apply, tmux};
use cockpit_ops::resolve::work_beads;

/// The revisions one `event-seq --since` reads, here and in the readiness look.
pub const EVENT_SEQ_SPAN: u64 = 10_000;
/// Ids per `plan items` call when the flow pass reads the live beads' type and labels.
const FLOW_CONTENT_CHUNK: usize = 200;
const REFRESH_FETCH: std::time::Duration =
    std::time::Duration::from_secs(spira_config::repo_admin::FORGE_FETCH_SECS);
const TMUX_DEADLINE: std::time::Duration = std::time::Duration::from_secs(3);

#[derive(Clone, Debug, Default, PartialEq)]
pub struct World {
    pub run_dir: PathBuf,
    /// `SPIRA_CR_TZ` and `SPIRA_CR_OPEN_HOUR` as configured; each is empty while unset.
    pub cr_tz: String,
    pub cr_open_hour: String,
    pub queue_dir: PathBuf,
    pub repo_map: PathBuf,
    pub home_repo: String,
    pub lc_socket: PathBuf,
    /// The runtime's control socket, which `scheduler status` is asked on.
    pub control_socket: PathBuf,
    pub proc_dir: PathBuf,
    pub mail: PathBuf,
    pub ask_label: String,
    pub wiki: PathBuf,
    pub hunk_dir: PathBuf,
    /// `SPIRA_OVERRIDES`: where operator override specs are declared.
    pub overrides_dir: PathBuf,
    /// The status line's records in the user runtime directory; empty without one.
    pub ctx_status_dir: PathBuf,
    /// Where the cockpit ops document is kept (`spira_config::cockpit_view_dir`); empty without a runtime directory.
    pub cockpit_view_dir: PathBuf,
    pub cockpit_state: PathBuf,
    pub cockpit_session: String,
    pub tmux: PathBuf,
    pub metrics_endpoint: Option<String>,
    pub scope_label: String,
    /// Events per hour the queue stage must keep up; `None` when the operator declares none.
    pub velocity_floor: Option<f64>,
    /// Seconds a bead may stay SUBMITTED before review is overdue; `None` when none is declared.
    pub dwell_limit: Option<u64>,
    pub export_bin: String,
    /// The batch machine is served from the control store, so a round the store does not hold is stale.
    pub batches_on_store: bool,
    /// When set, every store call of an observe shares this bound: (started, total).
    pub observe_bound: Option<(std::time::Instant, std::time::Duration)>,
    /// Git program for the landing-ref and log reads; `None` is `git` on `PATH`.
    pub git_bin: Option<PathBuf>,
    /// Where the host round slot file lives; `None` reads as no host round.
    pub host_slot_dir: Option<PathBuf>,
    /// The observe's run-volume reads, and the last answer to them.
    pub run_volume: RunVolume,
    /// The clock the observe's bound and phase seconds run on, and how its worker is waited for.
    pub time: ObserveTime,
}

type NowFn = Arc<dyn Fn() -> std::time::Instant + Send + Sync + std::panic::RefUnwindSafe>;
type LapseFn = Arc<dyn Fn(std::time::Duration) + Send + Sync + std::panic::RefUnwindSafe>;

/// Real time unless a test holds it: `now` is the instant, and `lapse` stands in for waiting out a span on the worker, after which the worker is looked at once.
#[derive(Clone, Default)]
pub struct ObserveTime {
    pub now: Option<NowFn>,
    pub lapse: Option<LapseFn>,
}

impl std::fmt::Debug for ObserveTime {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ObserveTime")
    }
}

impl PartialEq for ObserveTime {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

impl Eq for ObserveTime {}

impl ObserveTime {
    fn now(&self) -> std::time::Instant {
        self.now
            .as_ref()
            .map_or_else(std::time::Instant::now, |f| f())
    }

    fn since(&self, at: std::time::Instant) -> std::time::Duration {
        self.now().saturating_duration_since(at)
    }

    fn wait<T>(&self, rx: &std::sync::mpsc::Receiver<T>, span: std::time::Duration) -> Option<T> {
        match &self.lapse {
            Some(lapse) => {
                lapse(span);
                rx.try_recv().ok()
            }
            None => rx.recv_timeout(span).ok(),
        }
    }
}

type RunVolumeRead = Arc<
    dyn Fn(&Path, &Path) -> crate::tasks::e::watch_transitions::RunFacts
        + Send
        + Sync
        + std::panic::RefUnwindSafe,
>;

/// How long the observe waits for its run-volume reads before it goes on with what the last ones found.
const RUN_VOLUME_WAIT: std::time::Duration = std::time::Duration::from_millis(500);

#[derive(Default)]
struct Last {
    facts: Option<crate::tasks::e::watch_transitions::RunFacts>,
    began: u64,
    reading: bool,
}

#[derive(Clone, Default)]
pub struct RunVolume {
    last: Arc<Mutex<Last>>,
    /// The read itself; `None` reads the files. A test holds it.
    pub read: Option<RunVolumeRead>,
}

impl std::fmt::Debug for RunVolume {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("RunVolume")
    }
}

impl PartialEq for RunVolume {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

impl Eq for RunVolume {}

impl RunVolume {
    /// A fresh read when the volume answers within `RUN_VOLUME_WAIT`, else the last one that did.
    /// One read is in flight at a time, so a stuck volume holds one thread, and a read that began
    /// before the held one is dropped. Only the very first read has nothing to fall back on.
    fn facts(
        &self,
        run_dir: &Path,
        releases: &Path,
    ) -> crate::tasks::e::watch_transitions::RunFacts {
        let (tx, rx) = std::sync::mpsc::channel();
        let began = {
            let mut last = self.last.lock().unwrap_or_else(|e| e.into_inner());
            if last.reading {
                None
            } else {
                last.reading = true;
                Some(wall_ms())
            }
        };
        match began {
            Some(began) => {
                let (last, read, run_dir, releases) = (
                    Arc::clone(&self.last),
                    self.read.clone(),
                    run_dir.to_path_buf(),
                    releases.to_path_buf(),
                );
                std::thread::spawn(move || {
                    let facts = match read {
                        Some(read) => read(&run_dir, &releases),
                        None => {
                            crate::tasks::e::watch_transitions::RunFacts::read(&run_dir, &releases)
                        }
                    };
                    let mut held = last.lock().unwrap_or_else(|e| e.into_inner());
                    held.reading = false;
                    if held.facts.is_none() || began >= held.began {
                        held.facts = Some(facts.clone());
                        held.began = began;
                    }
                    let _ = tx.send(facts);
                });
            }
            None => drop(tx),
        }
        match rx.recv_timeout(RUN_VOLUME_WAIT) {
            Ok(fresh) => fresh,
            Err(_) => self.last().unwrap_or_else(|| rx.recv().unwrap_or_default()),
        }
    }

    fn last(&self) -> Option<crate::tasks::e::watch_transitions::RunFacts> {
        self.last
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .facts
            .clone()
    }
}

#[derive(Default)]
pub struct PrTarget {
    pub name: String,
    pub slug: Option<String>,
    pub path: PathBuf,
    pub land: String,
    /// A `queue.local` repo's publish ref as the checkout holds it.
    pub tip: Option<String>,
    /// The harness is live by release activation, so it gets no deploy verdict.
    pub home: bool,
}

/// Reads `<sha>:<file>` from a checkout; `None` when it is not there to read.
pub type Blob<'a> = dyn Fn(&Path, &str) -> Option<String> + 'a;

const DEPLOY_DECLARATION: &str = ".spira/deploy.toml";

fn declared_deploy(repo: &Path, sha: &str, blob: &Blob) -> Option<String> {
    let table: toml::Table = blob(repo, &format!("{sha}:{DEPLOY_DECLARATION}"))?
        .parse()
        .ok()?;
    table
        .get("after_landing")?
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .map(str::to_string)
}

/// Where a `queue.local` repo's landings are published, and that remote's commit as the checkout
/// holds it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Published {
    remote: String,
    tip: Option<String>,
}

/// The mapped checkouts the forge can answer for: a `queue.local` one only when it publishes to GitHub.
fn pr_targets(
    rows: Vec<MapRow>,
    home_repo: &str,
    published: &dyn Fn(&MapRow) -> Option<Published>,
) -> Vec<PrTarget> {
    rows.into_iter()
        .filter(|r| Path::new(&r.path).join(".git").is_dir())
        .filter_map(|r| {
            let path = PathBuf::from(&r.path);
            let (local, home) = (r.land == "queue.local", r.name == home_repo);
            let published = (local && !home).then(|| published(&r)).flatten();
            let url = published
                .as_ref()
                .and_then(|p| forge::remote_url(&path, &p.remote))
                .or_else(|| forge::origin_url(&path));
            let slug = match url.filter(|_| local) {
                Some(url) => forge::github_slug_of(&url),
                None => slug(&path),
            }?;
            let tip = published.and_then(|p| p.tip);
            Some(PrTarget {
                name: r.name,
                slug: Some(slug),
                path,
                land: r.land,
                tip,
                home,
            })
        })
        .collect()
}

/// `None` for a repo that publishes nowhere. Nothing is fetched; a ref that cannot be read is
/// reported, because its landings get no verdict until it can.
fn published_to(reg: &spira_config::repos::Registry, git: &Path, r: &MapRow) -> Option<Published> {
    let env = BTreeMap::new();
    if spira_config::repos::publishes_nowhere(reg, &r.name, &env) {
        return None;
    }
    let Some((remote, branch)) = spira_config::repos::publish_forge(reg, &r.name, &env) else {
        eprintln!(
            "deploy.verdict: {}: no publish target resolves, so no forge tip is read",
            r.name
        );
        return None;
    };
    let tip = crate::unpublished::rev(
        git,
        Path::new(&r.path),
        &format!("refs/remotes/{remote}/{branch}"),
    )
    .inspect_err(|e| eprintln!("deploy.verdict: {}: no forge tip is read: {e}", r.name))
    .ok();
    Some(Published { remote, tip })
}

/// The forge's word on each target's deploy runs and, for the home repo, its acceptance run.
pub fn pr_snapshot_from(
    targets: &[PrTarget],
    forge: &Forge,
    carry: &deploy_verdict::Carry,
    blob: &Blob,
) -> Result<String, String> {
    let mut repos = vec![];
    for t in targets {
        let prev = carry.repos.get(&t.name).cloned().unwrap_or_default();
        let mut obs = RepoObs {
            tip: t.tip.clone(),
            home: t.home,
            ..RepoObs::default()
        };
        if let Some(slug) = &t.slug {
            obs.slug = slug.clone();
            if t.home {
                obs.acceptance =
                    acceptance_run_judged(&|caller, path| forge.try_get(caller, path), slug).ok();
            } else {
                let moved = t.tip.as_deref().filter(|tip| prev.moved_to(tip));
                for sha in prev.deploys.iter().map(|d| d.sha.as_str()).chain(moved) {
                    let Ok(run) =
                        judged_run(&|caller, path| forge.try_get(caller, path), slug, sha)
                    else {
                        continue;
                    };
                    let completed = matches!(run, DeployRun::Completed(_));
                    obs.runs.insert(sha.to_string(), run);
                    if !completed {
                        obs.declared.extend(
                            declared_deploy(&t.path, sha, blob).map(|text| (sha.to_string(), text)),
                        );
                    }
                }
            }
        }
        repos.push((t.name.clone(), obs));
    }
    forge.report_spend();
    serde_json::to_string(&deploy_verdict::Snapshot { repos }).map_err(|e| e.to_string())
}

/// The listed deploy run of a commit, with its failure lines when it did not succeed.
fn judged_run(get: &Get, slug: &str, sha: &str) -> Result<DeployRun, String> {
    with_failure_lines(
        get,
        slug,
        deploy_run_from(get, slug, sha)?,
        failure_lines_from,
    )
}

/// The newest completed daily acceptance run, with its failure lines when it did not succeed.
fn acceptance_run_judged(get: &Get, slug: &str) -> Result<DeployRun, String> {
    with_failure_lines(
        get,
        slug,
        acceptance_run_from(get, slug)?,
        acceptance_failure_lines_from,
    )
}

fn with_failure_lines(
    get: &Get,
    slug: &str,
    mut listed: DeployRun,
    read: fn(&Get, &str, u64) -> Result<Vec<String>, String>,
) -> Result<DeployRun, String> {
    if let DeployRun::Completed(run) = &mut listed {
        if run.conclusion != "success" {
            match read(get, slug, run.id) {
                Ok(lines) => run.failed = fitted(lines),
                Err(why) => run.unread = Some(why),
            }
        }
    }
    Ok(listed)
}

/// The snapshot is journaled in one bounded row, and no condition says more than one line's bytes.
fn fitted(lines: Vec<String>) -> Vec<String> {
    let mut room = crate::watch_topics::LINE_BYTES;
    let cut = lines.into_iter().map_while(|mut line| {
        (room > 0).then(|| {
            crate::watch_topics::cut(&mut line, room);
            room = room.saturating_sub(line.len());
            line
        })
    });
    cut.collect()
}

/// `targets`, and a target the forge is not asked about for each mapped repo that holds a failed
/// deploy and did not resolve this pass: only leaving the map ends its condition unseen.
fn keeping_red(
    mut targets: Vec<PrTarget>,
    mapped: &[String],
    carry: &deploy_verdict::Carry,
) -> Vec<PrTarget> {
    let held = |name: &String| {
        carry
            .repos
            .get(name)
            .is_some_and(|rc| rc.deploy_red.is_some())
            && !targets.iter().any(|t| t.name == *name)
    };
    let unresolved: Vec<PrTarget> = mapped
        .iter()
        .filter(|name| held(name))
        .map(|name| PrTarget {
            name: name.clone(),
            ..PrTarget::default()
        })
        .collect();
    targets.extend(unresolved);
    targets
}

/// Each queue.local checkout's forge tip, fetched in parallel and best-effort: the measurement
/// that follows reads local refs and answers from the cached tip when this fails.
fn refresh_forge_tip(
    proc: &dyn Proc,
    refs: &spira_pub::refs::RefBus,
    git: &Path,
    reg: spira_config::repos::Registry,
    r: &MapRow,
) {
    use crate::tasks::a::queue_step::edge::git_through;
    let reg = &if git == Path::new("git") {
        reg
    } else {
        reg.with_git(git.to_path_buf())
    };
    if let Some((remote, branch)) =
        spira_config::repos::publish_forge(reg, &r.name, &BTreeMap::new())
    {
        if spira_config::repos::landref(reg, &r.name).is_some_and(|base| {
            crate::unpublished::published(Path::new(&r.path), &base, &remote, &branch)
        }) {
            return;
        }
        let run = || {
            git_through(
                proc,
                git,
                Path::new(&r.path),
                &["fetch", "--quiet", &remote, &branch],
                REFRESH_FETCH,
            )
        };
        let _ = crate::tasks::a::queue_step::edge::fetching(
            refs,
            &r.name,
            Path::new(&r.path),
            &format!("{remote}/{branch}"),
            run,
        );
    }
}

fn forge_refresh<'a>(
    proc: &'a dyn Proc,
    refs: &'a spira_pub::refs::RefBus,
    reg: Option<spira_config::repos::Registry>,
) -> impl Fn(&Path, &MapRow) + Sync + 'a {
    move |git, r| {
        reg.iter()
            .for_each(|reg| refresh_forge_tip(proc, refs, git, reg.clone(), r))
    }
}

/// Refreshes every queue.local checkout at once, waits for all of them, then measures each.
/// Nothing here reads the refresh outcome.
fn publish_backlog_snapshot_from(
    rows: &[MapRow],
    refresh: &(dyn Fn(&MapRow) + Sync),
    measure: &dyn Fn(&str) -> Result<Option<Read>, String>,
) -> Result<String, String> {
    let local = |r: &MapRow| {
        !r.path.is_empty() && Path::new(&r.path).join(".git").is_dir() && r.land == "queue.local"
    };
    let tally = spira_config::bounded::tally();
    std::thread::scope(|s| {
        let handles: Vec<_> = rows
            .iter()
            .filter(|r| local(r))
            .map(|r| {
                s.spawn({
                    let tally = tally.clone();
                    move || spira_config::bounded::in_tally(tally, || refresh(r))
                })
            })
            .collect();
        for h in handles {
            let _ = h.join();
        }
    });
    let mut repos = vec![];
    for r in rows {
        if r.path.is_empty() {
            repos.push((
                r.name.clone(),
                Read::Blind("the repo map has no checkout for it".into()),
            ));
            continue;
        }
        if !local(r) {
            continue;
        }
        match measure(&r.name) {
            Ok(None) => {}
            Ok(Some(read)) => repos.push((r.name.clone(), read)),
            Err(why) => repos.push((
                r.name.clone(),
                Read::Blind(format!(
                    "the unpublished range could not be computed: {why}"
                )),
            )),
        }
    }
    serde_json::to_string(&publish_backlog::Snapshot { repos }).map_err(|e| e.to_string())
}

struct MapRow {
    name: String,
    path: String,
    land: String,
}

fn map_rows(text: &str) -> Vec<MapRow> {
    text.lines()
        .filter(|l| !l.trim().is_empty() && !l.trim_start().starts_with('#'))
        .filter_map(|l| {
            let f: Vec<&str> = l.split('|').map(str::trim).collect();
            (f.len() >= 3 && !f[0].is_empty()).then(|| MapRow {
                name: f[0].into(),
                path: f[1].into(),
                land: f[2].into(),
            })
        })
        .collect()
}

fn held_key(key: impl FnOnce(&mut cockpit_collect::probes::inputs::Inputs)) -> u64 {
    let mut inputs = cockpit_collect::probes::inputs::Inputs::bare();
    key(&mut inputs);
    inputs.key(0).digest
}

/// `read`, held process-wide under the `key` of the inputs it reads and anchored at `anchor`.
fn held_on<T: Clone + Send + 'static>(
    question: &str,
    anchor: &Path,
    key: impl FnOnce(&mut cockpit_collect::probes::inputs::Inputs),
    read: impl FnOnce() -> Result<T, String>,
) -> Result<T, String> {
    spira_config::git_refs::held(anchor, question, &held_key(key).to_string(), read)
}

/// The work plane's stamp, if the plane is halted. Its age is its mtime; the present stands in
/// when the filesystem will not say.
pub fn read_halt(run_dir: &Path) -> Option<Halt> {
    let stamp = run_dir.join("world.halted");
    let meta = fs::metadata(&stamp).ok()?;
    let now = || {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs())
    };
    let since = meta
        .modified()
        .ok()
        .and_then(|m| m.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or_else(now, |d| d.as_secs());
    let text = fs::read_to_string(&stamp).unwrap_or_default();
    let why = text
        .lines()
        .find_map(|l| l.strip_prefix("why: "))
        .unwrap_or("unstated")
        .to_string();
    Some(Halt { since, why })
}

const WORK_BEAD_HEADER: &str = "X-Spira-Work-Bead: ";

type Stamp = (u64, u64, i64, i64);
type Reader<'a> = dyn Fn(&Path) -> Option<String> + 'a;

struct HeldMail {
    named: Vec<String>,
    text: Option<String>,
}

struct HeldPage {
    status: String,
    writer: String,
    urls: Vec<String>,
}

type FileKey = (u64, u64);
type MailHold = BTreeMap<PathBuf, BTreeMap<FileKey, (Stamp, HeldMail)>>;
type PageHold = BTreeMap<PathBuf, BTreeMap<PathBuf, (Stamp, HeldPage)>>;

/// Per mailbox root, per (device, inode): what the file named when last read.
static MAIL_HOLD: Mutex<MailHold> = Mutex::new(BTreeMap::new());
static PAGE_HOLD: Mutex<PageHold> = Mutex::new(BTreeMap::new());

fn file_stamp(p: &Path) -> Option<(FileKey, Stamp)> {
    use std::os::unix::fs::MetadataExt;
    let m = fs::metadata(p).ok()?;
    Some((
        (m.dev(), m.ino()),
        (m.ino(), m.len(), m.mtime(), m.mtime_nsec()),
    ))
}

/// A top-level frontmatter value, unquoted; empty when the page has none.
fn frontmatter(text: &str, key: &str) -> String {
    let mut lines = text.split('\n');
    if lines.next() != Some("---") {
        return String::new();
    }
    for l in lines.take_while(|l| *l != "---") {
        if let Some(v) = l.strip_prefix(key).and_then(|r| r.strip_prefix(':')) {
            return v
                .trim_start_matches([' ', '\t', '"', '\''])
                .trim_end_matches([' ', '\t', '"', '\'', '\r'])
                .to_string();
        }
    }
    String::new()
}

/// (ask id, fact) for each ask in `rows` the store already settles: `states` is the lifecycle
/// state of each `work-bead:` item, `read` the text of a design page named relative to the wiki.
fn moot_facts(
    rows: &[Value],
    states: &BTreeMap<String, String>,
    read: &dyn Fn(&Path) -> Option<String>,
) -> Vec<(String, String)> {
    let mut facts = vec![];
    for row in rows {
        let Some(ask) = row["id"].as_str() else {
            continue;
        };
        // `asks_snapshot` has already failed the probe on a row this cannot read.
        for item in work_beads(ask, &row.to_string()).unwrap_or_default() {
            if let Some(state) = states
                .get(&item)
                .filter(|s| spira_store::lc_state::is_terminal(s))
            {
                facts.push((ask.to_string(), format!("its item {item} is {state}")));
            }
        }
        for page in design_pages(row["description"].as_str().unwrap_or_default()) {
            if read(Path::new(page)).is_some_and(|text| frontmatter(&text, "status") == "approved")
            {
                facts.push((
                    ask.to_string(),
                    format!("its design {page} is status approved"),
                ));
            }
        }
    }
    facts
}

/// Each `wiki/projects/<project>/designs/<page>.md` that `text` names, once.
fn design_pages(text: &str) -> BTreeSet<&str> {
    text.match_indices("wiki/projects/")
        .filter_map(|(at, _)| {
            let tail = &text[at..];
            let end = tail.find(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.' | '/'))).unwrap_or(tail.len());
            let path = tail[..end].trim_end_matches('.');
            let parts: Vec<&str> = path.split('/').collect();
            matches!(parts[..], ["wiki", "projects", project, "designs", page] if project != ".." && page.ends_with(".md")).then_some(path)
        })
        .collect()
}

fn artifact_urls(text: &str) -> Vec<String> {
    const PREFIX: &str = "https://claude.ai/artifact/";
    text.match_indices(PREFIX)
        .map(|(i, _)| {
            let tail = &text[i + PREFIX.len()..];
            let id: String = tail
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-'))
                .collect();
            format!("{PREFIX}{id}")
        })
        .filter(|u| u.len() > PREFIX.len())
        .collect()
}

/// The `items` of the `{watermark, items}` object a `spira-lc plan items` door printed, skipping
/// any notice lines the store printed before it.
fn plan_items(out: &str) -> Option<Vec<Value>> {
    out.char_indices()
        .filter(|&(i, c)| c == '{' && (i == 0 || out.as_bytes()[i - 1] == b'\n'))
        .find_map(|(i, _)| {
            match serde_json::from_str::<Value>(&out[i..])
                .ok()?
                .get_mut("items")?
                .take()
            {
                Value::Array(list) => Some(list),
                _ => None,
            }
        })
}

impl World {
    fn lc(&self, argv: &[&str]) -> Option<String> {
        match store_view::held_read(argv) {
            Some(held) => held.ok(),
            None => lc_call(&self.lc_socket, argv).ok(),
        }
    }

    fn open_rounds(&self) -> Option<BTreeMap<String, u64>> {
        Some(open_rounds_by_repo(
            self.lc_json(&["list", "--batches"]).ok()?.as_array()?,
        ))
    }

    /// Every review and the epoch the next scheduled one is due. An unset or malformed zone or hour is an
    /// `Err` naming its key.
    pub fn cr_cadence_snapshot(&self, input: &str) -> Result<String, String> {
        let carry: cr_cadence::Carry = serde_json::from_str(input).unwrap_or_default();
        let (tz, hour) = (self.cr_tz.trim(), self.cr_open_hour.trim());
        if tz.is_empty() {
            return Err("SPIRA_CR_TZ is not set; the review cadence has no zone".into());
        }
        let hour: u32 =
            hour.parse().ok().filter(|h| *h < 24).ok_or_else(|| {
                format!("SPIRA_CR_OPEN_HOUR must be an hour 0 to 23, got {hour:?}")
            })?;
        let reviews = cr::record::all(&self.run_dir)?;
        let newest_closed = reviews
            .iter()
            .filter(|r| r.kind == cr::record::Kind::Scheduled)
            .max_by_key(|r| r.number)
            .and_then(|r| r.closed_at);
        let due_at = match newest_closed {
            Some(closed) => cr_open_epoch(tz, hour, closed / 1000, 1)?,
            None => {
                let base = carry.anchor.unwrap_or_else(|| {
                    std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .map_or(0, |d| d.as_secs())
                });
                let today = cr_open_epoch(tz, hour, base, 0)?;
                if today > base {
                    today
                } else {
                    cr_open_epoch(tz, hour, base, 1)?
                }
            }
        };
        serde_json::to_string(&cr_cadence::Snapshot::from_records(&reviews, due_at))
            .map_err(|e| e.to_string())
    }

    /// Stages the next scheduled review with `cr`; its stdout is the answer and its stderr the failure.
    pub fn cr_open(&self) -> Result<String, String> {
        let cr = spira_config::release_env::tool("cr")?;
        let out = spira_config::bounded::bounded_for(cr, &cr_cadence::OPEN_CALL_SECS.to_string())
            .args(["open", "--count", "1", "--scheduled"])
            .output()
            .map_err(|e| format!("cr: {e}"))?;
        if out.status.success() {
            return Ok(String::from_utf8_lossy(&out.stdout).into_owned());
        }
        let err = String::from_utf8_lossy(&out.stderr);
        Err(format!("cr exited {}: {}", out.status, err.trim()))
    }

    /// Mails one comment of the operator's in the reader to the Concierge, read through the configured reader.
    pub fn margin_deliver(
        &self,
        mail: Option<&mail::env::Env>,
        input: &str,
    ) -> Result<String, String> {
        let cfg = &|k: &str| spira_config::process::cfg(k);
        let margin = margin_client::HttpMargin::configured(cfg)?;
        let delivery =
            crate::sources::smtp::Delivery::of(mail.ok_or("no mail environment configured")?);
        self.margin_deliver_with(&margin, &margin.base, &delivery, input)
    }

    /// [`Self::margin_deliver`] over `margin`, whose address `base` names in an answer that has no `cr` review to go to.
    pub fn margin_deliver_with(
        &self,
        margin: &dyn margin_client::Margin,
        base: &str,
        delivery: &crate::sources::smtp::Delivery,
        input: &str,
    ) -> Result<String, String> {
        use crate::watchers::margin_comments::Deliver;
        let d: Deliver =
            serde_json::from_str(input).map_err(|e| format!("margin.deliver: bad input: {e}"))?;
        let raw = crate::margin_mail::build(
            margin,
            base,
            &self.run_dir,
            &d.collection,
            &d.thread,
            &d.comment,
        )?;
        let delivered = crate::margin_mail::deliver_once(delivery, &raw)?;
        crate::sources::margin_changed::record_done(&self.run_dir, d.seq, &d.batch, d.through)?;
        Ok(format!(
            "comment {} {}",
            d.comment,
            if delivered {
                "delivered"
            } else {
                "already delivered"
            }
        ))
    }

    /// Runs `cr unseal` for the open review holding the published collection; `cr` refuses any other state, so a replay skips it.
    pub fn margin_publish(
        &self,
        mail: Option<&mail::env::Env>,
        input: &str,
    ) -> Result<String, String> {
        self.margin_publish_with(
            &|| {
                let margin =
                    margin_client::HttpMargin::configured(|k: &str| spira_config::process::cfg(k))?;
                Ok((
                    Box::new(margin),
                    crate::sources::smtp::Delivery::of(
                        mail.ok_or("no mail environment configured")?,
                    ),
                ))
            },
            input,
        )
    }

    /// [`Self::margin_publish`] with the reader and delivery a design collection needs, built only when one is.
    pub fn margin_publish_with(
        &self,
        design_ports: &dyn Fn() -> Result<
            (
                Box<dyn margin_client::Margin>,
                crate::sources::smtp::Delivery,
            ),
            String,
        >,
        input: &str,
    ) -> Result<String, String> {
        use crate::watchers::margin_comments::{Publish, PUBLISH_CALL_SECS};
        let p: Publish =
            serde_json::from_str(input).map_err(|e| format!("margin.publish: bad input: {e}"))?;
        let review = cr::record::all(&self.run_dir)?
            .into_iter()
            .find(|r| r.collection.as_deref() == Some(p.collection.as_str()));
        let design = if review.is_none() {
            design_review::by_collection(&self.run_dir, &p.collection)
        } else {
            None
        };
        let note = match review {
            None if design.is_some() => {
                let (margin, delivery) = design_ports()?;
                self.design_published(
                    margin.as_ref(),
                    &delivery,
                    design.as_ref().expect("checked"),
                )?
            }
            None => "not a code review".to_string(),
            Some(r) if r.state != cr::record::State::Open => format!(
                "review {:03} is {}; nothing to unseal",
                r.number,
                r.state.as_str()
            ),
            Some(r) => {
                let cr = spira_config::release_env::tool("cr")?;
                let out = spira_config::bounded::bounded_for(cr, &PUBLISH_CALL_SECS.to_string())
                    .args(["unseal", "--review", &format!("{:03}", r.number)])
                    .output()
                    .map_err(|e| format!("cr: {e}"))?;
                if !out.status.success() {
                    return Err(format!(
                        "cr exited {}: {}",
                        out.status,
                        String::from_utf8_lossy(&out.stderr).trim()
                    ));
                }
                String::from_utf8_lossy(&out.stdout).trim().to_string()
            }
        };
        crate::sources::margin_changed::record_done(&self.run_dir, p.seq, &p.batch, p.through)?;
        Ok(note)
    }

    /// Mails the Concierge that his pass on a design page is done, once.
    pub fn design_published(
        &self,
        margin: &dyn margin_client::Margin,
        delivery: &crate::sources::smtp::Delivery,
        d: &design_review::Record,
    ) -> Result<String, String> {
        let sent = crate::margin_mail::publish_design(margin, d, delivery)?;
        Ok(format!(
            "design {} {}",
            d.page,
            if sent {
                "publish mailed"
            } else {
                "publish already mailed"
            }
        ))
    }

    /// The forge tips and deploy runs of the mapped repositories, for the carry in `input`.
    pub fn pr_snapshot(&self, forge: &Forge, input: &str) -> Result<String, String> {
        let carry: deploy_verdict::Carry = serde_json::from_str(input).unwrap_or_default();
        let rows = fs::read_to_string(&self.repo_map)
            .map(|t| map_rows(&t))
            .map_err(|e| format!("{}: {e}", self.repo_map.display()))?;
        let git = self.git_bin.as_deref().unwrap_or(Path::new("git"));
        let reg = crate::tasks::a::queue_step::edge::registry()
            .inspect_err(|e| eprintln!("deploy.verdict: no forge tip is read: {e}"))
            .ok();
        let reg = reg.map(|r| match &self.git_bin {
            Some(bin) => r.with_git(bin.clone()),
            None => r,
        });
        let home = reg
            .as_ref()
            .map_or(self.home_repo.as_str(), |reg| reg.home_repo());
        let mapped: Vec<String> = rows.iter().map(|r| r.name.clone()).collect();
        let targets = pr_targets(rows, home, &|r| {
            reg.as_ref().and_then(|reg| published_to(reg, git, r))
        });
        let targets = keeping_red(targets, &mapped, &carry);
        pr_snapshot_from(&targets, forge, &carry, &|repo, spec| {
            git_ok_with(git, repo, &["cat-file", "blob", spec])
                .ok()
                .map(|out| String::from_utf8_lossy(&out).into_owned())
        })
    }

    /// Per wanted bead, the mail files naming it as work bead, in mailbox order: every `new/` then
    /// every `cur/`. A file is read only when new or moved by inode, length or mtime ([`MAIL_HOLD`]).
    fn mails_by_bead(
        &self,
        ids: &BTreeSet<String>,
        read: &dyn Fn(&Path) -> Option<String>,
    ) -> BTreeMap<String, Vec<String>> {
        let mut boxes: Vec<PathBuf> = fs::read_dir(&self.mail)
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.path())
            .collect();
        boxes.sort();
        let mut hold_all = MAIL_HOLD.lock().unwrap_or_else(|e| e.into_inner());
        let hold = hold_all.entry(self.mail.clone()).or_default();
        let mut seen: BTreeSet<FileKey> = BTreeSet::new();
        let mut hits: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for sub in ["new", "cur"] {
            for b in &boxes {
                let mut files: Vec<PathBuf> = fs::read_dir(b.join(sub))
                    .into_iter()
                    .flatten()
                    .flatten()
                    .map(|e| e.path())
                    .collect();
                files.sort();
                for f in &files {
                    let Some((key, stamp)) = file_stamp(f) else {
                        continue;
                    };
                    seen.insert(key);
                    if hold.get(&key).is_none_or(|(held, _)| *held != stamp) {
                        match read(f) {
                            Some(text) => {
                                let named: Vec<String> = text
                                    .lines()
                                    .filter_map(|l| l.strip_prefix(WORK_BEAD_HEADER))
                                    .map(str::to_string)
                                    .collect();
                                let text = (!named.is_empty()).then_some(text);
                                hold.insert(key, (stamp, HeldMail { named, text }));
                            }
                            None => {
                                hold.remove(&key);
                                continue;
                            }
                        }
                    }
                    let Some((_, mail)) = hold.get(&key) else {
                        continue;
                    };
                    let Some(text) = &mail.text else { continue };
                    for id in ids.iter().filter(|id| mail.named.contains(id)) {
                        hits.entry(id.clone()).or_default().push(text.clone());
                    }
                }
            }
        }
        hold.retain(|k, _| seen.contains(k));
        hits
    }

    fn read_mail(p: &Path) -> Option<String> {
        fs::read_to_string(p).ok()
    }

    /// One spira-lc call, held to the observe's bound when it has one; an error names the command
    /// and what the store said.
    fn lc_named(&self, argv: &[&str]) -> Result<String, String> {
        if let Some((began, total)) = self.observe_bound {
            return lc_bounded(
                &spira_store::lc_call::LcClient::socket(&self.lc_socket),
                total,
                self.time.since(began),
                argv,
            );
        }
        lc_call(&self.lc_socket, argv).map_err(|e| {
            format!(
                "spira-lc {} failed: {}",
                argv.join(" "),
                e.to_string().trim()
            )
        })
    }

    /// A lifecycle `list` from the store view when this process keeps one (a stale view refuses, it
    /// does not fall through to the store), else [`Self::lc_named`].
    fn lc_listed(&self, argv: &[&str]) -> Result<String, String> {
        match store_view::held_list(argv) {
            Some(held) => held.map_err(|e| e.to_string()),
            None => self.lc_named(argv),
        }
    }

    /// The beads the lifecycle holds on an ask, from the socket's `list` (the `list-held` caller verb is the CLI's composition of it).
    pub fn held_asks(&self) -> Result<Vec<String>, String> {
        let out = self.lc_listed(&["list", "--live", "--hold", "ask"])?;
        let rows: Vec<Value> =
            serde_json::from_str(&out).map_err(|e| format!("held asks unparsed: {e}"))?;
        Ok(rows
            .iter()
            .filter_map(|r| r["bead_id"].as_str().map(str::to_string))
            .collect())
    }

    /// The open asks as a JSON list; lines before the list (a notice the store printed) are skipped.
    fn open_asks_json(&self) -> Result<String, String> {
        let [flag, filter] = status_args(Kind::Ask, Which::Open);
        let argv = [
            "plan",
            "items",
            "--label",
            &self.ask_label,
            &flag,
            &filter,
            "--full",
        ];
        let out = self.lc_named(&argv)?;
        match plan_items(&out) {
            Some(list) => Ok(Value::Array(list).to_string()),
            None => Err(format!(
                "spira-lc {} exited 0 but printed no item list: {:?}",
                argv.join(" "),
                out.chars().take(200).collect::<String>()
            )),
        }
    }

    /// Every open ask's JSON, then the mail of every held ask.
    fn asks_text(&self, read: &dyn Fn(&Path) -> Option<String>) -> Result<String, String> {
        let listed = self.open_asks_json()?;
        Ok(self.ask_text_from(listed, self.held_asks()?, read))
    }

    fn ask_text_from(
        &self,
        listed: String,
        held: Vec<String>,
        read: &dyn Fn(&Path) -> Option<String>,
    ) -> String {
        let mails = self.mails_by_bead(&held.iter().cloned().collect(), read);
        let joined = held
            .iter()
            .flat_map(|id| mails.get(id).cloned().unwrap_or_default());
        std::iter::once(listed)
            .chain(joined)
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// Every open ask, and each fact in the store or the wiki that already settles one. States
    /// that cannot be read fail the probe: "no facts" would end nothing and say nothing.
    pub fn asks_snapshot(&self) -> Result<String, String> {
        let rows: Vec<Value> = serde_json::from_str(&self.open_asks_json()?)
            .map_err(|e| format!("open asks unparsed: {e}"))?;
        let mut items = BTreeSet::new();
        for row in &rows {
            items.extend(work_beads(
                row["id"].as_str().unwrap_or_default(),
                &row.to_string(),
            )?);
        }
        let states: BTreeMap<String, String> = if items.is_empty() {
            BTreeMap::new()
        } else {
            let client = spira_store::lc_call::LcClient::socket(&self.lc_socket);
            let ids: Vec<String> = items.into_iter().collect();
            store_view::rows_by_ids(&client, &ids)?
                .into_iter()
                .map(|r| (r.bead_id, r.state))
                .collect()
        };
        let read = |page: &Path| {
            (!self.wiki.as_os_str().is_empty())
                .then(|| fs::read_to_string(self.wiki.join(page)).ok())
                .flatten()
        };
        let open = rows
            .iter()
            .filter_map(|r| r["id"].as_str().map(str::to_string))
            .collect();
        serde_json::to_string(&asks::Snapshot {
            open,
            moot: moot_facts(&rows, &states, &read),
        })
        .map_err(|e| e.to_string())
    }

    /// When the activation now restarting the store is over, from the release records that perform it.
    fn store_restart_ends_at(&self) -> Option<u64> {
        let bound: u64 = spira_config::process::cfg_parse("SPIRA_ACTIVATION_STORE_BOUND").ok()?;
        crate::watchers::current_activation(&self.run_dir).map(|a| a.since + bound + 1)
    }

    pub fn design_asks_snapshot(&self) -> Result<String, String> {
        self.design_asks_snapshot_from(&|read| self.asks_text(read), &Self::read_mail)
    }

    fn design_asks_snapshot_from(
        &self,
        asks_text: &dyn Fn(&Reader<'_>) -> Result<String, String>,
        read: &Reader<'_>,
    ) -> Result<String, String> {
        let failed = |why: String| {
            serde_json::to_string(&design_asks::Snapshot {
                failure: Some(why),
                ..Default::default()
            })
            .map_err(|e| e.to_string())
        };
        if self.wiki.as_os_str().is_empty() {
            return failed("SPIRA_WIKI is not set".into());
        }
        let brain = self.wiki.join("wiki/projects");
        if !brain.is_dir() {
            return failed(format!("{} is not a directory", brain.display()));
        }
        let asks = match asks_text(read) {
            Ok(a) => a,
            Err(why) => {
                let ends = self.store_restart_ends_at();
                return serde_json::to_string(&design_asks::Snapshot {
                    failure: Some(format!("the ask store could not be read: {why}")),
                    restart_ends_at: ends,
                    ..Default::default()
                })
                .map_err(|e| e.to_string());
            }
        };
        let mut pages = vec![];
        let mut hold_all = PAGE_HOLD.lock().unwrap_or_else(|e| e.into_inner());
        let hold = hold_all.entry(self.wiki.clone()).or_default();
        let mut seen: BTreeSet<PathBuf> = BTreeSet::new();
        let mut projects: Vec<PathBuf> = fs::read_dir(&brain)
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.path())
            .filter(|p| {
                !p.file_name()
                    .is_some_and(|n| n.as_encoded_bytes().starts_with(b"."))
            })
            .collect();
        projects.sort();
        for project in projects {
            let mut files: Vec<PathBuf> = fs::read_dir(project.join("designs"))
                .into_iter()
                .flatten()
                .flatten()
                .map(|e| e.path())
                .filter(|p| {
                    p.is_file()
                        && p.extension().is_some_and(|x| x == "md")
                        && !p
                            .file_name()
                            .is_some_and(|n| n.as_encoded_bytes().starts_with(b"."))
                })
                .collect();
            files.sort();
            for f in files {
                let Ok(rel) = f.strip_prefix(&brain) else {
                    continue;
                };
                let Some((_, stamp)) = file_stamp(&f) else {
                    continue;
                };
                if hold.get(&f).is_none_or(|(held, _)| *held != stamp) {
                    let Some(text) = read(&f) else {
                        hold.remove(&f);
                        continue;
                    };
                    let writer = ["bead", "session", "author"]
                        .iter()
                        .map(|k| frontmatter(&text, k))
                        .find(|v| !v.is_empty())
                        .unwrap_or_default();
                    hold.insert(
                        f.clone(),
                        (
                            stamp,
                            HeldPage {
                                status: frontmatter(&text, "status"),
                                writer,
                                urls: artifact_urls(&text),
                            },
                        ),
                    );
                }
                seen.insert(f.clone());
                let Some((_, page)) = hold.get(&f) else {
                    continue;
                };
                pages.push(Page {
                    rel: format!("wiki/projects/{}", rel.display()),
                    status: page.status.clone(),
                    writer: page.writer.clone(),
                    urls: page.urls.clone(),
                });
            }
        }
        hold.retain(|p, _| seen.contains(p));
        serde_json::to_string(&design_asks::Snapshot {
            failure: None,
            restart_ends_at: None,
            asks,
            pages,
        })
        .map_err(|e| e.to_string())
    }

    /// The readiness look: the records with an event in the one slice after `input`'s revision, and
    /// the revision read to. With no revision yet it only reads the head, and names no keys.
    pub fn readiness_look(&self, input: &str) -> Result<String, String> {
        use crate::watchers::readiness_dependents::Pass;
        let asked: Pass =
            serde_json::from_str(input).map_err(|e| format!("readiness-dependents input: {e}"))?;
        if spira_config::process::cfg("SPIRA_LC_STORE_PATH")?.is_empty() {
            return serde_json::to_string(&Pass {
                keys: vec![],
                ..asked
            })
            .map_err(|e| e.to_string());
        }
        let seen = match asked.through {
            Some(since) => self.lc_json(&[
                "event-seq",
                "--since",
                &since.to_string(),
                "--through",
                &since.saturating_add(EVENT_SEQ_SPAN).to_string(),
            ])?,
            None => self.lc_json(&["event-seq", "--head"])?,
        };
        let through = seen["seq"].as_u64().ok_or("event-seq: no seq")?;
        let keys = seen["keys"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(str::to_string)
            .collect();
        serde_json::to_string(&Pass {
            through: Some(through),
            changed: 0,
            keys,
        })
        .map_err(|e| e.to_string())
    }

    /// The skuld-drafts look: with no revision only the head, and no request. Otherwise the requests among the
    /// records with an event in one slice after it, and those already held, each read as DONE or not, and its drafts counted.
    pub fn skuld_drafts_snapshot(&self, input: &str) -> Result<String, String> {
        use crate::watchers::skuld_drafts::{Asked, Owed, Request, Snapshot};
        let asked: Asked =
            serde_json::from_str(input).map_err(|e| format!("skuld-drafts input: {e}"))?;
        let seen = match asked.through {
            Some(since) => self.lc_json(&[
                "event-seq",
                "--since",
                &since.to_string(),
                "--through",
                &since.saturating_add(EVENT_SEQ_SPAN).to_string(),
            ])?,
            None => self.lc_json(&["event-seq", "--head"])?,
        };
        let through = seen["seq"].as_u64().ok_or("event-seq: no seq")?;
        let mut snap = Snapshot {
            through: Some(through),
            ..Snapshot::default()
        };
        if asked.through.is_none() {
            return serde_json::to_string(&snap).map_err(|e| e.to_string());
        }
        let label = spira_config::process::cfg("SPIRA_SKULD_LABEL")?;
        if label.is_empty() {
            return Err("SPIRA_SKULD_LABEL is not set — refusing".into());
        }
        let mut ids: BTreeSet<String> = seen["keys"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(str::to_string)
            .collect();
        ids.extend(asked.held.iter().cloned());
        let ids: Vec<String> = ids.into_iter().collect();
        if ids.is_empty() {
            return serde_json::to_string(&snap).map_err(|e| e.to_string());
        }
        let client = spira_store::lc_call::LcClient::socket(&self.lc_socket);
        let states: BTreeMap<String, String> =
            match spira_store::lc_state::list_bare_ids_on(&client, &ids) {
                Ok(rows) => rows.into_iter().map(|r| (r.bead_id, r.state)).collect(),
                Err(_) => {
                    snap.unreadable = ids;
                    return serde_json::to_string(&snap).map_err(|e| e.to_string());
                }
            };
        for id in &ids {
            let done = states.get(id).is_some_and(|s| {
                s.chars()
                    .take_while(char::is_ascii_uppercase)
                    .collect::<String>()
                    == "DONE"
            });
            if !done {
                continue;
            }
            let shown = lc_call(&self.lc_socket, &["content", "show", id, "--json"])
                .map_err(|e| e.to_string())
                .and_then(|text| {
                    let at = text.find(['[', '{']).ok_or("no JSON")?;
                    match serde_json::from_str::<Value>(&text[at..]).map_err(|e| e.to_string())? {
                        Value::Array(a) => a.into_iter().next().ok_or_else(|| "empty".to_string()),
                        o => Ok(o),
                    }
                });
            let Ok(row) = shown else {
                snap.unreadable.push(id.clone());
                continue;
            };
            if !row["labels"]
                .as_array()
                .into_iter()
                .flatten()
                .any(|l| l.as_str() == Some(label.as_str()))
            {
                continue;
            }
            let notes = row["notes"].as_str().unwrap_or("");
            let metadata = row["metadata"].as_object().cloned().unwrap_or_default();
            let drafts = bead::draft_dispositions(notes, &metadata);
            let unfiled = drafts
                .iter()
                .filter(|(_, d)| matches!(d, bead::Disposition::Unfiled))
                .count();
            let steward = match bead::steward::Called::recorded(&metadata) {
                Some(called) => {
                    let waiting = bead::steward::unjudged(notes, &metadata).len();
                    let allowed =
                        spira_config::process::cfg_parse::<u64>("SPIRA_STEWARD_DEADLINE_SECS")?;
                    (waiting > 0).then(|| Owed {
                        pass: called.pass,
                        drafts: waiting,
                        due_ms: (called.ready.max(0) as u64 + allowed) * 1000,
                    })
                }
                None => None,
            };
            let priority = row["priority"].as_u64().map_or(2, |p| p.min(3) as u8);
            snap.requests.push(Request {
                id: id.clone(),
                title: row["title"].as_str().unwrap_or("").to_string(),
                priority,
                done: true,
                drafts: drafts.len(),
                unfiled,
                steward,
            });
        }
        serde_json::to_string(&snap).map_err(|e| e.to_string())
    }

    /// One readiness-dependents pass: the dependents of `input`'s keys are judged again.
    pub fn readiness_dependents(&self, input: &str) -> Result<String, String> {
        use crate::watchers::readiness_dependents::Pass;
        const CHUNK: usize = 100;
        let asked: Pass =
            serde_json::from_str(input).map_err(|e| format!("readiness-dependents input: {e}"))?;
        for chunk in asked.keys.chunks(CHUNK) {
            let argv = [
                "republish-dependents".to_string(),
                "--changed".into(),
                chunk.join(","),
            ];
            let out = spira_claim::cli::dispatch_in(&argv, &mut std::io::empty(), &|k| {
                std::env::var(k).ok()
            });
            if out.code != 0 {
                return Err(format!(
                    "republish-dependents: exit {}: {}",
                    out.code,
                    out.err.lines().next().unwrap_or("no message")
                ));
            }
        }
        serde_json::to_string(&Pass {
            through: asked.through,
            changed: asked.keys.len() as u64,
            keys: vec![],
        })
        .map_err(|e| e.to_string())
    }

    /// One `overrides.sh apply` pass; a failed override fails the pass, and its stdout and stderr say which.
    pub fn overrides_apply(
        &self,
        input: &str,
        held: &crate::wiki_git::Held,
    ) -> Result<String, String> {
        overrides_apply(&self.overrides_dir, input.trim().parse().ok(), held)
    }

    /// lc-serve's kept verdict on the content writer's grants, as the `writer-grants` verb answers it,
    /// and whether an activation is under way when it holds an error.
    pub fn writer_grants_snapshot(&self) -> Result<String, String> {
        let answer = lc_call(&self.lc_socket, &["writer-grants"]).map_err(|e| e.to_string())?;
        beside_activation(answer, &self.run_dir)
    }

    /// The control store's newest revision and its oldest unshipped one, as lc-serve's
    /// `ship-status` verb answers them.
    pub fn ship_head(&self) -> Result<crate::tasks::e::watch_off_box::ShipHead, String> {
        let text = lc_call(&self.lc_socket, &["ship-status"]).map_err(|e| e.to_string())?;
        crate::tasks::e::watch_off_box::ShipHead::parse(&text)
    }

    /// The wiki checkout's changed paths and their mtimes. A path that no longer exists has none
    /// and is left out; an unset wiki observes nothing.
    pub fn brain_dirty_snapshot(&self) -> Result<String, String> {
        use std::os::unix::ffi::OsStrExt;
        let wiki = self.wiki.display().to_string();
        let mut snap = brain_dirty::Snapshot {
            wiki,
            ..Default::default()
        };
        if !self.wiki.as_os_str().is_empty() {
            let is_repo = match spira_config::git_refs::git_dirs(&self.wiki)
                .filter(|(gitdir, _)| gitdir.join("HEAD").is_file())
            {
                Some(_) => true,
                None => git(&self.wiki, &["rev-parse", "--git-dir"])?.0 == Some(0),
            };
            if is_repo {
                let read = || -> Result<Vec<u8>, String> {
                    let (code, raw) = git(
                        &self.wiki,
                        &["status", "--porcelain", "-z", "--untracked-files=all"],
                    )?;
                    if code != Some(0) {
                        return Err(format!("git status exited {code:?}"));
                    }
                    Ok(raw)
                };
                let raw = match spira_config::git_refs::worktree_digest(&self.wiki) {
                    Some(digest) => spira_config::git_refs::held(
                        &self.wiki,
                        "status",
                        &digest.to_string(),
                        read,
                    )?,
                    None => read()?,
                };
                for path in brain_dirty::porcelain_paths(&raw) {
                    let mtime = fs::metadata(self.wiki.join(std::ffi::OsStr::from_bytes(&path)))
                        .and_then(|m| m.modified())
                        .ok()
                        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok());
                    if let Some(d) = mtime {
                        snap.dirty
                            .push((String::from_utf8_lossy(&path).into_owned(), d.as_secs()));
                    }
                }
            } else {
                snap.not_repo = true;
            }
        }
        serde_json::to_string(&snap).map_err(|e| e.to_string())
    }

    fn state_of(&self, id: &str) -> String {
        self.lc(&["state", id])
            .map(|s| s.trim().to_string())
            .unwrap_or_default()
    }

    /// Every bead under a manual hold, read unless `input` says its version was already read as no request.
    pub fn supersede_snapshot(&self, input: &str) -> Result<String, String> {
        let known: BTreeMap<String, String> = serde_json::from_str(input).unwrap_or_default();
        let listed = crate::reconcile_host::lc_read(
            &self.lc_socket,
            &["list", "--live", "--hold", "manual"],
        )?;
        let rows: Vec<Value> =
            serde_json::from_str(&listed).map_err(|e| format!("held list unparsed: {e}"))?;
        let text = |v: &Value| {
            v.as_str()
                .map(str::to_string)
                .unwrap_or_else(|| v.to_string())
        };
        let mut held = Vec::new();
        for r in rows.iter().filter(|r| !r["bead_id"].is_null()) {
            let (id, version) = (text(&r["bead_id"]), text(&r["version"]));
            let reading = if known.get(&id) == Some(&version) {
                Reading::Skipped
            } else {
                let raise = manual_hold_of(r).ok_or_else(|| format!("{id}: held manual but its record has no manual_hold; the store has not applied the manual_hold migration"))?;
                match supersede_duty::request_of(raise) {
                    None => Reading::NotARequest,
                    Some(succ) => Reading::Request {
                        succ,
                        own: r["state"].as_str().unwrap_or("").to_string(),
                        succ_state: String::new(),
                    },
                }
            };
            held.push(Held {
                id,
                version,
                reading,
            });
        }
        let successors: BTreeSet<String> = held
            .iter()
            .filter_map(|h| match &h.reading {
                Reading::Request { succ, own, .. }
                    if !own.is_empty() && !supersede_duty::terminal(own) =>
                {
                    Some(succ.clone())
                }
                _ => None,
            })
            .collect();
        if !successors.is_empty() {
            let ids: Vec<String> = successors.into_iter().collect();
            let client = spira_store::lc_call::LcClient::socket(&self.lc_socket);
            let states: BTreeMap<String, String> = store_view::rows_by_ids(&client, &ids)?
                .into_iter()
                .map(|r| (r.bead_id, r.state))
                .collect();
            for h in &mut held {
                if let Reading::Request {
                    succ,
                    own,
                    succ_state,
                } = &mut h.reading
                {
                    if !own.is_empty() && !supersede_duty::terminal(own) {
                        *succ_state = states.get(succ.as_str()).cloned().unwrap_or_default();
                    }
                }
            }
        }
        serde_json::to_string(&supersede_duty::Snapshot { held }).map_err(|e| e.to_string())
    }

    /// Every live item with a builder claim: its claim count and kept session ends, as the lifecycle row holds them.
    pub fn claim_count_snapshot(&self) -> Result<String, String> {
        let listed = crate::reconcile_host::lc_read(&self.lc_socket, &["list", "--live"])?; // BDQ_READ_CONSIDERED="the spira-lc lifecycle door, not a bd read"
        let rows: Vec<Value> =
            serde_json::from_str(&listed).map_err(|e| format!("live list unparsed: {e}"))?;
        let mut snap = claim_count::Snapshot::default();
        for r in &rows {
            let id = r["bead_id"]
                .as_str()
                .ok_or_else(|| format!("live row without a bead_id: {r}"))?;
            let n: u32 = match &r["builder_claims"] {
                Value::String(s) => s
                    .trim()
                    .parse()
                    .map_err(|e| format!("{id}: builder_claims {s:?} unparsed: {e}"))?,
                Value::Number(n) => n
                    .as_u64()
                    .and_then(|n| u32::try_from(n).ok())
                    .ok_or_else(|| format!("{id}: builder_claims {n} unparsed"))?,
                other => return Err(format!("{id}: builder_claims is {other}, not a number")),
            };
            let ends = r["session_ends"]
                .as_array()
                .ok_or_else(|| format!("{id}: session_ends is {}, not a list", r["session_ends"]))?
                .clone();
            if n >= 1 {
                snap.rows.push(claim_count::Claims {
                    id: id.to_string(),
                    n,
                    ends,
                });
            }
        }
        serde_json::to_string(&snap).map_err(|e| e.to_string())
    }

    /// The store prefixes each task read that its row in the task table does not declare.
    pub fn task_reads_undeclared(&self) -> Result<String, String> {
        let said = crate::reconcile_host::lc_read(&self.lc_socket, &["task-reads"])?; // BDQ_READ_CONSIDERED="the spira-lc store door, not a bd read"
        let read: std::collections::BTreeMap<String, Vec<String>> =
            serde_json::from_str(&said).map_err(|e| format!("task-reads unparsed: {e}"))?;
        self.undeclared_in(&read, crate::tasks::all())
    }

    pub fn undeclared_in<'a>(
        &self,
        read: &std::collections::BTreeMap<String, Vec<String>>,
        rows: impl Iterator<Item = &'a crate::tasks::Task>,
    ) -> Result<String, String> {
        let rows: Vec<&crate::tasks::Task> = rows.collect();
        let declared = |task: &str| {
            rows.iter()
                .find(|t| t.name == task)
                .filter(|t| !matches!(t.reads, crate::tasks::Reads::Undeclarable(_)))
                .map(|t| t.reads.declared())
        };
        serde_json::to_string(&wake_audit::undeclared(read, declared)).map_err(|e| e.to_string())
    }

    /// One adjudication write through the lifecycle, then the evidence note on the bead.
    pub fn supersede_act(&self, input: &str) -> Result<String, String> {
        let act: Act = serde_json::from_str(input).map_err(|e| e.to_string())?;
        let done = match act.verb {
            Verb::Unhold => lc_call(
                &self.lc_socket,
                &["unhold", &act.id, "manual", supersede_duty::ACTOR],
            ),
            Verb::Supersede => lc_call(
                &self.lc_socket,
                &["supersede", &act.id, &act.succ, supersede_duty::ACTOR],
            ),
        };
        if let Err(e) = done {
            return if act.verb == Verb::Supersede
                && supersede_duty::terminal(&self.state_of(&act.id))
            {
                Ok(supersede_duty::SETTLED.into())
            } else {
                Err(e.to_string())
            };
        }
        let mut flags = vec![];
        if act.verb == Verb::Supersede && self.lc(&["bd-supersede", &act.id, &act.succ]).is_none() {
            flags.push(supersede_duty::BD_FAILED);
        }
        if self.lc(&["bd-note", &act.id, &act.note]).is_none() {
            flags.push(supersede_duty::NOTE_FAILED);
        }
        Ok(if flags.is_empty() {
            supersede_duty::DONE.into()
        } else {
            flags.join(" ")
        })
    }

    fn lc_json(&self, argv: &[&str]) -> Result<Value, String> {
        let held = match self.observe_bound {
            Some((began, total)) if store_view::shared().is_some() => {
                let owned: Vec<String> = argv.iter().map(|a| a.to_string()).collect();
                let left = total.saturating_sub(self.time.since(began));
                run_within(left, move || store_view::held_read(&owned.iter().map(String::as_str).collect::<Vec<_>>()))
                    .ok_or_else(|| format!("store unavailable: the view's answer to spira-lc {} was not ready in the observe's bound of {} s", argv.join(" "), total.as_secs()))?
            }
            _ => store_view::held_read(argv),
        };
        let text = match held {
            Some(held) => held.map_err(|e| e.to_string())?,
            None if self.observe_bound.is_some() => self.lc_named(argv)?,
            None => lc_call(&self.lc_socket, argv).map_err(|e| e.to_string())?,
        };
        serde_json::from_str(&text).map_err(|e| format!("{} unparsed: {e}", argv[0]))
    }

    /// The beads still in the backlog: every work bead carrying the scope label whose lifecycle
    /// row is not terminal, the set `bd list --exclude-type epic,event --label <scope>` selected.
    /// The label is not the repository: a bead filed for another repository carries the scope
    /// label too, and a live epic has a lifecycle row, so the content store decides both.
    fn flow_backlog(&self, rows: Vec<spira_store::lc_state::Row>) -> Result<u64, String> {
        let live: Vec<&str> = rows
            .iter()
            .filter(|r| !r.terminal())
            .map(|r| r.bead_id.as_str())
            .collect();
        let mut ids = vec![];
        for chunk in live.chunks(FLOW_CONTENT_CHUNK) {
            let argv = ["plan", "items", "--ids", &chunk.join(",")];
            let out = self.lc_named(&argv)?;
            let found = plan_items(&out).ok_or_else(|| {
                format!(
                    "spira-lc plan items printed no item list: {:?}",
                    out.chars().take(200).collect::<String>()
                )
            })?;
            ids.extend(
                found
                    .iter()
                    .filter(|r| self.in_flow_backlog(r))
                    .filter_map(|r| r["id"].as_str().map(str::to_string)),
            );
        }
        Ok(::reconciler_flow::io::backlog_of(
            &ids,
            &spira_store::lc_state::index(rows),
        ))
    }

    fn in_flow_backlog(&self, content: &Value) -> bool {
        let work = !matches!(content["issue_type"].as_str(), Some("epic" | "event"));
        let scoped = self.scope_label.is_empty()
            || content["labels"].as_array().is_some_and(|l| {
                l.iter()
                    .any(|x| x.as_str() == Some(self.scope_label.as_str()))
            });
        work && scoped
    }

    /// Brings `bead-stage` up to the lifecycle log. A pass that runs the exporter takes its verdict:
    /// exit 0 means it drained the log, and the store may not yet show those rows. Only a pass with
    /// nothing to export asks the store whether the family trails the log.
    fn flow_export(&self) -> Result<(), String> {
        let logged = self.lc_json(&["event-seq", "--head"])?["seq"]
            .as_u64()
            .ok_or("event-seq: no seq")?;
        let checkpoint = self
            .run_dir
            .join("tsd")
            .join(".bead-stage-checkpoint-lifecycle.json");
        let exported = fs::read_to_string(checkpoint)
            .ok()
            .and_then(|t| serde_json::from_str::<Value>(&t).ok())
            .and_then(|v| v["last_seq"].as_u64())
            .unwrap_or(0);
        let bin = self.export_bin.as_str();
        if bin.is_empty() {
            return if logged <= exported {
                Ok(())
            } else {
                Err("bead-stage is behind the lifecycle log and no exporter is configured".into())
            };
        }
        if logged > exported {
            return exporter_run(bin, "lifecycle");
        }
        let mut lc = spira_store::lc_call::LcClient::socket(&self.lc_socket);
        let mut metrics = spira_otel::query::Store::new(self.metrics_endpoint.as_deref())
            .map_err(|e| e.to_string())?;
        if let Some((began, total)) = self.observe_bound {
            let left = total.saturating_sub(self.time.since(began));
            if left.is_zero() {
                return Err(format!("store unavailable: tried for {} s, the observe's bound, before the bead-stage check", total.as_secs()));
            }
            lc = lc.at_most(left);
            metrics = metrics.with_deadline(left);
        }
        tsd_lifecycle_export::check(&lc, &metrics)
    }

    /// The live rows, and when each one parked inside its review time at `now` falls due.
    fn flow_live(
        &self,
        now: u64,
    ) -> Result<(Vec<spira_store::lc_state::Row>, BTreeMap<String, i64>), String> {
        let listed = self.lc_listed(&["list", "--live"])?;
        let rows = spira_store::lc_state::parse_rows(&listed)
            .map_err(|e| format!("lifecycle state unreadable: {e}"))?;
        let raw: Vec<Value> = serde_json::from_str(listed.trim())
            .map_err(|e| format!("lifecycle state unreadable: {e}"))?;
        let raised = manual_raises(&listed);
        let parked = raw.iter().filter_map(sweep_row).filter_map(|r| {
            let until = bead_sweep::parked_until(
                &r.holds,
                &r.reason,
                raised.get(&r.id).map(String::as_str),
                now as f64,
            )?;
            Some((r.id, until))
        });
        Ok((rows, parked.collect()))
    }

    /// Each repository's landings from the lifecycle's own landing record, with the unheld work waiting on it.
    fn flow_velocity(
        &self,
        live: &[spira_store::lc_state::Row],
        p: &Params,
    ) -> Result<(Vec<RepoVelocity>, Option<u64>), String> {
        use ::reconciler_flow::io as flow;
        let baseline_s = (p.baseline_hours * 3600.0) as u64;
        let window_s = (p.window_hours * 3600.0) as u64;
        let baseline_start = p.now.saturating_sub(baseline_s);
        let window_start = p.now.saturating_sub(window_s);
        let answer = self.lc_json(&[
            "dwell",
            "--window",
            &baseline_s.to_string(),
            "--landed-after",
            &baseline_start.to_string(),
        ])?;
        if answer["complete"].as_bool() != Some(true) {
            return Err(format!(
                "lifecycle landing index reaches only {}, not {baseline_start}",
                answer["horizon"]
            ));
        }
        let mut repos: BTreeMap<String, RepoVelocity> = BTreeMap::new();
        fn entry<'a>(
            repos: &'a mut BTreeMap<String, RepoVelocity>,
            repo: &str,
        ) -> &'a mut RepoVelocity {
            repos
                .entry(repo.to_string())
                .or_insert_with(|| RepoVelocity {
                    repo: repo.to_string(),
                    landed: 0,
                    landed_baseline: 0,
                    waiting: 0,
                })
        }
        let mut counted = vec![];
        for (repo, landings) in answer["landed_after"].as_object().into_iter().flatten() {
            for at in landings
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|l| l["at"].as_u64())
            {
                if at >= baseline_start && at <= p.now {
                    counted.push(at);
                    entry(&mut repos, repo).landed_baseline += 1;
                    if at >= window_start {
                        entry(&mut repos, repo).landed += 1;
                    }
                }
            }
        }
        let repo_of: BTreeMap<&str, &str> = answer["beads"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|b| Some((b["id"].as_str()?, b["repo"].as_str()?)))
            .collect();
        for row in live.iter().filter(|r| flow::is_waiting_unheld(r)) {
            entry(
                &mut repos,
                repo_of.get(row.bead_id.as_str()).copied().unwrap_or("-"),
            )
            .waiting += 1;
        }
        Ok((
            repos.into_values().collect(),
            flow::ages_out_next(p.now, counted, &[window_s, baseline_s]),
        ))
    }

    pub fn flow_snapshot(&self, input: &str) -> Result<String, String> {
        use ::reconciler_flow::io as flow;
        let p: Params =
            serde_json::from_str(input).map_err(|e| format!("flow.watch params unparsed: {e}"))?;
        if self.run_dir.join("world.halted").exists() {
            return serde_json::to_string(&FlowSnapshot::halted(p.now)).map_err(|e| e.to_string());
        }
        let export = self.flow_export();
        let (velocity_floor, dwell_limit) = (self.velocity_floor, self.dwell_limit);
        let baseline = flow::backlog_baseline_in_process(&self.run_dir, p.now, p.baseline_hours);
        let live = self.flow_live(p.now);
        let (velocity, velocity_ages) = match live
            .as_ref()
            .map_err(String::clone)
            .and_then(|(rows, _)| self.flow_velocity(rows, &p))
        {
            Ok((repos, ages)) => (Ok(repos), ages),
            Err(e) => (Err(e), None),
        };
        let hold_falls_due = live
            .as_ref()
            .ok()
            .and_then(|(_, parked)| parked.values().min())
            .map(|at| *at as u64);
        let backlog = live.and_then(|(rows, parked)| {
            self.flow_backlog(
                rows.into_iter()
                    .filter(|r| !parked.contains_key(&r.bead_id))
                    .collect(),
            )
        });
        let mut backlog_turns = None;
        if let Ok(count) = &backlog {
            let _ = flow::record_backlog_in_process(
                &self.run_dir,
                p.now,
                *count,
                (p.baseline_hours * 1800.0) as u64,
            );
            backlog_turns = flow::backlog_turns_at(&self.run_dir, p.now, p.baseline_hours, *count)
                .ok()
                .flatten();
        }
        let endpoint = self.metrics_endpoint.as_deref();
        let mut stage_ages = None;
        let stage = flow::stage_rows(endpoint)
            .inspect(|rows| {
                stage_ages = flow::stage_ages_next(
                    rows,
                    p.now,
                    p.window_hours,
                    p.baseline_hours,
                    p.rework_window_hours,
                )
            })
            .map(|rows| Stage {
                dwell: flow::dwell_metrics(&rows, p.now, p.window_hours, p.baseline_hours),
                round_health: flow::round_health_metrics(
                    &rows,
                    p.now,
                    p.window_hours,
                    p.baseline_hours,
                ),
                rework: flow::rework_metrics(&rows, p.now, p.rework_window_hours),
                regression: flow::dwell_regression_metrics(
                    &rows,
                    p.now,
                    p.window_hours,
                    p.baseline_hours,
                ),
            });
        let cadence = spira_config::process::cfg(crate::tasks::g::cockpit_tier_60s::CADENCE_KEY)
            .and_then(|v| {
                v.parse::<u64>()
                    .map_err(|e| format!("the slots sampling cadence: {e}"))
            });
        let slots_settle = cadence
            .as_ref()
            .ok()
            .and_then(|c| flow::slots_settle_at(&self.run_dir, p.now, *c));
        let slots = cadence
            .and_then(|c| flow::slots_samples_in_process(&self.run_dir, p.now, c))
            .map(|(prev, cur)| (Slots::from(prev), Slots::from(cur)));
        let sentinel_window = (p.sentinel_timer_secs * 3).max(3600);
        let (sentinel, sentinel_ages) =
            match flow::sentinel_pass_wall_seconds(endpoint, p.now, sentinel_window) {
                Ok((wall, ages)) => (Ok(wall), ages),
                Err(e) => (Err(e), None),
            };
        let next_change = [
            velocity_ages,
            backlog_turns,
            hold_falls_due,
            stage_ages,
            slots_settle,
            sentinel_ages,
        ]
        .into_iter()
        .flatten()
        .min();
        serde_json::to_string(&FlowSnapshot {
            now: p.now,
            halted: false,
            export,
            velocity_floor,
            dwell_limit,
            backlog,
            baseline,
            velocity,
            stage,
            slots,
            sentinel,
            next_change,
        })
        .map_err(|e| e.to_string())
    }

    /// Records each verdict as a `reconciler-status` row; a row the store refuses is dropped, as the pass always did.
    pub fn flow_status(&self, input: &str) -> Result<String, String> {
        let s: Statuses = serde_json::from_str(input)
            .map_err(|e| format!("flow.watch statuses unparsed: {e}"))?;
        let store = tsd::store::Pusher::new(self.metrics_endpoint.clone());
        for row in &s.rows {
            reconciler_engine::io::push(&store, reconciler_engine::io::STATUS_FAMILY, &s.ts, row);
        }
        Ok(format!("{} rows", s.rows.len()))
    }

    pub fn sweep_snapshot(&self) -> Result<String, String> {
        let list = |states: &str| self.lc_json(&["list", "--state", states]);
        let rows = list("READY,REWORK,SUBMITTED,CERTIFIED,WORKING,OPEN,IN_DELIVERY")?;
        let [flag, filter] = status_args(Kind::Ask, Which::Live);
        let content =
            self.lc_json(&["content", "list", &flag, &filter, "--json", "--limit", "0"])?;
        let beads: Vec<Bead> = content
            .as_array()
            .ok_or("content list is not an array")?
            .iter()
            .filter_map(sweep_bead)
            .collect();
        let labels_of: BTreeMap<&str, &Vec<String>> =
            beads.iter().map(|b| (b.id.as_str(), &b.labels)).collect();
        let mut rows_out: Vec<Row> = Vec::new();
        for raw in rows.as_array().ok_or("list is not an array")? {
            let Some(mut r) = sweep_row(raw) else {
                continue;
            };
            let ours = r.holds.iter().any(|h| h == "manual")
                && !r.holds.iter().any(|h| h == "poison" || h == "ask")
                && !labels_of
                    .get(r.id.as_str())
                    .is_some_and(|l| l.contains(&self.ask_label));
            if ours && bead_sweep::review(&r.reason).is_none() {
                let raise = manual_hold_of(raw).ok_or_else(|| format!("{}: held manual but its record has no manual_hold; the store has not applied the manual_hold migration", r.id))?;
                if let Some(at) = raise["at"].as_f64() {
                    r.held_at = Some(at);
                    r.hold_review = raise["detail"]
                        .as_str()
                        .filter(|d| bead_sweep::review(d).is_some())
                        .map(str::to_string);
                }
            }
            rows_out.push(r);
        }
        let rows = rows_out;
        let terminal = self.terminal_among(
            beads.iter().map(|b| b.id.as_str()).chain(
                rows.iter()
                    .flat_map(|r| r.blocked_by.iter().map(String::as_str)),
            ),
            &rows,
        )?;
        let (stops, reserved) = self.scoped_stops();
        let pr_repos = fs::read_to_string(&self.repo_map)
            .map(|t| map_rows(&t))
            .unwrap_or_default()
            .into_iter()
            .filter(|r| r.land == "pr")
            .map(|r| r.name)
            .collect();
        let snap = bead_sweep::Snapshot {
            rows,
            content: beads,
            terminal,
            stops,
            reserved,
            carried: self.integrations(),
            pr_repos,
        };
        serde_json::to_string(&snap).map_err(|e| e.to_string())
    }

    /// The terminal rows among the beads the sweep names that hold no live row. The projection holds
    /// live rows only, so these ask the store, by id, once.
    fn terminal_among<'a>(
        &self,
        named: impl Iterator<Item = &'a str>,
        live: &[Row],
    ) -> Result<Vec<(String, String)>, String> {
        let live: BTreeSet<&str> = live.iter().map(|r| r.id.as_str()).collect();
        let ids: BTreeSet<&str> = named.filter(|i| !live.contains(i)).collect();
        if ids.is_empty() {
            return Ok(vec![]);
        }
        let ids: Vec<&str> = ids.into_iter().collect();
        let mut terminal = Vec::new();
        for chunk in ids.chunks(100) {
            let out = lc_call(&self.lc_socket, &["list", "--ids", &chunk.join(",")])
                .map_err(|e| e.to_string())?; // BDQ_READ_CONSIDERED="LcClient is the spira-lc door; no bdq"
            let rows: Value =
                serde_json::from_str(&out).map_err(|e| format!("list unparsed: {e}"))?;
            terminal.extend(
                rows.as_array()
                    .ok_or("list is not an array")?
                    .iter()
                    .filter_map(|r| {
                        Some((
                            r["bead_id"].as_str()?.to_string(),
                            r["state"].as_str()?.to_string(),
                        ))
                    })
                    .filter(|(_, st)| spira_store::lc_state::is_terminal(st)),
            );
        }
        Ok(terminal)
    }

    fn scoped_stops(&self) -> (Vec<Stop>, Vec<Reservation>) {
        let dir = self.run_dir.join("scoped-stops");
        let mut files: Vec<PathBuf> = fs::read_dir(&dir)
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.extension().is_some_and(|x| x == "json"))
            .collect();
        files.sort();
        let (mut stops, mut reserved): (Vec<Stop>, Vec<Reservation>) = (vec![], vec![]);
        for f in files {
            let name = f.file_name().and_then(|n| n.to_str()).unwrap_or("");
            let Some(v) = fs::read_to_string(&f)
                .ok()
                .and_then(|t| serde_json::from_str::<Value>(&t).ok())
            else {
                continue;
            };
            let text = |k: &str| v[k].as_str().unwrap_or("").to_string();
            let since = v["since"].as_f64().unwrap_or(0.0);
            if name.starts_with("repo-") {
                let lanes = v["lanes"]
                    .as_array()
                    .map(|a| {
                        a.iter()
                            .filter_map(|l| l.as_str().map(str::to_string))
                            .collect()
                    })
                    .unwrap_or_default();
                let s = Stop {
                    repo: text("repo"),
                    lanes,
                    owner: text("owner"),
                    until: text("until"),
                    since,
                };
                match stops.iter().position(|o| o.repo == s.repo) {
                    Some(i) => stops[i] = s,
                    None => stops.push(s),
                }
            } else if name.starts_with("reserve-") {
                let r = Reservation {
                    bead: text("bead"),
                    owner: text("owner"),
                    reason: text("reason"),
                    until: text("until"),
                    since,
                };
                match reserved.iter().position(|o| o.bead == r.bead) {
                    Some(i) => reserved[i] = r,
                    None => reserved.push(r),
                }
            }
        }
        (stops, reserved)
    }

    /// Each repo's open integrations: a record line is the integration's id then its members.
    fn integrations(&self) -> Vec<(String, Vec<String>)> {
        let mut dirs: Vec<PathBuf> = fs::read_dir(&self.queue_dir)
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.path())
            .collect();
        dirs.sort();
        let mut out: Vec<(String, Vec<String>)> = vec![];
        for d in dirs {
            for line in fs::read_to_string(d.join("integrations"))
                .unwrap_or_default()
                .lines()
            {
                let mut f = line.split_whitespace().map(str::to_string);
                let Some(id) = f.next() else { continue };
                let members: Vec<String> = f.collect();
                match out.iter().position(|(o, _)| *o == id) {
                    Some(i) => out[i].1 = members,
                    None => out.push((id, members)),
                }
            }
        }
        out
    }

    /// Mirrors the `blocks` edges the content bead carries into the lifecycle store; the edges, or why not all of them were.
    fn mirror_blocks(&self, id: &str) -> Result<Vec<String>, String> {
        let listed = lc_call(
            &self.lc_socket,
            &["content", "dep", "list", id, "--type", "blocks", "--json"],
        )
        .map_err(|e| format!("edges unreadable: {e}"))?;
        let targets = bead::parse_blocks_targets(&listed);
        for t in &targets {
            let argv = bead::lc::dep_argv("dep-add", id, t, Some("blocks"));
            lc_call(
                &self.lc_socket,
                &argv.iter().map(String::as_str).collect::<Vec<_>>(),
            )
            .map_err(|e| format!("edge {id} -> {t} not mirrored: {e}"))?;
        }
        Ok(targets)
    }

    /// Gives each rowless bead the row it lacks, OPEN, then its edges, then promotes it; `create-bead` ignores a bead that already has one.
    /// Nothing is created while `skew-check` refuses: after a restore bd can be hours behind the
    /// control plane, and its open beads may be ones the control plane already closed.
    pub fn sweep_repair(&self, input: &str) -> Result<String, String> {
        let Repair { ids: asked, claims } =
            serde_json::from_str(input).map_err(|e| e.to_string())?;
        if let Err(e) = lc_call(&self.lc_socket, &["skew-check"]) {
            eprintln!("bead-sweep: the rowless repair is refused: {e}");
            return serde_json::to_string(&Repaired::default()).map_err(|e| e.to_string());
        }
        let snap: bead_sweep::Snapshot =
            serde_json::from_str(&self.sweep_snapshot()?).map_err(|e| e.to_string())?;
        let todo: Vec<_> = bead_sweep::repairable(&self.ask_label, &snap)
            .into_iter()
            .filter(|r| asked.contains(&r.id))
            .collect();
        let has_row: BTreeSet<&str> = snap.rows.iter().map(|r| r.id.as_str()).collect();
        let mut edges = BTreeMap::new();
        let mut ids = vec![];
        for r in &todo {
            if !has_row.contains(r.id.as_str()) {
                let mut argv = vec!["create-bead", &r.id];
                if let Some(repo) = &r.repo {
                    argv.extend(["--repo", repo]);
                }
                if self.lc(&argv).is_none() {
                    continue;
                }
            }
            match self.mirror_blocks(&r.id) {
                Ok(mirrored) => {
                    if self.lc(&["promote-filed", &r.id]).is_some() {
                        edges.insert(r.id.clone(), mirrored);
                        ids.push(r.id.clone());
                    }
                }
                Err(e) => eprintln!(
                    "bead-sweep: {} keeps its OPEN row, its edges are retried next pass: {e}",
                    r.id
                ),
            }
        }
        let todo_claims: Vec<String> = bead_sweep::claim_unset(&snap)
            .into_iter()
            .filter(|id| claims.contains(id))
            .collect();
        let claimed = todo_claims
            .into_iter()
            .filter(|id| {
                match lc_call(
                    &self.lc_socket,
                    &["sync-claim-inputs", "--only-if-unset", id],
                ) {
                    Ok(out) => !out.contains(&format!("kept {id}:")),
                    Err(e) => {
                        eprintln!("bead-sweep: claim inputs of {id} not written: {e}");
                        false
                    }
                }
            })
            .collect();
        serde_json::to_string(&Repaired {
            ids,
            edges,
            claimed,
        })
        .map_err(|e| e.to_string())
    }

    /// Per queue.local repo, how far the forge trails the landing ref, as `spira-lc unpublished` measures it.
    pub fn publish_backlog_snapshot(
        &self,
        refs: &spira_pub::refs::RefBus,
    ) -> Result<String, String> {
        self.publish_backlog_through(
            &forge_refresh(
                &SysProc,
                refs,
                crate::tasks::a::queue_step::edge::registry().ok(),
            ),
            &crate::unpublished::measure,
        )
    }

    fn publish_backlog_through(
        &self,
        refresh: &(dyn Fn(&Path, &MapRow) + Sync),
        measure: &dyn Fn(&Path, &str, u64) -> Result<crate::unpublished::Measurement, String>,
    ) -> Result<String, String> {
        let rows = match fs::read_to_string(&self.repo_map) {
            Ok(t) => map_rows(&t),
            Err(e) => {
                return serde_json::to_string(&publish_backlog::Snapshot {
                    repos: vec![(
                        publish_backlog::REPO_MAP_KEY.into(),
                        Read::Blind(format!("the repo map is unreadable: {e}")),
                    )],
                })
                .map_err(|e| e.to_string())
            }
        };
        let git = self.git_bin.as_deref().unwrap_or(Path::new("git"));
        publish_backlog_snapshot_from(&rows, &|r| refresh(git, r), &|name| {
            self.unpublished(measure, git, name)
        })
    }

    /// Measures the repo here and records the measurement for lc-serve; a record that cannot be
    /// written is logged and the snapshot still carries what was read. `Ok(None)` is a repo declared to publish nowhere.
    fn unpublished(
        &self,
        measure: &dyn Fn(&Path, &str, u64) -> Result<crate::unpublished::Measurement, String>,
        git: &Path,
        name: &str,
    ) -> Result<Option<Read>, String> {
        let now = spira_config::vtime::now_epoch() as u64;
        let measurement = measure(git, name, now)?;
        if let Err(e) = lc_call(
            &self.lc_socket,
            &[
                "git-fact",
                "put",
                "unpublished",
                "--json",
                &measurement.record(name),
            ],
        ) {
            eprintln!("publish-backlog: the measurement of {name} was not recorded: {e}");
        }
        Ok(match measurement {
            crate::unpublished::Measurement::Declared => None,
            crate::unpublished::Measurement::Measured(m) => {
                let age = now.saturating_sub(m.read_at);
                Some(Read::Measured {
                    count: m.count,
                    arrival: m.oldest_arrival,
                    forge_tip_age_secs: (age >= spira_store::lc_call::UNPUBLISHED_STALE_AFTER_SECS)
                        .then_some(age),
                })
            }
        })
    }

    pub fn view_snapshot(&self, input: &str) -> Result<String, String> {
        let (live, error) = match hunk::live_ids(&self.hunk_dir) {
            Ok(live) => (Some(live), None),
            Err(e) => (None, Some(e)),
        };
        let lines =
            |name: &str| fs::read_to_string(self.cockpit_state.join(name)).unwrap_or_default();
        let ids = lines("dismissed")
            .lines()
            .filter(|l| !l.is_empty())
            .map(str::to_string)
            .collect();
        let absent = lines("dismissed.absent")
            .lines()
            .filter_map(|l| l.split_once(' '))
            .filter_map(|(id, since)| Some((id.to_string(), since.parse().ok()?)))
            .fold(BTreeMap::new(), |mut m, (id, since)| {
                m.entry(id).or_insert(since);
                m
            });
        serde_json::to_string(&view::Snapshot {
            seed: input == view::SEED,
            live,
            error,
            dismissed: view::Dismissed { ids, absent },
        })
        .map_err(|e| e.to_string())
    }

    fn tmux(&self, args: &[&str]) -> Result<String, String> {
        tmux(&self.tmux, args, TMUX_DEADLINE)
    }

    /// Shows the cockpit window linked to `<to>:0`: the cockpit-local index whose window id is that window's.
    pub fn view_flip(&self, to: &str) -> Result<String, String> {
        if !matches!(to, view::HUNK | view::BRAIN) {
            return Err(format!("no such view {to:?}"));
        }
        let cockpit = format!("={}", self.cockpit_session);
        let id = self
            .tmux(&[
                "display-message",
                "-p",
                "-t",
                &format!("={to}:0"),
                "#{window_id}",
            ])?
            .trim()
            .to_string();
        let windows = self.tmux(&[
            "list-windows",
            "-t",
            &cockpit,
            "-F",
            "#{window_index} #{window_id}",
        ])?;
        let idx = windows
            .lines()
            .filter_map(|l| l.split_once(' '))
            .find(|(_, w)| !id.is_empty() && *w == id)
            .map(|(i, _)| i.to_string())
            .ok_or_else(|| format!("no cockpit window shows {to}"))?;
        self.tmux(&["select-window", "-t", &format!("{cockpit}:{idx}")])?;
        Ok(format!("showing {to}"))
    }

    pub fn view_forget(&self, input: &str) -> Result<String, String> {
        let forget: view::Forget = serde_json::from_str(input).map_err(|e| e.to_string())?;
        fs::create_dir_all(&self.cockpit_state).map_err(|e| e.to_string())?;
        let path = |name: &str| self.cockpit_state.join(name);
        let marks: String = forget
            .dismissed
            .absent
            .iter()
            .map(|(id, since)| format!("{id} {since}\n"))
            .collect();
        if marks.is_empty() {
            let _ = fs::remove_file(path("dismissed.absent"));
        } else {
            fs::write(path("dismissed.absent"), marks).map_err(|e| e.to_string())?;
        }
        if forget.rewrite {
            let ids: String = forget
                .dismissed
                .ids
                .iter()
                .map(|id| format!("{id}\n"))
                .collect();
            fs::write(path("dismissed.tmp"), ids)
                .and_then(|()| fs::rename(path("dismissed.tmp"), path("dismissed")))
                .map_err(|e| e.to_string())?;
        }
        Ok("forgot".into())
    }

    /// The rows waiting to land: SUBMITTED, CERTIFIED and IN_DELIVERY.
    pub fn waiting_rows(&self) -> Result<Value, String> {
        Ok(Value::Array(
            self.live_rows()?
                .into_iter()
                .filter(|r| r["state"] != "WORKING")
                .collect(),
        ))
    }

    /// The rows in a live state (`dependency::LIVE`): one read for the waiting beads and the blockers' states.
    fn live_rows(&self) -> Result<Vec<Value>, String> {
        self.listed_rows(&[
            "list",
            "--state",
            &crate::watchers::dependency::LIVE.join(","),
        ])
    }

    fn listed_rows(&self, argv: &[&str]) -> Result<Vec<Value>, String> {
        let rows: Value =
            serde_json::from_str(&self.lc_listed(argv)?).map_err(|e| e.to_string())?;
        Ok(rows.as_array().cloned().unwrap_or_default())
    }

    /// The day's landings and rounds for `watch.throughput`: per repo, the beads landed on its
    /// landing ref by hour and the beads waiting to land, and every repo's rounds from the batch rows.
    pub fn throughput_snapshot(&self, input: &str) -> Result<String, String> {
        let bounded = World {
            observe_bound: Some((
                self.time.now(),
                crate::tasks::e::watch_throughput::STORE_BOUND,
            )),
            ..self.clone()
        };
        bounded.throughput_observed(input)
    }

    fn throughput_observed(&self, input: &str) -> Result<String, String> {
        let p: ThroughputParams =
            serde_json::from_str(input).map_err(|e| format!("throughput params unparsed: {e}"))?;
        let day = 24 * 3600;
        let halt = held_on(
            "throughput halt",
            &self.run_dir,
            |i| i.file(&self.run_dir.join("world.halted")),
            || Ok(read_halt(&self.run_dir)),
        )
        .unwrap_or_default();
        let releases = held_on(
            "throughput releases",
            &self.run_dir,
            |i| i.tree(&self.run_dir.join("release/machine"), 1),
            || Ok(release::machine::all(&self.run_dir.join("release")).ok()),
        )
        .ok()
        .flatten();
        let activated_at = releases
            .as_deref()
            .and_then(crate::watchers::last_activation_in);
        let activation = releases
            .as_deref()
            .and_then(crate::watchers::current_activation_in);
        let maintenance = held_on(
            "throughput maintenance",
            &self.run_dir,
            |i| i.file(&spira_world::freeze::maintenance_path(&self.run_dir)),
            || Ok(spira_world::freeze::read_maintenance(&self.run_dir)),
        )
        .unwrap_or_default();
        let blind = |why: String| ThroughputSnapshot {
            readable: false,
            halt: halt.clone(),
            activated_at,
            maintenance: maintenance.clone(),
            why,
            ..Default::default()
        };
        // Only a store read can fail because an activation is restarting the store.
        let store_down = |why: String| ThroughputSnapshot {
            store_down: true,
            activation: activation.clone(),
            ..blind(why)
        };
        let prefix = match held_on(
            "throughput id prefix",
            &self.run_dir,
            |i| i.config(),
            || spira_config::process::cfg("SPIRA_ID_PREFIX"),
        ) {
            Ok(p) => p,
            Err(e) => return to_json(&blind(format!("SPIRA_ID_PREFIX: {e}"))),
        };
        let mut landings = match self.landed_on_refs(p.now, &prefix) {
            Ok(l) => l,
            Err(e) => return to_json(&blind(format!("landings: {e}"))),
        };
        let live = match self.live_rows() {
            Ok(w) => w,
            Err(e) => return to_json(&store_down(format!("waiting rows: {e}"))),
        };
        let mut states = prerequisite_states(&live);
        let blocked = crate::watchers::dependency::store_blocks(&live);
        // No batcher cuts a held bead; it stays in `states` as a held prerequisite.
        let mut waiting: Vec<Value> = live
            .into_iter()
            .filter(|r| {
                r["state"] != "WORKING"
                    && strings(&r["holds"]).is_empty()
                    && !awaits_rework(r)
                    && !parked_provisional(r)
            })
            .collect();
        let idle: BTreeSet<&str> = waiting
            .iter()
            .filter_map(|r| blocked.get(r["bead_id"].as_str()?))
            .filter(|dep| !states.contains_key(*dep))
            .map(String::as_str)
            .collect();
        if !idle.is_empty() {
            match self.listed_rows(&[
                "list",
                "--ids",
                &idle.into_iter().collect::<Vec<_>>().join(","),
            ]) {
                // BDQ_READ_CONSIDERED="LcClient is the spira-lc door; no bdq"
                Ok(rows) => states.extend(prerequisite_states(&rows)),
                Err(e) => return to_json(&store_down(format!("prerequisite rows: {e}"))),
            }
        }
        let batches = match self.lc_json(&["list", "--batches", "--window", &day.to_string()]) {
            Ok(b) => b,
            Err(e) => return to_json(&store_down(format!("batches: {e}"))),
        };
        let Some(rows) = batches.as_array() else {
            return to_json(&store_down("batches: not a list".into()));
        };
        stamp_landings(&mut landings, rows);
        if let Err(e) = self.stamp_cuttable_waits(&mut landings, &mut waiting, p.now, p.stall_s) {
            return to_json(&store_down(format!("hold releases: {e}")));
        }
        let batches = batches.as_array().map(Vec::as_slice).unwrap_or_default();
        let repos = round_counts(batches, p.now, p.abandon_window_s);
        let unlanded = unlanded_rounds(batches, p.now);
        let parts = self.round_record_partition();
        let records = Records {
            clear: parts
                .clear
                .iter()
                .map(|f| f.display().to_string())
                .collect(),
            held: parts.held,
        };
        let at_of = |b: &Value| b["last_at"].as_i64().map(|t| t.max(0) as u64);
        let oldest_round = batches.iter().filter_map(at_of).min();
        let in_window = |b: &&Value| {
            matches!(
                b["state"].as_str(),
                Some("ABANDONED" | "LANDED" | "SETTLED")
            ) && at_of(b).is_some_and(|t| p.now.saturating_sub(t) <= p.abandon_window_s)
        };
        let oldest_recent_round = batches.iter().filter(in_window).filter_map(at_of).min();
        to_json(&ThroughputSnapshot {
            readable: true,
            landings,
            repos,
            unlanded,
            records,
            halt,
            activated_at,
            states,
            blocked,
            oldest_round,
            oldest_recent_round,
            ..Default::default()
        })
    }

    /// [`stamp_waiting`], with a wait counted from the bead's last hold release when that is later
    /// than its `since`: lifting a hold restamps nothing on the row. History is read only for a bead
    /// that would otherwise stall its repo, until each such repo's oldest has been dated.
    fn stamp_cuttable_waits(
        &self,
        landings: &mut [RepoLanding],
        waiting: &mut [Value],
        now: u64,
        stall_s: u64,
    ) -> Result<(), String> {
        let mut dated = BTreeSet::new();
        loop {
            stamp_waiting(landings, waiting);
            let stalled = landings
                .iter()
                .filter(|l| waited_s(l, now * 1000).is_some_and(|w| w >= stall_s));
            let Some(bead) = stalled
                .filter_map(|l| l.oldest.as_ref())
                .map(|o| o.bead.clone())
                .find(|b| !dated.contains(b))
            else {
                return Ok(());
            };
            let history = self.lc_named(&["history", &bead, "--machine", "bead"])?; // BDQ_READ_CONSIDERED="the spira-lc lifecycle door, not a bd read"
            let released =
                hold_released_at(&history).map_err(|e| format!("history {bead}: {e}"))?;
            if let Some(row) = waiting.iter_mut().find(|r| r["bead_id"] == bead.as_str()) {
                row["since"] = as_u64(&row["since"]).max(released).into();
            }
            dated.insert(bead);
        }
    }

    /// Every checkout of the repo map, as the registry resolves it. An unreadable map is one
    /// row carrying the error, so a caller's other work goes on and the failure is still reported.
    pub fn repos(&self) -> Vec<crate::tasks::c::sweep_reclaim::Repo> {
        use crate::tasks::c::sweep_reclaim::Repo;
        let map = match fs::read_to_string(&self.repo_map) {
            Ok(m) => m,
            Err(e) => {
                return vec![Repo {
                    name: "repo map".into(),
                    error: format!("{}: {e}", self.repo_map.display()),
                    ..Repo::default()
                }]
            }
        };
        let env = BTreeMap::from([("SPIRA_HOME_REPO".to_string(), self.home_repo.clone())]);
        let reg = spira_config::repos::Registry::new(Some(&map), &env, Path::new(""));
        reg.names()
            .into_iter()
            .map(|name| Repo {
                path: reg.root(&name).unwrap_or_default(),
                name,
                ..Repo::default()
            })
            .collect()
    }

    /// A git re-read is spent only while less than half the observe bound is gone, so the store
    /// reads after it keep the time they need to answer inside the deadline.
    fn has_time_to_reread(&self) -> bool {
        self.observe_bound
            .is_none_or(|(began, total)| self.time.since(began) < total / 2)
    }

    /// The beads landed over the 24 h ending `now`, per registered repo, read from its landing ref
    /// as `spira_landref` resolves it (the map row's `base`, else the remote's default; never the
    /// lane name): by hour of the last commit naming each bead, the oldest hour first, and the
    /// time of the last such commit. A repo whose ref cannot be resolved or read is an error.
    pub fn landed_on_refs(&self, now: u64, prefix: &str) -> Result<Vec<RepoLanding>, String> {
        let day = 24 * 3600;
        let map_key = held_key(|i| i.file(&self.repo_map));
        let map = held_on(
            "throughput map",
            &self.repo_map,
            |i| i.file(&self.repo_map),
            || {
                fs::read_to_string(&self.repo_map)
                    .map_err(|e| format!("{}: {e}", self.repo_map.display()))
            },
        )?;
        let env = BTreeMap::from([("SPIRA_HOME_REPO".to_string(), self.home_repo.clone())]);
        let mut reg = spira_config::repos::Registry::new(Some(&map), &env, Path::new(""));
        if let Some(git) = &self.git_bin {
            reg = reg.with_git(git.clone());
        }
        let from = now.saturating_sub(day);
        let since = format!("--since=@{from}");
        let mut out = vec![];
        for row in map_rows(&map) {
            let root = Path::new(&row.path);
            let resolve = || -> Result<(String, Option<String>), String> {
                let land = spira_config::repos::landref_explained(&reg, &row.name)
                    .or_else(|e| {
                        if self.has_time_to_reread() {
                            spira_config::repos::landref_explained(&reg, &row.name)
                        } else {
                            Err(e)
                        }
                    })
                    .map_err(|why| format!("{}: no landing ref resolves: {why}", row.name))?;
                let tip = spira_config::git_refs::sha_of(root, &land);
                Ok((land, tip))
            };
            let (land, tip) = match spira_config::git_refs::refs_digest(root) {
                Some(refs) => spira_config::git_refs::held(
                    root,
                    "throughput landref",
                    &format!("{refs}:{map_key}"),
                    resolve,
                )?,
                None => resolve()?,
            };
            let git = self.git_bin.as_deref().unwrap_or(Path::new("git"));
            let log_args = ["log", land.as_str(), &since, "--format=%ct %H %s"];
            let read = || -> Result<Vec<(u64, String, String)>, String> {
                let log = git_ok_with(git, Path::new(&row.path), &log_args)
                    .or_else(|e| {
                        if self.has_time_to_reread() {
                            git_ok_with(git, Path::new(&row.path), &log_args)
                        } else {
                            Err(e)
                        }
                    })
                    .map_err(|e| format!("{}: git log {land} in {}: {e}", row.name, row.path))?;
                Ok(String::from_utf8_lossy(&log)
                    .lines()
                    .filter_map(|l| {
                        let (at, rest) = l.split_once(' ')?;
                        let (commit, subject) = rest.split_once(' ')?;
                        Some((
                            at.parse::<u64>().ok()?,
                            commit.to_string(),
                            subject.to_string(),
                        ))
                    })
                    .collect())
            };
            let rows = match tip {
                Some(tip) => spira_config::git_refs::held(
                    Path::new(&row.path),
                    &format!("landed {land}"),
                    &tip,
                    read,
                )?,
                None => read()?,
            };
            let mut landed: BTreeMap<String, u64> = BTreeMap::new();
            let mut last: Option<LastLanding> = None;
            for (at, commit, subject) in rows.iter().filter(|(at, _, _)| *at >= from) {
                let at = *at;
                for id in bead_ids(subject, prefix) {
                    if last.as_ref().is_none_or(|l| at > l.at) {
                        last = Some(LastLanding {
                            commit: commit.clone(),
                            bead: id.clone(),
                            landref: land.clone(),
                            at,
                        });
                    }
                    let t = landed.entry(id).or_insert(at);
                    *t = (*t).max(at);
                }
            }
            let mut hourly = vec![0u64; 24];
            for at in landed.values() {
                if let Some(age) = now.checked_sub(*at).filter(|a| *a < day) {
                    hourly[(23 - age / 3600) as usize] += 1;
                }
            }
            out.push(RepoLanding {
                repo: row.name,
                hourly,
                last_landing: landed.values().copied().max().unwrap_or(0),
                waiting: 0,
                oldest: None,
                undated: None,
                beads: vec![],
                last,
            });
        }
        Ok(out)
    }

    /// The waits at every lifecycle state for `watch.transitions`: `spira-lc dwell` over the
    /// control store, and the newest activation among the release machine records. Anything
    /// unreadable, or no release ever recorded, answers BLIND rather than an empty table.
    pub fn transitions_snapshot(&self, input: &str) -> Result<String, String> {
        let bounded = World {
            observe_bound: Some((
                self.time.now(),
                crate::tasks::e::watch_transitions::STORE_BOUND,
            )),
            ..self.clone()
        };
        bounded.transitions_observed(input)
    }

    fn transitions_observed(&self, input: &str) -> Result<String, String> {
        self.transitions_phased(input, Arc::new(|_| {}))
    }

    /// Every phase of the observe runs on a worker the caller waits for only what is left of the
    /// bound, so a phase that hangs is a BLIND snapshot naming it. `enter` is called as each phase begins.
    fn transitions_phased(
        &self,
        input: &str,
        enter: Arc<dyn Fn(&str) + Send + Sync>,
    ) -> Result<String, String> {
        let progress = Arc::new(Mutex::new(Phases::new(&self.time)));
        let Some((began, total)) = self.observe_bound else {
            return self.transitions_phases(input, &progress, &*enter);
        };
        let asked_at_ms = serde_json::from_str::<serde_json::Value>(input)
            .ok()
            .and_then(|v| v["asked_at_ms"].as_u64())
            .unwrap_or(0);
        let (world, text, track) = (self.clone(), input.to_string(), Arc::clone(&progress));
        let left = total.saturating_sub(self.time.since(began)) + PHASE_GRACE;
        let engine_deadline = (asked_at_ms > 0).then(|| {
            std::time::Duration::from_millis(
                (asked_at_ms + crate::tasks::e::watch_transitions::DEADLINE_MS)
                    .saturating_sub(ENGINE_MARGIN_MS)
                    .saturating_sub(wall_ms()),
            )
        });
        let pushed_early = std::sync::atomic::AtomicBool::new(false);
        let answered = run_within_noting(
            &self.time,
            left,
            engine_deadline,
            move || world.transitions_phases(&text, &track, &*enter),
            || {
                let seen = progress.lock().unwrap_or_else(|e| e.into_inner()).clone();
                self.push_phase_durations(&seen, self.time.since(began), true);
                pushed_early.store(true, std::sync::atomic::Ordering::SeqCst);
            },
        );
        let phases = progress.lock().unwrap_or_else(|e| e.into_inner()).clone();
        if answered.is_some() || !pushed_early.load(std::sync::atomic::Ordering::SeqCst) {
            self.push_phase_durations(&phases, self.time.since(began), answered.is_none());
        }
        answered.unwrap_or_else(|| {
            use crate::tasks::e::watch_transitions as wt;
            let parts = phases.dwell_parts();
            let (part, store) = wt::open_part(phases.current, &phases.detail, parts.as_ref());
            let open = phases.elapsed().as_secs_f64();
            let seen = match &parts {
                Some(p) => format!("open {open:.2} s; {}", p.describe()),
                None => format!("open {open:.2} s"),
            };
            let waited = phases.before_start.map_or(String::new(), |b| format!(", the request waited {b:.2} s before the worker started"));
            let why = if store {
                format!("store unavailable: the {} phase of the observe ({part}) had not answered in its bound of {} s ({seen}{waited})", phases.current, total.as_secs())
            } else {
                format!("{part} had not answered in its bound of {} s (the {} phase; {seen}{waited})", total.as_secs(), phases.current)
            };
            let seen = self.run_volume.last().unwrap_or_default();
            let blind = crate::tasks::e::watch_transitions::Snapshot { not_store: !store, activated_at: seen.last_activation(), activation: seen.current_activation(), maintenance: seen.maintenance.clone(), halt: seen.halt.clone(), ..crate::tasks::e::watch_transitions::blind(&why) };
            serde_json::to_string(&blind).map_err(|e| e.to_string())
        })
    }

    fn push_phase_durations(&self, phases: &Phases, bounded: std::time::Duration, timed_out: bool) {
        let mut points: Vec<spira_otel::metrics::Point> = phases
            .done
            .iter()
            .map(|(name, secs)| spira_otel::metrics::Point::Gauge { name, value: *secs })
            .collect();
        if let Some(before) = phases.before_start {
            points.push(spira_otel::metrics::Point::Gauge {
                name: "spira_observe_phase_seconds_before_start",
                value: before,
            });
            let asked_for = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_millis() as u64)
                .saturating_sub(phases.asked_at_ms) as f64
                / 1000.0;
            points.push(spira_otel::metrics::Point::Gauge {
                name: "spira_observe_phase_seconds_outside_bound",
                value: (asked_for - bounded.as_secs_f64()).max(0.0),
            });
        }
        points.push(spira_otel::metrics::Point::Gauge {
            name: "spira_observe_phase_seconds_open",
            value: phases.elapsed().as_secs_f64(),
        });
        if let Some(parts) = phases.dwell_parts().filter(|_| timed_out) {
            points.push(spira_otel::metrics::Point::Gauge {
                name: "spira_observe_phase_seconds_dwell_run_volume",
                value: parts.run_volume,
            });
            points.push(spira_otel::metrics::Point::Gauge {
                name: "spira_observe_phase_seconds_dwell_answer",
                value: parts.answer,
            });
            points.push(spira_otel::metrics::Point::Gauge {
                name: "spira_observe_phase_seconds_dwell_other",
                value: parts.other,
            });
        }
        let sink = spira_otel::metrics::MetricsSink::for_component(
            self.metrics_endpoint.as_deref(),
            "spira-runtime",
        );
        let open = phases.current;
        std::thread::spawn(move || {
            sink.push(
                &points,
                &[
                    ("component", "spira-runtime"),
                    ("operation", "watch.transitions"),
                    ("open_phase", open),
                ],
            )
        });
    }

    fn transitions_phases(
        &self,
        input: &str,
        progress: &Mutex<Phases>,
        enter: &dyn Fn(&str),
    ) -> Result<String, String> {
        use crate::tasks::e::watch_transitions as wt;
        #[derive(serde::Deserialize)]
        struct P {
            window_s: u64,
            certify_par: u64,
            releases: PathBuf,
            release_repo: String,
            #[serde(default)]
            asked_at_ms: u64,
        }
        let p: P =
            serde_json::from_str(input).map_err(|e| format!("transitions params unparsed: {e}"))?;
        let began_ms = wall_ms();
        if p.asked_at_ms > 0 {
            let mut seen = progress.lock().unwrap_or_else(|e| e.into_inner());
            seen.before_start = Some(began_ms.saturating_sub(p.asked_at_ms) as f64 / 1000.0);
            seen.asked_at_ms = p.asked_at_ms;
        }
        let marker = self.run_dir.join(wt::PHASE_MARKER);
        let (marks, written) = std::sync::mpsc::channel::<String>();
        std::thread::spawn(move || {
            for text in written {
                let scratch = marker.with_extension("tmp");
                if fs::write(&scratch, text).is_ok() {
                    let _ = fs::rename(&scratch, &marker);
                }
            }
        });
        let mark = |name: &str, repo: &str, at: &str| {
            let _ = marks.send(format!("{began_ms} {name} {repo} {at}"));
        };
        let dwell_since = std::cell::Cell::new(0u64);
        let phase = |name: &'static str| {
            progress
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .enter(name);
            let since = wall_ms();
            dwell_since.set(since);
            mark(name, "", &format!("since={since}"));
            enter(name);
        };
        let ancestor = wt::repo_ancestor(&self.repo_map, &p.release_repo);
        phase("scheduler");
        let scheduler = spira_config::ticked::status_at(&self.control_socket).ok();
        phase("dwell");
        let facts = self.run_volume.facts(&self.run_dir, &p.releases);
        let mut snap = wt::observe(
            &facts,
            &p.release_repo,
            &|argv| {
                let called = wall_ms();
                let since = dwell_since.get();
                progress.lock().unwrap_or_else(|e| e.into_inner()).call_from =
                    Some(self.time.now());
                mark("dwell", "", &format!("since={since} call_from={called}"));
                enter("dwell_call");
                let answer = self.lc_json(argv);
                progress.lock().unwrap_or_else(|e| e.into_inner()).call_to = Some(self.time.now());
                mark(
                    "dwell",
                    "",
                    &format!("since={since} call_from={called} call_to={}", wall_ms()),
                );
                answer
            },
            &ancestor,
            p.window_s,
            scheduler.as_deref(),
        );
        phase("blocked");
        if snap.readable {
            match self.listed_rows(&["list", "--state", "SUBMITTED,CERTIFIED"]) {
                // BDQ_READ_CONSIDERED="LcClient is the spira-lc door; no bdq"
                Ok(rows) => snap.blocked = crate::watchers::dependency::store_blocks(&rows),
                Err(why) => {
                    snap = wt::Snapshot {
                        activated_at: snap.activated_at,
                        activation: facts.current_activation(),
                        maintenance: facts.maintenance.clone(),
                        ..wt::blind(&format!("spira-lc list: {why}"))
                    }
                }
            }
        }
        phase("open_rounds");
        snap.open_rounds = self.open_rounds();
        snap.halt = facts.halt.clone();
        phase("mark_landed");
        wt::mark_landed(&mut snap, &|repo, tip| {
            let (named, root) = match wt::repo_root(&self.repo_map, repo) {
                Ok(root) => (repo, root),
                Err(_) => (
                    p.release_repo.as_str(),
                    wt::repo_root(&self.repo_map, &p.release_repo)?,
                ),
            };
            progress.lock().unwrap_or_else(|e| e.into_inner()).detail = named.to_string();
            mark("mark_landed", named, "");
            wt::ancestor_in(
                &root,
                tip,
                &crate::tasks::e::watch_transitions::landing_ref(&root),
            )
        });
        phase("mark_gated");
        let pool = spira_config::admission::gate_occupancy(&self.run_dir, p.certify_par);
        wt::mark_gated(
            &mut snap,
            &wt::gates_of(
                &landing_pass::gateq::GateQueue::new(&self.run_dir).pending(),
                &pool.holders,
                crate::tasks::a::gate_worker::host_round_open_in(self.host_slot_dir.as_deref()),
            ),
            &landing_pass::records::gate_backoffs(&self.run_dir),
        );
        snap.gate_slots_free = p.certify_par.saturating_sub(pool.used());
        if let Ok(map) = fs::read_to_string(&self.repo_map) {
            let env = BTreeMap::from([("SPIRA_HOME_REPO".to_string(), self.home_repo.clone())]);
            let reg = spira_config::repos::Registry::new(Some(&map), &env, Path::new(""));
            wt::mark_prs(&mut snap, &|repo| reg.land(repo) == "pr");
        }
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        snap.landing_quiet_s = wt::task_quiet_s(scheduler.as_deref(), "landing", now);
        progress
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .enter("done");
        mark("done", "", "");
        serde_json::to_string(&snap).map_err(|e| e.to_string())
    }

    pub fn round_record_partition(&self) -> install::round_records::Partition {
        if !self.batches_on_store {
            return install::round_records::Partition {
                clear: vec![],
                held: vec![],
            };
        }
        let files = held_on(
            "throughput round files",
            &self.queue_dir,
            |i| i.tree(&self.queue_dir, 2),
            || Ok(install::round_records::round_files(&self.queue_dir)),
        )
        .unwrap_or_default();
        let (named, bare): (Vec<_>, Vec<_>) = files
            .into_iter()
            .partition(|f| !f.batch.is_empty() || !f.pr.is_empty());
        let mut parts = install::round_records::partition(&named, |batch| {
            match self.lc_json(&["show-batch", batch]) {
                Ok(v) => Ok(v["state"].as_str().map(str::to_string)),
                Err(e) if e.trim() == "{}" => Ok(None),
                Err(e) => Err(e),
            }
        });
        for f in &bare {
            if f.is_forge_state() {
                if let Some(why) = self.forge_state_refusal(&f.path) {
                    parts.held.push(why);
                }
            } else {
                parts.held.push(format!(
                    "{} names no round, so it cannot be told from a live record",
                    f.path.display()
                ));
            }
        }
        parts
    }

    /// Why a bare `forge-state` file is refused: `None` while the store holds an open batch for its repo, the file's live record.
    fn forge_state_refusal(&self, path: &Path) -> Option<String> {
        let repo = path
            .parent()
            .and_then(Path::file_name)
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let lc = queue::real::RealLc {
            bin: None,
            client: Some(spira_store::lc_call::LcClient::socket(&self.lc_socket)),
        };
        match queue::batches::open_batches(&lc, &repo) {
            Ok(open) if !open.is_empty() => None,
            Ok(_) => Some(format!(
                "{} names no round and the store holds no open batch for {repo}",
                path.display()
            )),
            Err(e) => Some(format!(
                "{} names no round and the store cannot tell whether {repo} has an open batch: {e}",
                path.display()
            )),
        }
    }

    /// Removes the round record files in `input` (a JSON list of paths) that the store still says
    /// nothing live names, re-asked now: a file whose round opened since the observation stays.
    pub fn clear_round_records(&self, input: &str) -> Result<String, String> {
        let asked: Vec<PathBuf> = serde_json::from_str::<Vec<String>>(input)
            .map_err(|e| format!("round record paths unparsed: {e}"))?
            .into_iter()
            .map(PathBuf::from)
            .collect();
        let parts = self.round_record_partition();
        let mut cleared = 0;
        for path in parts.clear.iter().filter(|p| asked.contains(p)) {
            fs::remove_file(path).map_err(|e| format!("{}: {e}", path.display()))?;
            cleared += 1;
        }
        Ok(format!(
            "cleared {cleared} of {}; {} refused",
            asked.len(),
            parts.held.len()
        ))
    }
}

#[derive(serde::Deserialize)]
struct ThroughputParams {
    now: u64,
    abandon_window_s: u64,
    /// Absent reads as 0, which dates every repo's oldest from history.
    #[serde(default)]
    stall_s: u64,
}

/// The phase an observe is in and how long each finished one took, seconds, as gauge names.
#[derive(Clone)]
struct Phases {
    current: &'static str,
    since: std::time::Instant,
    done: Vec<(&'static str, f64)>,
    detail: String,
    before_start: Option<f64>,
    asked_at_ms: u64,
    call_from: Option<std::time::Instant>,
    call_to: Option<std::time::Instant>,
    time: ObserveTime,
}

impl Phases {
    fn new(time: &ObserveTime) -> Self {
        Phases {
            current: "start",
            since: time.now(),
            done: vec![],
            detail: String::new(),
            before_start: None,
            asked_at_ms: 0,
            call_from: None,
            call_to: None,
            time: time.clone(),
        }
    }

    fn elapsed(&self) -> std::time::Duration {
        self.time.since(self.since)
    }

    fn enter(&mut self, next: &'static str) {
        let name = match self.current {
            "scheduler" => "spira_observe_phase_seconds_scheduler",
            "dwell" => "spira_observe_phase_seconds_dwell",
            "blocked" => "spira_observe_phase_seconds_blocked",
            "open_rounds" => "spira_observe_phase_seconds_open_rounds",
            "mark_landed" => "spira_observe_phase_seconds_mark_landed",
            "mark_gated" => "spira_observe_phase_seconds_mark_gated",
            _ => "",
        };
        if !name.is_empty() {
            self.done.push((name, self.elapsed().as_secs_f64()));
        }
        self.current = next;
        self.since = self.time.now();
        self.call_from = None;
        self.call_to = None;
    }

    fn dwell_parts(&self) -> Option<crate::tasks::e::watch_transitions::DwellParts> {
        let into = |at: Option<std::time::Instant>| {
            at.map(|t| t.saturating_duration_since(self.since).as_secs_f64())
        };
        (self.current == "dwell").then(|| {
            crate::tasks::e::watch_transitions::DwellParts::of(
                self.elapsed().as_secs_f64(),
                into(self.call_from),
                into(self.call_to),
            )
        })
    }
}

fn wall_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

/// How long before the engine's own deadline a still-running observe pushes what it has, so the reading is not later than the page.
const ENGINE_MARGIN_MS: u64 = 1_000;

/// How long the observe's worker is awaited past the bound, so a store read that gives up on the bound names itself before the worker is abandoned.
const PHASE_GRACE: std::time::Duration = std::time::Duration::from_millis(250);

/// `f` on a worker, abandoned when it has not answered within `left`: `None`.
fn run_within<T: Send + 'static>(
    left: std::time::Duration,
    f: impl FnOnce() -> T + Send + 'static,
) -> Option<T> {
    run_within_noting(&ObserveTime::default(), left, None, f, || {})
}

/// `run_within`, calling `note` once if `f` has not answered after `early` (when that is inside `left`).
fn run_within_noting<T: Send + 'static>(
    time: &ObserveTime,
    left: std::time::Duration,
    early: Option<std::time::Duration>,
    f: impl FnOnce() -> T + Send + 'static,
    note: impl FnOnce(),
) -> Option<T> {
    let (tx, rx) = std::sync::mpsc::channel();
    let task = spira_store::lc_call::current_task();
    let tally = spira_config::bounded::tally();
    std::thread::spawn(move || {
        let _ = tx.send(spira_config::bounded::in_tally(tally, || {
            spira_store::lc_call::as_task_of(task.as_deref(), f)
        }));
    });
    match early.filter(|e| *e < left) {
        Some(early) => match time.wait(&rx, early) {
            Some(answer) => Some(answer),
            None => {
                note();
                time.wait(&rx, left - early)
            }
        },
        None => time.wait(&rx, left),
    }
}

/// One call to the control store through the shared client, which sends it again through a restart.
pub(crate) fn lc_call(
    socket: &Path,
    argv: &[&str],
) -> Result<String, spira_store::lc_call::LcError> {
    spira_store::lc_call::LcClient::socket(socket).answer(argv)
}

/// One store call held to what is left of its observe's bound; an absent store, a silent one, or no time left,
/// answers `store unavailable`, which an observe's snapshot carries as its `why`.
fn lc_bounded(
    client: &spira_store::lc_call::LcClient,
    total: std::time::Duration,
    spent: std::time::Duration,
    argv: &[&str],
) -> Result<String, String> {
    use spira_store::lc_call::LcError;
    let left = total.saturating_sub(spent);
    if left.is_zero() {
        return Err(format!(
            "store unavailable: tried for {} s, the observe's bound, before spira-lc {}",
            total.as_secs(),
            argv.join(" ")
        ));
    }
    client.at_most(left).answer(argv).map_err(|e| match e {
        LcError::NotRunning(m) | LcError::Fault(m) => format!("store unavailable: {m}"),
        LcError::ReadEnded(m) => format!("read ended at the store's read limit: {m}"),
        e => e.to_string(),
    })
}

use crate::tasks::e::watch_throughput::{
    waited_s, LastLanding, Records, RepoLanding, RepoRounds, Snapshot as ThroughputSnapshot,
    Unlanded, Waiting,
};

fn to_json(s: &ThroughputSnapshot) -> Result<String, String> {
    serde_json::to_string(s).map_err(|e| e.to_string())
}

fn prerequisite_states(rows: &[Value]) -> BTreeMap<String, String> {
    rows.iter()
        .filter_map(|r| {
            Some((
                r["bead_id"].as_str()?.to_string(),
                crate::watchers::dependency::prerequisite_state(
                    r["state"].as_str()?,
                    !strings(&r["holds"]).is_empty(),
                ),
            ))
        })
        .collect()
}

/// The distinct bead ids (`<prefix>-<word>`) named in commit subjects.
pub fn bead_ids(subjects: &str, prefix: &str) -> BTreeSet<String> {
    let lead = format!("{prefix}-");
    subjects
        .split(|c: char| !(c.is_ascii_alphanumeric() || c == '-' || c == '.'))
        .filter(|w| {
            w.starts_with(&lead)
                && w.len() > lead.len()
                && w[lead.len()..]
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '.')
        })
        .map(|w| w.trim_end_matches('.').to_string())
        .collect()
}

fn round_unended(state: &str) -> bool {
    !matches!(state, "LANDED" | "SETTLED" | "ABANDONED" | "DISCARDED")
}

/// Per repo, batches short of a terminal state in any phase; a row naming no repo is skipped.
pub fn open_rounds_by_repo(batches: &[Value]) -> BTreeMap<String, u64> {
    let mut by = BTreeMap::new();
    for b in batches {
        let (Some(repo), Some(state)) = (b["repo"].as_str(), b["state"].as_str()) else {
            continue;
        };
        if round_unended(state) {
            *by.entry(repo.to_string()).or_default() += 1;
        }
    }
    by
}

/// Per repo: rounds cut over the batch rows' day, how each ended, and how many ended inside
/// `recent_s` (by the batch's last applied event, not by when it was cut).
pub fn round_counts(batches: &[Value], now: u64, recent_s: u64) -> Vec<RepoRounds> {
    let mut by: BTreeMap<String, RepoRounds> = BTreeMap::new();
    for b in batches {
        let Some(repo) = b["repo"].as_str() else {
            continue;
        };
        let r = by.entry(repo.to_string()).or_insert_with(|| RepoRounds {
            repo: repo.to_string(),
            ..Default::default()
        });
        let recent = b["last_at"]
            .as_i64()
            .is_some_and(|t| now.saturating_sub(t.max(0) as u64) <= recent_s);
        r.cut += 1;
        r.green_runs += b["passes"].as_array().map_or(0, |p| {
            p.iter().filter(|p| p["verdict"] == "green").count() as u64
        });
        match b["state"].as_str() {
            Some("ABANDONED") => {
                r.abandoned += 1;
                r.abandoned_recent += u64::from(recent);
            }
            Some("LANDED" | "SETTLED") => {
                r.landed += 1;
                r.landed_recent += u64::from(recent);
            }
            _ => {}
        }
    }
    by.into_values().collect()
}

/// A round's merge commits carry its cut time, so the lifecycle's LANDED time is when the ref
/// moved. A repo with no LANDED round in the window keeps the ref's commit time.
pub fn stamp_landings(landings: &mut [RepoLanding], batches: &[Value]) {
    for l in landings {
        let landed = batches
            .iter()
            .filter(|b| b["repo"].as_str() == Some(l.repo.as_str()) && b["state"] == "LANDED")
            .filter_map(|b| b["last_at"].as_i64())
            .map(|t| t.max(0) as u64)
            .max();
        if let Some(t) = landed {
            l.last_landing = t;
        }
    }
}

/// Each repo's waiting count, its oldest dated waiting bead, and the first with a null `since`.
pub fn stamp_waiting(landings: &mut [RepoLanding], rows: &[Value]) {
    for l in landings {
        let mine: Vec<Waiting> = rows
            .iter()
            .filter(|r| r["repo"].as_str() == Some(l.repo.as_str()))
            .map(|r| Waiting {
                bead: r["bead_id"].as_str().unwrap_or_default().to_string(),
                since: as_u64(&r["since"]),
            })
            .collect();
        l.waiting = mine.len() as u64;
        l.beads = mine.iter().map(|w| w.bead.clone()).collect();
        l.undated = mine
            .iter()
            .find(|w| w.since.is_none())
            .map(|w| w.bead.clone());
        l.oldest = mine
            .into_iter()
            .filter(|w| w.since.is_some())
            .min_by_key(|w| w.since);
    }
}

/// Rounds that passed CI and sit in a state short of landed, with the seconds since their last event.
pub fn unlanded_rounds(batches: &[Value], now: u64) -> Vec<Unlanded> {
    batches
        .iter()
        .filter_map(|b| {
            let state = b["state"].as_str().filter(|s| *s == "GREEN")?;
            let last = b["last_at"].as_i64()?.max(0) as u64;
            Some(Unlanded {
                repo: b["repo"].as_str()?.to_string(),
                batch: b["batch_id"].as_str()?.to_string(),
                state: state.to_string(),
                age_s: now.saturating_sub(last),
            })
        })
        .collect()
}

/// When a bead's `history` last shows a hold lifted: the newest applied event that removes one
/// without changing the bead's state.
fn hold_released_at(history: &str) -> Result<Option<u64>, String> {
    let rows: Vec<Value> = serde_json::from_str(history).map_err(|e| e.to_string())?;
    let lifts = |r: &&Value| {
        r["applied"] == true
            && matches!(
                r["event"].as_str(),
                Some("Unhold" | "Reply" | "AskWithdrawn")
            )
    };
    Ok(rows
        .iter()
        .filter(lifts)
        .filter_map(|r| as_u64(&r["at"]))
        .max())
}

/// A row sent back to its builder (REWORK) or whose delivery has exited awaits rework, not landing.
fn awaits_rework(r: &Value) -> bool {
    r["state"] == "REWORK" || r["delivery"] == "EXITED"
}

/// A provisional round member parked behind an unlanded or unapproved prerequisite: deliberate, not a stall.
fn parked_provisional(r: &Value) -> bool {
    r["reason"] == lifecycle::bead::DELIVERED_CERTIFIES_NOTHING
}

fn as_u64(v: &Value) -> Option<u64> {
    v.as_u64()
        .or_else(|| v.as_str().and_then(|s| s.trim().parse().ok()))
}

/// A JSON number, or a string of digits, as a float; anything else is zero.
fn as_num(v: &Value) -> f64 {
    v.as_f64()
        .or_else(|| v.as_str().and_then(|s| s.trim().parse().ok()))
        .unwrap_or(0.0)
}

fn strings(v: &Value) -> Vec<String> {
    let parsed = v
        .as_str()
        .and_then(|s| serde_json::from_str::<Value>(s).ok());
    parsed
        .as_ref()
        .unwrap_or(v)
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|x| x.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
}

/// The raise of the manual hold a listed row stands under; `None` when its record has none.
fn manual_hold_of(r: &Value) -> Option<&Value> {
    Some(&r["manual_hold"]).filter(|m| m.is_object())
}

/// The detail each row of a lifecycle `list` had its manual hold raised with, by bead id.
pub fn manual_raises(listed: &str) -> BTreeMap<String, String> {
    let rows: Vec<Value> = serde_json::from_str(listed.trim()).unwrap_or_default();
    rows.iter()
        .filter_map(|r| {
            Some((
                r["bead_id"].as_str()?.to_string(),
                manual_hold_of(r)?["detail"].as_str()?.to_string(),
            ))
        })
        .collect()
}

fn sweep_row(r: &Value) -> Option<Row> {
    let since = [&r["since"], &r["updated_at"]]
        .into_iter()
        .map(as_num)
        .find(|n| *n != 0.0);
    Some(Row {
        id: r["bead_id"].as_str()?.to_string(),
        state: r["state"].as_str().unwrap_or("").to_string(),
        holds: strings(&r["holds"]),
        since,
        blocked_by: strings(&r["blocked_by"]),
        reason: r["reason"].as_str().unwrap_or("").to_string(),
        lease_until: as_num(&r["lease_until"]),
        holder: match &r["holder"] {
            Value::Null => None,
            Value::String(s) => Some(s.clone()),
            other => Some(other.to_string()),
        },
        hold_review: None,
        held_at: None,
        claim: r["claim_view"]["verdict"].as_str().map(str::to_string),
        claim_unset: r["claim"].is_null(),
        claim_why: claim_why(&r["claim_view"]),
        express: spira_store::lc_state::express(r.get("express")).unwrap_or(false),
    })
}

fn claim_why(view: &Value) -> Option<String> {
    let missing = strings(&view["missing"]);
    if missing.is_empty() {
        return view["error"].as_str().map(str::to_string);
    }
    Some(
        missing
            .iter()
            .map(|m| format!("no {m}"))
            .collect::<Vec<_>>()
            .join(", "),
    )
}

fn sweep_bead(b: &Value) -> Option<Bead> {
    Some(Bead {
        id: b["id"].as_str()?.to_string(),
        labels: strings(&b["labels"]),
        issue_type: b["issue_type"].as_str().map(str::to_string),
        status: b["status"].as_str().unwrap_or("").to_string(),
        priority: b["priority"].as_i64().unwrap_or(2),
        title: b["title"].as_str().unwrap_or("").to_string(),
    })
}

/// `answer` with `activating` set from the release component's activation record. An answer that
/// is no snapshot, or holds no error, is passed on as it is.
fn beside_activation(answer: String, run_dir: &Path) -> Result<String, String> {
    use crate::watchers::writer_grants::Snapshot;
    let Some(mut snap) = serde_json::from_str::<Snapshot>(&answer)
        .ok()
        .filter(|s| s.error.is_some())
    else {
        return Ok(answer);
    };
    snap.activating = release::waiting::query(&run_dir.join("release"))?.is_some();
    serde_json::to_string(&snap).map_err(|e| e.to_string())
}

#[cfg(test)]
mod writer_grants_tests {
    #[test_id(tvxsbrm)]
    #[test]
    fn a_grant_error_carries_whether_the_release_records_an_activation_under_way() {
        let run = testkit::TempDir::new("grants-activating");
        let state = run.path().join("release");
        std::fs::create_dir_all(&state).unwrap();
        let sock = run.path().join("lc.sock");
        let listener = std::os::unix::net::UnixListener::bind(&sock).unwrap();
        std::thread::spawn(move || {
            runtime::socket::answer(&listener, &|_| {
                Ok(r#"{"checked_at":1,"writer":true,"missing":[],"error":"refused"}"#.into())
            })
        });
        let world = crate::world::World {
            run_dir: run.path().into(),
            lc_socket: sock,
            ..Default::default()
        };
        let activating = || {
            serde_json::from_str::<serde_json::Value>(&world.writer_grants_snapshot().unwrap())
                .unwrap()["activating"]
                .clone()
        };
        let held = release::waiting::begin(&state, "abc", &["lc-serve.service".into()]).unwrap();
        assert_eq!(activating(), serde_json::json!(true));
        drop(held);
        assert_eq!(activating(), serde_json::json!(false));
    }
}

#[cfg(test)]
mod pr_snapshot_tests {
    use super::*;
    use crate::forge::tests::{answer, forge_at, stub};
    use crate::watchers::deploy_verdict::{
        decide, Carry, Deploy, DeployRun, DeployVerdict, RepoCarry, Said, Snapshot,
    };

    fn target(name: &str, land: &str) -> PrTarget {
        PrTarget {
            name: name.into(),
            slug: Some("o/r".into()),
            land: land.into(),
            ..PrTarget::default()
        }
    }

    fn snapshot_of(targets: &[PrTarget], forge: &Forge, carry: &Carry) -> Result<String, String> {
        pr_snapshot_from(targets, forge, carry, &|_, _| None)
    }

    const OLD: &str = "bdab763500000000";
    const NEW: &str = "70bf904e00000000";
    const GITEA: &str = "git@gitea.example:acme/pipeline.git";

    fn checkout(root: &Path, name: &str, origin: &str) -> MapRow {
        let dir = root.join(name);
        fs::create_dir_all(dir.join(".git")).unwrap();
        fs::write(
            dir.join(".git/config"),
            format!("[remote \"origin\"]\n\turl = {origin}\n"),
        )
        .unwrap();
        MapRow {
            name: name.into(),
            path: dir.display().to_string(),
            land: "queue.local".into(),
        }
    }

    fn published(remote: &str, tip: Option<&str>) -> Option<Published> {
        Some(Published {
            remote: remote.into(),
            tip: tip.map(str::to_string),
        })
    }

    fn at_tip(name: &str, tip: &str) -> Carry {
        Carry {
            repos: BTreeMap::from([(
                name.to_string(),
                RepoCarry {
                    tip: tip.into(),
                    ..Default::default()
                },
            )]),
            ..Default::default()
        }
    }

    fn judge(carry: &Carry, out: &str, now: u64) -> (Carry, Said) {
        decide(
            &DeployVerdict {
                deploy_giveup_secs: 100,
            },
            carry,
            &snapshot(out),
            now,
        )
    }

    #[test_id(tvwxvwy)]
    #[test]
    fn a_queue_local_repo_not_on_github_is_not_observed() {
        let tmp = testkit::TempDir::new("pr-gitea");
        let targets = pr_targets(
            vec![checkout(tmp.path(), "pipeline", GITEA)],
            "spira",
            &|_| published("origin", Some(NEW)),
        );
        let (api, seen) = stub(vec![]);
        let carry = at_tip("pipeline", OLD);
        let out = snapshot_of(&targets, &forge_at(api), &carry).unwrap();
        assert!(
            seen.join().unwrap().is_empty(),
            "no forge is asked about a repository that is not on GitHub"
        );
        assert_eq!(judge(&carry, &out, 1000).1, Said::default());
        assert!(targets.is_empty());
    }

    #[test_id(tq8jc60)]
    #[test]
    fn a_queue_local_repo_on_github_is_asked_by_its_slug() {
        let tmp = testkit::TempDir::new("pr-github");
        let rows = vec![checkout(
            tmp.path(),
            "cubby",
            "git@github.com:acme/cubby.git",
        )];
        let targets = pr_targets(rows, "spira", &|_| published("origin", Some(NEW)));
        assert_eq!(
            (targets[0].slug.as_deref(), targets[0].tip.as_deref()),
            (Some("acme/cubby"), Some(NEW))
        );
    }

    #[test_id(toz2tsl)]
    #[test]
    fn the_publish_remote_not_origin_says_which_repository_is_observed() {
        let tmp = testkit::TempDir::new("pr-two-remotes");
        let row = checkout(tmp.path(), "pipeline", "git@github.com:acme/mirror.git");
        let config = Path::new(&row.path).join(".git/config");
        fs::write(
            &config,
            format!(
                "{}[remote \"prod\"]\n\turl = {GITEA}\n",
                fs::read_to_string(&config).unwrap()
            ),
        )
        .unwrap();
        let targets = pr_targets(vec![row], "spira", &|_| published("prod", Some(NEW)));
        assert!(
            targets.is_empty(),
            "{:?}",
            targets.iter().map(|t| &t.slug).collect::<Vec<_>>()
        );
    }

    #[test_id(t0dkwyz)]
    #[test]
    fn a_look_with_nothing_queued_and_no_tip_move_asks_the_forge_nothing() {
        let (api, seen) = stub(vec![]);
        let carry = at_tip("r", NEW);
        let targets = [PrTarget {
            tip: Some(NEW.into()),
            ..target("r", "queue.local")
        }];
        let out = snapshot_of(&targets, &forge_at(api), &carry).unwrap();
        assert!(
            seen.join().unwrap().is_empty(),
            "no forge call for a woken look that has nothing to ask about"
        );
        assert_eq!(judge(&carry, &out, 1000), (carry, Said::default()));
    }

    #[test_id(trdbu10)]
    #[test]
    fn a_github_not_live_note_quotes_the_repos_declared_deploy() {
        let (api, _seen) = stub(vec![answer("404 Not Found", "", "{}")]);
        let carry = at_tip("r", OLD);
        let targets = [PrTarget {
            tip: Some(NEW.into()),
            ..target("r", "queue.local")
        }];
        let declared = "on the host, install.sh builds it; ## probe $(x)";
        let out = pr_snapshot_from(&targets, &forge_at(api), &carry, &|_, spec| {
            (spec == format!("{NEW}:.spira/deploy.toml"))
                .then(|| format!("after_landing = \"{declared}\"\n"))
        })
        .unwrap();
        let said = judge(&carry, &out, 1000).1;
        assert_eq!(
            said.notes[0].body,
            format!("NOT LIVE [r] 70bf904e0: no deploy.yml on o/r\nDeclared deploy: {declared}\n")
        );
    }

    #[test_id(tmdzn8z)]
    #[test]
    fn the_forge_tip_is_the_configured_publish_ref_and_an_unread_one_is_no_tip() {
        let tmp = testkit::TempDir::new("pr-tip");
        let row = checkout(tmp.path(), "pipeline", GITEA);
        let git_dir = Path::new(&row.path).join(".git");
        for (name, sha) in [
            ("refs/heads/local/main", "a"),
            ("refs/remotes/prod/trunk", "b"),
        ] {
            fs::create_dir_all(git_dir.join(name).parent().unwrap()).unwrap();
            fs::write(git_dir.join(name), format!("{}\n", sha.repeat(40))).unwrap();
        }
        let map = format!("pipeline|{}|queue.local|local/main||\n", row.path);
        let reading = |branch: &str| {
            let section = spira_config::PublishSection {
                remote: Some("prod".into()),
                branch: Some(branch.into()),
                ..Default::default()
            };
            let reg = spira_config::repos::Registry::new(Some(&map), &BTreeMap::new(), tmp.path())
                .with_publish(BTreeMap::from([("pipeline".to_string(), section)]));
            published_to(&reg, &tmp.path().join("no-such-git"), &row)
        };
        assert_eq!(reading("trunk"), published("prod", Some(&"b".repeat(40))));
        assert_eq!(reading("absent"), published("prod", None));
    }

    #[test_id(tolpjwq)]
    #[test]
    fn the_home_repo_gets_no_deploy_verdict() {
        let tmp = testkit::TempDir::new("pr-home");
        let rows = vec![checkout(
            tmp.path(),
            "spira",
            "git@github.com:acme/spira.git",
        )];
        let targets = pr_targets(rows, "spira", &|_| published("origin", Some(NEW)));
        let (api, seen) = stub(vec![]);
        let mut carry = at_tip("spira", OLD);
        carry.repos.get_mut("spira").unwrap().deploys.push(Deploy {
            sha: OLD.into(),
            at: 1000,
        });
        let out = snapshot_of(&targets, &forge_at(api), &carry).unwrap();
        assert!(
            seen.join().unwrap().is_empty(),
            "no deploy run is asked for"
        );
        let (waiting, said) = judge(&carry, &out, 1050);
        assert_eq!(
            (said, waiting.repos["spira"].deploys.len()),
            (Said::default(), 1),
            "the PR's merged topic is carried as before"
        );
        let (after, said) = judge(&waiting, &out, 5000);
        assert_eq!(
            (said, after.repos["spira"].deploys.len()),
            (Said::default(), 0)
        );
        let gitea = pr_targets(vec![checkout(tmp.path(), "spira", GITEA)], "spira", &|_| {
            published("origin", Some(NEW))
        });
        assert!(gitea.is_empty());
    }

    #[test_id(t9cebw3)]
    #[test]
    fn only_the_home_target_reads_the_acceptance_run_and_an_unanswered_read_is_none() {
        let tmp = testkit::TempDir::new("pr-acc");
        let rows = vec![checkout(
            tmp.path(),
            "spira",
            "git@github.com:acme/spira.git",
        )];
        let targets = pr_targets(rows, "spira", &|_| published("origin", Some(NEW)));
        let runs = r#"{"workflow_runs":[{"id":9,"status":"completed","conclusion":"success","html_url":"http://u","head_sha":"abc"}]}"#;
        let (api, seen) = stub(vec![answer("200 OK", "", runs)]);
        let out = snapshot_of(&targets, &forge_at(api), &Carry::default()).unwrap();
        let seen = seen.join().unwrap();
        assert_eq!(seen.len(), 1, "{seen:?}");
        assert!(
            seen[0].contains("/workflows/acceptance-daily.yml/runs?"),
            "{}",
            seen[0]
        ); // not a path: request URL path
        let obs = &snapshot(&out).repos[0].1;
        assert!(
            matches!(&obs.acceptance, Some(DeployRun::Completed(r)) if r.id == 9 && r.failed.is_empty()),
            "{:?}",
            obs.acceptance
        );
        assert!(obs.runs.is_empty());
        let (api, _seen) = stub(vec![answer("500 Internal Server Error", "", "{}")]);
        let out = snapshot_of(&targets, &forge_at(api), &Carry::default()).unwrap();
        assert_eq!(snapshot(&out).repos[0].1.acceptance, None);
        let other = vec![target("r", "queue.local")];
        let (api, seen) = stub(vec![]);
        let out = snapshot_of(&other, &forge_at(api), &Carry::default()).unwrap();
        assert!(seen.join().unwrap().is_empty());
        assert_eq!(snapshot(&out).repos[0].1.acceptance, None);
    }

    #[test_id(t9hc2m7)]
    #[test]
    fn an_unanswered_deploy_listing_is_not_a_verdict() {
        let mut carry = Carry::default();
        carry
            .repos
            .entry("r".into())
            .or_default()
            .deploys
            .push(Deploy {
                sha: NEW.into(),
                at: 1000,
            });
        let (api, seen) = stub(vec![answer("500 Internal Server Error", "", "{}")]);
        let out = snapshot_of(&[target("r", "queue.local")], &forge_at(api), &carry).unwrap();
        assert_eq!(seen.join().unwrap().len(), 1);
        let (after, said) = judge(&carry, &out, 1_000_000);
        assert_eq!((said, after.repos["r"].deploys.len()), (Said::default(), 1));
    }

    #[test_id(to5c871)]
    #[test]
    fn a_404_on_the_deploy_listing_is_no_workflow_and_an_empty_listing_is_not_yet() {
        let (api, seen) = stub(vec![
            answer("404 Not Found", "", "{}"),
            answer(
                "200 OK",
                "",
                r#"{"workflow_runs":[{"status":"in_progress"}]}"#,
            ),
            answer("200 OK", "", r#"{"message":"odd"}"#),
        ]);
        let forge = forge_at(api);
        assert_eq!(forge.deploy_run("o/r", "a"), Ok(DeployRun::NoWorkflow));
        assert_eq!(forge.deploy_run("o/r", "b"), Ok(DeployRun::NotYet));
        assert!(forge.deploy_run("o/r", "c").is_err());
        assert!(seen.join().unwrap()[0]
            .starts_with("get /repos/o/r/actions/workflows/deploy.yml/runs?head_sha=a"));
    }

    const JOBS: &str = r#"{"total_count":3,"jobs":[{"id":11,"conclusion":"success"},{"id":12,"conclusion":"failure"},{"id":13,"conclusion":null}]}"#;
    const ANNOTATIONS: &str = r#"[{"annotation_level":"warning","message":"node is old"},{"annotation_level":"failure","message":"apply-mcp.sh failed (exit 1)"},{"annotation_level":"notice","message":"n"},{"annotation_level":"failure","message":"Process completed with exit code 1."}]"#;

    #[test_id(tqb2txi)]
    #[test]
    fn the_failure_lines_come_from_the_failed_jobs_annotations() {
        let (api, seen) = stub(vec![
            answer("200 OK", "", JOBS),
            answer("200 OK", "", ANNOTATIONS),
        ]);
        assert_eq!(
            forge_at(api).failure_lines("o/r", 9),
            Ok(vec![
                "apply-mcp.sh failed (exit 1)".to_string(),
                "Process completed with exit code 1.".to_string()
            ])
        );
        let seen = seen.join().unwrap();
        assert!(
            seen[0].starts_with("get /repos/o/r/actions/runs/9/jobs?"),
            "{}",
            seen[0]
        );
        assert!(
            seen[1].starts_with("get /repos/o/r/check-runs/12/annotations?"),
            "{}",
            seen[1]
        );
        let (api, _seen) = stub(vec![
            answer("200 OK", "", JOBS),
            answer("500 Internal Server Error", "", "{}"),
        ]);
        assert!(forge_at(api).failure_lines("o/r", 9).is_err());
    }

    #[test_id(tjg4t5u)]
    #[test]
    fn acceptance_run_reads_the_newest_completed_daily_run_and_its_failure_lines() {
        let runs = r#"{"workflow_runs":[{"id":9,"status":"completed","conclusion":"failure","html_url":"http://u","head_sha":"abc"}]}"#;
        let (api, seen) = stub(vec![
            answer("200 OK", "", runs),
            answer("200 OK", "", JOBS),
            answer("200 OK", "", ANNOTATIONS),
            answer("404 Not Found", "", "{}"),
            answer("200 OK", "", r#"{"workflow_runs":[]}"#),
        ]);
        let forge = forge_at(api);
        let get = |caller: &str, path: &str| forge.try_get(caller, path);
        let Ok(DeployRun::Completed(run)) = acceptance_run_judged(&get, "o/r") else {
            panic!("no completed run")
        };
        assert_eq!(
            (run.id, run.sha.as_str(), run.failed),
            (
                9,
                "abc",
                vec![
                    "apply-mcp.sh failed (exit 1)".to_string(),
                    "Process completed with exit code 1.".to_string()
                ]
            )
        );
        assert_eq!(forge.acceptance_run("o/r"), Ok(DeployRun::NoWorkflow));
        assert_eq!(forge.acceptance_run("o/r"), Ok(DeployRun::NotYet));
        let seen = seen.join().unwrap();
        assert!(seen[0].starts_with("get /repos/o/r/actions/workflows/acceptance-daily.yml/runs?branch=main&status=completed&per_page=1"), "{}", seen[0]);
        // not a path: request URL path
    }

    #[test_id(tvq8s4o)]
    #[test]
    fn a_spot_reclaim_on_the_teardown_job_leads_the_acceptance_failure_lines() {
        let runs = r#"{"workflow_runs":[{"id":9,"status":"completed","conclusion":"failure","html_url":"http://u","head_sha":"abc"}]}"#;
        let jobs = r#"{"total_count":2,"jobs":[{"id":21,"name":"acceptance","conclusion":"failure"},{"id":22,"name":"teardown","conclusion":"success"}]}"#;
        let exit =
            r#"[{"annotation_level":"failure","message":"Process completed with exit code 143."}]"#;
        let reclaim = "runner ci-spira-46876140035-1 was reclaimed by EC2 spot (Server.SpotInstanceTermination)";
        let teardown = format!(
            r#"[{{"annotation_level":"warning","message":"unrelated"}},{{"annotation_level":"warning","message":"{reclaim}"}}]"#
        );
        let judge = |jobs: &str, answers: Vec<&str>| {
            let mut bodies = vec![runs, jobs];
            bodies.extend(answers);
            let (api, seen) = stub(
                bodies
                    .iter()
                    .map(|b| {
                        if *b == "500" {
                            answer("500 Internal Server Error", "", "{}")
                        } else {
                            answer("200 OK", "", b)
                        }
                    })
                    .collect(),
            );
            let forge = forge_at(api);
            let get = |caller: &str, path: &str| forge.try_get(caller, path);
            let Ok(DeployRun::Completed(run)) = acceptance_run_judged(&get, "o/r") else {
                panic!("no completed run")
            };
            drop(forge);
            (run, seen.join().unwrap())
        };
        let code = vec!["Process completed with exit code 143.".to_string()];
        let (run, seen) = judge(jobs, vec![exit, &teardown]);
        assert_eq!(
            (run.failed, run.unread),
            (vec![reclaim.to_string(), code[0].clone()], None)
        );
        assert_eq!(seen.len(), 4, "{seen:?}");
        assert!(
            seen[1].contains("/actions/runs/9/jobs?")
                && seen[2].contains("/check-runs/21/annotations?")
                && seen[3].contains("/check-runs/22/annotations?"),
            "{seen:?}"
        ); // not a path: request URL path
        let (run, _) = judge(
            jobs,
            vec![
                exit,
                r#"[{"annotation_level":"warning","message":"unrelated"}]"#,
            ],
        );
        assert_eq!((run.failed, run.unread), (code.clone(), None));
        let (run, _) = judge(jobs, vec![exit, "500"]);
        assert_eq!((run.failed, run.unread), (code.clone(), None));
        let only_acceptance =
            r#"{"total_count":1,"jobs":[{"id":21,"name":"acceptance","conclusion":"failure"}]}"#;
        let (run, seen) = judge(only_acceptance, vec![exit]);
        assert_eq!((run.failed, run.unread, seen.len()), (code, None, 3));
        let failed_teardown =
            r#"{"total_count":1,"jobs":[{"id":22,"name":"teardown","conclusion":"failure"}]}"#;
        let both = format!(
            r#"[{{"annotation_level":"warning","message":"{reclaim}"}},{{"annotation_level":"failure","message":"teardown broke"}}]"#
        );
        let (run, seen) = judge(failed_teardown, vec![&both]);
        assert_eq!(
            (run.failed, run.unread, seen.len()),
            (
                vec![reclaim.to_string(), "teardown broke".to_string()],
                None,
                3
            ),
            "{seen:?}"
        );
        let ok = runs.replace("\"failure\"", "\"success\"");
        let (api, seen) = stub(vec![answer("200 OK", "", &ok)]);
        let forge = forge_at(api);
        let get = |caller: &str, path: &str| forge.try_get(caller, path);
        assert!(matches!(
            acceptance_run_judged(&get, "o/r"),
            Ok(DeployRun::Completed(_))
        ));
        drop(forge);
        assert_eq!(seen.join().unwrap().len(), 1);
    }

    /// What `judged_run` answers over a forge that serves `jobs` and `annotations`, and the paths it asked.
    fn judged(
        conclusion: &str,
        jobs: &str,
        annotations: Result<String, &str>,
    ) -> (deploy_verdict::Run, Vec<String>) {
        let asked = std::cell::RefCell::new(vec![]);
        let get = |_: &str, path: &str| {
            asked.borrow_mut().push(path.to_string());
            let body = if path.contains("/workflows/deploy.yml/") {
                // not a path: request URL path
                format!(
                    r#"{{"workflow_runs":[{{"id":9,"status":"completed","conclusion":"{conclusion}","html_url":"http://u"}}]}}"#
                )
            } else if path.contains("/actions/runs/9/jobs?") {
                // not a path: request URL path
                jobs.to_string()
            } else {
                annotations.clone().map_err(str::to_string)?
            };
            serde_json::from_str(&body).map_err(|e| e.to_string())
        };
        let Ok(DeployRun::Completed(run)) = judged_run(&get, "o/r", NEW) else {
            panic!("no completed run")
        };
        (run, asked.into_inner())
    }

    #[test_id(tpep4bm)]
    #[test]
    fn only_a_run_that_did_not_succeed_is_read_for_failure_lines_and_they_stay_journal_sized() {
        let (run, asked) = judged("failure", JOBS, Ok(ANNOTATIONS.into()));
        assert_eq!(
            (run.id, run.failed.len(), run.unread, asked.len()),
            (9, 2, None, 3),
            "{asked:?}"
        );
        assert!(
            asked[1].contains("/actions/runs/9/jobs?")
                && asked[2].contains("/check-runs/12/annotations?"),
            "{asked:?}"
        ); // not a path: request URL path
        let (run, _) = judged("cancelled", JOBS, Err("status code 500"));
        assert_eq!(
            (run.failed, run.unread.as_deref()),
            (vec![], Some("status code 500"))
        );
        assert_eq!(judged("success", JOBS, Ok(ANNOTATIONS.into())).1.len(), 1);
        let huge = format!(
            r#"[{{"annotation_level":"failure","message":"{}"}},{{"annotation_level":"failure","message":"second"}}]"#,
            "x".repeat(100_000)
        );
        let (run, _) = judged("failure", JOBS, Ok(huge));
        assert!(
            run.failed.iter().map(String::len).sum::<usize>() < 2 * crate::watch_topics::LINE_BYTES,
            "{}",
            run.failed.len()
        );
    }

    #[test_id(tgjcd3a)]
    #[test]
    fn a_listing_that_may_be_cut_short_is_unread_and_never_no_annotation() {
        let (run, _) = judged(
            "failure",
            r#"{"total_count":101,"jobs":[]}"#,
            Ok("[]".into()),
        );
        assert!(
            run.unread
                .as_deref()
                .is_some_and(|why| why.contains("cut short at 0 of 101")),
            "{run:?}"
        );
        let page = format!(
            "[{}]",
            vec![r#"{"annotation_level":"warning","message":"w"}"#; 100].join(",")
        );
        let (run, _) = judged("failure", JOBS, Ok(page));
        assert!(
            run.unread
                .as_deref()
                .is_some_and(|why| why.contains("cut short")),
            "{run:?}"
        );
    }

    #[test_id(t26pia5)]
    #[test]
    fn a_mapped_repo_that_did_not_resolve_keeps_its_failed_deploy_until_it_leaves_the_map() {
        let red = deploy_verdict::Red {
            sha: OLD.into(),
            url: "http://u".into(),
            lines: vec![],
            at: 1,
        };
        let carry = Carry {
            repos: BTreeMap::from([(
                "r".to_string(),
                RepoCarry {
                    deploy_red: Some(red),
                    ..Default::default()
                },
            )]),
            ..Default::default()
        };
        let (held, _) = judge(
            &carry,
            &serde_json::to_string(&Snapshot {
                repos: vec![("r".into(), Default::default())],
            })
            .unwrap(),
            10,
        );
        let pass = |mapped: &[String]| {
            let targets = keeping_red(vec![], mapped, &held);
            let out = snapshot_of(&targets, &Forge::default(), &held).unwrap();
            judge(&held, &out, 20)
        };
        let (after, said) = pass(&["r".to_string()]);
        assert_eq!((said.watch, &after), (None, &held));
        let cleared = pass(&[])
            .1
            .watch
            .expect("a repo off the map ends its condition");
        assert!(
            cleared.input.contains(r#""clear":["r"]"#),
            "{}",
            cleared.input
        );
        assert_eq!(
            keeping_red(vec![target("r", "pr")], &["r".to_string()], &held).len(),
            1
        );
    }

    fn snapshot(out: &str) -> Snapshot {
        serde_json::from_str(out).unwrap()
    }
}

#[cfg(test)]
mod sweep_row_tests {
    use super::*;

    #[test_id(thx6bje)]
    #[test]
    fn a_list_row_keeps_the_claim_views_verdict() {
        let r = sweep_row(&serde_json::json!({"bead_id": "sp-r", "state": "REWORK", "claim_view": {"verdict": "claimable", "blocker": null, "runes": ["a"]}})).unwrap();
        assert_eq!(r.claim.as_deref(), Some("claimable"));
        let bare = sweep_row(&serde_json::json!({"bead_id": "sp-r"})).unwrap();
        assert_eq!(bare.claim, None);
        assert!(
            sweep_row(&serde_json::json!({"bead_id": "sp-r", "claim": null}))
                .unwrap()
                .claim_unset
        );
        assert!(
            !sweep_row(&serde_json::json!({"bead_id": "sp-r", "claim": {"blocked_by": []}}))
                .unwrap()
                .claim_unset
        );
        let why = |view: serde_json::Value| {
            sweep_row(&serde_json::json!({"bead_id": "sp-r", "claim": {}, "claim_view": view}))
                .unwrap()
                .claim_why
        };
        assert_eq!(
            why(serde_json::json!({"verdict": "cannot-tell", "missing": ["repo"]})).as_deref(),
            Some("no repo")
        );
        assert_eq!(
            why(serde_json::json!({"verdict": "cannot-tell", "missing": ["claim", "repo"]}))
                .as_deref(),
            Some("no claim, no repo")
        );
        assert_eq!(
            why(
                serde_json::json!({"verdict": "cannot-tell", "missing": [], "error": "store down"})
            )
            .as_deref(),
            Some("store down")
        );
        assert_eq!(
            why(serde_json::json!({"verdict": "claimable", "missing": []})),
            None
        );
    }

    #[test_id(t10vtx3)]
    #[test]
    fn a_list_rows_express_column_reads_as_a_flag() {
        let express = |v: serde_json::Value| {
            sweep_row(&serde_json::json!({"bead_id": "sp-r", "express": v}))
                .unwrap()
                .express
        };
        assert!(
            express(serde_json::json!("1"))
                && express(serde_json::json!(true))
                && express(serde_json::json!("true"))
        );
        assert!(
            !express(serde_json::json!("0"))
                && !express(serde_json::json!(false))
                && !express(serde_json::Value::Null)
        );
        assert!(
            !sweep_row(&serde_json::json!({"bead_id": "sp-r"}))
                .unwrap()
                .express
        );
    }
}

#[cfg(test)]
mod publish_backlog_tests {
    use super::*;
    use runtime::ports::{ProcOutput, ProcSpec};
    use std::sync::Mutex;

    #[derive(Default)]
    struct Recording(Mutex<Vec<ProcSpec>>);

    impl Proc for Recording {
        fn run(&self, spec: &ProcSpec) -> Result<ProcOutput, String> {
            self.0.lock().unwrap().push(spec.clone());
            Ok(ProcOutput {
                code: Some(0),
                stdout: vec![],
                stderr: vec![],
            })
        }
    }

    fn row(dir: &Path, name: &str, land: &str) -> MapRow {
        let path = dir.join(name);
        fs::create_dir_all(path.join(".git")).unwrap();
        MapRow {
            name: name.into(),
            path: path.to_string_lossy().into(),
            land: land.into(),
        }
    }

    fn measured(count: u64) -> Read {
        Read::Measured {
            count,
            arrival: None,
            forge_tip_age_secs: None,
        }
    }

    #[test_id(tqz6yv3)]
    #[test]
    fn the_backlog_snapshot_refreshes_every_queue_local_repo_before_measuring_it() {
        let tmp = testkit::TempDir::new("backlog");
        let rows = vec![
            row(tmp.path(), "a", "queue.local"),
            row(tmp.path(), "b", "queue.local"),
            row(tmp.path(), "q", "queue"),
        ];
        let calls = Mutex::new(vec![]);
        publish_backlog_snapshot_from(
            &rows,
            &|r| calls.lock().unwrap().push(format!("refresh {}", r.name)),
            &|n| {
                calls.lock().unwrap().push(format!("measure {n}"));
                Ok(Some(measured(1)))
            },
        )
        .unwrap();
        let mut calls = calls.into_inner().unwrap();
        let measures = calls.split_off(2);
        calls.sort();
        assert_eq!(calls, ["refresh a", "refresh b"]);
        assert_eq!(measures, ["measure a", "measure b"]);
    }

    #[test_id(t0c73oq)]
    #[test]
    fn a_refresh_that_hangs_or_fails_still_yields_a_measurement() {
        let tmp = testkit::TempDir::new("backlog");
        let rows = vec![
            row(tmp.path(), "a", "queue.local"),
            row(tmp.path(), "b", "queue.local"),
        ];
        let out = publish_backlog_snapshot_from(
            &rows,
            &|r| assert_ne!(r.name, "a", "refresh failed"),
            &|_| Ok(Some(measured(3))),
        )
        .unwrap();
        let snap: publish_backlog::Snapshot = serde_json::from_str(&out).unwrap();
        assert_eq!(
            snap.repos,
            vec![
                ("a".to_string(), measured(3)),
                ("b".to_string(), measured(3))
            ]
        );
    }

    #[test_id(t8j0xi6)]
    #[test]
    fn the_production_refresh_fetches_the_forge_branch_with_the_git_it_was_handed() {
        let tmp = testkit::TempDir::new("backlog");
        let alpha = row(tmp.path(), "alpha", "queue.local");
        let refs = Path::new(&alpha.path).join(".git/refs/heads/local");
        fs::create_dir_all(&refs).unwrap();
        fs::write(refs.join("main"), format!("{}\n", "a".repeat(40))).unwrap();
        let map = format!("alpha|{}|queue.local|local/main||\n", alpha.path);
        let reg = spira_config::repos::Registry::new(Some(&map), &BTreeMap::new(), tmp.path());
        let rec = Recording::default();
        let handed = tmp.path().join("handed-git");

        forge_refresh(&rec, &spira_pub::refs::RefBus::off(), Some(reg))(&handed, &alpha);

        let specs = rec.0.into_inner().unwrap();
        assert_eq!(specs.len(), 1, "one fetch through the port: {specs:?}");
        assert_eq!(
            specs[0].prog,
            handed.display().to_string(),
            "the fetch ran the handed git"
        );
        assert_eq!(
            specs[0].args,
            [
                "-C",
                alpha.path.as_str(),
                "fetch",
                "--quiet",
                "origin",
                "main"
            ]
        );
    }

    #[test_id(tpr5txo)]
    #[test]
    fn the_snapshot_records_the_unpublished_range_it_measured_and_runs_no_verb_that_measures() {
        let dir = testkit::TempDir::new("world-publish-backlog");
        let alpha = row(dir.path(), "alpha", "queue.local");
        let map = dir.path().join("repos");
        fs::write(
            &map,
            format!("alpha|{}|queue.local|local/main||\n", alpha.path),
        )
        .unwrap();

        let sock = dir.path().join("lc.sock");
        let listener = std::os::unix::net::UnixListener::bind(&sock).unwrap();
        let asked: std::sync::Arc<Mutex<Vec<Vec<String>>>> = Default::default();
        let seen = asked.clone();
        std::thread::spawn(move || {
            runtime::socket::answer(&listener, &|argv| {
                seen.lock().unwrap().push(argv.to_vec());
                match argv.first().map(String::as_str) {
                    Some("git-fact") => Ok("{}".into()),
                    _ => Err(runtime::RuntimeError::new("the double has no such verb")),
                }
            })
        });

        let handed = dir.path().join("handed-git");
        let world = World {
            lc_socket: sock,
            repo_map: map,
            run_dir: dir.path().join("run"),
            home_repo: "alpha".into(),
            git_bin: Some(handed.clone()),
            ..World::default()
        };
        let refreshed = Mutex::new(vec![]);
        let measured_with = Mutex::new(vec![]);
        let snapshot = world
            .publish_backlog_through(
                &|git: &Path, _: &MapRow| refreshed.lock().unwrap().push(git.to_path_buf()),
                &|git, name, now| {
                    measured_with
                        .lock()
                        .unwrap()
                        .push((git.to_path_buf(), name.to_string()));
                    Ok(crate::unpublished::Measurement::Measured(
                        crate::unpublished::Measured {
                            landing_tip: "landing".into(),
                            forge_tip: "forge".into(),
                            count: 2,
                            oldest_arrival: Some(1_700_000_000),
                            read_at: now,
                        },
                    ))
                },
            )
            .unwrap();

        assert!(snapshot.contains("\"count\":2"), "{snapshot}");
        assert_eq!(
            *refreshed.lock().unwrap(),
            std::slice::from_ref(&handed),
            "the forge refresh was handed the world's git"
        );
        assert_eq!(
            *measured_with.lock().unwrap(),
            [(handed, "alpha".to_string())],
            "the measurement was handed the world's git"
        );
        let asked = asked.lock().unwrap();
        assert_eq!(asked.len(), 1, "one call, the record: {asked:?}");
        assert_eq!(asked[0][..4], ["git-fact", "put", "unpublished", "--json"]);
        let body: serde_json::Value = serde_json::from_str(&asked[0][4]).unwrap();
        assert_eq!(
            (body["repo"].as_str(), body["count"].as_u64()),
            (Some("alpha"), Some(2))
        );
        assert_eq!(
            (
                body["forge_tip"].as_str(),
                body["landing_tip"].as_str(),
                body["oldest_arrival"].as_u64()
            ),
            (Some("forge"), Some("landing"), Some(1_700_000_000))
        );
        assert!(body["read_at"].is_u64(), "{body}");
    }
}

#[cfg(test)]
mod bounded_store_tests {
    use super::lc_bounded;
    use spira_store::lc_call::{LcClient, LcError, Reply, Transport};
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    struct Absent(Mutex<Vec<Duration>>);

    impl Transport for Absent {
        fn exchange(&self, _: &[String], _: Option<&str>, _: Duration) -> Result<Reply, String> {
            unreachable!("a socket client asks exchange_kind")
        }
        fn exchange_kind(
            &self,
            _: &[String],
            _: Option<&str>,
            _: Duration,
            wait: Duration,
        ) -> Result<Reply, LcError> {
            self.0.lock().unwrap().push(wait);
            Err(LcError::NotRunning(format!(
                "store not running: nothing was sent; waited {} s",
                wait.as_secs()
            )))
        }
    }

    #[test_id(tzv6gll)]
    #[test]
    fn a_store_absent_past_the_bound_is_unavailable_within_what_was_left_of_the_observe() {
        let double = Arc::new(Absent(Mutex::default()));
        let client = LcClient::over(double.clone(), true);
        let why = lc_bounded(
            &client,
            Duration::from_secs(25),
            Duration::from_secs(10),
            &["dwell"],
        )
        .unwrap_err();
        assert!(
            why.starts_with("store unavailable:") && why.contains("waited 15 s"),
            "{why}"
        );
        assert_eq!(
            *double.0.lock().unwrap(),
            [Duration::from_secs(15)],
            "the client was bounded by the time left"
        );
    }

    struct Ended;

    impl Transport for Ended {
        fn exchange(&self, _: &[String], _: Option<&str>, _: Duration) -> Result<Reply, String> {
            unreachable!("a socket client asks exchange_kind")
        }
        fn exchange_kind(
            &self,
            _: &[String],
            _: Option<&str>,
            _: Duration,
            _: Duration,
        ) -> Result<Reply, LcError> {
            Ok(Reply {
                code: 2,
                out: "cannot tell: dwell".into(),
                err: String::new(),
                read_ended: true,
            })
        }
    }

    #[test_id(tgtm0pn)]
    #[test]
    fn a_read_the_store_ended_at_its_limit_is_reported_as_that_and_not_as_an_unavailable_store() {
        let client = LcClient::over(Arc::new(Ended), true);
        let why =
            lc_bounded(&client, Duration::from_secs(25), Duration::ZERO, &["dwell"]).unwrap_err();
        assert!(
            why.starts_with("read ended at the store's read limit"),
            "{why}"
        );
        assert!(!why.contains("store unavailable"), "{why}");
    }

    #[test_id(txhwgjg)]
    #[test]
    fn a_store_that_accepts_and_never_replies_is_unavailable_inside_the_bound() {
        let t = testkit::TempDir::new("observe-silent");
        let listener = std::os::unix::net::UnixListener::bind(t.path().join("sock")).unwrap();
        std::thread::spawn(move || {
            let held: Vec<_> = listener.incoming().flatten().collect();
            drop(held);
        });
        let client = LcClient::socket(t.path().join("sock"));
        let (done, answered) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            done.send(lc_bounded(
                &client,
                Duration::from_secs(25),
                Duration::from_secs(24),
                &["list"],
            ))
            .unwrap()
        }); // BDQ_READ_CONSIDERED="LcClient is the spira-lc door; no bdq"
        let why = answered
            .recv_timeout(Duration::from_secs(3))
            .expect("the call returns inside what was left of the bound")
            .unwrap_err(); // clock-safe: caps the wait for the call to return
        assert!(why.starts_with("store unavailable"), "{why}");
    }

    #[test_id(t094c4i)]
    #[test]
    fn an_observe_with_no_time_left_is_unavailable_without_asking_the_store() {
        let double = Arc::new(Absent(Mutex::default()));
        let client = LcClient::over(double.clone(), true);
        let why = lc_bounded(
            &client,
            Duration::from_secs(25),
            Duration::from_secs(26),
            &["dwell"],
        )
        .unwrap_err();
        assert!(
            why.contains("store unavailable") && why.contains("25 s"),
            "{why}"
        );
        assert!(double.0.lock().unwrap().is_empty());
    }

    #[test_id(ts3cer5)]
    #[test]
    fn a_throughput_store_read_that_fails_during_an_activation_names_the_store_and_the_activation()
    {
        crate::fixture::fixture_config_door();
        let t = testkit::TempDir::new("throughput-store-down");
        std::fs::write(t.path().join("map"), "").unwrap();
        release::machine::enter(
            &t.path().join("release"),
            &"a".repeat(40),
            release::machine::ReleaseState::Activated,
            "current switched",
        )
        .unwrap();
        for (n, (rows, batches, cause)) in [
            (None, None, "waiting rows:"),
            (Some("[]"), None, "batches:"),
            (Some("[]"), Some("{}"), "batches: not a list"),
        ]
        .into_iter()
        .enumerate()
        {
            let sock = t.path().join(format!("lc{n}.sock"));
            let listener = std::os::unix::net::UnixListener::bind(&sock).unwrap();
            std::thread::spawn(move || {
                runtime::socket::answer(&listener, &|argv| {
                    let held = if argv.iter().any(|a| a == "--batches") {
                        batches
                    } else {
                        rows
                    };
                    held.map(str::to_string)
                        .ok_or_else(|| runtime::RuntimeError::new("the store is restarting"))
                })
            });
            let world = super::super::World {
                run_dir: t.path().into(),
                repo_map: t.path().join("map"),
                lc_socket: sock,
                ..Default::default()
            };
            let snap: crate::tasks::e::watch_throughput::Snapshot = serde_json::from_str(
                &world
                    .throughput_snapshot(r#"{"now":1700000000,"abandon_window_s":7200}"#)
                    .unwrap(),
            )
            .unwrap();
            assert!(
                !snap.readable && snap.why.starts_with(cause),
                "{cause}: {}",
                snap.why
            );
            assert!(
                snap.store_down && snap.activation.is_some_and(|a| a.sha == "a".repeat(40)),
                "{cause}"
            );
        }
    }

    #[test_id(tkwhqxl)]
    #[test]
    fn an_unbounded_store_read_cut_more_than_three_times_is_asked_until_it_answers() {
        crate::fixture::fixture_config_door();
        let t = testkit::TempDir::new("world-cut-read");
        let sock = t.path().join("lc.sock");
        let listener = std::os::unix::net::UnixListener::bind(&sock).unwrap();
        std::thread::spawn(move || {
            let asked = std::sync::atomic::AtomicUsize::new(0);
            runtime::socket::answer(&listener, &|_| match asked
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst)
            {
                0..4 => Err(runtime::RuntimeError::cannot_tell(
                    spira_store::lc_call::DEADLINE_ANSWER,
                )),
                _ => Ok(r#"[{"bead_id":"sp-a"}]"#.to_string()),
            })
        });
        let world = super::super::World {
            lc_socket: sock,
            ..Default::default()
        };
        assert_eq!(world.held_asks(), Ok(vec!["sp-a".to_string()]));
    }

    #[test_id(t4brhmz)]
    #[test]
    fn an_observe_with_the_store_absent_past_its_bound_answers_unreadable_with_the_store_unavailable(
    ) {
        let t = testkit::TempDir::new("observe-bound");
        let rel = t.path().join("releases");
        std::fs::create_dir_all(&rel).unwrap();
        release::machine::enter(
            &t.path().join("release"),
            &"a".repeat(40),
            release::machine::ReleaseState::Activated,
            "current switched",
        )
        .unwrap();
        let world = super::super::World {
            run_dir: t.path().into(),
            repo_map: t.path().join("map"),
            lc_socket: t.path().join("absent.sock"),
            observe_bound: Some((std::time::Instant::now(), Duration::from_millis(200))),
            ..Default::default()
        };
        let input = serde_json::json!({ "window_s": 3600, "certify_par": 2, "releases": rel, "release_repo": "spira" }).to_string();
        let snap: crate::tasks::e::watch_transitions::Snapshot =
            serde_json::from_str(&world.transitions_observed(&input).unwrap()).unwrap();
        assert!(
            !snap.readable && snap.why.contains("store unavailable"),
            "{}",
            snap.why
        );
    }

    fn transitions_with_list(
        list: Option<&'static str>,
    ) -> crate::tasks::e::watch_transitions::Snapshot {
        transitions_with(list, None)
    }

    #[test_id(t2ttk2n)]
    #[test]
    fn a_run_volume_held_past_the_bound_does_not_hold_an_observe_the_store_answers() {
        let t = testkit::TempDir::new("observe-run-volume-held");
        let rel = t.path().join("releases");
        std::fs::create_dir_all(&rel).unwrap();
        release::machine::enter(
            &t.path().join("release"),
            &"a".repeat(40),
            release::machine::ReleaseState::Activated,
            "current switched",
        )
        .unwrap();
        let sock = t.path().join("lc.sock");
        let listener = std::os::unix::net::UnixListener::bind(&sock).unwrap();
        std::thread::spawn(move || {
            runtime::socket::answer(&listener, &|argv| {
                Ok(if argv.iter().any(|a| a == "dwell") {
                    r#"{"beads":[],"horizon":1,"last":{}}"#.to_string()
                } else {
                    "[]".to_string()
                })
            })
        });
        let held = Arc::new((Mutex::new(false), std::sync::Condvar::new()));
        let gate = held.clone();
        let read: super::super::RunVolumeRead = Arc::new(move |run, releases| {
            let (m, c) = &*gate;
            let _open = c.wait_while(m.lock().unwrap(), |held| *held).unwrap();
            crate::tasks::e::watch_transitions::RunFacts::read(run, releases)
        });
        let bound = Duration::from_secs(60);
        let world = super::super::World {
            run_dir: t.path().into(),
            repo_map: t.path().join("map"),
            lc_socket: sock,
            run_volume: super::super::RunVolume {
                read: Some(read),
                ..Default::default()
            },
            ..Default::default()
        };
        let input = serde_json::json!({ "window_s": 3600, "certify_par": 2, "releases": rel, "release_repo": "spira", "asked_at_ms": super::super::wall_ms() }).to_string();
        let observe = |world: &super::super::World| {
            let world = super::super::World {
                observe_bound: Some((std::time::Instant::now(), bound)),
                ..world.clone()
            };
            serde_json::from_str::<crate::tasks::e::watch_transitions::Snapshot>(
                &world.transitions_phased(&input, Arc::new(|_| {})).unwrap(),
            )
            .unwrap()
        };
        let first = observe(&world);
        assert!(
            first.readable && first.activated_at.is_some(),
            "the first observe reads the volume"
        );
        *held.0.lock().unwrap() = true;
        let snap = observe(&world);
        assert!(
            snap.readable && snap.activated_at == first.activated_at,
            "{}",
            snap.why
        );
        *held.0.lock().unwrap() = false;
        held.1.notify_all();
    }

    #[test_id(tehbvce)]
    #[test]
    fn a_stalled_metrics_sink_does_not_hold_the_observes_answer() {
        use std::io::Read;
        crate::fixture::fixture_config_door();
        let t = testkit::TempDir::new("observe-stalled-sink");
        let rel = t.path().join("releases");
        std::fs::create_dir_all(&rel).unwrap();
        release::machine::enter(
            &t.path().join("release"),
            &"a".repeat(40),
            release::machine::ReleaseState::Activated,
            "current switched",
        )
        .unwrap();
        let sock = t.path().join("lc.sock");
        let listener = std::os::unix::net::UnixListener::bind(&sock).unwrap();
        std::thread::spawn(move || {
            runtime::socket::answer(&listener, &|argv| {
                Ok(if argv.iter().any(|a| a == "dwell") {
                    r#"{"beads":[],"horizon":1,"last":{}}"#.to_string()
                } else {
                    "[]".to_string()
                })
            })
        });
        let sink = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let world = super::super::World {
            run_dir: t.path().into(),
            repo_map: t.path().join("map"),
            lc_socket: sock,
            metrics_endpoint: Some(sink.local_addr().unwrap().to_string()),
            observe_bound: Some((std::time::Instant::now(), Duration::from_millis(1000))),
            ..Default::default()
        };
        let input = serde_json::json!({ "window_s": 3600, "certify_par": 2, "releases": rel, "release_repo": "spira", "asked_at_ms": super::super::wall_ms() }).to_string();
        let snap: crate::tasks::e::watch_transitions::Snapshot =
            serde_json::from_str(&world.transitions_phased(&input, Arc::new(|_| {})).unwrap())
                .unwrap();
        assert!(snap.readable, "{}", snap.why);

        let (mut push, body, _) = read_push(&sink);
        let mut buf = [0u8; 4096];
        for gauge in [
            "spira_observe_phase_seconds_scheduler",
            "spira_observe_phase_seconds_before_start",
            "spira_observe_phase_seconds_outside_bound",
        ] {
            assert!(
                body.contains(gauge),
                "the push after the answer carries {gauge}"
            );
        }
        push.set_nonblocking(true).unwrap();
        let still_waiting = loop {
            match push.read(&mut buf) {
                Ok(0) => break false,
                Ok(_) => continue,
                Err(e) => break e.kind() == std::io::ErrorKind::WouldBlock,
            }
        };
        assert!(
            still_waiting,
            "the push had given up on the stalled sink before the observe answered"
        );
    }

    fn read_push(sink: &std::net::TcpListener) -> (std::net::TcpStream, String, Vec<u8>) {
        use std::io::Read;
        let (mut push, _) = sink.accept().unwrap();
        let mut request = Vec::new();
        let mut buf = [0u8; 4096];
        let sent = |r: &[u8]| {
            let text = String::from_utf8_lossy(r);
            let (head, body) = text.split_once("\r\n\r\n").unwrap_or((&text, ""));
            let want = head.lines().find_map(|l| {
                l.to_ascii_lowercase()
                    .strip_prefix("content-length:")
                    .and_then(|n| n.trim().parse::<usize>().ok())
            });
            want.is_some_and(|n| body.len() >= n)
        };
        while !sent(&request) {
            let n = push.read(&mut buf).unwrap();
            request.extend_from_slice(&buf[..n]);
        }
        (
            push,
            String::from_utf8_lossy(&request).into_owned(),
            request,
        )
    }

    fn transitions_with(
        list: Option<&'static str>,
        scheduler: Option<String>,
    ) -> crate::tasks::e::watch_transitions::Snapshot {
        crate::fixture::fixture_config_door();
        let t = testkit::TempDir::new("transitions-store-blocks");
        let rel = t.path().join("releases");
        std::fs::create_dir_all(&rel).unwrap();
        release::machine::enter(
            &t.path().join("release"),
            &"a".repeat(40),
            release::machine::ReleaseState::Activated,
            "current switched",
        )
        .unwrap();
        let sock = t.path().join("lc.sock");
        let listener = std::os::unix::net::UnixListener::bind(&sock).unwrap();
        std::thread::spawn(move || {
            runtime::socket::answer(&listener, &|argv| {
                if argv.iter().any(|a| a == "dwell") {
                    return Ok(r#"{"beads":[],"horizon":1,"last":{}}"#.to_string());
                }
                let held = list.filter(|_| argv.iter().any(|a| a == "SUBMITTED,CERTIFIED"));
                held.map(str::to_string)
                    .ok_or_else(|| runtime::RuntimeError::new("the list is refused"))
            })
        });
        let control_socket = t.path().join("control.sock");
        if let Some(reply) = scheduler {
            let control = std::os::unix::net::UnixListener::bind(&control_socket).unwrap();
            std::thread::spawn(move || runtime::socket::answer(&control, &|_| Ok(reply.clone())));
        }
        let world = super::World {
            run_dir: t.path().into(),
            repo_map: t.path().join("map"),
            lc_socket: sock,
            control_socket,
            observe_bound: Some((std::time::Instant::now(), Duration::from_millis(600))),
            ..Default::default()
        };
        let input = serde_json::json!({ "window_s": 3600, "certify_par": 2, "releases": rel, "release_repo": "spira" }).to_string();
        serde_json::from_str(&world.transitions_observed(&input).unwrap()).unwrap()
    }

    #[test_id(tj18jjp)]
    #[test]
    fn the_transitions_snapshot_asks_the_scheduler_when_the_owner_and_landing_tasks_observed() {
        use crate::tasks::e::watch_transitions::TASK_OWNERS;
        let now_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis() as u64;
        let tasks: Vec<_> = TASK_OWNERS
            .iter()
            .map(|(_, task)| *task)
            .chain(["landing"])
            .map(|task| serde_json::json!({ "name": task, "observed_at": now_ms }))
            .collect();
        let snap = transitions_with(
            Some("[]"),
            Some(serde_json::json!({ "at": now_ms, "tasks": tasks }).to_string()),
        );
        assert!(snap.landing_quiet_s.is_some(), "{}", snap.why);
        assert!(
            TASK_OWNERS
                .iter()
                .all(|(edge, _)| snap.owners[*edge].beat.is_some()),
            "{:?}",
            snap.owners
        );
        let silent = transitions_with(Some("[]"), None);
        assert_eq!(silent.landing_quiet_s, None);
        assert!(
            TASK_OWNERS
                .iter()
                .all(|(edge, _)| silent.owners[*edge].beat.is_none()),
            "{:?}",
            silent.owners
        );
    }

    #[test_id(tia6jvw)]
    #[test]
    fn the_transitions_snapshot_carries_each_waiting_rows_first_prerequisite() {
        let snap = transitions_with_list(Some(
            r#"[{"bead_id":"sp-kid","state":"SUBMITTED","blocked_by":["sp-parent"]}]"#,
        ));
        assert!(snap.readable, "{}", snap.why);
        assert_eq!(
            snap.blocked,
            std::collections::BTreeMap::from([("sp-kid".to_string(), "sp-parent".to_string())])
        );
    }

    #[test_id(taye2hv)]
    #[test]
    fn a_prerequisite_read_that_fails_makes_the_transitions_snapshot_blind() {
        let snap = transitions_with_list(None);
        assert!(
            !snap.readable && snap.why.contains("spira-lc list"),
            "{}",
            snap.why
        );
    }

    fn blocked_in(
        phase: &'static str,
        release: Arc<(Mutex<bool>, std::sync::Condvar)>,
    ) -> Arc<dyn Fn(&str) + Send + Sync> {
        Arc::new(move |entered| {
            if entered == phase {
                let (m, c) = &*release;
                let _held = c.wait_while(m.lock().unwrap(), |open| !*open).unwrap();
            }
        })
    }

    fn slow_phase_snapshot(phase: &'static str) -> crate::tasks::e::watch_transitions::Snapshot {
        slow_phase_pushed(phase).0
    }

    fn slow_phase_pushed(
        phase: &'static str,
    ) -> (
        crate::tasks::e::watch_transitions::Snapshot,
        String,
        Vec<u8>,
    ) {
        let (snap, body, raw, _) = slow_phase_timed(phase, Arc::new(|_, _| {}));
        (snap, body, raw)
    }

    type PhaseSeen = Arc<dyn Fn(&str, u64) + Send + Sync>;
    const SLOW_BOUND: Duration = Duration::from_millis(1500);

    /// As `slow_phase_pushed`, with `seen` told each phase as it begins and the injected clock's millisecond then;
    /// the observe's bound runs out when the clock is advanced past it, once the held phase has begun. Also returns the
    /// clock's reading, in ms, once the observe answered.
    fn slow_phase_timed(
        phase: &'static str,
        seen: PhaseSeen,
    ) -> (
        crate::tasks::e::watch_transitions::Snapshot,
        String,
        Vec<u8>,
        u64,
    ) {
        use runtime::ports::{Clock, VirtualClock};
        let t = testkit::TempDir::new("observe-phase");
        let rel = t.path().join("releases");
        std::fs::create_dir_all(&rel).unwrap();
        release::machine::enter(
            &t.path().join("release"),
            &"a".repeat(40),
            release::machine::ReleaseState::Activated,
            "current switched",
        )
        .unwrap();
        let bound = SLOW_BOUND;
        let sink = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let listener =
            std::os::unix::net::UnixListener::bind(t.path().join("answers.sock")).unwrap();
        std::thread::spawn(move || {
            runtime::socket::answer(&listener, &|argv| {
                Ok(if argv.iter().any(|a| a == "dwell") {
                    r#"{"beads":[],"horizon":1,"last":{}}"#.to_string()
                } else {
                    "[]".to_string()
                })
            })
        });
        let clock = VirtualClock::new(0);
        let epoch = std::time::Instant::now();
        let reading = Arc::new((Mutex::new(false), std::sync::Condvar::new()));
        let time = super::ObserveTime {
            now: Some({
                let clock = clock.clone();
                Arc::new(move || epoch + Duration::from_millis(clock.now_ms()))
            }),
            lapse: Some({
                let (clock, reading) = (clock.clone(), reading.clone());
                Arc::new(move |span| {
                    drop(
                        reading
                            .1
                            .wait_while(reading.0.lock().unwrap(), |held| !*held)
                            .unwrap(),
                    );
                    clock.advance(span.as_millis() as u64);
                })
            }),
        };
        let world = super::World {
            run_dir: t.path().into(),
            repo_map: t.path().join("map"),
            lc_socket: t.path().join("answers.sock"),
            metrics_endpoint: Some(sink.local_addr().unwrap().to_string()),
            observe_bound: Some((time.now(), bound)),
            time,
            ..Default::default()
        };
        let input = serde_json::json!({ "window_s": 3600, "certify_par": 2, "releases": rel, "release_repo": "spira", "asked_at_ms": super::wall_ms() }).to_string();
        let release = Arc::new((Mutex::new(false), std::sync::Condvar::new()));
        let held = blocked_in(phase, release.clone());
        let hook: Arc<dyn Fn(&str) + Send + Sync> = Arc::new({
            let clock = clock.clone();
            move |entered| {
                seen(entered, clock.now_ms());
                if entered == phase {
                    *reading.0.lock().unwrap() = true;
                    reading.1.notify_all();
                }
                held(entered);
            }
        });
        let snap: crate::tasks::e::watch_transitions::Snapshot =
            serde_json::from_str(&world.transitions_phased(&input, hook).unwrap()).unwrap();
        *release.0.lock().unwrap() = true;
        release.1.notify_all();
        let (_, body, raw) = read_push(&sink);
        (snap, body, raw, clock.now_ms())
    }

    fn gauge(raw: &[u8], name: &str) -> f64 {
        let body = raw
            .windows(4)
            .position(|w| w == b"\r\n\r\n")
            .map_or(raw, |i| &raw[i + 4..]);
        spira_otel::fixture::points_in(body)
            .into_iter()
            .find(|p| p.name == name)
            .unwrap_or_else(|| panic!("{name} is pushed"))
            .value
    }

    fn slow_phase_is_blind(held: &'static str, phase: &str) {
        let snap = slow_phase_snapshot(held);
        assert!(
            !snap.readable
                && !snap.not_store
                && snap.why.contains("store unavailable")
                && snap.why.contains(phase),
            "{}",
            snap.why
        );
    }

    #[test_id(tqjh4w3)]
    #[test]
    fn a_dwell_held_in_the_stores_answer_is_blind_with_its_seconds_and_parts_pushed() {
        let entered: Arc<Mutex<std::collections::BTreeMap<String, u64>>> = Arc::default();
        let note = Arc::clone(&entered);
        let (snap, body, raw, out) = slow_phase_timed(
            "dwell_call",
            Arc::new(move |phase, at_ms| {
                note.lock().unwrap().insert(phase.to_string(), at_ms);
            }),
        );
        let entered = entered.lock().unwrap().clone();
        let at_least = |phase: &str| out.saturating_sub(entered[phase]) as f64 / 1000.0;
        let open: f64 = snap
            .why
            .split_once("open ")
            .and_then(|(_, r)| r.split_once(" s"))
            .and_then(|(n, _)| n.parse().ok())
            .unwrap_or_else(|| panic!("the why names how long the phase was open: {}", snap.why));
        assert!(
            !snap.readable
                && !snap.not_store
                && open >= at_least("dwell") - 0.01
                && snap.why.contains("run-volume reads")
                && snap.why.contains("waited"),
            "{}",
            snap.why
        );
        for gauge in [
            "spira_observe_phase_seconds_dwell_run_volume",
            "spira_observe_phase_seconds_dwell_answer",
            "spira_observe_phase_seconds_dwell_other",
            "spira_observe_phase_seconds_before_start",
            "spira_observe_phase_seconds_open",
        ] {
            assert!(body.contains(gauge), "the push carries {gauge}: {body}");
        }
        assert!(
            gauge(&raw, "spira_observe_phase_seconds_open") >= at_least("dwell"),
            "{body}"
        );
        assert!(
            gauge(&raw, "spira_observe_phase_seconds_dwell_answer") >= at_least("dwell_call"),
            "{body}"
        );
    }

    #[test_id(tgvt6j8)]
    #[test]
    fn a_dwell_held_in_the_run_volume_reads_is_blind_not_store_naming_them() {
        let entered: Arc<Mutex<Option<u64>>> = Arc::default();
        let note = Arc::clone(&entered);
        let (snap, body, raw, out) = slow_phase_timed(
            "dwell",
            Arc::new(move |phase, at_ms| {
                if phase == "dwell" {
                    *note.lock().unwrap() = Some(at_ms);
                }
            }),
        );
        let at_least = out.saturating_sub(entered.lock().unwrap().expect("the dwell phase began"))
            as f64
            / 1000.0;
        assert!(
            !snap.readable
                && snap.not_store
                && snap.why.contains("run-volume reads")
                && !snap.why.contains("store"),
            "{}",
            snap.why
        );
        assert!(
            gauge(&raw, "spira_observe_phase_seconds_dwell_run_volume") >= at_least,
            "{body}"
        );
    }

    #[test_id(tx3m9pa)]
    #[test]
    fn an_observe_still_open_at_the_engines_deadline_pushes_before_its_own_bound() {
        let t = testkit::TempDir::new("observe-engine-deadline");
        let rel = t.path().join("releases");
        std::fs::create_dir_all(&rel).unwrap();
        release::machine::enter(
            &t.path().join("release"),
            &"a".repeat(40),
            release::machine::ReleaseState::Activated,
            "current switched",
        )
        .unwrap();
        let sink = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let world = super::super::World {
            run_dir: t.path().into(),
            repo_map: t.path().join("map"),
            metrics_endpoint: Some(sink.local_addr().unwrap().to_string()),
            observe_bound: Some((std::time::Instant::now(), Duration::from_secs(60))),
            ..Default::default()
        };
        let asked = super::super::wall_ms()
            - (crate::tasks::e::watch_transitions::DEADLINE_MS
                - super::super::ENGINE_MARGIN_MS
                - 300);
        let input = serde_json::json!({ "window_s": 3600, "certify_par": 2, "releases": rel, "release_repo": "spira", "asked_at_ms": asked }).to_string();
        let release = Arc::new((Mutex::new(false), std::sync::Condvar::new()));
        let (hold, w) = (blocked_in("dwell_call", release.clone()), world.clone());
        let observe = std::thread::spawn(move || w.transitions_phased(&input, hold));
        let (_, body, _) = read_push(&sink);
        assert!(
            body.contains("spira_observe_phase_seconds_dwell_answer"),
            "{body}"
        );
        assert!(
            !observe.is_finished(),
            "the push came while the observe was still open"
        );
        *release.0.lock().unwrap() = true;
        release.1.notify_all();
        let _ = observe.join();
    }

    fn slow_part_is_blind_naming(phase: &'static str, part: &str) {
        let snap = slow_phase_snapshot(phase);
        assert!(
            !snap.readable
                && snap.not_store
                && snap.why.contains(part)
                && !snap.why.contains("store"),
            "{}",
            snap.why
        );
    }

    #[test_id(t75yddq)]
    #[test]
    fn a_held_read_that_blocks_past_the_bound_is_blind_naming_the_dwell_phase() {
        slow_phase_is_blind("dwell_call", "dwell");
    }

    #[test_id(tu10i5l)]
    #[test]
    fn a_slow_prerequisite_read_is_blind_naming_the_blocked_phase() {
        slow_phase_is_blind("blocked", "blocked");
    }

    #[test_id(tnrq5te)]
    #[test]
    fn a_slow_open_rounds_read_is_blind_naming_its_phase() {
        slow_phase_is_blind("open_rounds", "open_rounds");
    }

    #[test_id(t5su0ho)]
    #[test]
    fn a_slow_landed_ancestry_is_blind_naming_mark_landed() {
        slow_part_is_blind_naming("mark_landed", "landed ancestry (git");
    }

    #[test_id(tzjwu1i)]
    #[test]
    fn a_slow_gate_record_read_is_blind_naming_the_gate_records() {
        slow_part_is_blind_naming("mark_gated", "the gate records");
    }

    #[test_id(t8qih3v)]
    #[test]
    fn a_slow_scheduler_status_is_blind_naming_the_scheduler() {
        slow_part_is_blind_naming("scheduler", "the scheduler's status");
    }

    #[test_id(t0c9uxm)]
    #[test]
    fn a_held_read_not_ready_within_what_is_left_gives_up() {
        let release = Arc::new((Mutex::new(false), std::sync::Condvar::new()));
        let r2 = release.clone();
        let got = super::super::run_within(Duration::from_millis(200), move || {
            let (m, c) = &*r2;
            drop(c.wait_while(m.lock().unwrap(), |open| !*open).unwrap());
        });
        assert!(
            got.is_none(),
            "the worker is still blocked, so the call returned on its bound"
        );
        *release.0.lock().unwrap() = true;
        release.1.notify_all();
    }

    #[test_id(tohb7us)]
    #[test]
    fn a_program_a_bounded_worker_starts_is_charged_to_the_caller() {
        let (_, got) = spira_config::bounded::counting(|| {
            super::super::run_within(Duration::from_secs(30), || {
                spira_config::bounded::count_start("worker-program".as_ref())
            })
        });
        assert_eq!(got.get("worker-program"), Some(&1));
    }

    #[test_id(tjv9adv)]
    #[test]
    fn a_worker_run_within_a_task_carries_that_task() {
        let got = spira_store::lc_call::as_task("t", || {
            super::super::run_within(Duration::from_secs(5), spira_store::lc_call::current_task)
        });
        assert_eq!(got, Some(Some("t".to_string())));
    }
}

/// The epoch of `hour`:00 in zone `tz`, `days_after` local days after the local day of epoch `at`.
/// The zone conversion is the `date` program's. The answer is held for the
/// local day `at` falls in, bounded by the epochs `date` gave for that day's start and the next's.
pub fn cr_open_epoch(tz: &str, hour: u32, at: u64, days_after: u32) -> Result<u64, String> {
    static HELD: std::sync::OnceLock<HeldEpochs> = std::sync::OnceLock::new();
    open_epoch_held(
        HELD.get_or_init(Default::default),
        tz,
        hour,
        at,
        days_after,
        &|args| {
            let out = spira_config::bounded::bounded("date")
                .env("TZ", tz)
                .args(args)
                .output()
                .map_err(|e| format!("date: {e}"))?;
            if !out.status.success() {
                return Err(format!(
                    "date {}: {}",
                    args.join(" "),
                    String::from_utf8_lossy(&out.stderr).trim()
                ));
            }
            Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
        },
    )
}

type HeldEpochs = std::sync::Mutex<std::collections::HashMap<(String, u32, u32), (i64, i64, u64)>>;

fn open_epoch_held(
    held: &HeldEpochs,
    tz: &str,
    hour: u32,
    at: u64,
    days_after: u32,
    date: &dyn Fn(&[&str]) -> Result<String, String>,
) -> Result<u64, String> {
    let key = (tz.to_string(), hour, days_after);
    if let Some(&(_, _, epoch)) = held
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&key)
        .filter(|(from, to, _)| (*from..*to).contains(&(at as i64)))
    {
        return Ok(epoch);
    }
    let epoch_of = |when: String| -> Result<i64, String> {
        date(&["-d", &when, "+%s"])?
            .parse()
            .map_err(|_| format!("date gave no epoch for TZ={tz}"))
    };
    let day = date(&["-d", &format!("@{at}"), "+%F"])?;
    let (from, to) = (
        epoch_of(format!("{day} 00:00"))?,
        epoch_of(format!("{day} 00:00 1 day"))?,
    );
    let epoch = u64::try_from(epoch_of(format!("{day} {hour:02}:00 {days_after} day"))?)
        .map_err(|_| format!("date gave a negative epoch for TZ={tz}"))?;
    held.lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(key, (from, to, epoch));
    Ok(epoch)
}

#[cfg(test)]
mod cr_cadence_tests {
    use super::*;
    use cr::record::{self, Kind, Review, State};

    const LA: &str = "America/Los_Angeles";
    const LATE: u64 = 1_795_159_800; // 2026-11-19 23:30 PST, which is already the 20th in UTC
    const SEVEN_NEXT_MORNING: u64 = 1_795_186_800; // 2026-11-20 07:00 PST
    const SMALL_HOURS: u64 = 1_795_086_000; // 2026-11-19 03:00 PST

    fn world(run: &Path, tz: &str, hour: &str) -> World {
        World {
            run_dir: run.into(),
            cr_tz: tz.into(),
            cr_open_hour: hour.into(),
            ..World::default()
        }
    }

    fn scheduled(run: &Path, state: State, closed_at: Option<u64>) {
        let unit = cr::units::Unit {
            id: "u".into(),
            kind: cr::units::Kind::Module,
            files: vec![],
            title: "t".into(),
        };
        let n = record::allocate(run).unwrap();
        let r = Review {
            number: n,
            kind: Kind::Scheduled,
            state,
            source_repo: "s".into(),
            source_sha: "c".into(),
            collection: None,
            url: None,
            unit,
            sealed_sha256: None,
            staged_at: 0,
            opened_at: None,
            published_at: None,
            closed_at,
        };
        record::save(run, &r).unwrap();
    }

    fn counting_date(
        asked: &std::cell::Cell<u32>,
    ) -> impl Fn(&[&str]) -> Result<String, String> + '_ {
        move |args| {
            asked.set(asked.get() + 1);
            let when = args[1];
            Ok(match args[2] {
                "+%F" => if when.trim_start_matches('@').parse::<u64>().unwrap() < 86_400 {
                    "1970-01-01"
                } else {
                    "1970-01-02"
                }
                .to_string(),
                _ => {
                    let day = if when.starts_with("1970-01-01") {
                        0
                    } else {
                        86_400
                    };
                    let hour: u64 = when.get(11..13).unwrap().parse().unwrap();
                    let next = if when.ends_with("1 day") { 86_400 } else { 0 };
                    (day + hour * 3600 + next).to_string()
                }
            })
        }
    }

    #[test_id(tkr5kyh)]
    #[test]
    fn an_open_epoch_is_asked_of_date_once_per_local_day_and_again_after_midnight() {
        let (held, asked) = (HeldEpochs::default(), std::cell::Cell::new(0));
        let date = counting_date(&asked);
        let open = |at: u64| open_epoch_held(&held, "Z", 7, at, 1, &date).unwrap();
        assert_eq!(open(100), 86_400 + 7 * 3600);
        let first = asked.get();
        assert!(first > 0);
        assert_eq!(open(80_000), 86_400 + 7 * 3600);
        assert_eq!(asked.get(), first, "the same local day asks date nothing");
        assert_eq!(open(86_400 + 5), 2 * 86_400 + 7 * 3600);
        assert_eq!(
            asked.get(),
            2 * first,
            "a crossed midnight asks again, once"
        );
    }

    #[test_id(t753hk6)]
    #[test]
    fn a_failing_date_is_not_held_and_is_asked_again() {
        let held = HeldEpochs::default();
        let asked = std::cell::Cell::new(0);
        let failing = |_: &[&str]| -> Result<String, String> {
            asked.set(asked.get() + 1);
            Err("no date".into())
        };
        assert!(open_epoch_held(&held, "Z", 7, 100, 0, &failing).is_err());
        assert!(open_epoch_held(&held, "Z", 7, 100, 0, &failing).is_err());
        assert_eq!(asked.get(), 2);
    }

    fn due(w: &World, input: &str) -> u64 {
        serde_json::from_str::<cr_cadence::Snapshot>(&w.cr_cadence_snapshot(input).unwrap())
            .unwrap()
            .due_at
    }

    #[test_id(tftq9pf)]
    #[test]
    fn the_world_snapshot_names_the_staged_scheduled_review_as_the_blocker_and_none_once_it_closes()
    {
        let t = testkit::TempDir::new("cr-cadence-blocker");
        scheduled(t.path(), State::Staged, None);
        let snap = |w: &World| {
            serde_json::from_str::<cr_cadence::Snapshot>(&w.cr_cadence_snapshot("").unwrap())
                .unwrap()
        };
        assert_eq!(
            snap(&world(t.path(), LA, "7")).blocker,
            Some((1, State::Staged))
        );
        record::set_state(t.path(), 1, State::Closed, 5).unwrap();
        assert_eq!(snap(&world(t.path(), LA, "7")).blocker, None);
    }

    #[test_id(tilri32)]
    #[test]
    fn a_review_closed_at_half_past_eleven_local_is_due_the_next_days_open_hour() {
        let t = testkit::TempDir::new("cr-cadence-late");
        scheduled(t.path(), State::Closed, Some(LATE * 1000));
        assert_eq!(due(&world(t.path(), LA, "7"), ""), SEVEN_NEXT_MORNING);
    }

    #[test_id(thbagur)]
    #[test]
    fn with_no_scheduled_review_ever_the_first_is_due_the_next_open_hour_after_the_anchor() {
        let t = testkit::TempDir::new("cr-cadence-first");
        let carry = |anchor| {
            serde_json::to_string(&cr_cadence::Carry {
                anchor: Some(anchor),
                ..Default::default()
            })
            .unwrap()
        };
        let w = world(t.path(), LA, "7");
        assert_eq!(
            (due(&w, &carry(LATE)), due(&w, &carry(SMALL_HOURS))),
            (SEVEN_NEXT_MORNING, SEVEN_NEXT_MORNING - 86_400)
        );
    }

    #[test_id(tax06qy)]
    #[test]
    fn an_unset_zone_or_a_bad_hour_fails_naming_its_key() {
        let t = testkit::TempDir::new("cr-cadence-unset");
        assert!(world(t.path(), "", "7")
            .cr_cadence_snapshot("")
            .unwrap_err()
            .contains("SPIRA_CR_TZ"));
        for hour in ["", "24", "seven"] {
            assert!(
                world(t.path(), LA, hour)
                    .cr_cadence_snapshot("")
                    .unwrap_err()
                    .contains("SPIRA_CR_OPEN_HOUR"),
                "{hour}"
            );
        }
    }
}

#[cfg(test)]
mod ask_mail_tests {
    use super::*;
    use std::cell::Cell;

    fn mail(bead: &str, subject: &str, default: &str, id: &str) -> String {
        format!("Subject: {subject}\nX-Spira-Default: {default}\nMessage-ID: {id}\nX-Spira-Work-Bead: {bead}\n\nbody\n")
    }

    fn seed(root: &Path) {
        for b in ["a", "b", "c"] {
            for sub in ["new", "cur"] {
                fs::create_dir_all(root.join(b).join(sub)).unwrap();
            }
        }
        let filler = |b: &str, sub: &str, n: usize| {
            for i in 0..n {
                fs::write(
                    root.join(b).join(sub).join(format!("{i:03}")),
                    "Subject: noise\n\nbody\n",
                )
                .unwrap();
            }
        };
        filler("a", "new", 48);
        filler("a", "cur", 50);
        filler("b", "new", 50);
        filler("b", "cur", 50);
        filler("c", "new", 51);
        filler("c", "cur", 47);
        fs::write(
            root.join("a/cur/zz1"),
            mail("sp-one", "first", "d1", "<m1>"),
        )
        .unwrap();
        fs::write(
            root.join("b/new/zz2"),
            mail("sp-one", "second", "d2", "<m2>"),
        )
        .unwrap();
        fs::write(
            root.join("c/new/zz3"),
            mail("sp-two", "other", "d3", "<m3>"),
        )
        .unwrap();
        fs::write(
            root.join("c/cur/zz4"),
            mail("sp-three", "third", "d4", "<m4>"),
        )
        .unwrap();
    }

    fn world(root: &Path) -> World {
        World {
            mail: root.into(),
            lc_socket: root.join("absent.sock"),
            ..World::default()
        }
    }

    #[test_id(tjewpgl)]
    #[test]
    fn the_asks_text_joins_each_held_asks_mails_in_held_order_then_mailbox_order() {
        let t = testkit::TempDir::new("ask-mail-text");
        seed(t.path());
        let w = world(t.path());
        let got = w.ask_text_from(
            "[]".into(),
            ["sp-three", "sp-one"].map(String::from).to_vec(),
            &World::read_mail,
        );
        let want = [
            "[]".to_string(),
            mail("sp-three", "third", "d4", "<m4>"),
            mail("sp-one", "second", "d2", "<m2>"),
            mail("sp-one", "first", "d1", "<m1>"),
        ];
        assert_eq!(got, want.join("\n"));
    }

    #[test_id(ttyywvh)]
    #[test]
    fn mails_by_bead_reads_each_file_once_however_many_beads_are_held() {
        let t = testkit::TempDir::new("ask-mail-reads");
        seed(t.path());
        let w = world(t.path());
        let reads = Cell::new(0usize);
        let counting = |p: &Path| {
            reads.set(reads.get() + 1);
            fs::read_to_string(p).ok()
        };
        let ids: BTreeSet<String> = ["sp-one", "sp-two", "sp-three"].map(String::from).into();
        let got = w.mails_by_bead(&ids, &counting);
        assert_eq!(reads.get(), 300);
        assert_eq!(
            got["sp-one"],
            [
                mail("sp-one", "second", "d2", "<m2>"),
                mail("sp-one", "first", "d1", "<m1>")
            ]
        );
        assert_eq!(got["sp-two"], [mail("sp-two", "other", "d3", "<m3>")]);
        assert_eq!(got["sp-three"], [mail("sp-three", "third", "d4", "<m4>")]);

        reads.set(0);
        for id in &ids {
            w.mails_by_bead(&[id.clone()].into(), &counting);
        }
        assert_eq!(
            reads.get(),
            0,
            "a file unmoved since the first pass is not read again, whichever bead asks"
        );
    }

    struct Fixture {
        dir: testkit::TempDir,
        reads: Cell<usize>,
    }

    impl Fixture {
        fn new() -> Self {
            let dir = testkit::TempDir::new("design-asks-holds");
            let root = dir.path();
            for (n, status) in [
                ("one", "draft"),
                ("two", "approved"),
                ("three", "in-review"),
            ] {
                fs::create_dir_all(root.join("wiki/projects/p/designs")).unwrap();
                fs::write(
                    root.join(format!("wiki/projects/p/designs/{n}.md")),
                    format!("---\nstatus: {status}\nbead: sp-{n}\n---\nbody\n"),
                )
                .unwrap();
            }
            for sub in ["new", "cur"] {
                fs::create_dir_all(root.join("mail/a").join(sub)).unwrap();
            }
            for i in 0..100 {
                let text = match i {
                    10 => mail("sp-one", "first", "d1", "<m1>"),
                    20 => mail("sp-two", "other", "d2", "<m2>"),
                    30 => mail("sp-three", "third", "d3", "<m3>"),
                    _ => "Subject: noise\n\nbody\n".into(),
                };
                fs::write(root.join("mail/a/new").join(format!("{i:03}")), text).unwrap();
            }
            Fixture {
                dir,
                reads: Cell::new(0),
            }
        }

        fn pass(&self) -> design_asks::Snapshot {
            let root = self.dir.path();
            let w = World {
                mail: root.join("mail"),
                wiki: root.into(),
                lc_socket: root.join("absent.sock"),
                ..World::default()
            };
            let counting = |p: &Path| {
                self.reads.set(self.reads.get() + 1);
                fs::read_to_string(p).ok()
            };
            let held = ["sp-one", "sp-two", "sp-three"].map(String::from).to_vec();
            let asks = |read: &Reader<'_>| Ok(w.ask_text_from("[]".into(), held.clone(), read));
            self.reads.set(0);
            serde_json::from_str(&w.design_asks_snapshot_from(&asks, &counting).unwrap()).unwrap()
        }
    }

    #[test_id(t6zwrcr)]
    #[test]
    fn an_ask_read_refused_inside_an_activation_names_when_the_restart_ends() {
        crate::fixture::fixture_config_door();
        let t = testkit::TempDir::new("design-asks-restart");
        fs::create_dir_all(t.path().join("wiki/projects")).unwrap();
        let w = World {
            wiki: t.path().into(),
            run_dir: t.path().into(),
            ..World::default()
        };
        let refuse = |_: &Reader<'_>| Err::<String, String>("Connection refused".into());
        let unread = |_: &Path| None;
        let look = || -> design_asks::Snapshot {
            serde_json::from_str(&w.design_asks_snapshot_from(&refuse, &unread).unwrap()).unwrap()
        };
        assert_eq!(look().restart_ends_at, None, "no activation, no restart");
        release::machine::enter(
            &t.path().join("release"),
            &"a".repeat(40),
            release::machine::ReleaseState::Activated,
            "current switched",
        )
        .unwrap();
        let snap = look();
        assert!(snap.restart_ends_at.is_some(), "{snap:?}");
        assert!(snap
            .failure
            .is_some_and(|f| f.starts_with("the ask store could not be read: ")));
    }

    #[test_id(tgtr8md)]
    #[test]
    fn an_ask_read_refused_after_the_activation_window_closed_names_no_restart() {
        crate::fixture::fixture_config_door();
        let t = testkit::TempDir::new("design-asks-after-restart");
        fs::create_dir_all(t.path().join("wiki/projects")).unwrap();
        let w = World {
            wiki: t.path().into(),
            run_dir: t.path().into(),
            ..World::default()
        };
        let mut old = release::machine::Release::new(&"a".repeat(40));
        old.record(release::machine::ReleaseState::Cut, "cut", 1)
            .unwrap();
        old.record(release::machine::ReleaseState::Accepted, "accepted", 2)
            .unwrap();
        old.record(release::machine::ReleaseState::Published, "published", 3)
            .unwrap();
        old.record(
            release::machine::ReleaseState::Activated,
            "current switched",
            4,
        )
        .unwrap();
        release::machine::save(&t.path().join("release"), &old).unwrap();
        let refuse = |_: &Reader<'_>| Err::<String, String>("Connection refused".into());
        let snap: design_asks::Snapshot = serde_json::from_str(
            &w.design_asks_snapshot_from(&refuse, &|_: &Path| None)
                .unwrap(),
        )
        .unwrap();
        assert_eq!(snap.restart_ends_at, None);
        assert!(snap.failure.is_some());
    }

    #[test_id(tsqpbvk)]
    #[test]
    fn a_second_design_asks_pass_with_nothing_moved_reads_no_file() {
        let f = Fixture::new();
        let first = f.pass();
        assert_eq!(f.reads.get(), 103);
        assert_eq!(first.pages.len(), 3);
        let second = f.pass();
        assert_eq!(f.reads.get(), 0);
        assert_eq!(second, first);
    }

    #[test_id(tkdwmrz)]
    #[test]
    fn a_new_mail_naming_a_held_ask_is_read_and_its_text_is_in_asks() {
        let f = Fixture::new();
        f.pass();
        fs::write(
            f.dir.path().join("mail/a/new/zzz"),
            mail("sp-one", "late", "d9", "<m9>"),
        )
        .unwrap();
        let third = f.pass();
        assert_eq!(f.reads.get(), 1);
        assert!(third.asks.contains("Subject: late"));
    }

    #[test_id(tnhgxcj)]
    #[test]
    fn a_page_whose_status_is_edited_changes_pages() {
        let f = Fixture::new();
        f.pass();
        let page = f.dir.path().join("wiki/projects/p/designs/one.md");
        fs::write(
            &page,
            "---\nstatus: approved\nbead: sp-one\n---\nbody plus more\n",
        )
        .unwrap();
        let third = f.pass();
        assert_eq!(f.reads.get(), 1);
        let one = third
            .pages
            .iter()
            .find(|p| p.rel.ends_with("one.md"))
            .unwrap();
        assert_eq!(one.status, "approved");
    }

    #[test_id(tvbyrfe)]
    #[test]
    fn a_mail_moved_from_new_to_cur_is_not_read_again() {
        let f = Fixture::new();
        let first = f.pass();
        let root = f.dir.path().join("mail/a");
        fs::rename(root.join("new/010"), root.join("cur/010")).unwrap();
        let third = f.pass();
        assert_eq!(f.reads.get(), 0);
        assert_eq!(third, first);
    }

    #[test_id(tuaczpm)]
    #[test]
    fn a_deleted_page_leaves_pages() {
        let f = Fixture::new();
        f.pass();
        fs::remove_file(f.dir.path().join("wiki/projects/p/designs/two.md")).unwrap();
        let third = f.pass();
        assert_eq!(f.reads.get(), 0);
        assert!(third.pages.iter().all(|p| !p.rel.ends_with("two.md")));
        assert_eq!(third.pages.len(), 2);
    }
}

#[cfg(test)]
mod margin_deliver_tests {
    use super::*;
    use crate::sources::smtp::Delivery;
    use crate::watchers::margin_comments::Deliver;
    use cr::record::{self, Kind, Review, State};
    use margin_client::{Anchor, Doc, FakeMargin, Margin};

    const BASE: &str = "http://reader.test";

    struct Fixture {
        dir: testkit::TempDir,
        fake: FakeMargin,
        input: String,
    }

    fn fixture(review: bool) -> Fixture {
        let dir = testkit::TempDir::new("margin-deliver");
        let fake = FakeMargin::default();
        let text: String = (1..=12).map(|n| format!("line {n}\n")).collect();
        let col = fake
            .post_collection(
                "Review of a",
                "cover",
                &[Doc {
                    path: "src/a.rs".into(),
                    kind: "code".into(),
                    text,
                }],
                None,
            )
            .unwrap();
        let anchor = Anchor {
            path: "src/a.rs".into(),
            first: 6,
            last: 7,
        };
        let thread = fake.his_thread(
            &col.id,
            anchor,
            "why is this pair swapped?",
            1_795_000_000_000,
        );
        if review {
            let unit = cr::units::Unit {
                id: "u".into(),
                kind: cr::units::Kind::Module,
                files: vec![],
                title: "t".into(),
            };
            let n = record::allocate(dir.path()).unwrap();
            let r = Review {
                number: n,
                kind: Kind::Scheduled,
                state: State::Open,
                source_repo: "s".into(),
                source_sha: "c".into(),
                collection: Some(col.id.clone()),
                url: None,
                unit,
                sealed_sha256: None,
                staged_at: 0,
                opened_at: None,
                published_at: None,
                closed_at: None,
            };
            record::save(dir.path(), &r).unwrap();
        }
        let input = serde_json::to_string(&Deliver {
            collection: col.id,
            comment: format!("{thread}-0"),
            thread,
            seq: 4,
            batch: vec![4],
            through: 4,
        })
        .unwrap();
        Fixture { dir, fake, input }
    }

    fn deliver(f: &Fixture) -> Result<String, String> {
        let mail_root = f.dir.path().join("mail");
        let delivery = Delivery {
            run_dir: f.dir.path().into(),
            home: f.dir.path().into(),
            mail_root,
            mute: false,
        };
        World {
            run_dir: f.dir.path().into(),
            ..World::default()
        }
        .margin_deliver_with(&f.fake, BASE, &delivery, &f.input)
    }

    fn mailbox(f: &Fixture) -> Vec<String> {
        let new = f.dir.path().join("mail/concierge/new");
        let mut files: Vec<_> = fs::read_dir(new)
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| fs::read_to_string(e.path()).unwrap())
            .collect();
        files.sort();
        files
    }

    #[test_id(t5j29kn)]
    #[test]
    fn a_comment_on_a_review_lands_once_in_the_concierge_mailbox_with_its_source_and_the_cr_reply_command(
    ) {
        let f = fixture(true);
        assert_eq!(
            deliver(&f).unwrap(),
            format!("comment {}-0 delivered", "col1-his0")
        );
        let mail = mailbox(&f);
        assert_eq!(mail.len(), 1);
        let m = &mail[0];
        assert!(
            m.contains("Subject: margin: Review of a — src/a.rs:6-7\n"),
            "{m}"
        );
        assert!(
            m.contains("Message-ID: <margin-comment-col1-his0-0@spira>\n")
                && m.contains("From: Operator <operator@spira>\n"),
            "{m}"
        );
        assert!(m.contains("why is this pair swapped?"), "{m}");
        assert!(
            m.contains("     1  line 1\n")
                && m.contains(">    6  line 6\n")
                && m.contains(">    7  line 7\n")
                && m.contains("    12  line 12\n"),
            "{m}"
        );
        assert!(!m.contains(">    8  line 8"), "{m}");
        assert!(
            m.contains("cr reply --review 001 --thread col1-his0 < reply.txt"),
            "{m}"
        );
        assert_eq!(
            deliver(&f).unwrap(),
            "comment col1-his0-0 already delivered"
        );
        assert_eq!(mailbox(&f).len(), 1, "a second run delivers nothing new");
        assert_eq!(
            crate::sources::margin_changed::resume_point(f.dir.path()),
            4
        );
    }

    #[test_id(t2j5z84)]
    #[test]
    fn the_thread_so_far_and_the_reader_url_stand_in_when_no_review_holds_the_collection() {
        let f = fixture(false);
        f.fake.reply_as(
            "col1-his0",
            &FakeMargin::agent_author(),
            "it is deliberate",
            1_795_000_100_000,
        );
        f.fake.reply_as(
            "col1-his0",
            "ryan",
            "then say so in a comment",
            1_795_000_200_000,
        );
        let d: Deliver = serde_json::from_str(&f.input).unwrap();
        let input = serde_json::to_string(&Deliver {
            comment: "col1-his0-r2".into(),
            ..d
        })
        .unwrap();
        let f = Fixture { input, ..f };
        deliver(&f).unwrap();
        let m = &mailbox(&f)[0];
        assert!(m.contains("then say so in a comment"), "{m}");
        assert!(
            m.contains("Thread so far:")
                && m.contains("concierge at 2026-")
                && m.contains("it is deliberate"),
            "{m}"
        );
        assert!(
            m.contains(&format!("{BASE}/c/col1#col1-his0-r2")) && !m.contains("cr reply"),
            "{m}"
        );
    }

    #[test_id(tkozu7k)]
    #[test]
    fn a_publish_replayed_for_a_review_that_is_no_longer_open_runs_no_cr() {
        let f = fixture(true);
        record::set_state(f.dir.path(), 1, State::Closed, 5).unwrap();
        let input = serde_json::to_string(&crate::watchers::margin_comments::Publish {
            collection: "col1".into(),
            seq: 2,
            batch: vec![2],
            through: 2,
        })
        .unwrap();
        let w = World {
            run_dir: f.dir.path().into(),
            ..World::default()
        };
        assert_eq!(
            w.margin_publish(None, &input).unwrap(),
            "review 001 is closed; nothing to unseal"
        );
    }

    #[test_id(t9q2xyo)]
    #[test]
    fn a_published_collection_no_review_holds_is_not_a_code_review() {
        let t = testkit::TempDir::new("margin-publish");
        let input = serde_json::to_string(&crate::watchers::margin_comments::Publish {
            collection: "other".into(),
            seq: 2,
            batch: vec![2],
            through: 2,
        })
        .unwrap();
        let w = World {
            run_dir: t.path().into(),
            ..World::default()
        };
        assert_eq!(w.margin_publish(None, &input).unwrap(), "not a code review");
        assert_eq!(crate::sources::margin_changed::resume_point(t.path()), 2);
    }

    fn design_fixture() -> Fixture {
        let f = fixture(false);
        let rec = design_review::Record {
            page: "wiki/projects/p/designs/d.md".into(),
            collection: "col1".into(),
            document: "col1-d1".into(),
            version: 1,
            url: format!("{BASE}/c/col1"),
            sha256: "x".into(),
            state: "open".into(),
            posted_at_ms: 1_795_000_000_000,
        };
        let path = f.dir.path().join("design-review");
        fs::create_dir_all(&path).unwrap();
        fs::write(path.join("p.json"), serde_json::to_string(&rec).unwrap()).unwrap();
        f
    }

    #[test_id(tdm0001)]
    #[test]
    fn a_comment_on_a_design_page_names_the_design_review_reply_line_and_the_design_subject() {
        let f = design_fixture();
        deliver(&f).unwrap();
        let m = &mailbox(&f)[0];
        assert!(
            m.contains("Subject: margin: design wiki/projects/p/designs/d.md — src/a.rs:6-7\n"),
            "{m}"
        );
        assert!(m.contains("design-review reply --page wiki/projects/p/designs/d.md --thread col1-his0 < reply.txt"), "{m}");
    }

    #[test_id(tdm0002)]
    #[test]
    fn a_design_publish_mails_the_concierge_once_with_the_count_of_his_threads() {
        let f = design_fixture();
        let w = World {
            run_dir: f.dir.path().into(),
            ..World::default()
        };
        let anchor = margin_client::Anchor {
            path: "src/a.rs".into(),
            first: 1,
            last: 1,
        };
        f.fake
            .thread_by("col1", anchor, &FakeMargin::agent_author(), "mine", 2);
        let ports = || {
            Ok((
                Box::new(f.fake.clone()) as Box<dyn Margin>,
                Delivery {
                    run_dir: f.dir.path().into(),
                    home: f.dir.path().into(),
                    mail_root: f.dir.path().join("mail"),
                    mute: false,
                },
            ))
        };
        let input = serde_json::to_string(&crate::watchers::margin_comments::Publish {
            collection: "col1".into(),
            seq: 9,
            batch: vec![9],
            through: 9,
        })
        .unwrap();
        assert_eq!(
            w.margin_publish_with(&ports, &input).unwrap(),
            "design wiki/projects/p/designs/d.md publish mailed"
        );
        assert_eq!(
            w.margin_publish_with(&ports, &input).unwrap(),
            "design wiki/projects/p/designs/d.md publish already mailed"
        );
        assert_eq!(
            crate::sources::margin_changed::resume_point(f.dir.path()),
            9
        );
        let mail = mailbox(&f);
        assert_eq!(mail.len(), 1);
        let m = &mail[0];
        assert!(m.contains("Message-ID: <margin-publish-col1-1@spira>\n") && m.contains("Subject: margin: design wiki/projects/p/designs/d.md — his pass is published\n"), "{m}");
        assert!(
            m.contains("His threads on version 1: 1\n") && m.contains("http://reader.test/c/col1"),
            "{m}"
        );
    }
}

#[cfg(test)]
mod moot_facts_tests {
    use super::*;

    #[test_id(t17ap1g)]
    #[test]
    fn only_an_ask_with_a_finished_item_or_an_approved_page_is_moot() {
        let wiki = testkit::TempDir::new("moot-facts");
        let designs = wiki.path().join("wiki/projects/zed/designs");
        fs::create_dir_all(&designs).unwrap();
        fs::write(designs.join("yes.md"), "---\nstatus: approved\n---\nbody\n").unwrap();
        fs::write(
            designs.join("no.md"),
            "---\nstatus: draft\n---\nstatus: approved\n",
        )
        .unwrap();
        let ask = |id: &str, labels: &[&str], description: &str| serde_json::json!({"id": id, "labels": labels, "description": description});
        let rows = [
            ask("sp-1", &["needs-x", "work-bead:sp-w"], "why"),
            ask("sp-2", &["work-bead:sp-r"], "why"),
            ask("sp-3", &[], "brain: wiki/projects/zed/designs/yes.md."),
            ask("sp-4", &[], "see (wiki/projects/zed/designs/no.md)"),
            ask("sp-5", &[], "wiki/projects/zed/designs/gone.md"),
        ];
        let states = [("sp-w", "LANDED"), ("sp-r", "WORKING")]
            .map(|(i, s)| (i.to_string(), s.to_string()))
            .into();
        let read = |rel: &Path| fs::read_to_string(wiki.path().join(rel)).ok();
        let want = [
            ("sp-1", "its item sp-w is LANDED"),
            (
                "sp-3",
                "its design wiki/projects/zed/designs/yes.md is status approved",
            ),
        ];
        assert_eq!(
            moot_facts(&rows, &states, &read),
            want.map(|(i, f)| (i.to_string(), f.to_string()))
        );
    }
}

#[cfg(test)]
mod asks_snapshot_tests {
    use super::*;

    /// A world whose lifecycle socket lists two open asks and answers `list --ids` with `states`.
    fn world(dir: &testkit::TempDir, states: Option<&'static str>) -> World {
        let wiki = dir.path().join("brain");
        fs::create_dir_all(wiki.join("wiki/projects/zed/designs")).unwrap();
        fs::write(
            wiki.join("wiki/projects/zed/designs/yes.md"),
            "---\nstatus: approved\n---\n",
        )
        .unwrap();
        let sock = dir.path().join(if states.is_some() {
            "up.sock"
        } else {
            "down.sock"
        });
        let listener = std::os::unix::net::UnixListener::bind(&sock).unwrap();
        std::thread::spawn(move || {
            runtime::socket::answer(&listener, &|argv| {
                match (argv.first().map(String::as_str), argv.get(1).map(String::as_str), states) {
                (Some("plan"), Some("items"), _) => Ok(r#"{"items":[{"id":"sp-1","labels":["work-bead:sp-w","work-bead:"],"description":""},{"id":"sp-3","labels":[],"description":"brain: wiki/projects/zed/designs/yes.md"}]}"#.into()),
                (Some("list"), Some("--ids"), Some(rows)) if argv.get(2).map(String::as_str) == Some("sp-w") => Ok(rows.into()),
                _ => Err(runtime::RuntimeError::new("the store cannot answer")),
            }
            })
        });
        World {
            lc_socket: sock,
            wiki,
            ask_label: "needs-x".into(),
            ..World::default()
        }
    }

    #[test_id(ttla3sp)]
    #[test]
    fn the_snapshot_lists_the_open_asks_and_the_facts_the_store_and_the_wiki_hold() {
        let dir = testkit::TempDir::new("asks-snapshot");
        let text = world(&dir, Some(r#"[{"bead_id":"sp-w","state":"DROPPED"}]"#))
            .asks_snapshot()
            .unwrap();
        let snap: asks::Snapshot = serde_json::from_str(&text).unwrap();
        assert_eq!(snap.open.iter().collect::<Vec<_>>(), ["sp-1", "sp-3"]);
        let want = [
            ("sp-1", "its item sp-w is DROPPED"),
            (
                "sp-3",
                "its design wiki/projects/zed/designs/yes.md is status approved",
            ),
        ];
        assert_eq!(snap.moot, want.map(|(i, f)| (i.to_string(), f.to_string())));
    }

    #[test_id(tl2zyzm)]
    #[test]
    fn item_states_that_cannot_be_read_fail_the_probe() {
        let dir = testkit::TempDir::new("asks-snapshot-down");
        let why = world(&dir, None)
            .asks_snapshot()
            .expect_err("not a snapshot with no facts");
        assert!(why.contains("list"), "{why}");
    }
}
