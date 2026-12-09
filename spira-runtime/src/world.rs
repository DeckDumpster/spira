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
use crate::review_topics::{self, SayReview};
use crate::watchers::asks;
use crate::watchers::bead_sweep::{self, Bead, Repair, Repaired, Reservation, Row, Stop};
use crate::watchers::brain_dirty;
use crate::watchers::cr_cadence;
use crate::watchers::deploy_verdict::{self, DeployRun, RepoObs};
use crate::watchers::design_asks::{self, Page};
use crate::watchers::publish_backlog::{self, Read};
use crate::watchers::reconciler_flow::{
    FlowSnapshot, Params, RepoVelocity, Slots, Stage, Statuses,
};
use crate::watchers::supersede_duty::{self, Act, Held, Reading, Verb};
use crate::watchers::{claim_count, wake_audit};
use crate::wiki_git::{exporter_run, git, git_ok_with, overrides_apply};
use cockpit_ops::resolve::work_beads;

/// The revisions one `event-seq --since` reads, here and in the readiness look.
pub const EVENT_SEQ_SPAN: u64 = 10_000;
/// Ids per `plan items` call when the flow pass reads the live beads' type and labels.
const FLOW_CONTENT_CHUNK: usize = 200;
const REFRESH_FETCH: std::time::Duration =
    std::time::Duration::from_secs(spira_config::repo_admin::FORGE_FETCH_SECS);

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
    /// `SPIRA_OVERRIDES`: where operator override specs are declared.
    pub overrides_dir: PathBuf,
    /// Where the cockpit ops document is kept (`spira_config::cockpit_view_dir`); empty without a runtime directory.
    pub cockpit_view_dir: PathBuf,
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
pub use tasks_alert::halt::read_halt;

/// The ancestry test against the checkout `repo` has in the repo map. A commit the checkout
/// does not know is an error, not "not contained".
pub fn repo_ancestor<'a>(
    repo_map: &'a std::path::Path,
    repo: &'a str,
) -> impl Fn(&str, &str) -> Result<bool, String> + 'a {
    move |commit, release| ancestor_in(&crate::tasks::e::watch_transitions::repo_root(repo_map, repo)?, commit, release)
}

/// `git merge-base --is-ancestor commit of` in the checkout at `root`.
pub fn ancestor_in(root: &str, commit: &str, of: &str) -> Result<bool, String> {
    match crate::wiki_git::git(
        std::path::Path::new(root),
        &["merge-base", "--is-ancestor", commit, of],
    )? {
        (Some(0), _) => Ok(true),
        (Some(1), _) => Ok(false),
        (code, _) => Err(format!(
            "git merge-base --is-ancestor {commit} {of} exited {code:?}"
        )),
    }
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

    /// Publishes one comment of the operator's in the reader on its review's topic, read through the configured reader.
    pub fn margin_deliver(&self, say: SayReview, input: &str) -> Result<String, String> {
        let margin =
            margin_client::HttpMargin::configured(|k: &str| spira_config::process::cfg(k))?;
        self.margin_deliver_with(&margin, &margin.base, say, input)
    }

    /// [`Self::margin_deliver`] over `margin`, whose address `base` links a collection neither `cr` nor `design-review` posted.
    pub fn margin_deliver_with(
        &self,
        margin: &dyn margin_client::Margin,
        base: &str,
        say: SayReview,
        input: &str,
    ) -> Result<String, String> {
        use crate::watchers::margin_comments::Deliver;
        let d: Deliver =
            serde_json::from_str(input).map_err(|e| format!("margin.deliver: bad input: {e}"))?;
        let (topic, value) = review_topics::comment(margin, base, &self.run_dir, &d)?;
        say(&topic, &value)?;
        crate::sources::margin_changed::record_done(&self.run_dir, d.seq, &d.batch, d.through)?;
        Ok(format!("comment {} published on {topic}", d.comment))
    }

    /// Runs `cr unseal` for the open review holding the published collection; `cr` refuses any other state, so a replay skips it.
    pub fn margin_publish(&self, say: SayReview, input: &str) -> Result<String, String> {
        self.margin_publish_with(
            &|| {
                let margin =
                    margin_client::HttpMargin::configured(|k: &str| spira_config::process::cfg(k))?;
                Ok(Box::new(margin))
            },
            say,
            input,
        )
    }

    /// [`Self::margin_publish`] with the reader a design collection needs, built only when one is.
    pub fn margin_publish_with(
        &self,
        reader: &dyn Fn() -> Result<Box<dyn margin_client::Margin>, String>,
        say: SayReview,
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
            None => match design {
                Some(d) if d.state != "open" => {
                    format!("design {} is {}; nothing to publish", d.page, d.state)
                }
                Some(d) => review_topics::design_published(reader()?.as_ref(), say, &d)?,
                None => "not a code review".to_string(),
            },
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

    fn steward_change<T>(
        &self,
        run: impl FnOnce(&crate::watchers::steward_change::Looking) -> Result<T, String>,
    ) -> Result<T, String> {
        let client = spira_store::lc_call::LcClient::socket(&self.lc_socket);
        run(&crate::watchers::steward_change::Looking {
            lc: &client,
            run: &self.run_dir,
            repo_of: &bead::steward::checkout_of,
            allowed_secs: spira_config::process::cfg_parse("SPIRA_STEWARD_DEADLINE_SECS")?,
            now_secs: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_secs() as i64),
        })
    }

    pub fn steward_change_observe(
        &self,
        asked: &crate::watchers::steward_change::Asked,
    ) -> Result<String, String> {
        self.steward_change(|at| crate::watchers::steward_change::observe(asked, at))
    }

    pub fn steward_change_act(&self, input: &str) -> Result<String, String> {
        use crate::watchers::steward_change::{act, count_landed, Action, NAME};
        let action: Action =
            serde_json::from_str(input).map_err(|e| format!("steward-change input: {e}"))?;
        let sink =
            spira_otel::metrics::MetricsSink::for_component(self.metrics_endpoint.as_deref(), NAME);
        self.steward_change(|at| {
            act(&action, at, &|product, captures| {
                count_landed(&sink, product, captures)
            })
        })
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
    pub fn overrides_apply(&self, held: &crate::wiki_git::Held) -> Result<String, String> {
        overrides_apply(&self.overrides_dir, held)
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
        let ancestor = repo_ancestor(&self.repo_map, &p.release_repo);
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
            ancestor_in(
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
use tasks_sentinel::hold_review::{manual_hold_of, manual_raises};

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





