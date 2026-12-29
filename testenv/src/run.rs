//! The pipeline (DESIGN.md §4): resolve, acquire the worktree, select, key, consult the
//! cache, build, stand up the container, install, run, record, judge, tear down. Every exit
//! goes through [`Finish`], which is printed as the final `VERDICT` line.

use crate::batch::{self, now_epoch, BatchCfg, Hooks};
use crate::build::{artifacts_dir, profile_dir, BuildError, Builder};
use crate::cap;
use crate::cli::{Invocation, RunArgs, SuitesArg};
use crate::fixture::{Fixtures, Provision, Session, SetupFault, WORKSPACE};
use crate::foreign;
use crate::load;
use crate::phase::{RunEvent, RunLog};
use crate::prebuilt::{self, Prebuilt};
use crate::record::{suite_line, Mode, Producer, ResultRecord, Status};
use crate::runtime::{cancelled, ContainerRuntime, RC_DEADLINE};
use crate::schedule::{self, Job, MaxparInputs};
use crate::selection;
use crate::settings::Settings;
use crate::suite::{SuiteHeaders, SuiteState};
use crate::telemetry::Subject;
use crate::timing::{self, RoundPhaseRow, SuiteTimingRow};
use crate::util::{self, git, iso_utc};
use crate::verdict::{self, CacheDecision, KeyInputs, Verdict, VerdictFile};
use crate::warm;
use crate::worktree;
use spira_config::admission;
use spira_config::bounded::Counted as _;
use spira_config::check_policy::CheckPolicy;
use spira_config::SpiraToml;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::process::Stdio;
use std::time::{Duration, Instant};

/// Why the unit script shares the box with no suite: the cap stands still while it compiles,
/// and would stop metering whatever ran beside it.
const UNIT_ALONE: &str = "the suite cap stands still while it compiles";

/// The sandbox's program.
fn bwrap() -> String {
    #[cfg(test)]
    if let Some(stand_in) = BWRAP_STAND_IN.with(|b| b.borrow().clone()) {
        return stand_in;
    }
    crate::sandbox::PROGRAM.into()
}

#[cfg(test)]
thread_local! {
    static BWRAP_STAND_IN: std::cell::RefCell<Option<String>> = const { std::cell::RefCell::new(None) };
}

/// Exit code of a run whose every selected suite was skipped: not green, not a harness fault.
pub const RC_EMPTY: i32 = 5;

/// How a run ended; rendered as the last stdout line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Finish {
    pub rc: i32,
    pub ran: usize,
    pub red: usize,
    pub reason: Option<&'static str>,
    pub cached: Option<Box<str>>,
    pub selected_none: bool,
    /// `--deadline` runs that reached the suite phase: (deferred count, deadline secs).
    /// Renders ` deferred=<d> (deadline <S>s)` on GREEN and RED; None renders nothing (D7).
    pub deferred: Option<(u32, u32)>,
    /// Renders ` skipped=<n>` on GREEN and RED when > 0.
    pub skipped: usize,
    /// Which container session a setup fault came from (`main` or `sim`).
    pub session: Option<&'static str>,
    /// Seconds spent queued for admission slots, and seconds of the run itself, from `run`.
    pub timing: Option<Box<(u64, u64)>>,
    /// Behind one pointer, so a `Finish` stays small enough to be an `Err`.
    pub named: Option<Box<Named>>,
}

/// What the verdict line names.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Named {
    /// On RED: the first red suite and the case it stopped at, from its `.tap.json`.
    pub first_red: Option<String>,
    /// The tests needing a container backend that the run left out, comma-separated.
    pub not_run: Option<String>,
}

impl Named {
    pub fn boxed(first_red: Option<String>, not_run: Option<String>) -> Option<Box<Named>> {
        (first_red.is_some() || not_run.is_some()).then(|| Box::new(Named { first_red, not_run }))
    }
}

impl Finish {
    fn fault(rc: i32, reason: &'static str, ran: usize) -> Self {
        Finish {
            rc,
            ran,
            red: 0,
            reason: Some(reason),
            cached: None,
            selected_none: false,
            deferred: None,
            skipped: 0,
            session: None,
            timing: None,
            named: None,
        }
    }
    fn in_session(self, session: &'static str) -> Self {
        Finish {
            session: Some(session),
            ..self
        }
    }
    pub(crate) fn green(ran: usize) -> Self {
        Finish {
            rc: 0,
            ran,
            red: 0,
            reason: None,
            cached: None,
            selected_none: false,
            deferred: None,
            skipped: 0,
            session: None,
            timing: None,
            named: None,
        }
    }
    fn empty(skipped: usize) -> Self {
        Finish {
            rc: RC_EMPTY,
            skipped,
            ..Finish::green(0)
        }
    }
    fn nothing() -> Self {
        Finish {
            rc: 0,
            ran: 0,
            red: 0,
            reason: None,
            cached: None,
            selected_none: true,
            deferred: None,
            skipped: 0,
            session: None,
            timing: None,
            named: None,
        }
    }

    /// The verdict word and, for a fault, its reason: what the run's event record keeps.
    pub fn verdict_parts(&self) -> (String, String, Option<String>) {
        match self.rc {
            0 => ("GREEN".into(), "-".into(), None),
            1 => ("RED".into(), "-".into(), None),
            RC_EMPTY => ("EMPTY".into(), "-".into(), None),
            _ => (
                "FAULT".into(),
                self.reason.unwrap_or("harness").into(),
                self.session.map(String::from),
            ),
        }
    }

    pub fn verdict_line(&self) -> String {
        self.verdict_line_filtered(None)
    }

    /// The verdict line of a run held to `--tests`, which names the filter so a filtered green
    /// is never read as a full one.
    pub fn verdict_line_filtered(&self, tests: Option<&str>) -> String {
        let deferred = self
            .deferred
            .map(|(d, secs)| format!(" deferred={d} (deadline {secs}s)"))
            .unwrap_or_default();
        let skipped = if self.skipped > 0 {
            format!(" skipped={}", self.skipped)
        } else {
            Default::default()
        };
        let tests = tests.map(|t| format!(" tests={t}")).unwrap_or_default();
        let timing = self
            .timing
            .as_deref()
            .map(|(w, r)| format!(" slot_wait={w}s suite={r}s"))
            .unwrap_or_default();
        let not_run = self
            .named
            .as_deref()
            .and_then(|n| n.not_run.as_deref())
            .map(|n| format!(" not_run={n}"))
            .unwrap_or_default();
        let tests = format!("{tests}{timing}{not_run}");
        match self.rc {
            0 => {
                let mut s = format!("VERDICT GREEN ran={}", self.ran);
                if let Some(w) = &self.cached {
                    s.push_str(&format!(" cached={w}"));
                }
                if self.selected_none {
                    s.push_str(" selected=0");
                }
                s.push_str(&deferred);
                s.push_str(&skipped);
                s.push_str(&tests);
                s
            }
            1 => format!(
                "VERDICT RED ran={} red={}{deferred}{skipped}{tests}{}",
                self.ran,
                self.red,
                self.named.as_deref().and_then(|n| n.first_red.as_deref()).map(|c| format!(" first={c}")).unwrap_or_default()
            ),
            RC_EMPTY => format!(
                "VERDICT EMPTY rc={RC_EMPTY} ran={} skipped={}{tests} — all {} selected suites skipped, nothing was tested",
                self.ran, self.skipped, self.skipped
            ),
            rc => format!(
                "VERDICT FAULT rc={rc} ran={} reason={}{}{tests}",
                self.ran,
                self.reason.unwrap_or("harness"),
                self.session.map(|s| format!(" session={s}")).unwrap_or_default()
            ),
        }
    }
}

/// `<suite>: case <n> <name> at <file>:<line>` for the first of `reds` whose `.tap.json` names a
/// failing case; `None` when none does (a timeout, a crash before the first assertion).
fn first_red_case(results: &Path, reds: &[String]) -> Option<String> {
    reds.iter().find_map(|suite| {
        let text = fs::read_to_string(results.join(format!("{suite}.tap.json"))).ok()?;
        let tap: crate::tap::TapSummary = serde_json::from_str(&text).ok()?;
        Some(format!("{suite}: {}", tap.first_failure()?))
    })
}

/// The harness copy this binary belongs to: its `spira/` holds the helper scripts.
#[derive(Debug, Clone)]
pub struct Harness {
    pub root: PathBuf,
}

impl Harness {
    pub fn script(&self, name: &str) -> PathBuf {
        self.root.join("spira").join(name)
    }

    /// A compiled binary this release ships at `bin/<name>` — resolved the same way a suite
    /// itself finds it (bare name, launcher PATH = `bin/` first). Used for identity hashing:
    /// `read_file_bytes` on this path, not a hardcoded guess at where cargo put a debug build.
    pub fn bin(&self, name: &str) -> PathBuf {
        self.root.join("bin").join(name)
    }

    /// SPIRA_TESTENV_HARNESS, else the nearest ancestor of the executable that holds
    /// [`crate::container::HARNESS_MARKER`] (a checkout's `target/<p>/testenv`, a release's
    /// `bin/testenv`).
    pub fn locate(env: &dyn Fn(&str) -> Option<String>) -> Option<Harness> {
        if let Some(r) = env("SPIRA_TESTENV_HARNESS").filter(|v| !v.is_empty()) {
            return Some(Harness {
                root: PathBuf::from(r),
            });
        }
        let exe = std::env::current_exe().ok()?;
        let exe = fs::canonicalize(&exe).unwrap_or(exe);
        exe.ancestors()
            .skip(1)
            .find(|d| d.join(crate::container::HARNESS_MARKER).is_file())
            .map(|d| Harness {
                root: d.to_path_buf(),
            })
    }
}

pub const FIXTURE_FAULT_FILE: &str = "fixture-fault.out";

/// First line `FIXTURE-FAULT: <step> rc=<n>: <message>`, then the step's output tail, as the fixture logged it.
fn append_fixture_fault(results: &Path, text: &str) {
    if let Ok(mut f) = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(results.join(FIXTURE_FAULT_FILE))
    {
        let _ = f.write_all(text.as_bytes());
    }
}

pub fn fixture_fault_text(session: &str, message: &str, reason: &str, steps: &str) -> String {
    let head = steps
        .lines()
        .next()
        .and_then(|l| l.strip_suffix(" output tail:"))
        .unwrap_or(reason);
    format!("FIXTURE-FAULT: {head} ({session} session): {message}\n{steps}\n")
}

pub type PolicyReader<'a> = dyn Fn(&str) -> Result<Option<CheckPolicy>, String> + Sync + 'a;

/// What a run of a registered repository's own tiers is told to run.
enum Entry {
    /// The tree's declaration text.
    Tree(String),
    /// The operator's policy, whose fixtures matched their digests when the run began.
    Policy(CheckPolicy),
}

impl Entry {
    /// Whether the run's checks are under the offline isolation profile.
    fn offline(&self) -> bool {
        matches!(self, Entry::Policy(p) if p.isolation.is_some())
    }
}

pub struct Deps<'a> {
    pub rt: &'a dyn ContainerRuntime,
    /// Where a foreign tier that declares `needs` runs.
    pub tier_host: &'a dyn crate::tierhost::TierHost,
    pub builder: &'a dyn Builder,
    pub harness: Harness,
    pub env: &'a dyn Fn(&str) -> Option<String>,
    pub config: Option<&'a SpiraToml>,
    /// A registered repository's checkout by name: the repo-map the other tools read, not
    /// only `[repo.*]` in spira.toml.
    pub repo_root: &'a (dyn Fn(&str) -> Option<PathBuf> + Sync),
    /// The check policy the operator registered for a repository: `Err` when it cannot be read,
    /// which is never the same as `Ok(None)`.
    pub policy: &'a PolicyReader<'a>,
    /// Loaded once at the true top level (`main`), per Ryan 2026-10-05: one source of
    /// config. Pure logic (`run`, `report`, `warm_refill`, `warm_sweep`, ...) reads this
    /// field, never the environment or `spira_config::process::cfg` directly — which is
    /// what lets a test drive it per-case with a plain struct literal.
    pub settings: Settings,
    pub stdin: &'a dyn Fn() -> String,
    /// Every stdout line (logs, per-suite lines, helper output, the VERDICT).
    pub out: &'a (dyn Fn(&str) + Sync),
    /// Where owner files live: /tmp, shared with `testenv container` (§12).
    pub owner_dir: PathBuf,
    pub cwd: PathBuf,
    /// Bytes that identify this runner for the batch key (the executable in production).
    pub runner_identity: Vec<u8>,
    /// Spawn the detached refill of warm slot `i` (run dir, the slot's checkout; DESIGN.md §11.2).
    pub warm_refill: &'a (dyn Fn(usize, &Path, &Path) + Sync),
    /// Spawn `testenv warm sweep` detached (DESIGN.md D12): a gate trial never runs the
    /// orphan sweep on its critical path.
    pub spawn_sweep: &'a (dyn Fn(&Path) + Sync),
    /// This executable: linked into the worktree as the in-container setup runner (§11.4).
    pub runner_exe: PathBuf,
    /// The host's 1-minute load average, for load admission.
    pub load1: &'a (dyn Fn() -> Option<f64> + Sync),
    /// How load and slot admission wait between probes.
    pub sleep: &'a (dyn Fn(Duration) + Sync),
}

impl Deps<'_> {
    /// A harness script on this run's PATH (sp-gypjk), or None.
    pub fn which(&self, name: &str) -> Option<PathBuf> {
        crate::util::which_in(&(self.env)("PATH").unwrap_or_default(), name)
    }

    fn log(&self, msg: &str) {
        (self.out)(&format!("{} spira: batch: {msg}", iso_utc(now_epoch())));
    }
}

/// The per-suite lines a cached green replays; the first suite without a parsable record is the `Err`.
fn cached_suite_lines(results: &Path, active: &[String]) -> Result<Vec<String>, String> {
    active
        .iter()
        .map(|n| {
            fs::read_to_string(results.join(format!("{n}.result")))
                .ok()
                .and_then(|t| ResultRecord::parse(&t))
                .map(|rec| suite_line(n, &rec))
                .ok_or_else(|| n.clone())
        })
        .collect()
}

fn prune_results(s: &Settings, own: &str) {
    s.results_retention
        .prune("testenv", &s.results_root, now_epoch(), &|n| n == own);
}

pub(crate) const TESTS_WITHOUT_UNIT_TIER: &str =
    "batch: --tests filters the unit-tests tier, and --suites leaves it out — add unit-tests to --suites, or drop --suites and --tests selects it alone";

fn stderr(msg: &str) {
    eprintln!("{msg}");
}

/// Entry point for a parsed invocation: runs, prints the verdict, returns the exit status.
pub fn execute(inv: Invocation, deps: &Deps) -> i32 {
    match inv {
        Invocation::Report(n) => report(n, deps),
        Invocation::Run(args) if args.share_publish.is_some() => publish_share(&args, deps),
        Invocation::Run(args) => {
            let subject = subject(&args, deps);
            let record = |fin: &Finish| {
                crate::telemetry::push_run_verdict(&deps.settings.otlp_endpoint, fin, &subject)
            };
            // A panic has already printed its VERDICT line from `main`'s hook.
            let fin = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                run(&args, deps, &subject)
            }))
            .unwrap_or_else(|panic| {
                record(&Finish::fault(101, "exit-101", 0));
                std::panic::resume_unwind(panic)
            });
            crate::telemetry::push_finish(
                &crate::telemetry::sink(),
                fin.rc,
                fin.ran,
                fin.red,
                fin.skipped,
                fin.reason,
            );
            (deps.out)(&fin.verdict_line_filtered(subject.tests.as_deref()));
            record(&fin);
            fin.rc
        }
    }
}

fn subject(args: &RunArgs, deps: &Deps) -> Subject {
    let repo = resolve_repo(args.repo.as_deref(), deps).map(|r| r.name);
    Subject {
        repo: repo.unwrap_or_else(|_| args.repo.clone().unwrap_or_default()),
        branch: args.branch.clone(),
        bead: bound_bead(deps).unwrap_or_default(),
        tests: args.tests.as_ref().map(|t| t.join(",")),
        suites: Default::default(),
        sent: Default::default(),
    }
}

/// Finish a kept share: no tier, no checkout, no verdict; a skipped or failed merge is not a failure.
fn publish_share(args: &RunArgs, deps: &Deps) -> i32 {
    let Some(key) = args.share_publish.clone() else {
        return 0;
    };
    let repo = match resolve_repo(args.repo.as_deref(), deps) {
        Ok(r) => r,
        Err(e) => {
            stderr(&e);
            return 0;
        }
    };
    foreign_cache(&deps.settings, &repo.name, deps.rt)
        .shared(Some(foreign::Share { key, keep: false }))
        .publish_share(&|m| deps.log(m));
    0
}

fn foreign_cache(s: &Settings, repo: &str, rt: &dyn ContainerRuntime) -> foreign::Cache {
    foreign::Cache::new(&spira_config::foreign_cache::root(&s.run), repo)
        .bounded(foreign::Bound {
            max_bytes: s.foreign_target_max_gib << 30,
            idle: (s.foreign_target_idle_hours > 0)
                .then(|| Duration::from_secs(s.foreign_target_idle_hours * 3600)),
        })
        .removing_with(rt.tree_remover())
}

fn report(n: usize, deps: &Deps) -> i32 {
    let s = deps.settings.clone();
    let text =
        fs::read_to_string(tsd::family_path(&s.run, timing::SUITE_TIMING)).unwrap_or_default();
    let meds = timing::suite_medians(&text, n.max(1));
    (deps.out)(&serde_json::to_string_pretty(&meds).unwrap_or_else(|_| "[]".into()));
    0
}

struct RepoRef {
    path: PathBuf,
    name: String,
}

fn resolve_repo(arg: Option<&str>, deps: &Deps) -> Result<RepoRef, String> {
    let cfg_repos = deps.config.map(|c| &c.repo);
    let path = match arg {
        Some(a) if a.contains('/') => PathBuf::from(a),
        Some(name) => {
            let p = cfg_repos
                .and_then(|r| r.get(name))
                .map(|r| PathBuf::from(&r.path))
                .or_else(|| (deps.repo_root)(name))
                .ok_or_else(|| format!("batch: cannot find repo {name} in repo-map"))?;
            return Ok(RepoRef {
                path: p,
                name: name.to_string(),
            });
        }
        None => (deps.env)("SPIRA_REPO")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| deps.harness.root.clone()),
    };
    let canon = fs::canonicalize(&path).unwrap_or_else(|_| path.clone());
    let by_map = cfg_repos.and_then(|r| {
        r.iter()
            .find(|(_, s)| {
                fs::canonicalize(&s.path)
                    .map(|p| p == canon)
                    .unwrap_or(false)
            })
            .map(|(n, _)| n.clone())
    });
    let home = || {
        let repo_env = (deps.env)("SPIRA_REPO")?;
        let same = fs::canonicalize(&repo_env)
            .map(|p| p == canon)
            .unwrap_or(false);
        if !same {
            return None;
        }
        deps.config
            .and_then(|c| c.spira.as_ref())
            .and_then(|s| spira_config::said(s.get_str("SPIRA_HOME_REPO")))
    };
    if by_map.is_none() && home().is_none() && !path.join(".git").exists() {
        let home_name = deps
            .config
            .and_then(|c| c.spira.as_ref())
            .and_then(|s| spira_config::said(s.get_str("SPIRA_HOME_REPO")));
        if let Some((n, r)) = home_name.and_then(|n| cfg_repos?.get(&n).map(|r| (n, r))) {
            return Ok(RepoRef {
                path: PathBuf::from(&r.path),
                name: n,
            });
        }
    }
    let by_common = || {
        let out = git(
            &canon,
            &["rev-parse", "--path-format=absolute", "--git-common-dir"],
        )
        .ok()?;
        let common = fs::canonicalize(out.trim()).ok()?;
        let owner = common.parent()?.to_path_buf();
        cfg_repos?
            .iter()
            .find(|(_, s)| {
                fs::canonicalize(&s.path)
                    .map(|p| p == owner)
                    .unwrap_or(false)
            })
            .map(|(n, _)| n.clone())
    };
    let name = by_map.or_else(by_common).or_else(home).unwrap_or_else(|| {
        canon
            .file_name()
            .map(|f| f.to_string_lossy().into_owned())
            .unwrap_or_default()
    });
    Ok(RepoRef { path, name })
}

/// The deny list this run was handed: its file, absolute so it can be mounted, and its rows.
fn handed_deny_list(
    deps: &Deps,
) -> Result<Option<(PathBuf, spira_config::unit_tier::DenyList)>, Finish> {
    use spira_config::unit_tier::{DenyList, DENY_LIST_ENV};
    let Some(path) = (deps.env)(DENY_LIST_ENV).filter(|v| !v.is_empty()) else {
        return Ok(None);
    };
    fs::read_to_string(&path)
        .map_err(|e| e.to_string())
        .and_then(|t| DenyList::parse(&t))
        .and_then(|list| Ok((std::path::absolute(&path).map_err(|e| e.to_string())?, list)))
        .map(Some)
        .map_err(|e| {
            stderr(&format!("batch: {DENY_LIST_ENV} {path}: {e}"));
            Finish::fault(2, "deny-list", 0)
        })
}

/// The revision under test: the repository holding it, its commit and tree, and the worktree
/// checked out at it.
struct Tested<'a> {
    repo: &'a Path,
    commit: &'a str,
    tree: &'a str,
    wt: &'a Path,
}

fn run_foreign(
    args: &RunArgs,
    deps: &Deps,
    entry: &Entry,
    tested: &Tested,
    subject: &Subject,
    started: &std::cell::RefCell<Option<PathBuf>>,
) -> Finish {
    let (s, repo) = (&deps.settings, subject.repo.as_str());
    let (decl, text, source) = match entry {
        Entry::Tree(text) => match foreign::Decl::parse(text) {
            Ok(d) => (d, text.clone(), foreign::DECL.to_string()),
            Err(e) => {
                stderr(&format!("batch: {e}"));
                return Finish::fault(2, "test-entry-invalid", 0);
            }
        },
        Entry::Policy(p) => (
            foreign::Decl::from_policy(p),
            format!("policy {}", p.identity()),
            format!("the check policy of {repo}"),
        ),
    };
    let text = text.as_str();
    let exists = |n: &str| decl.known(n);
    let picked = match &args.suites {
        Some(SuitesArg::List(l)) => selection::from_list(l, &exists),
        Some(SuitesArg::Stdin) => selection::from_lines(&(deps.stdin)(), &exists),
        None => Ok(decl.default_tiers()),
    };
    let tiers = match picked {
        Ok(v) => v,
        Err(selection::UnknownSuite(n)) => {
            stderr(&format!("batch: unknown suite: {n}"));
            stderr(&format!(
                "batch: suite must be a tier declared in {source}: {}",
                decl.tier.keys().cloned().collect::<Vec<_>>().join(", ")
            ));
            return Finish::fault(2, "unknown-suite", 0);
        }
    };
    subject.select(&tiers);
    if tiers.is_empty() {
        deps.log("no suites selected — nothing to do");
        return Finish::nothing();
    }
    let deny = match handed_deny_list(deps) {
        Ok(d) => d,
        Err(fault) => return fault,
    };
    let mut keyed = format!("foreign\n{}\n{text}\n{}", tested.tree, tiers.join(","));
    if let Some((_, list)) = &deny {
        keyed = format!("{keyed}\n{}", list.render());
    }
    let key = verdict::sha256_hex(keyed.as_bytes());
    let results = s.results_root.join(&key);
    prune_results(s, &key);
    if let Err(e) = fs::create_dir_all(&results) {
        stderr(&format!("batch: cannot create {}: {e}", results.display()));
        return Finish::fault(2, "results-dir", 0);
    }
    *started.borrow_mut() = Some(results.clone());
    let isolated = entry.offline().then_some(foreign::Isolated {
        repo: tested.repo,
        commit: tested.commit,
    });
    let images: std::collections::BTreeSet<String> = tiers
        .iter()
        .filter(|t| decl.tier[*t].needs.is_empty())
        .map(|t| decl.image_for(t).to_string())
        .collect();
    let images = images.into_iter().collect::<Vec<_>>();
    let fit = match isolated {
        Some(_) => deps.rt.check_offline(&images, &results),
        None => deps.rt.check_backend(&images, &results),
    };
    if let Err(line) = fit {
        match isolated {
            Some(_) => stderr(&format!("batch: {line}; no check started")),
            None => stderr(&format!("batch: {line}")),
        }
        return Finish::fault(2, "container-backend", 0);
    }
    // A share is warm build state carried between calls, which the profile mounts none of.
    let share = args.share.clone().filter(|_| isolated.is_none());
    if isolated.is_some() && deny.is_some() {
        deps.log("the offline isolation profile mounts no deny list: every test of a check runs");
    }
    let cache = foreign_cache(s, repo, deps.rt).shared(share.clone());
    let cap = args.deadline.or(decl.cap).unwrap_or(foreign::DEFAULT_CAP);
    let t0 = Instant::now();
    let pending = std::sync::Mutex::new(Vec::<String>::new());
    let waited_for = std::sync::Mutex::new(None::<String>);
    let owner = session_owner(deps);
    let runner = foreign::TierRun {
        cache: &cache,
        rt: deps.rt,
        host: deps.tier_host,
        repo,
        decl: &decl,
        tree: tested.wt,
        isolated,
        results: &results,
        key: &key,
        deadline: Some(t0 + Duration::from_secs(cap)),
        log: &|m| {
            if let Some((_, who)) = m.split_once(foreign::WAITING_FOR) {
                *waited_for.lock().unwrap() = Some(who.to_string());
            }
            pending.lock().unwrap().push(m.to_string())
        },
        cores: std::thread::available_parallelism().map_or(1, |n| n.get()),
        concurrent: if share.is_some() { 1 } else { tiers.len() },
        pids_limit: s.pids_limit,
        deny_list: deny.as_ref().map(|(path, _)| path.as_path()),
        session: owner.as_ref().map(|o| (s.run.as_path(), o)),
    };
    let outcomes = runner.run_all(&tiers);
    for m in pending.lock().unwrap().drain(..) {
        deps.log(&m);
    }
    let (mut ran, mut red) = (0, 0);
    let mut fault = None;
    let record = RunLog::begin(&results);
    let handed = s.tier_events.as_deref().map(RunLog::at_file);
    for (t, (o, _)) in tiers.iter().zip(&outcomes) {
        let event = || RunEvent::Suite {
            name: t.clone(),
            status: foreign::tier_status(o).word().into(),
        };
        let handed_on = handed
            .as_ref()
            .map_or(Ok(()), |h| h.append(event(), now_epoch()));
        for e in [record.record(event(), now_epoch()), handed_on]
            .into_iter()
            .filter_map(Result::err)
        {
            stderr(&format!("batch: tier event not recorded: {e}"));
        }
    }
    for (t, (o, secs)) in tiers.iter().zip(outcomes) {
        (deps.out)(&foreign::tier_line(t, o, secs));
        (deps.out)(&cap::log_line(t, &results.join(format!("{t}.log"))));
        if o == foreign::Outcome::Red {
            (deps.out)(&format!("  command ({t}): {}", decl.tier[t].argv.join(" ")));
            let log = fs::read_to_string(results.join(format!("{t}.log"))).unwrap_or_default();
            if let Some(e) = foreign::first_error(&log) {
                (deps.out)(&format!("  first error ({t}): {e}"));
            }
            let tail = foreign::tail(&log, 60);
            if !tail.is_empty() {
                let dir = s.run.join("testenv-evidence");
                let file = dir.join(format!("{repo}-{t}.tail"));
                if fs::create_dir_all(&dir)
                    .and_then(|_| fs::write(&file, &tail))
                    .is_ok()
                {
                    (deps.out)(&format!("  evidence ({t}): {}", file.display()));
                }
                (deps.out)(&format!("  last 60 lines ({t}):"));
                for l in tail.lines() {
                    (deps.out)(&format!("    {l}"));
                }
            }
        }
        match o {
            foreign::Outcome::Pass => ran += 1,
            foreign::Outcome::Red => {
                ran += 1;
                red += 1;
            }
            foreign::Outcome::Fault(reason) => {
                fault.get_or_insert(reason);
            }
        }
    }
    if let Some(reason) = fault {
        if reason == "deadline-suites" {
            (deps.out)(&format!(
                "  over the {cap}s cap after {}s",
                t0.elapsed().as_secs()
            ));
        }
        if reason == "cache-wait" {
            let who = waited_for.lock().unwrap().take().unwrap_or_default();
            (deps.out)(&format!(
                "  the warm cache stayed held for the {cap}s cap by {who}"
            ));
        }
        return Finish::fault(2, reason, ran);
    }
    if red == 0 {
        Finish::green(ran)
    } else {
        Finish {
            rc: 1,
            red,
            ..Finish::green(ran)
        }
    }
}

fn verified(repo: &Path, r: &str) -> bool {
    git(repo, &["rev-parse", "--verify", "-q", r]).is_ok()
}

/// spira_landref's rungs: declared base, origin/HEAD, ask the remote once, the local HEAD
/// branch of a remote-less repository.
fn landref(repo: &RepoRef, deps: &Deps) -> Option<String> {
    landref_configured(repo, deps).or_else(|| {
        let has_cfg = deps
            .config
            .and_then(|c| c.repo.get(&repo.name))
            .and_then(|r| r.base.as_ref())
            .is_some_and(|b| !b.is_empty());
        (!has_cfg && verified(&repo.path, "local/main")).then(|| "local/main".to_string())
    })
}

fn landref_configured(repo: &RepoRef, deps: &Deps) -> Option<String> {
    if let Some(base) = deps
        .config
        .and_then(|c| c.repo.get(&repo.name))
        .and_then(|r| r.base.clone())
        .filter(|b| !b.is_empty())
    {
        return verified(&repo.path, &base).then_some(base);
    }
    let sym = |r: &str| {
        git(&repo.path, &["symbolic-ref", "-q", "--short", r])
            .ok()
            .filter(|v| !v.is_empty() && verified(&repo.path, v))
    };
    if let Some(r) = sym("refs/remotes/origin/HEAD") {
        return Some(r);
    }
    let remotes: Vec<String> = git(&repo.path, &["remote"])
        .unwrap_or_default()
        .lines()
        .map(str::to_string)
        .filter(|l| !l.is_empty())
        .collect();
    if !remotes.is_empty() {
        let remote = if remotes.iter().any(|r| r == "origin") {
            "origin".to_string()
        } else if remotes.len() == 1 {
            remotes[0].clone()
        } else {
            return None;
        };
        git(&repo.path, &["remote", "set-head", &remote, "--auto"]).ok()?;
        return sym(&format!("refs/remotes/{remote}/HEAD"));
    }
    if verified(&repo.path, "local/main") {
        return Some("local/main".to_string());
    }
    sym("HEAD")
}

/// Run a helper script on the host, on testenv's own (launcher-set) PATH; stdout returned,
/// stderr passed on.
fn helper(
    script: &Path,
    args: &[&str],
    extra_env: &[(&str, String)],
    stdin: Option<&str>,
) -> Option<(i32, String)> {
    if !script.is_file() {
        return None;
    }
    // batch-job: part of a testenv trial, which is bounded by the trial deadline, not per call
    let mut cmd = Command::new("bash");
    match spira_config::release_env::child_path_env_for_process() {
        Ok(e) => cmd.envs(e),
        Err(e) => return Some((3, e)),
    };
    cmd.arg(script).args(args).stderr(Stdio::inherit());
    for (k, v) in extra_env {
        cmd.env(k, v);
    }
    cmd.stdin(if stdin.is_some() {
        Stdio::piped()
    } else {
        Stdio::null()
    })
    .stdout(Stdio::piped());
    let mut child = cmd.counted().spawn().ok()?;
    if let (Some(text), Some(mut w)) = (stdin, child.stdin.take()) {
        let _ = w.write_all(text.as_bytes());
    }
    let o = child.wait_with_output().ok()?;
    Some((
        o.status.code().unwrap_or(1),
        String::from_utf8_lossy(&o.stdout).into_owned(),
    ))
}

/// Like `helper`, but runs a compiled binary directly — no `bash` hop — for a Rust-to-Rust
/// call. `None` when the binary is not there (a caller falls back to the script shim).
fn helper_bin(bin: &Path, args: &[&str], extra_env: &[(&str, String)]) -> Option<(i32, String)> {
    if !bin.is_file() {
        return None;
    }
    // batch-job: part of a testenv trial, which is bounded by the trial deadline, not per call
    let mut cmd = Command::new(bin);
    cmd.args(args).stderr(Stdio::inherit());
    for (k, v) in extra_env {
        cmd.env(k, v);
    }
    cmd.stdin(Stdio::null()).stdout(Stdio::piped());
    let child = cmd.counted().spawn().ok()?;
    let o = child.wait_with_output().ok()?;
    Some((
        o.status.code().unwrap_or(1),
        String::from_utf8_lossy(&o.stdout).into_owned(),
    ))
}

/// `gate-diag`'s two callers (below) prefer the compiled binary staged into `artifacts`
/// beside every other crate this workspace builds — a straight Rust-to-Rust call, no `bash`
/// hop — falling back to the `gate-diag.sh` shim (sp-ubw2o) when the binary is not there.
fn gate_diag(
    deps: &Deps,
    artifacts: &Path,
    results_s: &str,
    run_env: &[(&str, String)],
) -> Option<(i32, String)> {
    let bin = artifacts.join("gate-diag");
    let home = deps.harness.root.join("spira");
    let home_s = home.display().to_string();
    helper_bin(&bin, &["--home", &home_s, results_s], run_env)
        .or_else(|| helper(&deps.which("gate-diag.sh")?, &[results_s], run_env, None))
}

/// Holds the container for the batch; tears it down however the run ends.
struct ContainerGuard<'a> {
    session: &'a Session<'a>,
    owner_file: PathBuf,
    /// The batch key's owner file when the container has a name of its own (a warm slot's):
    /// released with the run, whatever happened to the container.
    key_owner: Option<PathBuf>,
    home: PathBuf,
    deps: &'a Deps<'a>,
    /// Set where the run has its verdict: only then may the removal be detached.
    settled: std::cell::Cell<bool>,
    /// The run directory recording this container for a builder session, when it is recorded.
    recorded_in: Option<PathBuf>,
    _held: cap::Holding,
}

impl<'a> ContainerGuard<'a> {
    fn new(
        session: &'a Session<'a>,
        owner_file: PathBuf,
        key_owner: Option<PathBuf>,
        home: PathBuf,
        deps: &'a Deps<'a>,
    ) -> Self {
        let _held = cap::holding(&session.name);
        ContainerGuard {
            session,
            owner_file,
            key_owner,
            home,
            deps,
            settled: std::cell::Cell::new(false),
            recorded_in: None,
            _held,
        }
    }

    fn recorded_in(mut self, run: Option<PathBuf>) -> Self {
        self.recorded_in = run;
        self
    }

    fn settle(self) {
        self.settled.set(true);
    }
}

impl Drop for ContainerGuard<'_> {
    fn drop(&mut self) {
        use crate::fixture::Teardown;
        let mine = fs::read_to_string(&self.owner_file)
            .map(|s| s.trim() == std::process::id().to_string())
            .unwrap_or(false);
        let name = &self.session.name;
        let mut gone = false;
        if mine {
            // A pass removes its container inline: a detached removal cannot be confirmed here.
            let detach = self.settled.get() && self.session.pass_record.is_none();
            match self.session.teardown(detach) {
                Teardown::Detached(reap) => {
                    self.deps.log(&format!(
                        "container {name} renamed {reap}, removed detached (rm -f -t 0); the orphan sweep removes it if that fails"
                    ));
                    gone = true;
                }
                Teardown::Removed => {
                    self.deps
                        .log(&format!("container {name} removed before the verdict"));
                    gone = true;
                }
                Teardown::Survived => self.deps.log(&format!(
                    "container {name} survived teardown — leaving owner file for the orphan sweep"
                )),
            }
        } else {
            self.deps.log(&format!(
                "{name}'s owner file no longer names this run — leaving teardown to its real owner"
            ));
        }
        let _ = fs::remove_dir_all(&self.home);
        forget_if_gone(self.session, self.deps);
        if gone {
            let _ = fs::remove_file(&self.owner_file);
            if let Some(run) = &self.recorded_in {
                spira_config::session_containers::release(run, name);
            }
        }
        if let Some(k) = self.key_owner.as_ref().filter(|k| **k != self.owner_file) {
            let ours = fs::read_to_string(k)
                .map(|s| s.trim() == std::process::id().to_string())
                .unwrap_or(false);
            if ours {
                let _ = fs::remove_file(k);
            }
        }
    }
}

/// The record of `name` for a pass whose home is `pass`, made before the container starts.
fn pass_record(pass: &Path, name: &str, deps: &Deps) -> Result<PathBuf, String> {
    let daemon = deps
        .rt
        .daemon()
        .ok_or("the container runtime names no daemon")?;
    spira_config::pass_fixtures::create(pass, name, std::process::id(), &daemon)
        .map_err(|e| e.to_string())
}

/// Makes sure the pass's record holds the container's ID; a claimed spare, and a container
/// that was already there, had no client to write it.
fn identify(session: &Session, deps: &Deps) -> Result<(), String> {
    use spira_config::pass_fixtures as records;
    let Some(record) = &session.pass_record else {
        return Ok(());
    };
    if records::id(record).map_err(|e| e.to_string())?.is_some() {
        return Ok(());
    }
    let id = deps
        .rt
        .inspect(&session.name, "{{.Id}}")
        .ok_or_else(|| format!("the daemon gives no ID for {}", session.name))?;
    records::set_id(record, &id).map_err(|e| e.to_string())
}

/// Drops the pass's record once the daemon no longer holds its container.
fn forget_if_gone(session: &Session, deps: &Deps) {
    use spira_config::pass_fixtures as records;
    let Some(record) = &session.pass_record else {
        return;
    };
    let gone = match records::id(record) {
        Ok(Some(id)) => deps.rt.gone(&id),
        Ok(None) => deps.rt.gone(&session.name),
        Err(_) => false,
    };
    if !gone {
        deps.log(&format!(
            "{} may still be there — keeping the pass's record of it",
            session.name
        ));
    } else if let Err(e) = records::remove(record) {
        deps.log(&format!("cannot drop the record {}: {e}", record.display()));
    }
}

fn pid_alive(pid: &str) -> bool {
    spira_config::proc_table::exists_named(pid)
}

#[derive(Debug, PartialEq)]
enum SweepPlacement {
    WarmRefill,
    Detached,
}

/// A held warm slot's refill sweeps; any other run spawns the sweep detached (D12), since
/// every podman call of a sweep waits on podman's global locks and cannot be cut.
fn sweep_placement(warm_slot: Option<usize>) -> SweepPlacement {
    match warm_slot {
        Some(_) => SweepPlacement::WarmRefill,
        None => SweepPlacement::Detached,
    }
}

/// Both arms of the orphan sweep: owner file with a dead pid; no owner file and old enough.
fn sweep_orphans(s: &Settings, deps: &Deps) {
    if let Ok(rd) = fs::read_dir(&deps.owner_dir) {
        for e in rd.flatten() {
            let fname = e.file_name().to_string_lossy().into_owned();
            let Some(cname) = fname.strip_suffix(".owner") else {
                continue;
            };
            if !cname.starts_with(&s.orphan_prefix) {
                continue;
            }
            let pid = fs::read_to_string(e.path())
                .unwrap_or_default()
                .trim()
                .to_string();
            if pid.is_empty() || pid_alive(&pid) {
                continue;
            }
            deps.rt.purge(cname);
            let _ = fs::remove_dir_all(deps.owner_dir.join(cname));
            let _ = fs::remove_file(e.path());
            deps.log(&format!(
                "swept orphan container {cname} (owner pid {pid} gone)"
            ));
        }
    }
    for cname in deps.rt.names_with_prefix(&s.orphan_prefix) {
        if deps.owner_dir.join(format!("{cname}.owner")).exists() {
            continue;
        }
        let Some(started) = deps.rt.inspect(&cname, "{{.State.StartedAt}}") else {
            continue;
        };
        let Some(epoch) = parse_started_at(&started) else {
            continue;
        };
        let age = now_epoch().saturating_sub(epoch);
        if age < s.orphan_min_age {
            continue;
        }
        deps.rt.purge(&cname);
        let _ = fs::remove_dir_all(deps.owner_dir.join(&cname));
        deps.log(&format!(
            "swept ownerless container {cname} (age {age}s, no owner file)"
        ));
    }
}

/// podman's StartedAt (`2026-09-28 12:34:56.123 +0000 UTC`), via `date -d` as the script did.
fn parse_started_at(s: &str) -> Option<u64> {
    // batch-job: part of a testenv trial, which is bounded by the trial deadline, not per call
    let o = Command::new("date")
        .args(["-d", s, "+%s"])
        .stderr(Stdio::null())
        .counted()
        .output()
        .ok()?;
    String::from_utf8_lossy(&o.stdout).trim().parse().ok()
}

fn claim_owner(file: &Path) -> bool {
    let me = std::process::id().to_string();
    if let Ok(existing) = fs::read_to_string(file) {
        let existing = existing.trim();
        if !existing.is_empty() && existing != me && pid_alive(existing) {
            return false;
        }
    }
    fs::write(file, format!("{me}\n")).is_ok()
}

fn write_meta(results: &Path, name: &str, pairs: &[(&str, String)]) {
    let text = pairs.iter().fold(String::new(), |mut acc, (k, v)| {
        use std::fmt::Write as _;
        let _ = writeln!(acc, "{k}={v}");
        acc
    });
    let _ = fs::write(results.join(name), text);
}

/// The trial's phases in order, seconds each (DESIGN.md §11.2, D11).
struct Phases {
    last: Instant,
    done: Vec<(&'static str, f64)>,
    log: Option<RunLog>,
}

impl Phases {
    fn new(start: Instant) -> Self {
        Phases {
            last: start,
            done: Vec::new(),
            log: None,
        }
    }
    /// Starts the run's event record and replays the phases closed before it had a place.
    fn attach(&mut self, results: &Path) {
        let log = RunLog::begin(results);
        let _ = fs::remove_file(results.join(FIXTURE_FAULT_FILE));
        for (n, _) in &self.done {
            note(log.record(RunEvent::Phase { name: (*n).into() }, now_epoch()));
        }
        self.log = Some(log);
    }
    fn record(&self, name: &str) {
        if let Some(l) = &self.log {
            note(l.record(RunEvent::Phase { name: name.into() }, now_epoch()));
        }
    }
    /// Close the phase that ran since the previous mark.
    fn mark(&mut self, name: &'static str) {
        cap::phase(name);
        let now = Instant::now();
        self.done
            .push((name, now.saturating_duration_since(self.last).as_secs_f64()));
        self.last = now;
        self.record(name);
    }
    /// Close the time since the previous mark as `parts` measured elsewhere (inside the
    /// setup exec): every part but the first as given, the first gets the remainder (the
    /// exec's own overhead lands there), and `carry` seconds stay open for the next mark.
    fn mark_split(&mut self, parts: &[(&'static str, f64)], carry: f64) {
        let now = Instant::now();
        let total = now.saturating_duration_since(self.last).as_secs_f64();
        let rest: f64 = parts.iter().skip(1).map(|(_, s)| s).sum::<f64>() + carry;
        let first = (total - rest).max(0.0);
        for (i, (n, s)) in parts.iter().enumerate() {
            self.done.push((n, if i == 0 { first } else { *s }));
            self.record(n);
        }
        let carry = std::time::Duration::from_secs_f64(carry.clamp(0.0, total));
        self.last = now.checked_sub(carry).unwrap_or(now);
    }
    fn render(&self) -> String {
        self.done
            .iter()
            .map(|(n, s)| format!("{n}:{}", s.round() as u64))
            .collect::<Vec<_>>()
            .join(",")
    }
}

/// `deadline-<phase>`: the VERDICT reason of a setup phase cut at its share (D9).
fn deadline_reason(phase: &str) -> &'static str {
    match phase {
        "tag" => "deadline-tag",
        "up" => "deadline-up",
        "install" => "deadline-install",
        "requirements" => "deadline-requirements",
        "testdb" => "deadline-testdb",
        _ => "deadline-setup",
    }
}

/// Spawns the refill of a warm slot when the trial that held it ends, however it ends.
struct RefillOnDrop<'a> {
    index: usize,
    run: PathBuf,
    slot: PathBuf,
    spawn: &'a (dyn Fn(usize, &Path, &Path) + Sync),
}

impl Drop for RefillOnDrop<'_> {
    fn drop(&mut self) {
        (self.spawn)(self.index, &self.run, &self.slot);
    }
}

fn note(r: Result<(), String>) {
    if let Err(e) = r {
        stderr(&format!("batch: run event not recorded: {e}"));
    }
}

/// The dwarf's bead this run works for, if any.
fn bound_bead(deps: &Deps) -> Option<String> {
    ["SPIRA_WORK_BEAD_ID", "BEAD_ID"]
        .iter()
        .find_map(|k| (deps.env)(k).filter(|v| !v.trim().is_empty()))
}

/// The builder session this run works for: its bead and the dwarf unit it runs in.
fn session_owner(deps: &Deps) -> Option<spira_config::session_containers::Owner> {
    let cgroup =
        fs::read_to_string(format!("{}/cgroup", system_paths::PROC_SELF)).unwrap_or_default();
    session_owner_in(bound_bead(deps)?, &cgroup)
}

/// `cgroup` is this process's `/proc/self/cgroup`; the unit is spelled as systemd's `%n` is.
fn session_owner_in(bead: String, cgroup: &str) -> Option<spira_config::session_containers::Owner> {
    let unit = runtime::units::dwarf_units_in_cgroup(cgroup)
        .last()
        .map(|u| u.to_string())
        .unwrap_or_default();
    Some(spira_config::session_containers::Owner { bead, unit })
}

/// The label an admission lease of this run carries: the dwarf's bead, else the branch.
fn lease_label(args: &RunArgs, deps: &Deps) -> String {
    bound_bead(deps).unwrap_or_else(|| args.branch.clone())
}

/// Runs, then records the verdict in the run's event file once one was started.
fn builder_deadline_refusal(
    deadline: Option<u64>,
    cap: u64,
    bead: Option<String>,
) -> Option<String> {
    let bead = bead.filter(|b| !b.is_empty())?;
    let given = deadline.filter(|d| *d > cap)?;
    Some(format!(
        "batch: --deadline {given} is above the {cap}s suite cap for a builder run ({bead}): drop --deadline, or pass --deadline {cap} or less and narrow --tests/--crates; a longer run is the Concierge's (no SPIRA_WORK_BEAD_ID)"
    ))
}

pub fn run(args: &RunArgs, deps: &Deps, subject: &Subject) -> Finish {
    if let Some(msg) = builder_deadline_refusal(
        args.deadline,
        deps.settings.suite_cap,
        (deps.env)("SPIRA_WORK_BEAD_ID"),
    ) {
        stderr(&msg);
        return Finish::fault(2, "deadline-over-cap", 0);
    }
    let results = std::cell::RefCell::new(None);
    let rec = std::cell::RefCell::new(gate::unitrecord::UnitRecord::default());
    let load1_start = (deps.load1)();
    let cap = cap::limit(
        deps.settings.suite_cap,
        deps.settings.gate_cap,
        args.deadline,
    );
    let mut load_wait_s = 0;
    if args.deadline.is_none() {
        let say = |l: &str| deps.log(l);
        match load::admit(
            deps.settings.load_max_pct,
            deps.settings.load_wait,
            util::nproc(),
            deps.load1,
            deps.sleep,
            &cancelled,
            &mut |l: &str| say(l),
        ) {
            load::Admit::Waited(s) => {
                load_wait_s = s;
                deps.log(&format!("load-wait: admitted after {s}s"))
            }
            load::Admit::GaveUp(s, l) => {
                load_wait_s = s;
                deps.log(&format!(
                    "load-wait: starting after {s}s with load1={l:.2} still over the ceiling"
                ))
            }
            load::Admit::Immediate => {}
        }
    }
    let armed = cap::arm(cap);
    let (endpoint, cut_subject) = (deps.settings.otlp_endpoint.clone(), subject.clone());
    armed.on_cut_off(move |reason, timing| {
        let fin = Finish {
            timing: Some(Box::new(timing)),
            ..Finish::fault(2, reason, 0)
        };
        crate::telemetry::push_run_verdict(&endpoint, &fin, &cut_subject);
    });
    let began = Instant::now();
    let mut fin = run_recorded(args, deps, subject, &results, &rec);
    if let Some(names) = left_out_by_name(args, &fin) {
        deps.log(&format!(
            "unit-tests: {} marked as needing nested containers: running them in a container that can",
            names.join(",")
        ));
        *rec.borrow_mut() = Default::default();
        let again = RunArgs {
            nested_containers: names,
            ..args.clone()
        };
        fin = run_recorded(&again, deps, subject, &results, &rec);
    }
    let queued = armed.waited().as_secs();
    if let Some(trip) = armed.finish() {
        for line in &trip.report {
            deps.log(line);
        }
        fin = Finish::fault(2, trip.reason, fin.ran);
    }
    fin.timing = Some(Box::new((
        queued,
        began.elapsed().as_secs().saturating_sub(queued),
    )));
    if let Some(path) = &args.record {
        let mut r = rec.into_inner();
        if r.selection.is_some() {
            r.load1_start = load1_start;
            r.load_wait_s = Some(load_wait_s);
            r.rc = Some(fin.rc);
            if let Some(dir) = results.borrow().as_deref() {
                write_unit_record(dir, &mut r);
            }
            if let Err(e) = fs::write(path, serde_json::to_string(&r).unwrap_or_default()) {
                stderr(&format!("batch: unit record not written to {path}: {e}"));
            }
        }
    }
    if let Some(dir) = results.into_inner() {
        let (word, reason, session) = fin.verdict_parts();
        note(RunLog::in_dir(&dir).record(
            RunEvent::Verdict {
                word,
                reason,
                session,
            },
            now_epoch(),
        ));
    }
    fin
}

/// The marked tests a first run left out because `--tests` named them: they run again where they can.
fn left_out_by_name(args: &RunArgs, fin: &Finish) -> Option<Vec<String>> {
    if args.tests.is_none() || !args.nested_containers.is_empty() || fin.rc != 0 {
        return None;
    }
    let named = fin.named.as_deref()?.not_run.as_deref()?;
    Some(named.split(',').map(str::to_string).collect())
}

/// What the unit script's `.out` and `.result` say, added to what the run saw as it went.
fn write_unit_record(dir: &Path, r: &mut gate::unitrecord::UnitRecord) {
    let Ok(text) = fs::read_to_string(dir.join(format!("{}.out", crate::unit::SCRIPT))) else {
        return;
    };
    crate::unit::read_back(&text, r);
    let secs = fs::read_to_string(dir.join(format!("{}.result", crate::unit::SCRIPT)))
        .ok()
        .and_then(|l| ResultRecord::parse(&l))
        .map(|rec| rec.secs as f64);
    r.test_s = secs.map(|t| ((t - r.build_s.unwrap_or(0.0)).max(0.0) * 10.0).round() / 10.0);
}

fn run_recorded(
    args: &RunArgs,
    deps: &Deps,
    subject: &Subject,
    started: &std::cell::RefCell<Option<PathBuf>>,
    rec: &std::cell::RefCell<gate::unitrecord::UnitRecord>,
) -> Finish {
    let s = deps.settings.clone();
    // sp-tj8k3: a given-but-bad SPIRA_BATCH_MAXPAR (zero, negative, not a number) refuses by
    // name before any work starts — it is never silently folded into "unset" (the
    // scheduler's own bounded default) or, worse, read as "unlimited".
    if let Some(reason) = &s.maxpar_refusal {
        stderr(&format!("batch: {reason}"));
        return Finish::fault(2, "maxpar-refused", 0);
    }
    let t_batch = Instant::now();
    let load_start = timing::load1();
    // D9: under --deadline the budget is the whole trial's; setup gets its share of it.
    // Cells: an admission-slot wait and the host build move both later, and `excused` keeps
    // their sum — the budget meters neither queueing nor compiling.
    let setup_cutoff = std::cell::Cell::new(
        args.deadline
            .map(|d| t_batch + Duration::from_millis(d * 1000 * s.setup_share / 100)),
    );
    let deadline_at = std::cell::Cell::new(args.deadline.map(|d| t_batch + Duration::from_secs(d)));
    let past_cutoff = || setup_cutoff.get().is_some_and(|c| Instant::now() >= c);
    let excused = std::cell::Cell::new(Duration::ZERO);
    let shift = |by: Duration| {
        excused.set(excused.get() + by);
        setup_cutoff.set(setup_cutoff.get().map(|c| c + by));
        deadline_at.set(deadline_at.get().map(|c| c + by));
    };
    let setup_so_far = || t_batch.elapsed().saturating_sub(excused.get()).as_secs();
    // HOST-WIDE ADMISSION (sp-f4ig1): the container, through teardown, takes a test slot.
    // Waiting never fails; it is said on stderr.
    let admit = |pool: admission::Pool| -> Option<admission::Guard> {
        // The wait for a slot is queueing, not this run's work: the cap stands still (sp-u56az1).
        let _held = cap::hold();
        let inherit = (deps.env)(admission::INHERIT_ENV);
        let who = lease_label(args, deps);
        // The document's size first, on every pass: a session started before the operator
        // raised a pool keeps the old size in its environment (sp-c9mabt).
        let size_of = || {
            admission::size_in(
                pool,
                admission::doc_size_now(pool),
                (deps.env)(pool.size_env()).as_deref(),
                admission::Host::read(),
            )
        };
        let q = admission::Request {
            run: &s.run,
            pool,
            holder_pid: std::process::id(),
            who: &who,
            inherit: inherit.as_deref(),
            weight: 1,
            bound_secs: cap::remaining(),
        };
        let seams = admission::Seams {
            size_of: &size_of,
            procs: &admission::RealProcs,
            sleep: deps.sleep,
        };
        admission::acquire_unless(&q, &seams, &mut |l: &str| deps.log(l), &cancelled)
    };
    // A setup phase cut at its share: say so, and still leave the trial's `__batch__` row
    // (rc 2), so a reader sees the overrun and which phase it was (D11).
    let share_note = |phase: &str, ph: &Phases| {
        deps.log(&format!(
            "setup phase {phase} did not finish within its share of the budget ({}% of {}s) — no verdict; the trial judged nothing",
            s.setup_share,
            args.deadline.unwrap_or(0)
        ));
        let mut phases = ph.render();
        if !phases.is_empty() {
            phases.push(',');
        }
        phases.push_str(&format!(
            "{phase}:{}",
            Instant::now().saturating_duration_since(ph.last).as_secs()
        ));
        let secs = t_batch.elapsed().as_secs();
        let _ = timing::append(
            &s.run,
            timing::SUITE_TIMING,
            &iso_utc(now_epoch()),
            &util::hostname(),
            &SuiteTimingRow {
                setup_secs: Some(setup_so_far()),
                excused_secs: Some(excused.get().as_secs()),
                phases: Some(phases),
                ..SuiteTimingRow::new(
                    &s.run_id,
                    &args.branch,
                    timing::BATCH_ROW,
                    2,
                    secs,
                    args.mode.as_str(),
                )
            },
        );
    };
    let mut ph = Phases::new(t_batch);

    // ---- repo, base, revision ------------------------------------------------------
    let repo = match resolve_repo(args.repo.as_deref(), deps) {
        Ok(r) => r,
        Err(e) => {
            stderr(&e);
            return Finish::fault(2, "repo", 0);
        }
    };
    let policy = match (deps.policy)(&repo.name) {
        Ok(p) => p,
        Err(e) => {
            deps.log(&format!(
                "the check policy of {} cannot be read ({e}); the tree's own declaration is never run in its place",
                repo.name
            ));
            return Finish::fault(2, "policy", 0);
        }
    };
    if let Some(Err(e)) = policy.as_ref().map(CheckPolicy::verify_fixtures) {
        deps.log(&format!("{e}; no check started"));
        return Finish::fault(2, "fixture", 0);
    }
    let Some(base) = landref(&repo, deps) else {
        stderr(&format!(
            "batch: cannot resolve the base ref for {}",
            repo.name
        ));
        stderr("batch: add a base column to the repo-map, or run: git remote set-head origin -a");
        return Finish::fault(2, "base-ref", 0);
    };
    let br = &args.branch;
    let (Ok(commit), Ok(tree)) = (
        git(
            &repo.path,
            &["rev-parse", "--verify", "-q", &format!("{br}^{{commit}}")],
        ),
        git(
            &repo.path,
            &["rev-parse", "--verify", "-q", &format!("{br}^{{tree}}")],
        ),
    ) else {
        stderr(&format!(
            "batch: cannot create worktree for {br} in {}",
            repo.path.display()
        ));
        return Finish::fault(2, "revision", 0);
    };
    // ---- the branch as it would land (sp-5zz517) ----------------------------------------
    // Every local test sees the branch's delta on the current landing ref, the base the
    // round will merge it onto; --bare-tip tests the tip alone (a red-first run at an old base).
    let (commit, tree) = if args.bare_tip {
        (commit, tree)
    } else {
        match crate::base::onto(&repo.path, &base, &commit) {
            Ok(crate::base::Basis::Tip) => (commit, tree),
            Ok(crate::base::Basis::Merged {
                commit: m,
                tree: t,
                base: b,
            }) => {
                deps.log(&format!(
                    "testing {br} merged onto {base} ({}): tip {} -> run commit {}",
                    &b[..b.len().min(12)],
                    &commit[..commit.len().min(12)],
                    &m[..m.len().min(12)]
                ));
                (m, t)
            }
            Ok(crate::base::Basis::Conflict { base: b, paths }) => {
                stderr(&format!(
                    "batch: {br} does not merge onto {base} ({}): conflicts in {} — rebase it onto {base}; nothing was tested",
                    &b[..b.len().min(12)],
                    paths.join(", ")
                ));
                return Finish::fault(2, "merge-conflict", 0);
            }
            Err(e) => {
                stderr(&format!("batch: cannot merge {br} onto {base}: {e}"));
                return Finish::fault(2, "base-merge", 0);
            }
        }
    };
    // `named` is the branch as the caller gave it: labels, the meta file, the per-branch
    // unit volume. `br` is the revision tested: the tip, or its merge onto the landing ref.
    let named = br;
    let br = &commit;

    // ---- the run ceiling: a CPU slot before any disk or build work ------------------------
    let _run_slot = if (deps.env)(admission::INHERIT_ENV)
        .as_deref()
        .is_some_and(admission::is_gate_token)
    {
        None
    } else {
        let _held = cap::hold();
        let who = lease_label(args, deps);
        let size = s
            .max_runs
            .unwrap_or_else(|| admission::derive(admission::Pool::Run, admission::Host::read()));
        let out_of_time = || cancelled() || deadline_at.get().is_some_and(|d| Instant::now() >= d);
        let size_of = || size;
        let seams = admission::Seams {
            size_of: &size_of,
            procs: &admission::RealProcs,
            sleep: deps.sleep,
        };
        match crate::runslot::take(
            &crate::runslot::request(&s.run, std::process::id(), &who),
            &seams,
            &out_of_time,
            &mut |l: &str| deps.log(l),
        ) {
            Ok(slot) => {
                if slot.0.waited > 0 {
                    deps.log(&format!("queue-wait={}s pool=run", slot.0.waited));
                }
                Some(slot)
            }
            Err(_) if cancelled() => return Finish::fault(2, "interrupted", 0),
            Err(e) => {
                deps.log(&e.line());
                return Finish::fault(2, "deadline-slot", 0);
            }
        }
    };

    // ---- worktree ------------------------------------------------------------------
    let wreq = worktree::Request {
        repo: &repo.path,
        rev: br,
        commit: &commit,
        cwd: &deps.cwd,
        scratch: &s.scratch_root,
        slots: s.scratch_slots,
    };
    let entry = match policy {
        Some(p) => Some(Entry::Policy(p)),
        None => match foreign::read_declaration_with(&repo.path, br, git) {
            foreign::Declaration::Text(t) => Some(Entry::Tree(t)),
            foreign::Declaration::Absent => None,
            foreign::Declaration::Unreadable { repo, why } => {
                stderr(&format!("batch: {}", foreign::unreadable(br, &repo, &why)));
                return Finish::fault(2, "declaration", 0);
            }
        },
    };
    // A profiled check mounts its own checkout, so a share's would be left registered and unused.
    let share_tree = entry.as_ref().filter(|e| !e.offline()).and_then(|_| {
        foreign::share_tree(
            &spira_config::foreign_cache::root(&s.run),
            &repo.name,
            args.share.as_ref(),
        )
    });
    let warm_wanted = share_tree.is_none()
        && args.deadline.is_some()
        && args.artifacts.is_none()
        && s.warm_slots > 0;
    let warm_wt = if warm_wanted {
        worktree::acquire_warm(&wreq, s.warm_slots, &|m| deps.log(m))
    } else {
        None
    };
    let shared_wt = share_tree
        .as_ref()
        .map(|t| worktree::acquire_share(&repo.path, t, &commit));
    let wt = match (shared_wt, warm_wt) {
        (Some(Ok(w)), _) => w,
        (Some(Err(e)), _) => {
            stderr(&format!("batch: {e}"));
            return Finish::fault(2, "worktree", 0);
        }
        (None, Some(w)) => w,
        (None, None) => match worktree::acquire(&wreq, &|m| deps.log(m)) {
            Ok(w) => w,
            Err(e) => {
                stderr(&format!("batch: {e}"));
                return Finish::fault(2, "worktree", 0);
            }
        },
    };
    let _refill = wt.warm_index().map(|index| RefillOnDrop {
        index,
        run: s.run.clone(),
        slot: wt.path.clone(),
        spawn: deps.warm_refill,
    });
    deps.log(&format!(
        "testing {named} ({}) {} at {}",
        &commit[..commit.len().min(12)],
        wt.describe(),
        wt.path.display()
    ));

    // ---- a registered repository other than the harness: its own declared tiers ------
    let has_suite_dir = git(&repo.path, &["cat-file", "-e", &format!("{br}:spira")]).is_ok();
    match entry {
        Some(entry) => {
            let Some(lease) = admit(admission::Pool::Test) else {
                return Finish::fault(2, "interrupted", 0);
            };
            crate::telemetry::note_queue_wait("test", lease.waited);
            if lease.waited > 0 {
                deps.log(&format!("queue-wait={}s pool=test", lease.waited));
            }
            let tested = Tested {
                repo: &repo.path,
                commit: &commit,
                tree: &tree,
                wt: &wt.path,
            };
            return run_foreign(args, deps, &entry, &tested, subject, started);
        }
        None if !has_suite_dir => {
            stderr(&format!(
                "batch: {} declares no test entry: add {} to the tree under test",
                repo.name,
                foreign::DECL
            ));
            return Finish::fault(2, "no-test-entry", 0);
        }
        None => {}
    }

    // ---- --artifacts: validate the prebuilt set before anything else (DESIGN.md D8) ----
    let prebuilt: Option<Prebuilt> = match &args.artifacts {
        None => None,
        Some(a) => {
            let dir = deps.cwd.join(a);
            let dir = fs::canonicalize(&dir).unwrap_or(dir);
            let required = match prebuilt::required(&wt.path) {
                Ok(r) => r,
                Err(e) => {
                    stderr(&format!("testenv: {e}"));
                    return Finish::fault(2, "workspace-unreadable", 0);
                }
            };
            match prebuilt::inspect(&dir, &required) {
                Ok(p) => {
                    deps.log(&format!(
                        "--artifacts: {} prebuilt executable(s) in {} (id {}) — cargo is not run",
                        p.names.len(),
                        p.dir.display(),
                        &p.id[..12]
                    ));
                    Some(p)
                }
                Err(e) => {
                    stderr(&e.message());
                    return Finish::fault(2, "artifacts-invalid", 0);
                }
            }
        }
    };
    let key_profile = if prebuilt.is_some() {
        prebuilt::STAGE_DIR.to_string()
    } else {
        args.profile.clone()
    };

    let producer = Producer::Explicit;
    let suite_dir = s.suite_dir.clone().unwrap_or_else(|| wt.path.join("spira"));
    let exists = |n: &str| selection::plausible_name(n) && suite_dir.join(n).is_file();

    // ---- selection -----------------------------------------------------------------
    let selected = match &args.suites {
        Some(SuitesArg::List(list)) => {
            match selection::from_list(&crate::unit::resolve(list), &exists) {
                Ok(v) => {
                    deps.log(&format!("--suites: selected {} explicit suite(s)", v.len()));
                    v
                }
                Err(selection::UnknownSuite(n)) => {
                    stderr(&format!("batch: unknown suite: {n}"));
                    stderr(&format!(
                        "batch: suite must exist in {}",
                        suite_dir.display()
                    ));
                    return Finish::fault(2, "unknown-suite", 0);
                }
            }
        }
        Some(SuitesArg::Stdin) => match selection::from_lines(&(deps.stdin)(), &exists) {
            Ok(v) if v.is_empty() => {
                deps.log("--suites -: empty stdin — nothing to run");
                return Finish::nothing();
            }
            Ok(v) => {
                deps.log(&format!(
                    "--suites -: selected {} suite(s) from stdin",
                    v.len()
                ));
                v
            }
            Err(selection::UnknownSuite(n)) => {
                stderr(&format!("batch: unknown suite: {n}"));
                stderr(&format!(
                    "batch: suite must exist in {}",
                    suite_dir.display()
                ));
                return Finish::fault(2, "unknown-suite", 0);
            }
        },
        None if args.tests.is_some() => {
            match selection::from_list(&crate::unit::resolve(crate::unit::NAME), &exists) {
                Ok(v) => {
                    deps.log("--tests: no --suites, so the unit-tests tier alone is selected");
                    v
                }
                Err(selection::UnknownSuite(n)) => {
                    stderr(&format!("batch: unknown suite: {n}"));
                    return Finish::fault(2, "unknown-suite", 0);
                }
            }
        }
        None => {
            deps.log(&format!(
                "no --suites and the tree declares no {} — nothing to run",
                foreign::DECL
            ));
            return Finish::nothing();
        }
    };
    subject.select(&selected);
    if args.tests.is_some() && !crate::unit::selected(&selected) {
        stderr(TESTS_WITHOUT_UNIT_TIER);
        return Finish::fault(2, "tests-without-unit-tier", 0);
    }
    if selected.is_empty() {
        deps.log("no suites selected — nothing to do");
        return Finish::nothing();
    }
    let mut unit_selection: Option<verdict::UnitSelection> = None;
    if crate::unit::selected(&selected) {
        let picked = match &args.crates {
            Some(named) => crate::unit::write_named(&wt.path, named, args.tests.as_deref()),
            None => crate::unit::write_crates(
                &repo.path,
                &base,
                br,
                &wt.path,
                args.tests.as_deref(),
                !args.direct,
            ),
        };
        // A test needing a container backend runs when named, whatever the diff touches.
        let listed = args.nested_containers.clone();
        let names_listed = !listed.is_empty();
        let picked = match (&picked, &args.crates, args.tests.as_deref()) {
            (Ok(p), None, Some(tests)) if p.affected.is_empty() || names_listed => {
                let held = crate::unit::write_holding(&wt.path, tests);
                if let Ok(h) = &held {
                    let why = if p.affected.is_empty() {
                        "the diff touches no crate"
                    } else {
                        "they need a container backend"
                    };
                    deps.log(&format!(
                        "unit-tests: --tests {}: {why}; {} workspace crate(s) hold them: {}",
                        tests.join(","),
                        h.crates.len(),
                        h.crates.join(" ")
                    ));
                }
                // The diff's own account stands where it touched anything.
                held.map(|mut h| {
                    if !p.affected.is_empty() {
                        h.affected = p.affected.clone();
                    }
                    h
                })
            }
            _ => picked,
        };
        let crates = match picked {
            Ok(crate::unit::Picked {
                affected: c,
                crates,
            }) => {
                deps.log(&format!(
                    "unit-tests: {} affected crate(s) (selection={}): {}",
                    c.len(),
                    if args.crates.is_some() {
                        "crates"
                    } else if args.direct {
                        "direct"
                    } else {
                        "transitive"
                    },
                    c.join(" ")
                ));
                // law-absence-needs-a-positive-control: an empty list over a wrong base would
                // pass having tested nothing.
                match c
                    .is_empty()
                    .then(|| crate::unit::no_crate_doubt(&repo.path, &base, br))
                {
                    Some(Ok(Some(why))) => {
                        deps.log(&format!(
                            "unit-tests: the diff against {base} {why} — no verdict"
                        ));
                        return Finish::fault(2, "unit-no-crates", 0);
                    }
                    Some(Err(e)) => {
                        stderr(&format!("batch: unit-tests: {e}"));
                        return Finish::fault(2, "unit-crates", 0);
                    }
                    _ => {}
                }
                if let Some(t) = &args.tests {
                    if crates.is_empty() {
                        deps.log(&format!(
                            "unit-tests: no affected crate's sources name {} — no verdict",
                            t.join(",")
                        ));
                        return Finish::fault(2, "tests-matched-none", 0);
                    }
                    deps.log(&format!(
                        "unit-tests: --tests {}: {} crate(s) hold them: {}",
                        t.join(","),
                        crates.len(),
                        crates.join(" ")
                    ));
                }
                crates
            }
            Err(e) => {
                stderr(&format!("batch: unit-tests: {e}"));
                return Finish::fault(2, "unit-crates", 0);
            }
        };
        let Ok(diff_base) = git(&repo.path, &["merge-base", &base, br]) else {
            stderr(&format!(
                "batch: unit-tests: no merge base of {base} and {br}"
            ));
            return Finish::fault(2, "unit-crates", 0);
        };
        {
            let mut r = rec.borrow_mut();
            r.selection = Some(
                if args.crates.is_some() {
                    "crates"
                } else if args.tests.is_some() {
                    "tests"
                } else if args.direct {
                    "direct"
                } else {
                    "transitive"
                }
                .into(),
            );
            r.crates = crates.clone();
            r.runner = Some("container".into());
            r.target = Some("branch".into());
        }
        unit_selection = Some(verdict::UnitSelection {
            base: diff_base,
            crates,
        });
        if let Err(e) = crate::unit::prepare_clean_report(&wt.path) {
            deps.log(&format!(
                "unit-tests: this run's clean will not be recorded: {e}"
            ));
        }
        if let Err(e) = crate::unit::write_filter(&wt.path, args.tests.as_deref()) {
            stderr(&format!("batch: unit-tests: {e}"));
            return Finish::fault(2, "unit-filter", 0);
        }
    }
    let headers: HashMap<String, SuiteHeaders> = selected
        .iter()
        .map(|n| {
            (
                n.clone(),
                SuiteHeaders::parse(&fs::read_to_string(suite_dir.join(n)).unwrap_or_default()),
            )
        })
        .collect();

    // ---- key, results dir ----------------------------------------------------------
    let image_tag = {
        let o = deps.rt.testenv(
            &["tag".into(), "--tree".into(), wt.path.display().to_string()],
            setup_cutoff.get(),
        );
        if o.rc == RC_DEADLINE {
            share_note("tag", &ph);
            return Finish::fault(2, deadline_reason("tag"), 0);
        }
        let t = o.output.trim().to_string();
        if o.ok() && !t.is_empty() {
            t
        } else {
            "-".into()
        }
    };
    // sp-7p5la8: decided before the key, which names the runner.
    let unit_only = selected.len() == 1 && crate::unit::selected(&selected);
    let route = crate::sandbox::route(
        unit_only,
        args.runner.unwrap_or(s.unit_runner),
        &args.nested_containers,
    );
    let (runs_sandboxed, to_container) = match route {
        crate::sandbox::Route::Sandbox => (true, String::new()),
        crate::sandbox::Route::Container { because } => (false, because),
    };
    // The deny list is the only source of lifecycle state.
    let deny = match handed_deny_list(deps) {
        Ok(d) => d.map(|(_, list)| list).unwrap_or_default(),
        Err(fault) => return fault,
    };
    let mut denied_tests: Vec<String> = Vec::new();
    if crate::unit::selected(&selected) {
        match crate::unit::write_deny(&wt.path, &deny) {
            Ok(names) => denied_tests = names,
            Err(e) => {
                stderr(&format!("batch: unit-tests: {e}"));
                return Finish::fault(2, "unit-deny", 0);
            }
        }
    }
    let key_inputs = KeyInputs {
        repo_name: repo.name.clone(),
        tree: tree.clone(),
        image_tag: image_tag.clone(),
        suites: selected.clone(),
        harness_hash: verdict::sha256_hex(&deps.runner_identity),
        mode: args.mode,
        producer,
        profile: key_profile.clone(),
        artifacts_id: prebuilt.as_ref().map(|p| p.id.clone()),
        tests: args.tests.as_ref().map(|t| t.join(",")),
        unit: unit_selection.clone(),
        runner: runs_sandboxed.then(|| crate::sandbox::Runner::Sandbox.as_str().to_string()),
        deny: (!denied_tests.is_empty()).then(|| denied_tests.join(",")),
        execution: verdict::Execution {
            network: s.testenv_network.name().to_string(),
            security: s.testenv_security.words(),
            backend: deps
                .rt
                .daemon()
                .map_or_else(|| "none".to_string(), |b| format!("{b:?}")),
            built_with: s
                .round_batch_id
                .as_ref()
                .filter(|_| prebuilt.is_some())
                .and_then(|_| deps.builder.toolchain(&wt.path)),
        },
    };
    let key = key_inputs.key();
    // law-absence-needs-a-positive-control: a unit tier over no crate tested nothing, and a
    // cached green from it would answer for a later run that does select crates.
    let verdict_ttl = if unit_selection.as_ref().is_some_and(|u| u.crates.is_empty()) {
        deps.log("unit-tests: no crate selected — this verdict is not cached");
        0
    } else {
        s.verdict_ttl
    };
    let results = s.results_root.join(&key);
    prune_results(&s, &key);
    if let Err(e) = fs::create_dir_all(&results) {
        stderr(&format!("batch: cannot create {}: {e}", results.display()));
        return Finish::fault(2, "results-dir", 0);
    }
    ph.attach(&results);
    *started.borrow_mut() = Some(results.clone());

    let denied = |n: &str| {
        let rows = deny.suites();
        let mut hit = rows
            .iter()
            .filter(|(f, _)| *f == n)
            .map(|(_, st)| *st)
            .peekable();
        hit.peek()?;
        Some(if hit.any(|st| st == "disabled") {
            SuiteState::Disabled
        } else {
            SuiteState::Quarantined
        })
    };
    let mut active: Vec<String> = Vec::new();
    let mut quarantined: BTreeSet<String> = BTreeSet::new();
    let mut preempted: BTreeMap<String, ResultRecord> = BTreeMap::new();
    for n in &selected {
        match denied(n).unwrap_or(SuiteState::Active) {
            SuiteState::Disabled => {
                let rec = ResultRecord {
                    status: Status::Disabled,
                    epoch: now_epoch(),
                    secs: 0,
                    fingerprint: "-".into(),
                    mode: Some(args.mode),
                    producer: Some(producer),
                    rc: None,
                };
                batch::write_preempted(&results, n, &rec);
                (deps.out)(&suite_line(n, &rec));
                preempted.insert(n.clone(), rec);
            }
            SuiteState::Quarantined => {
                quarantined.insert(n.clone());
                active.push(n.clone());
            }
            SuiteState::Active => active.push(n.clone()),
        }
    }
    if active.is_empty() {
        deps.log("all suites pre-empted by lifecycle state — nothing to run");
        return Finish::green(0);
    }

    // ---- preflight: every host dependency of the suites about to run, before any container ----
    {
        let wanted: Vec<(String, SuiteHeaders)> = active
            .iter()
            .map(|n| (n.clone(), headers[n].clone()))
            .collect();
        let gaps = crate::preflight::missing(&wanted, &crate::preflight::host_has);
        if !gaps.is_empty() {
            for l in crate::preflight::report(&gaps).lines() {
                deps.log(l);
            }
            return Finish::fault(2, "preflight", 0);
        }
    }

    // ---- verdict cache: before anything is built -----------------------------------
    let verdict_path = s.verdicts.join(format!("batch-{key}"));
    let prior = fs::read_to_string(&verdict_path)
        .ok()
        .map(|t| VerdictFile::parse(&t));
    let mut override_reason: Option<String> = None;
    let decision = verdict::decide(
        prior.as_ref(),
        now_epoch(),
        verdict_ttl,
        args.repeat_reason.as_deref().or(s.repeat_reason.as_deref()),
        args.repeat_reason.is_some(),
    );
    if !matches!(decision, CacheDecision::RepeatRefused { .. }) {
        end_repeat_refused(deps, &s, named);
    }
    match decision {
        CacheDecision::Miss => {}
        CacheDecision::Green { when } => match cached_suite_lines(&results, &active) {
            Ok(lines) => {
                for l in &lines {
                    (deps.out)(l);
                }
                deps.log(&format!("tree already passed at {when} — key batch-{key}"));
                let out = results.join(format!("{}.out", crate::unit::SCRIPT));
                let out = fs::read_to_string(out).unwrap_or_default();
                let not_run = match report_left_out(deps, args, &out, rec) {
                    Ok(n) => n,
                    Err(fault) => return fault,
                };
                return Finish {
                    named: Named::boxed(None, not_run),
                    cached: Some(when.into()),
                    ..Finish::green(0)
                };
            }
            Err(suite) => deps.log(&format!(
                "cached green at {when} has no record for {suite} — running"
            )),
        },
        CacheDecision::RepeatAllowed { reason } => {
            deps.log(&format!("repeat allowed — reason: {reason}"));
            override_reason = Some(reason);
        }
        CacheDecision::RepeatRefused {
            when,
            red_suites,
            short_reason,
            already_notified,
            prior_override,
        } => {
            refuse_repeat(
                deps,
                &s,
                &repo,
                named,
                &key,
                &verdict_path,
                &when,
                &red_suites,
                short_reason,
                already_notified,
                prior_override.as_deref(),
            );
            return Finish::fault(2, "repeat-refused", 0);
        }
    }

    // ---- resume: suites a previous attempt of this job already passed for this tree ----
    // A filtered run is seconds long, and its pass covers only the tests it named.
    let resume = s
        .resume
        .as_deref()
        .filter(|_| args.tests.is_none())
        .and_then(|spec| {
            let aws = deps.which("aws").unwrap_or_else(|| PathBuf::from("aws"));
            match crate::resume::backend_from_spec(spec, &aws) {
                Ok(backend) => backend,
                Err(e) => {
                    deps.log(&format!("resume: {e} — every suite runs"));
                    None
                }
            }
        });
    let pass = (deps.env)(crate::resume::PASS_ENV).filter(|p| !p.is_empty());
    let resume = resume.map(|backend| {
        let label = crate::resume::attempt_label(
            (deps.env)("GITHUB_RUN_ID").as_deref(),
            (deps.env)("GITHUB_RUN_ATTEMPT").as_deref(),
            pass.as_deref(),
        );
        let first_attempt = (deps.env)("GITHUB_RUN_ATTEMPT").as_deref() == Some("1");
        let store = crate::resume::Store::new(backend, &key_inputs, &label, !first_attempt);
        let store = if pass.is_some() {
            store.pass_only()
        } else {
            store
        };
        let removed = store.prune(s.results_retention.rounds_keep);
        if removed > 0 {
            deps.log(&format!(
                "resume: removed {removed} tree and environment directories beyond the newest {}",
                s.results_retention.rounds_keep
            ));
        }
        store
    });
    if let Some(store) = &resume {
        deps.log(&format!(
            "resume: lookup took {} ms",
            store.lookup_time().as_millis()
        ));
        let mut left = Vec::new();
        for n in std::mem::take(&mut active) {
            match store.passed(&n).filter(|_| !quarantined.contains(&n)) {
                Some(from) => {
                    deps.log(&match from.strip_prefix(crate::resume::PASS_PREFIX) {
                        Some(name) => format!(
                            "resumed: {n} passed in pass {name} for this tree — not run again"
                        ),
                        None => format!(
                            "resumed: {n} passed in run/attempt {from} for this tree — not run again"
                        ),
                    });
                    let rec = ResultRecord {
                        status: Status::Ok,
                        epoch: now_epoch(),
                        secs: 0,
                        fingerprint: format!("resumed:{from}"),
                        mode: Some(args.mode),
                        producer: Some(producer),
                        rc: Some(0),
                    };
                    batch::write_preempted(&results, &n, &rec);
                    (deps.out)(&suite_line(&n, &rec));
                    preempted.insert(n, rec);
                }
                None => left.push(n),
            }
        }
        active = left;
        if active.is_empty() {
            deps.log("every suite was passed by an earlier attempt of this job — nothing to run");
            let out = results.join(format!("{}.out", crate::unit::SCRIPT));
            let out = fs::read_to_string(out).unwrap_or_default();
            let not_run = match report_left_out(deps, args, &out, rec) {
                Ok(n) => n,
                Err(fault) => return fault,
            };
            return Finish {
                named: Named::boxed(None, not_run),
                ..Finish::green(0)
            };
        }
    }

    ph.mark("resolve");
    let _unit_lease = if crate::unit::selected(&active)
        && !(deps.env)(admission::INHERIT_ENV)
            .as_deref()
            .is_some_and(admission::is_gate_token)
    {
        let Some(l) = admit(admission::Pool::Unit) else {
            return Finish::fault(2, "interrupted", 0);
        };
        shift(Duration::from_secs(l.waited));
        crate::telemetry::note_queue_wait("unit", l.waited);
        if l.waited > 0 {
            deps.log(&format!("queue-wait={}s pool=unit", l.waited));
            ph.mark("admit-unit");
        }
        Some(l)
    } else {
        None
    };
    // ---- the sandbox runner (sp-yx0yu9): a filtered unit run under bwrap, no container ---
    if !to_container.is_empty() {
        deps.log(&format!("unit-tests: runner=container with nested containers for this run: {to_container} marked as needing a container backend"));
    }
    if runs_sandboxed && active.len() == 1 {
        let branch = git(&repo.path, &["rev-parse", "--symbolic-full-name", named])
            .ok()
            .and_then(|r| r.strip_prefix("refs/heads/").map(str::to_string));
        let volume = crate::container::unit_target_volume(branch.as_deref(), &tree);
        let item = branch.unwrap_or_else(|| tree.clone());
        return run_sandboxed(
            args,
            deps,
            &s,
            &wt.path,
            &CleanLabels {
                volume,
                item,
                repo: &repo.name,
            },
            &results,
            rec,
        );
    }
    if crate::unit::selected(&active) {
        if let Err(fault) = plan_test_step(deps, &s, &wt.path, !to_container.is_empty()) {
            return fault;
        }
    }
    // ---- build in place (or stage the prebuilt set: D8) -----------------------------
    let (pdir, artifacts) = match &prebuilt {
        Some(_) => (
            prebuilt::STAGE_DIR.to_string(),
            wt.path.join("target").join(prebuilt::STAGE_DIR),
        ),
        None => (
            profile_dir(&args.profile).to_string(),
            artifacts_dir(&wt.path, &args.profile),
        ),
    };
    let mut build_wall_secs = 0u64;
    // A filtered unit run needs no workspace: the script builds the crates that hold the named
    // tests and the test-bins they declare in the container, so the host builds nothing, the
    // release stages no binary and the instance is not installed (sp-gt2tar).
    let unit_tests_only =
        args.tests.is_some() && active.len() == 1 && crate::unit::selected(&active);
    if let Some(p) = &prebuilt {
        if let Err(e) = prebuilt::stage(p, &artifacts) {
            stderr(&format!(
                "batch: --artifacts: cannot stage {} into {}: {e}",
                p.dir.display(),
                artifacts.display()
            ));
            return Finish::fault(2, "artifacts-stage", 0);
        }
        deps.log(&format!(
            "staged prebuilt {} — artifacts {}",
            p.dir.display(),
            artifacts.display()
        ));
    } else if unit_tests_only {
        deps.log("--tests: no workspace build and no install — the unit tier builds the crates that hold the named tests, and their test-bins, in the container");
    } else {
        // No budget meters a compile: the run's cap stands still and only the hang guard ends it.
        let compiling = cap::hold();
        let build_started = Instant::now();
        let built = build(
            args,
            deps,
            &wt.path,
            br,
            &artifacts,
            Duration::from_secs(s.build_hang_secs),
        );
        let build_took = build_started.elapsed();
        cap::handle().compiled_for(build_took);
        drop(compiling);
        build_wall_secs = build_took.as_secs();
        if let Some(fin) = built {
            return fin;
        }
        shift(build_took);
    }
    if cancelled() {
        return Finish::fault(2, "interrupted", 0);
    }
    if let Some(fin) = warm_conf_gen(&wt.path) {
        return fin;
    }
    ph.mark("build");
    let Some(_test_lease) = admit(admission::Pool::Test) else {
        return Finish::fault(2, "interrupted", 0);
    };
    shift(Duration::from_secs(_test_lease.waited));
    crate::telemetry::note_queue_wait("test", _test_lease.waited);
    if _test_lease.waited > 0 {
        deps.log(&format!("queue-wait={}s pool=test", _test_lease.waited));
        ph.mark("admit-test");
    }

    // ---- container -----------------------------------------------------------------
    let instance = s.instance.clone().unwrap_or_else(|| key[..12].to_string());
    let mut session = Session::new(deps.rt, &instance, &pdir);
    // The staged release's bin/: every binary target of the tree under test (sp-isom7).
    session.bins = match &prebuilt {
        Some(p) => p.names.clone(),
        None if unit_tests_only => Vec::new(),
        None => match prebuilt::required(&wt.path) {
            Ok(r) => r,
            Err(e) => {
                stderr(&format!("testenv: {e}"));
                return Finish::fault(2, "workspace-unreadable", 0);
            }
        },
    };
    session.liveness_retries = s.liveness_retries;
    session.liveness_sleep = Duration::from_secs(s.liveness_sleep);
    session.setup_deadline = setup_cutoff.get();
    session.testdb_cache = crate::fixture::host_testdb_cache(&s.run);
    session.nested_containers = !to_container.is_empty();
    let unit_batch = crate::unit::selected(&active);
    // The target volume and the item its clean is recorded under.
    let mut unit_clean: Option<(String, String)> = None;
    if unit_batch {
        // A branch name keys the volume; a SHA (or any rev that is no local branch) its tree.
        let branch = git(&repo.path, &["rev-parse", "--symbolic-full-name", named])
            .ok()
            .and_then(|r| r.strip_prefix("refs/heads/").map(str::to_string));
        let volume = crate::container::unit_target_volume(branch.as_deref(), &tree);
        session.cargo_target_volume = Some(volume.clone());
        unit_clean = Some((volume, branch.unwrap_or_else(|| tree.clone())));
    }
    // A container slot may eat at most half of what is left of setup: past that the trial
    // judged nothing and says `queue`, rather than being cut mid-wait as `deadline-up`.
    session.queue_bound = setup_cutoff
        .get()
        .map(|c| (c.saturating_duration_since(Instant::now()).as_secs() / 2).max(1));
    // The batch's own owner file: one live run per key, warm or cold (§4.2).
    let key_owner = deps.owner_dir.join(format!("{}.owner", session.name));
    let warm_slot = wt.warm_index();
    if sweep_placement(warm_slot) == SweepPlacement::Detached {
        (deps.spawn_sweep)(&s.run);
        deps.log("orphan sweep spawned detached — off the run's critical path");
    }
    if !claim_owner(&key_owner) {
        deps.log(&format!("{} is already claimed by a live pid — a concurrent run with the same tree+selection is in flight; refusing to share its container", session.name));
        return Finish::fault(2, "concurrent-run", 0);
    }
    // The warm path (§11.2): the slot's spare, else a container of our own on the slot.
    let mut warm_word = "off";
    let mut claimed = false;
    if let Some(i) = warm_slot {
        let claim = if unit_batch {
            warm::Claim::Cold("a unit-tests batch mounts its branch's cargo target volume, which a booted spare lacks".into())
        } else {
            warm::claim(
                deps.rt,
                &s.scratch_root,
                &deps.owner_dir,
                i,
                &wt.path,
                &s.spare_tag(&image_tag),
                setup_cutoff.get(),
            )
        };
        match claim {
            warm::Claim::Spare(name) => {
                session.name = name;
                claimed = true;
            }
            warm::Claim::Cold(why) => {
                deps.log(&format!(
                    "warm slot {i}: {why} — booting a container on the slot"
                ));
                session.name = warm::fresh_name(i);
            }
        }
        warm_word = if claimed { "spare" } else { "cold" };
    }
    let owner_file = deps.owner_dir.join(format!("{}.owner", session.name));
    if owner_file != key_owner && !claim_owner(&owner_file) {
        deps.log(&format!(
            "{} is claimed by another live pid — refusing to share it",
            session.name
        ));
        let _ = fs::remove_file(&key_owner);
        return Finish::fault(2, "concurrent-run", 0);
    }
    if let Some(lc) = &s.landing_containers {
        if let Ok(mut f) = fs::OpenOptions::new().create(true).append(true).open(lc) {
            let _ = writeln!(f, "{}", session.name);
        }
    }
    let home = deps.owner_dir.join(format!("spira-batch-{instance}"));
    let _ = fs::create_dir_all(&home);
    let recorded_in = session_owner(deps)
        .filter(|_| !session.name.starts_with(warm::PREFIX))
        .and_then(|owner| match spira_config::session_containers::register(&s.run, &owner, &session.name) {
            Ok(()) => Some(s.run.clone()),
            Err(e) => {
                deps.log(&format!("{} is not recorded for its session ({e}); the session's end will not find it", session.name));
                None
            }
        });
    let recorded = match &s.pass_home {
        Some(pass) => pass_record(pass, &session.name, deps).map(Some),
        None => Ok(None),
    };
    session.pass_record = recorded.as_ref().ok().cloned().flatten();
    let guard = ContainerGuard::new(&session, owner_file, Some(key_owner), home, deps)
        .recorded_in(recorded_in);
    if let Err(e) = recorded {
        deps.log(&format!(
            "cannot record {} under the pass's home: {e}",
            session.name
        ));
        return Finish::fault(2, "pass-record", 0);
    }
    // A spare is already running: on record with its ID before any other work.
    let spare_named = if claimed {
        identify(&session, deps)
    } else {
        Ok(())
    };

    // sp-vkmgmx: only a `# requires: testenv` suite uses the instance's systemd user units, so
    // a session whose suites declare none is configured (every suite's SPIRA_TOML) and never
    // installed. The unit tier is not a corpus suite and declares nothing, so it keeps its
    // install.
    let provision = Provision::for_batch(
        !s.skip_install && !(unit_tests_only && prebuilt.is_none()),
        unit_batch || active.iter().any(|n| headers[n].needs_install()),
    );
    deps.log(&format!("setup: session {}", provision.describe()));
    let runner = match crate::plan::stage_runner(&wt.path, &deps.runner_exe) {
        Ok(_) => format!("{WORKSPACE}/{}", crate::plan::RUNNER_REL),
        Err(e) => {
            deps.log(&format!(
                "cannot stage the setup runner into {}: {e}",
                wt.path.display()
            ));
            return Finish::fault(2, "stage", 0);
        }
    };
    let setup_log = std::sync::Mutex::new(Vec::<String>::new());
    let up = if claimed {
        deps.log(&format!(
            "claimed warm spare {} (branch {br}) — booted before this trial, torn down after it",
            session.name
        ));
        match spare_named {
            Ok(()) => session.probe(),
            Err(e) => Err(crate::fixture::Fault::Up(e)),
        }
    } else {
        deps.log(&format!(
            "starting container {} (branch {br})",
            session.name
        ));
        session
            .up(&wt.path)
            .and_then(|()| identify(&session, deps).map_err(crate::fixture::Fault::Up))
    };
    ph.mark("up");
    let setup_res = up.is_ok().then(|| {
        session.setup(
            &runner,
            provision,
            active.iter().flat_map(|n| headers[n].checkable_requires()),
            &|m| {
                setup_log
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .push(m.to_string());
                deps.log(m)
            },
        )
    });
    if let Err(f) = up {
        if let crate::fixture::Fault::Deadline(p) = f {
            share_note(p, &ph);
            return Finish::fault(2, deadline_reason(p), 0);
        }
        if f == crate::fixture::Fault::Queue {
            deps.log("no container slot came free inside the queue bound — no verdict; the trial judged nothing");
            return Finish::fault(2, "queue", 0);
        }
        deps.log(f.message());
        let reason = if f == crate::fixture::Fault::ImageNotReady {
            "image-not-ready"
        } else {
            "container-up"
        };
        return Finish::fault(f.rc(), reason, 0);
    }
    // ---- setup (ran above): stage, install, requirements, testdb template — ONE exec (§11.4) ------
    // The tree under test is staged as a release whether or not the install runs: every
    // exec's PATH is built from it (DESIGN.md §5). Each podman exec pays podman's global
    // locks, whose cost under load is set by everyone else's podman calls and the host's
    // flush latency (sp-t26yx), so the whole setup is one exec of our own runner.
    let setup = match setup_res {
        Some(Ok(v)) => v,
        Some(Err(SetupFault {
            fault: crate::fixture::Fault::Deadline(p),
            ..
        })) => {
            share_note(p, &ph);
            return Finish::fault(2, deadline_reason(p), 0);
        }
        Some(Err(SetupFault { fault, reason })) => {
            deps.log(fault.message());
            let steps = setup_log
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .join("\n");
            append_fixture_fault(
                &results,
                &fixture_fault_text("main", fault.message(), reason, &steps),
            );
            return Finish::fault(fault.rc(), reason, 0).in_session("main");
        }
        None => return Finish::fault(2, "container-up", 0),
    };
    // podman's own cost of the exec is the install phase's, where each exec used to pay it;
    // the testdb share stays open for the embedded fallback below (D11).
    let part = |p: &str| {
        setup
            .phase_secs
            .iter()
            .find(|(n, _)| *n == p)
            .map(|(_, s)| *s)
            .unwrap_or(0.0)
    };
    ph.mark_split(
        &[
            ("install", part("install")),
            ("requirements", part("requirements")),
        ],
        part("testdb"),
    );
    let unmet = setup.unmet.clone();
    for t in &unmet {
        deps.log(&format!("requirement not met in container: {t}"));
    }
    let mut runnable: Vec<String> = Vec::new();
    for n in &active {
        let missing: Vec<&str> = headers[n]
            .requires
            .iter()
            .map(String::as_str)
            .filter(|t| unmet.contains(*t))
            .collect();
        if missing.is_empty() {
            runnable.push(n.clone());
        } else {
            let rec = ResultRecord {
                status: Status::SkipReq,
                epoch: now_epoch(),
                secs: 0,
                fingerprint: format!("requires:{}", missing.join(",")),
                mode: Some(args.mode),
                producer: Some(producer),
                rc: None,
            };
            let rec = rec.skip_as_red(quarantined.contains(n));
            batch::write_preempted(&results, n, &rec);
            (deps.out)(&suite_line(n, &rec));
            preempted.insert(n.clone(), rec);
        }
    }
    if runnable.is_empty() {
        // Pre-emption is not automatically green: an unmet requirement is red like any other.
        let reds: Vec<String> = active
            .iter()
            .filter(|n| preempted.get(*n).is_some_and(|r| r.status.blocking()))
            .cloned()
            .collect();
        guard.settle();
        if reds.is_empty() {
            deps.log("all suites pre-empted by unmet requirements — nothing to run");
            return Finish::empty(0);
        }
        deps.log(&format!(
            "{} suite(s) red (undeclared skip/skip-req) — no suite was runnable",
            reds.len()
        ));
        let results_s = results.display().to_string();
        let run_env = [("SPIRA_RUN", s.run.display().to_string())];
        if let Some((_, o)) = gate_diag(deps, &artifacts, &results_s, &run_env) {
            for l in o.lines() {
                (deps.out)(l);
            }
        }
        if verdict_ttl > 0 {
            let _ = fs::create_dir_all(&s.verdicts);
            let f = VerdictFile::new(
                Verdict::Red,
                iso_utc(now_epoch()),
                now_epoch(),
                Some(reds.join(" ")),
                override_reason,
            );
            let _ = fs::write(&verdict_path, f.render());
        }
        if let Some(gt) = deps.which("gate-timing.sh") {
            let _ = helper(&gt, &[&results_s, "red"], &run_env, None);
        }
        return Finish {
            rc: 1,
            ran: 0,
            red: reds.len(),
            reason: None,
            cached: None,
            selected_none: false,
            deferred: None,
            skipped: 0,
            session: None,
            named: Named::boxed(first_red_case(&results, &reds), None),
            timing: None,
        };
    }

    // ---- test databases (DESIGN-testdb.md §2.4) -----------------------------------------
    // The server template first: when it builds, every suite gets a private sql-server
    // fixture and no embedded baseline is built. A `bd` call against an embedded store opens
    // the Dolt engine and replays its journal every time (sp-34ru2: 61 % of suite wall).
    let tpl = &setup.template;
    let fixtures = if tpl.ok() {
        deps.log(&format!(
            "testdb template ready in {} ms (under {}) — every suite gets a private server fixture",
            setup.template_ms,
            crate::fixture::CONTAINER_TESTDB_ROOT
        ));
        if let Some(m) = session.keep_template(tpl) {
            deps.log(&m);
        }
        Fixtures::Server
    } else {
        deps.log(&format!(
            "testdb template build failed (rc={}) — falling back to the embedded baseline; server-mode suites will report it:\n{}",
            tpl.rc,
            tpl.tail(20)
        ));
        deps.log(&format!(
            "building shared testdb baseline in {}",
            session.name
        ));
        let (testdb, bl_out) = session.baseline();
        if bl_out.rc == RC_DEADLINE {
            share_note("testdb", &ph);
            return Finish::fault(2, deadline_reason("testdb"), 0);
        }
        match testdb {
            Some(t) => Fixtures::Shared(t),
            None => {
                eprint!("{}", bl_out.output);
                Fixtures::PerSuite
            }
        }
    };
    deps.log(&format!("testdb: {}", fixtures.describe()));
    ph.mark("testdb");
    if past_cutoff() {
        share_note("testdb", &ph);
        return Finish::fault(2, deadline_reason("testdb"), 0);
    }
    let setup_secs = setup_so_far();

    // ---- schedule ------------------------------------------------------------------
    let meminfo = util::read(&format!("{}/meminfo", system_paths::PROC));
    let mx = schedule::maxpar(&MaxparInputs {
        nproc: util::nproc(),
        ceiling: s.maxpar_ceiling,
        mem_avail_mib: s.mem_avail_mib.unwrap_or_else(|| {
            spira_config::proc_table::memory_available_kib().unwrap_or(0) as i64 / 1024
        }),
        mem_reserve_mib: s.mem_reserve_mib,
        mem_per_suite_mib: s.mem_per_suite_mib,
        requested: s.maxpar_requested,
    });
    let jobs: Vec<Job> = runnable
        .iter()
        .map(|n| Job {
            weight: headers[n].pids.unwrap_or(schedule::DEFAULT_PIDS_WEIGHT),
            ..Job::new(
                n,
                headers[n].exclusive.clone().or_else(|| {
                    (n == crate::unit::SCRIPT && runnable.len() > 1).then(|| UNIT_ALONE.to_string())
                }),
            )
        })
        .collect();
    // Order is never implicit: an explicit --suites list is the caller's order and runs exactly
    // as given (exclusive suites first, in their given order).
    let jobs = match args.mode {
        Mode::Serial => jobs,
        Mode::Parallel => schedule::given(&jobs),
    };
    match args.mode {
        // sp-tj8k3: maxpar is always a positive, bounded count now — "unlimited" is no
        // longer a value `mx.value` ever carries (0 refuses before this point is reached).
        Mode::Parallel => deps.log(&format!(
            "running {} suite(s) in {} (mode: parallel, maxpar: {} [{}-bound: cpu={} ceiling={} hardware={}])",
            jobs.len(),
            session.name,
            mx.value,
            mx.binding.as_str(),
            util::nproc(),
            mx.cpu_ceiling,
            mx.hardware
        )),
        Mode::Serial => deps.log(&format!("running {} suite(s) in {} (mode: serial, nproc: {})", jobs.len(), session.name, util::nproc())),
    }

    let host = util::hostname();
    let run_root = s.run.clone();
    let filtered = args.tests.is_some();
    let branch = br.clone();
    let tiers: HashMap<String, String> = headers
        .iter()
        .map(|(k, h)| (k.clone(), h.tier.clone()))
        .collect();
    let timing_hook = |suite: &str, rc: i32, secs: u64, calls: u64, ms: u64| {
        let row = SuiteTimingRow {
            run_id: s.run_id.clone(),
            branch: branch.clone(),
            suite: suite.into(),
            rc: rc as i64,
            wall_secs: secs,
            bd_calls: calls,
            bd_ms: ms,
            mode: args.mode.as_str().into(),
            tier: tiers.get(suite).cloned().unwrap_or_default(),
            setup_secs: None,
            excused_secs: None,
            phases: None,
            warm: None,
            suites: None,
            load_start: None,
            load_end: None,
        };
        // A filtered unit tier's seconds are no sample of the full tier's wall time.
        if !filtered {
            let _ = timing::append(
                &run_root,
                timing::SUITE_TIMING,
                &iso_utc(now_epoch()),
                &host,
                &row,
            );
        }
    };
    let psi_threshold = s.psi_threshold;
    let psi = move || {
        psi_threshold > 0.0
            && util::psi_some_avg10(&util::read(&format!(
                "{}/memory",
                system_paths::PROC_PRESSURE
            )))
            .is_some_and(|v| v > psi_threshold)
    };
    let out_fn = deps.out;
    let log_hook = move |m: &str| out_fn(&format!("{} spira: batch: {m}", iso_utc(now_epoch())));
    let hooks = Hooks {
        log: &log_hook,
        line: deps.out,
        timing: &timing_hook,
        psi_high: &psi,
    };
    let cfg = BatchCfg {
        mode: args.mode,
        producer,
        results: results.clone(),
        timeout: (s.suite_timeout > 0).then(|| Duration::from_secs(s.suite_timeout)),
        maxpar: mx.value,
        pids_budget: schedule::pids_budget(),
        exec_fault_threshold: s.exec_fault_threshold,
        quarantined: quarantined.clone(),
        psi_pause: Duration::from_secs(5),
        liveness_every: Duration::from_secs(5),
        // D9: what is left of the trial's budget, not S from here.
        deadline: deadline_at
            .get()
            .map(|d| d.saturating_duration_since(Instant::now())),
        embedded_only: active
            .iter()
            .filter(|n| headers[*n].testdb_embedded)
            .cloned()
            .collect(),
        resume: resume.clone(),
        unit_build: unit_batch.then(|| crate::unit::BuildGuard {
            tree: wt.path.clone(),
            hang: Duration::from_secs(s.build_hang_secs),
            cap: cap::handle(),
            compile: Default::default(),
        }),
    };
    if let (Some(d), Some(left)) = (args.deadline, cfg.deadline) {
        deps.log(&format!(
            "deadline {d}s on the trial — setup took {setup_secs}s, the suites get the remaining {}s; suites not finished by then are deferred",
            left.as_secs()
        ));
    }
    let cpu0 = util::cpu_jiffies(&util::read(&format!("{}/stat", system_paths::PROC)));
    let t_suites = Instant::now();
    let outcome = batch::run(&session, &cfg, &hooks, &fixtures, &jobs);
    if let Some((volume, item)) = &unit_clean {
        crate::unit::push_clean_report(&wt.path, volume, item, &repo.name, &clean_sink());
    }
    if let Some(store) = &resume {
        store.flush();
    }
    let suites_wall = t_suites.elapsed().as_secs();
    ph.mark("suites");
    let cpu1 = util::cpu_jiffies(&util::read(&format!("{}/stat", system_paths::PROC)));

    if args.mode == Mode::Parallel {
        if let Some(peak) = session.cgroup_peak_mib() {
            let per_slot = if mx.value > 0 {
                peak / mx.value as u64
            } else {
                peak
            };
            deps.log(&format!(
                "cgroup peak {peak}MiB (maxpar {}, ~{per_slot}MiB/slot; budget {}MiB/suite)",
                mx.value, s.mem_per_suite_mib
            ));
            let total = util::meminfo_kb(&meminfo, "MemTotal").unwrap_or(0) / 1024;
            if s.peak_warn_frac > 0 && total > 0 && peak > total * s.peak_warn_frac / 100 {
                deps.log(&format!("WARNING cgroup peak {peak}MiB exceeds {}% of MemTotal ({total}MiB) — SPIRA_BATCH_PEAK_WARN_FRAC or runner allocation needs adjustment", s.peak_warn_frac));
            }
        }
    }

    if let Some(line) = session.pids_peak_line() {
        deps.log(&line);
    }

    // ---- unreached: selected, no record, never overwriting a completed one ---------
    let mut records = outcome.records.clone();
    records.extend(preempted);
    for n in &selected {
        if records.contains_key(n) || results.join(format!("{n}.result")).exists() {
            continue;
        }
        let rec = ResultRecord::unreached(now_epoch());
        batch::write_preempted(&results, n, &rec);
        (deps.out)(&suite_line(n, &rec));
        records.insert(n.clone(), rec);
    }
    let ran = records
        .values()
        .filter(|r| r.status.executed() && !matches!(r.status, Status::Skip | Status::SkipReq))
        .count();

    // ---- metadata, timings ---------------------------------------------------------
    write_meta(
        &results,
        "batch.meta",
        &[
            ("image_tag", image_tag.clone()),
            ("branch", named.clone()),
            ("base", base.clone()),
            ("tested", br.clone()),
            ("key", key.clone()),
            ("mode", args.mode.as_str().into()),
            ("selection", producer.as_str().into()),
            ("profile", key_profile.clone()),
            (
                "artifacts",
                prebuilt
                    .as_ref()
                    .map(|p| p.dir.clone())
                    .unwrap_or_else(|| artifacts.clone())
                    .display()
                    .to_string(),
            ),
            ("worktree", wt.path.display().to_string()),
            ("tree", tree.clone()),
        ]
        .into_iter()
        .chain(
            prebuilt
                .as_ref()
                .map(|p| {
                    [
                        ("build", "prebuilt".to_string()),
                        ("artifacts_id", p.id.clone()),
                        ("staged", artifacts.display().to_string()),
                    ]
                })
                .into_iter()
                .flatten(),
        )
        .chain(
            args.deadline
                .map(|d| {
                    let names: Vec<&str> = selected
                        .iter()
                        .filter(|n| {
                            records
                                .get(*n)
                                .is_some_and(|r| r.status == Status::Deferred)
                        })
                        .map(String::as_str)
                        .collect();
                    [
                        ("deadline", d.to_string()),
                        ("deferred", names.len().to_string()),
                        ("deferred_suites", names.join(" ")),
                    ]
                })
                .into_iter()
                .flatten(),
        )
        .collect::<Vec<_>>(),
    );
    // A prebuilt run builds nothing, so it has no build phase to record.
    if let Some(id) = s.round_batch_id.as_ref().filter(|_| prebuilt.is_none()) {
        let batch_wall = t_batch.elapsed().as_secs();
        let reds = records.values().filter(|r| r.status.blocking()).count() as u64;
        let row = RoundPhaseRow {
            batch_id: id.clone(),
            phase: "build".into(),
            secs: batch_wall,
            members: s.round_members,
            reds,
        };
        let _ = timing::append(&s.run, timing::ROUND, &iso_utc(now_epoch()), &host, &row);
    }
    let cpu_pct = match (cpu0, cpu1) {
        (Some(a), Some(b)) => util::cpu_busy_pct(a, b)
            .map(|v| v.to_string())
            .unwrap_or_else(|| "-".into()),
        _ => "-".into(),
    };
    write_meta(
        &results,
        "runner.meta",
        &[
            ("nproc", util::nproc().to_string()),
            (
                "memtotal_kb",
                util::meminfo_kb(&meminfo, "MemTotal")
                    .map(|v| v.to_string())
                    .unwrap_or_else(|| "-".into()),
            ),
            (
                "maxpar",
                s.maxpar_requested
                    .map(|v| v.to_string())
                    .unwrap_or_else(|| util::nproc().to_string()),
            ),
            ("cpu_busy_pct", cpu_pct),
            ("suites_wall_s", suites_wall.to_string()),
            ("build_wall_s", build_wall_secs.to_string()),
            ("suite_cap_s", s.suite_cap.to_string()),
        ],
    );
    let t_tail = Instant::now();
    let bd_paths: Vec<String> = selected
        .iter()
        .map(|n| format!("{}/{n}.log", session.bd_timing_dir()))
        .collect();
    let bd_ms: HashMap<String, u64> = selected
        .iter()
        .zip(session.read_files(&bd_paths))
        .filter_map(|(n, t)| {
            (!t.trim().is_empty()).then(|| (n.clone(), timing::bd_totals(t.trim_end()).1))
        })
        .collect();
    deps.log(&format!(
        "tail: bd timing read for {} suites in {}s",
        bd_paths.len(),
        t_tail.elapsed().as_secs()
    ));
    let tsv: String = selected
        .iter()
        .filter_map(|n| {
            let r = records.get(n)?;
            Some(format!(
                "{n}\t{}\t{}\t{}\n",
                r.secs,
                r.status.as_str(),
                bd_ms
                    .get(n)
                    .map(|v| v.to_string())
                    .unwrap_or_else(|| "-".into())
            ))
        })
        .collect();
    let _ = fs::write(results.join("timing.tsv"), tsv);
    deps.log(&format!("testdb: {} used", fixtures.describe()));
    ph.mark("post");
    let t_down = Instant::now();
    guard.settle();
    ph.mark("teardown");
    deps.log(&format!("tail: teardown {}s", t_down.elapsed().as_secs()));
    let batch_wall = t_batch.elapsed().as_secs();
    let _ = timing::append(
        &run_root,
        timing::SUITE_TIMING,
        &iso_utc(now_epoch()),
        &host,
        &SuiteTimingRow {
            setup_secs: Some(setup_secs),
            excused_secs: Some(excused.get().as_secs()),
            phases: Some(ph.render()),
            warm: Some(warm_word.into()),
            suites: Some(ran as u64),
            load_start,
            load_end: timing::load1(),
            ..SuiteTimingRow::new(
                &s.run_id,
                br,
                timing::BATCH_ROW,
                0,
                batch_wall,
                args.mode.as_str(),
            )
        },
    );
    deps.log(&format!("wall {batch_wall}s"));
    deps.log(&format!(
        "phases: {} (setup {setup_secs}s, warm: {warm_word})",
        ph.render()
    ));
    if args.deadline.is_some() {
        if let Ok(mut f) = fs::OpenOptions::new()
            .append(true)
            .open(results.join("batch.meta"))
        {
            let _ = writeln!(
                f,
                "phases={}\nwarm={warm_word}\nsetup_secs={setup_secs}",
                ph.render()
            );
        }
    }

    // ---- judge ---------------------------------------------------------------------
    if outcome.cancelled {
        deps.log("interrupted — suites not all run");
        return Finish::fault(2, "interrupted", ran);
    }
    if let Some(k) = outcome.exec_fault {
        deps.log(&format!(
            "harness fault — exec failures, not suite reds ({k})"
        ));
        return Finish::fault(2, "exec-storm", ran);
    }
    if let Some(d) = &outcome.container_dead {
        deps.log(&format!("harness fault — container died mid-batch ({d})"));
        return Finish::fault(2, "container-died", ran);
    }
    if let Some(d) = &outcome.account_fault {
        deps.log(&format!("harness fault — {d}"));
        return Finish::fault(2, "user-account", ran);
    }
    if let Some(d) = &outcome.disk_fault {
        deps.log(&format!(
            "harness fault — disk full, not a suite defect: {d}"
        ));
        return Finish::fault(2, "disk-full", ran);
    }
    // sp-3azqi: podman's own exec lost one or more suites' exit status (conmon's
    // exit-file wait gave up under load) — their verdict is unknown, never a red, and
    // takes priority over whatever other suites did: a batch that can't vouch for every
    // suite reports VERDICT FAULT, not RED, and names the ones it lost.
    if records
        .get(crate::unit::SCRIPT)
        .is_some_and(|r| r.rc == Some(gate::compose::NO_NEXTEST_RC))
    {
        return no_nextest(deps, "container", ran);
    }
    if !to_container.is_empty()
        && records
            .get(crate::unit::SCRIPT)
            .is_some_and(|r| r.rc == Some(crate::unit::NESTED_SETUP_RC))
    {
        deps.log(
            "unit-tests: the container could not run containers of its own — no test was judged",
        );
        return Finish::fault(2, "nested-containers", ran);
    }
    let faulted = outcome.faulted();
    if !faulted.is_empty() {
        deps.log(&format!(
            "harness fault — podman lost the exit status for {} suite(s), not a suite defect: {}",
            faulted.len(),
            faulted.join(" ")
        ));
        return Finish::fault(2, "exec-lost", ran);
    }
    let not_run = match report_left_out(
        deps,
        args,
        &fs::read_to_string(results.join(format!("{}.out", crate::unit::SCRIPT)))
            .unwrap_or_default(),
        rec,
    ) {
        Ok(n) => n,
        Err(fault) => return fault,
    };
    // A marked test `--tests` named was left out: nothing is concluded here, nor cached.
    let run_again = args.tests.is_some() && args.nested_containers.is_empty() && not_run.is_some();
    if let Some(t) = &args.tests {
        let out = fs::read_to_string(results.join(format!("{}.out", crate::unit::SCRIPT)))
            .unwrap_or_default();
        let names = crate::unit::tests_ran(&out);
        deps.log(&format!(
            "unit-tests: --tests {} ran {} test(s): {}",
            t.join(","),
            names.len(),
            names.join(" ")
        ));
        // law-absence-needs-a-positive-control: each name the verdict claims must have run a test.
        let unmatched: Vec<&str> = t
            .iter()
            .map(String::as_str)
            .filter(|f| !names.iter().any(|n| n.contains(f)))
            .filter(|f| !crate::unit::denied(&out, f, &denied_tests))
            .collect();
        if !unmatched.is_empty()
            && !run_again
            && records
                .get(crate::unit::SCRIPT)
                .is_some_and(|r| r.status == Status::Ok)
        {
            deps.log(&format!(
                "unit-tests: no test matched {} — no verdict",
                unmatched.join(",")
            ));
            return Finish::fault(2, "tests-matched-none", ran);
        }
    }
    let qreds = outcome.quarantined_reds();
    if !qreds.is_empty() {
        deps.log(&format!(
            "quarantined red (not blocking): {}",
            qreds.join(", ")
        ));
    }
    let reds: Vec<String> = selected
        .iter()
        .filter(|n| records.get(*n).is_some_and(|r| r.status.blocking()))
        .cloned()
        .collect();
    let deferred: Vec<String> = selected
        .iter()
        .filter(|n| {
            records
                .get(*n)
                .is_some_and(|r| r.status == Status::Deferred)
        })
        .cloned()
        .collect();
    let deferred_count = args.deadline.map(|d| (deferred.len() as u32, d as u32));
    // D9: a trial whose every runnable suite was deferred judged nothing — not a pass.
    if args.deadline.is_some() && ran == 0 && !deferred.is_empty() && reds.is_empty() {
        deps.log(&format!(
            "no suite finished inside the budget ({} deferred) — no verdict",
            deferred.len()
        ));
        return Finish::fault(2, "deadline-suites", 0);
    }
    if !deferred.is_empty() {
        deps.log(&format!(
            "{} suite(s) deferred by the deadline (the round covers them): {}",
            deferred.len(),
            deferred.join(" ")
        ));
    }
    let run_env = [("SPIRA_RUN", s.run.display().to_string())];
    let results_s = results.display().to_string();
    if !reds.is_empty() {
        deps.log(&format!("{} suite(s) red", reds.len()));
        if reds.iter().any(|r| r == crate::unit::SCRIPT) {
            let out = fs::read_to_string(results.join(format!("{}.out", crate::unit::SCRIPT)))
                .unwrap_or_default();
            for l in crate::unit::failing_report(&out) {
                deps.log(&l);
            }
        }
        if let Some((_, o)) = gate_diag(deps, &artifacts, &results_s, &run_env) {
            for l in o.lines() {
                (deps.out)(l);
            }
        }
        if verdict_ttl > 0 {
            let _ = fs::create_dir_all(&s.verdicts);
            let f = VerdictFile::new(
                Verdict::Red,
                iso_utc(now_epoch()),
                now_epoch(),
                Some(reds.join(" ")),
                override_reason,
            );
            let _ = fs::write(&verdict_path, f.render());
        }
        if let Some(gt) = deps.which("gate-timing.sh") {
            let _ = helper(&gt, &[&results_s, "red"], &run_env, None);
        }
        return Finish {
            rc: 1,
            ran,
            red: reds.len(),
            reason: None,
            cached: None,
            selected_none: false,
            deferred: deferred_count,
            skipped: 0,
            session: None,
            named: Named::boxed(first_red_case(&results, &reds), not_run.clone()),
            timing: None,
        };
    }
    if run_again {
        return Finish {
            named: Named::boxed(None, not_run),
            ..Finish::green(ran)
        };
    }
    if verdict_ttl > 0 {
        let _ = fs::create_dir_all(&s.verdicts);
        // A deadline-cut green is recorded as partial, never as a full green (D7).
        let mut f = VerdictFile::new(
            if deferred.is_empty() {
                Verdict::Green
            } else {
                Verdict::Partial
            },
            iso_utc(now_epoch()),
            now_epoch(),
            None,
            override_reason,
        );
        if !deferred.is_empty() {
            f.deferred_suites = Some(deferred.join(" "));
        }
        let _ = fs::write(&verdict_path, f.render());
    }
    if deferred.is_empty() {
        deps.log("all suites passed");
    } else {
        deps.log("every suite that finished before the deadline passed");
    }
    if ran > 0 {
        if let Err(e) = write_results_jsonl(&results, &suite_dir) {
            deps.log(&format!("results.jsonl not written: {e}"));
        }
    }
    if let Some(gt) = deps.which("gate-timing.sh") {
        let _ = helper(&gt, &[&results_s, "green"], &run_env, None);
    }
    Finish {
        deferred: deferred_count,
        skipped: 0,
        named: Named::boxed(None, not_run),
        ..Finish::green(ran)
    }
}

/// The `results.jsonl` of a green run, with the rows gate-diag writes for a red one.
fn write_results_jsonl(results: &Path, suite_dir: &Path) -> std::io::Result<()> {
    let mut files: Vec<PathBuf> = fs::read_dir(results)?
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "result"))
        .collect();
    files.sort();
    // gate-diag reads each of these with its trailing newlines trimmed.
    let read = |p: &Path| {
        fs::read_to_string(p)
            .ok()
            .map(|t| t.trim_end_matches('\n').to_string())
    };
    let mut rows = String::new();
    for path in files {
        let Some(suite) = path.file_stem().and_then(|s| s.to_str()) else {
            continue;
        };
        let record = read(&path).and_then(|t| ResultRecord::parse(&t));
        let (status, secs) = record.map_or(("red", 0), |r| (r.status.as_str(), r.secs));
        let source = read(&suite_dir.join(suite)).unwrap_or_default();
        let out = read(&path.with_extension("out"));
        rows.push_str(&crate::tap::jsonl_rows(
            suite,
            &source,
            out.as_deref(),
            status,
            &secs.to_string(),
        ));
    }
    fs::write(results.join("results.jsonl"), rows)
}

/// `testenv warm refill <i>` (DESIGN.md §11.2): wait for slot `i`'s lock, run the orphan
/// sweeps the trials no longer run inline, boot the slot's spare and record it. Detached from
/// the trial that spawned it; a failure only means the next trial boots cold.
pub fn warm_refill(i: usize, deps: &Deps) -> i32 {
    let s = deps.settings.clone();
    let (_, lock_path, _) = warm::paths(&s.scratch_root, i);
    let end = Instant::now() + Duration::from_secs(s.warm_boot_timeout);
    let lock = loop {
        if let Some(l) = worktree::try_lock(&lock_path) {
            break l;
        }
        if Instant::now() >= end {
            deps.log(&format!(
                "warm refill {i}: slot still busy after {}s — no spare",
                s.warm_boot_timeout
            ));
            return 1;
        }
        std::thread::sleep(Duration::from_secs(1));
    };
    sweep_orphans(&s, deps);
    warm::sweep(
        deps.rt,
        &deps.owner_dir,
        &s.scratch_root,
        s.warm_slots,
        s.orphan_min_age,
        &|n| {
            deps.rt
                .inspect(n, "{{.State.StartedAt}}")
                .and_then(|t| parse_started_at(&t))
        },
        &|m| deps.log(m),
    );
    // sp-s8v5r: before adding another ~4.5 GB spare to the scratch root, shed whatever
    // idle warm slots real free space there can no longer afford (never this slot — its
    // own lock is held above). Reduce the COUNT, never throttle the job.
    warm::shed(
        deps.rt,
        &deps.owner_dir,
        s.warm_slots,
        s.warm_shed_free_mib,
        &s.scratch_root,
        &worktree::free_mib,
        &|m| deps.log(m),
    );
    let tag = deps.rt.testenv(&["tag".into()], Some(end));
    let tag = tag.output.trim().to_string();
    if tag.is_empty() {
        deps.log(&format!("warm refill {i}: no image tag — no spare"));
        return 1;
    }
    let left = end.saturating_duration_since(Instant::now());
    let rc = match warm::boot(
        deps.rt,
        &s.run,
        &s.scratch_root,
        &deps.owner_dir,
        i,
        &s.spare_tag(&tag),
        left,
    ) {
        Ok(Some(n)) => {
            deps.log(&format!(
                "warm refill {i}: spare {n} booted and recorded (image {tag})"
            ));
            0
        }
        Ok(None) => {
            deps.log(&format!(
                "warm refill {i}: a live spare is already recorded"
            ));
            0
        }
        Err(e) => {
            deps.log(&format!("warm refill {i}: {e}"));
            1
        }
    };
    drop(lock);
    rc
}

/// `testenv warm sweep`: both orphan sweeps, detached from the gate trial that spawned it
/// (D12). One sweeper at a time: a sweep already running is this one's work done.
pub fn warm_sweep(deps: &Deps) -> i32 {
    let s = deps.settings.clone();
    let Some(_lock) = worktree::try_lock(&s.run.join("testenv-sweep.lock")) else {
        return 0;
    };
    sweep_orphans(&s, deps);
    warm::sweep(
        deps.rt,
        &deps.owner_dir,
        &s.scratch_root,
        s.warm_slots,
        s.orphan_min_age,
        &|n| {
            deps.rt
                .inspect(n, "{{.State.StartedAt}}")
                .and_then(|t| parse_started_at(&t))
        },
        &|m| deps.log(m),
    );
    // sp-s8v5r: the scratch root's real free space, not its byte usage, is what paged
    // "Disk quota exceeded" — reduce the COUNT of warm slots when it runs short, rather
    // than throttle a trial (law-reduce-the-count-never-throttle-the-job).
    warm::shed(
        deps.rt,
        &deps.owner_dir,
        s.warm_slots,
        s.warm_shed_free_mib,
        &s.scratch_root,
        &worktree::free_mib,
        &|m| deps.log(m),
    );
    sweep_scratch(deps);
    0
}

/// Fixture scratch older than a day (SPIRA_SCRATCH_SWEEP_PREFIXES /
/// SPIRA_SCRATCH_SWEEP_MIN_AGE_HOURS): a crashed suite's leftovers must not fill the
/// shared tmpfs for the next gate.
fn sweep_scratch(deps: &Deps) {
    const DEFAULT: &str = "testenv-testdb-priv spira-toml loom-shim loom-fake spira-claim-unpoison spira-claim-test batcher-cut- sop-test queue-test- install-units-test strand-lc work-switch tl-run.";
    let var = |k: &str| std::env::var(k).ok().filter(|v| !v.trim().is_empty());
    let prefixes = var("SPIRA_SCRATCH_SWEEP_PREFIXES").unwrap_or_else(|| DEFAULT.into());
    let hours = var("SPIRA_SCRATCH_SWEEP_MIN_AGE_HOURS")
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(24);
    let prefixes: Vec<&str> = prefixes.split_whitespace().collect();
    let gone = spira_config::scratch::sweep(
        Path::new(system_paths::TMP),
        &prefixes,
        std::time::Duration::from_secs(hours * 3600),
    );
    if !gone.is_empty() {
        deps.log(&format!(
            "swept {} stale scratch entries from /tmp",
            gone.len()
        ));
    }
}

/// The branch's target volume name, and what the run's clean is recorded under.
struct CleanLabels<'a> {
    volume: String,
    item: String,
    repo: &'a str,
}

/// Leaves the unit script the round's test step; the answer is the test threads it was given.
fn plan_test_step(deps: &Deps, s: &Settings, tree: &Path, nested: bool) -> Result<u64, Finish> {
    let threads = (deps.env)("RUST_TEST_THREADS")
        .and_then(|v| v.trim().parse().ok())
        .unwrap_or(spira_config::admission::RUN_TEST_THREADS);
    crate::unit::workspace_metadata(tree)
        .and_then(|meta| {
            crate::unit::write_test_step(
                tree,
                &meta,
                s.unit_deadline,
                s.integration_deadline,
                threads,
                nested,
            )
        })
        .map_err(|e| {
            deps.log(&format!("unit-tests: {e}"));
            Finish::fault(2, "unit-run-plan", 0)
        })?;
    Ok(threads)
}

fn no_nextest(deps: &Deps, runner: &str, ran: usize) -> Finish {
    deps.log(&format!(
        "unit-tests: the {runner} could not start cargo nextest — no test was judged"
    ));
    Finish::fault(2, "unit-no-nextest", ran)
}

/// Ends the run's hold on its branch target and prunes the root, however the run returns.
struct BranchTarget<'a, 'd> {
    held: Option<crate::sandbox::InUse>,
    root: &'a Path,
    target: PathBuf,
    keep: usize,
    deps: &'a Deps<'d>,
}

impl Drop for BranchTarget<'_, '_> {
    fn drop(&mut self) {
        // Its age for a later prune is when it was last used, not when this run began.
        crate::sandbox::touch(&self.target);
        self.held = None;
        for gone in crate::sandbox::prune_targets(self.root, &self.target, self.keep) {
            self.deps.log(&format!(
                "unit-tests: pruned the least recently used sandbox target {}",
                gone.display()
            ));
        }
    }
}

/// A filtered unit run in the sandbox (sp-yx0yu9): `spira/unit-tests.sh` under bwrap in this
/// run's worktree, its cargo target kept per branch under `testenv.sandbox_target_root`. The
/// same `.out`/`.result` files and verdict as the container path; no image, volume or test DB.
fn run_sandboxed(
    args: &RunArgs,
    deps: &Deps,
    s: &Settings,
    tree: &Path,
    labels: &CleanLabels,
    results: &Path,
    rec: &std::cell::RefCell<gate::unitrecord::UnitRecord>,
) -> Finish {
    let script = crate::unit::SCRIPT;
    let CleanLabels { volume, item, repo } = labels;
    // THE SESSION'S ONE TARGET (sp-ke0uk8): a dwarf session's owned build directory, else the
    // branch's own under the sandbox root.
    let owned = spira_config::build_dir::owned(
        (deps.env)("CARGO_TARGET_DIR").map(Into::into),
        &spira_config::build_dir::configured_bases(),
    );
    let is_owned = owned.is_some();
    {
        let mut r = rec.borrow_mut();
        r.runner = Some("sandbox".into());
        r.target = Some(if is_owned { "owned" } else { "branch" }.into());
    }
    let Some(target) = crate::sandbox::unit_target(owned, &s.sandbox_target_root, volume) else {
        deps.log("unit-tests: runner=sandbox needs SPIRA_TESTENV_SANDBOX_TARGET_ROOT (where each branch's cargo target lives) — set it, or run with --runner container");
        return Finish::fault(2, "sandbox-target-root", 0);
    };
    if let Err(e) = crate::sandbox::usable(&bwrap()) {
        deps.log(&format!("unit-tests: runner=sandbox: {e} — run with --runner container, or set SPIRA_TESTENV_UNIT_RUNNER=container"));
        return Finish::fault(2, "sandbox-unusable", 0);
    }
    let Some(home) = (deps.env)("HOME").filter(|h| !h.is_empty()) else {
        deps.log("unit-tests: runner=sandbox: HOME is not set — the sandbox replaces it and binds the toolchain back under it");
        return Finish::fault(2, "sandbox-home", 0);
    };
    let root = s.sandbox_target_root.trim();
    // Held for the run; the owned directory is not under the root, so nothing prunes it.
    let _branch_target = if is_owned {
        let _ = fs::create_dir_all(&target);
        None
    } else {
        match crate::sandbox::hold_target(&target) {
            Ok(held) => Some(BranchTarget {
                held: Some(held),
                root: Path::new(root),
                target: target.clone(),
                keep: s.sandbox_target_keep,
                deps,
            }),
            Err(e) => {
                deps.log(&format!(
                    "unit-tests: runner=sandbox: cannot hold {}: {e}",
                    target.display()
                ));
                return Finish::fault(2, "sandbox-target", 0);
            }
        }
    };
    crate::sandbox::touch(&target);
    let threads = match plan_test_step(deps, s, tree, false) {
        Ok(t) => t,
        Err(fault) => return fault,
    };
    let profile =
        crate::sandbox::Profile::for_run(tree, &target, Path::new(root), Path::new(&home), threads);
    let out = results.join(format!("{script}.out"));
    deps.log(&format!(
        "unit-tests: runner=sandbox tree={} target={}",
        tree.display(),
        target.display()
    ));
    let building = match crate::unit::hold_until_built(tree, Duration::from_secs(s.build_hang_secs))
    {
        Ok(w) => w,
        Err(e) => {
            deps.log(&format!("unit-tests: {e}"));
            return Finish::fault(2, "unit-built-marker", 0);
        }
    };
    let began = spira_config::build_dir::build_began(&target);
    let ran = match crate::sandbox::run(
        &bwrap(),
        &profile,
        &crate::sandbox::tree_inside(&bwrap(), tree)
            .join("spira")
            .join(script),
        &out,
        args.deadline.map(Duration::from_secs),
        Some(&building.compile()),
    ) {
        Ok(r) => r,
        Err(e) => {
            deps.log(&format!("unit-tests: runner=sandbox could not start: {e}"));
            return Finish::fault(2, "sandbox-start", 0);
        }
    };
    let hung = building.finish();
    let noted = began.and_then(|began| {
        let mount = crate::sandbox::tree_inside(&bwrap(), tree);
        if mount == tree {
            return Ok(());
        }
        spira_config::build_dir::note_mounted_units(&target, began, &mount, tree)
    });
    if let Err(e) = noted {
        deps.log(&format!("unit-tests: cannot record the tree this run compiled, so a release will rebuild its units: {e}"));
    }
    crate::unit::push_clean_report(
        tree,
        &target.display().to_string(),
        item,
        repo,
        &clean_sink(),
    );
    let text = fs::read_to_string(&out).unwrap_or_default();
    let compiled = text
        .lines()
        .filter(|l| l.trim_start().starts_with("Compiling "))
        .count();
    deps.log(&sandbox_metrics(&ran, compiled));
    if hung {
        return Finish::fault(2, crate::unit::BUILD_HANG, 0);
    }
    if ran.rc == Some(gate::compose::NO_NEXTEST_RC) {
        return no_nextest(deps, "sandbox", 0);
    }
    let not_run = match report_left_out(deps, args, &text, rec) {
        Ok(n) => n,
        Err(fault) => return fault,
    };
    let status = match (ran.timed_out, ran.rc) {
        (true, _) => Status::Timeout,
        (false, Some(0)) => Status::Ok,
        _ => Status::Red,
    };
    let rec = ResultRecord {
        status,
        epoch: now_epoch(),
        secs: ran.secs,
        fingerprint: "-".into(),
        mode: Some(args.mode),
        producer: Some(Producer::Explicit),
        rc: ran.rc,
    };
    if let Err(e) = fs::write(results.join(format!("{script}.result")), format!("{rec}\n")) {
        deps.log(&format!("unit-tests: cannot write the result record: {e}"));
        return Finish::fault(2, "results-dir", 0);
    }
    (deps.out)(&suite_line(script, &rec));
    if let Some(t) = &args.tests {
        let names = crate::unit::tests_ran(&text);
        deps.log(&format!(
            "unit-tests: --tests {} ran {} test(s): {}",
            t.join(","),
            names.len(),
            names.join(" ")
        ));
        let unmatched: Vec<&str> = t
            .iter()
            .map(String::as_str)
            .filter(|f| !names.iter().any(|n| n.contains(f)))
            .collect();
        // A named marked test left out here is run again where it can.
        if !unmatched.is_empty() && status == Status::Ok && not_run.is_none() {
            deps.log(&format!(
                "unit-tests: no test matched {} — no verdict",
                unmatched.join(",")
            ));
            return Finish::fault(2, "tests-matched-none", 1);
        }
    }
    let fin = match status {
        Status::Ok => Finish::green(1),
        Status::Timeout => Finish::fault(2, "deadline-suites", 0),
        _ => {
            for l in crate::unit::failing_report(&text) {
                deps.log(&l);
            }
            sandbox_red(script, &ran)
        }
    };
    let first_red = fin.named.as_ref().and_then(|n| n.first_red.clone());
    Finish {
        named: Named::boxed(first_red, not_run),
        ..fin
    }
}

/// Names, in the log and for the verdict line, the marked tests `output` reports as left out.
/// Under `--tests`, only those the filters selected. Two marked tests of one name fail the run.
fn report_left_out(
    deps: &Deps,
    args: &RunArgs,
    output: &str,
    rec: &std::cell::RefCell<gate::unitrecord::UnitRecord>,
) -> Result<Option<String>, Finish> {
    let names = crate::unit::left_out(output, args.tests.as_deref()).map_err(|e| {
        deps.log(&format!("unit-tests: {e}"));
        Finish::fault(2, "nested-containers-mark", 0)
    })?;
    rec.borrow_mut().skipped = Some(names.len() as u64);
    if names.is_empty() {
        return Ok(None);
    }
    deps.log(&format!(
        "unit-tests: NOT RUN, {} test(s) needing a container backend (run them with --tests <name>): {}",
        names.len(),
        names.join(" ")
    ));
    Ok(Some(names.join(",")))
}

fn clean_sink() -> spira_otel::metrics::MetricsSink {
    spira_config::process::metrics_sink("build-dir")
}

fn sandbox_metrics(ran: &crate::sandbox::Ran, compiled: usize) -> String {
    format!(
        "sandbox-metrics runner=sandbox secs={} compiled={compiled} rc={} timed_out={}{}",
        ran.secs,
        ran.rc.map(|c| c.to_string()).unwrap_or_else(|| "-".into()),
        ran.timed_out,
        ran.stopped
            .as_ref()
            .map(|s| format!(" {}", s.metrics_field()))
            .unwrap_or_default()
    )
}

fn sandbox_red(script: &str, ran: &crate::sandbox::Ran) -> Finish {
    let exit = ran
        .rc
        .map(|c| c.to_string())
        .unwrap_or_else(|| "signal".into());
    let stopped = ran
        .stopped
        .as_ref()
        .map(|s| format!(" {}", s.verdict_field()))
        .unwrap_or_default();
    Finish {
        rc: 1,
        ran: 1,
        red: 1,
        named: Named::boxed(Some(format!("{script}: exit {exit}{stopped}")), None),
        ..Finish::green(1)
    }
}

/// Regenerate `spira/conf.d.keys.generated.sh` on the host, as the worktree's owner, before the
/// container mounts it for its unprivileged user: conf.sh refuses a stale file and cannot
/// rewrite one there. Runs on the prebuilt-artifacts path too, which skips [`build`].
fn warm_conf_gen(wt: &Path) -> Option<Finish> {
    let conf_gen = wt.join("spira/conf-gen.sh");
    if conf_gen.exists() {
        let envs = match spira_config::release_env::child_path_env_for_process() {
            Ok(e) => e,
            Err(e) => {
                stderr(&format!(
                    "batch: spira/conf-gen.sh cannot run: {e} — harness fault"
                ));
                return Some(Finish::fault(3, "conf-gen", 0));
            }
        };
        // batch-job: the tree's own conf-gen, part of a testenv trial bounded by its deadline
        match std::process::Command::new("bash")
            .envs(envs)
            .arg(&conf_gen)
            .current_dir(wt)
            .counted()
            .output()
        {
            Ok(o) if o.status.success() => {}
            Ok(o) => {
                stderr(&format!(
                    "batch: spira/conf-gen.sh failed (rc={:?}) against the worktree — harness fault:\n{}",
                    o.status.code(),
                    String::from_utf8_lossy(&o.stderr)
                ));
                return Some(Finish::fault(3, "conf-gen", 0));
            }
            Err(e) => {
                stderr(&format!(
                    "batch: spira/conf-gen.sh could not be run against the worktree: {e} — harness fault"
                ));
                return Some(Finish::fault(3, "conf-gen", 0));
            }
        }
    }
    None
}

/// `cargo build` in place; `Some` is the fault that ends the run.
fn build(
    args: &RunArgs,
    deps: &Deps,
    wt: &Path,
    br: &str,
    artifacts: &Path,
    hang: Duration,
) -> Option<Finish> {
    deps.log(&format!(
        "building {br} in place: cargo build --profile {} --workspace ({})",
        args.profile,
        artifacts.display()
    ));
    let began = Instant::now();
    match deps.builder.build(wt, &args.profile, Some(began + hang)) {
        Ok(d) => deps.log(&format!(
            "build {:.1}s — artifacts {}",
            d.as_secs_f64(),
            artifacts.display()
        )),
        Err(BuildError::NoCargo) => {
            stderr("batch: cargo is required on PATH to build the workspace — harness fault (or pass --artifacts <dir> of prebuilt executables)");
            return Some(Finish::fault(3, "no-cargo", 0));
        }
        Err(BuildError::NoArtifacts(p)) => {
            stderr(&format!(
                "batch: cargo built, but not into {} (a target-dir override?) — harness fault",
                p.display()
            ));
            return Some(Finish::fault(3, "artifacts-missing", 0));
        }
        Err(BuildError::NoCache(e)) => {
            stderr(&format!("batch: {e} — harness fault"));
            return Some(Finish::fault(3, "no-build-cache", 0));
        }
        Err(BuildError::Deadline) => {
            deps.log(&format!(
                "batch: cargo was still building at the {}s hang guard ({}) after {}s — a hang, not the candidate's build failure",
                hang.as_secs(),
                crate::unit::HANG_KEY,
                began.elapsed().as_secs()
            ));
            return Some(Finish::fault(2, crate::unit::BUILD_HANG, 0));
        }
        Err(BuildError::Cancelled) => {
            stderr("batch: interrupted — cargo was still building");
            return Some(Finish::fault(2, "interrupted", 0));
        }
        Err(BuildError::NoSpace(at)) => {
            let probe = if at.exists() {
                at.clone()
            } else {
                wt.to_path_buf()
            };
            let free = worktree::free_mib(&probe).map_or("unknown".into(), |m| format!("{m} MiB"));
            stderr(&format!(
                "batch: the build ran out of space — filesystem {} (path {}), {free} free — harness fault, not the candidate's build failure",
                worktree::mount_point(&probe).display(),
                at.display()
            ));
            return Some(Finish::fault(3, "build-enospc", 0));
        }
        Err(BuildError::Oom) => {
            stderr("batch: the build was OOM-killed (SIGKILL with a cgroup oom_kill event) — harness fault, not the candidate's build failure");
            return Some(Finish::fault(3, "build-oom", 0));
        }
        Err(BuildError::Failed(rc)) => {
            stderr(&format!(
                "batch: workspace failed to build (cargo rc={rc}) — candidate fault"
            ));
            return Some(Finish::fault(4, "build", 0));
        }
    }
    None
}

/// A run of `br` that is not refused ends the alarm its refusal raised, if the intake holds it.
fn end_repeat_refused(deps: &Deps, s: &Settings, br: &str) {
    let reference = format!("repeat-refused:{br}");
    let held = fs::read_to_string(s.run.join("incident-alarms.tsv")).is_ok_and(|state| {
        state
            .lines()
            .any(|l| l.split('\t').next() == Some(reference.as_str()))
    });
    if !held {
        return;
    }
    if let Some(incident) = s.incident_cmd.clone().or_else(|| deps.which("incident.sh")) {
        let cleared = helper(&incident, &["alarm", "--clear", &reference], &[], None);
        if !matches!(cleared, Some((0, _))) {
            deps.log(&format!(
                "{reference} ended but was not cleared; the next run of {br} asks again"
            ));
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn refuse_repeat(
    deps: &Deps,
    s: &Settings,
    repo: &RepoRef,
    br: &str,
    key: &str,
    verdict_path: &Path,
    when: &str,
    red_suites: &str,
    short_reason: bool,
    already_notified: bool,
    prior_override: Option<&str>,
) {
    if short_reason {
        deps.log("SPIRA_VERDICT_REPEAT_CONSIDERED must be a sentence (min 10 chars)");
    }
    deps.log(&format!(
        "repeat attempt refused — prior red at {when} — key batch-{key} — red suites: {red_suites} — to override: SPIRA_VERDICT_REPEAT_CONSIDERED='<reason, min 10 chars>' testenv ..."
    ));
    let csv = red_suites.replace(' ', ",");
    let short = &key[..16];
    if !already_notified {
        let mail = s.mail_cmd.clone().or_else(|| deps.which("mail"));
        if let Some(mail) = mail.filter(|m| m.is_file()) {
            let tip = git(&repo.path, &["rev-parse", "--verify", "-q", br])
                .unwrap_or_else(|_| "unknown".into());
            let mut body = format!(
                "## Note\n\nBranch: {br}\nTip: {tip}\nSuite(s): {csv}\nLast verdict: red at {when} (key batch-{short})\n\nRe-run: SPIRA_VERDICT_REPEAT_CONSIDERED=\"<reason>\" testenv --suites {csv} {br}\n"
            );
            if let Some(p) = prior_override {
                body.push_str(&format!("Prior override attempted: {p}\n"));
            }
            let subject = format!("re-run needed: {br} {csv} (repeat-refused)");
            let _ = helper(
                &mail,
                &[
                    "send",
                    "concierge",
                    "--from",
                    "testenv-batch <testenv-batch@spira>",
                    "--subject",
                    &subject,
                    "--kind",
                    "note",
                ],
                &[],
                Some(&body),
            );
        }
        if let Ok(mut f) = fs::OpenOptions::new().append(true).open(verdict_path) {
            let _ = writeln!(f, "concierge_notified={}", now_epoch());
        }
    }
    let incident = s.incident_cmd.clone().or_else(|| deps.which("incident.sh"));
    let in_map = deps.config.is_some_and(|c| c.repo.contains_key(&repo.name));
    if !in_map {
        deps.log(&format!(
            "repeat-refused incident not filed: repo {} is not in the repo-map",
            repo.name
        ));
    }
    if let Some(incident) = incident.filter(|i| in_map && i.is_file() && s.spira_db.is_some()) {
        let mut body = format!(
            "Repeat attempt refused. Prior red at {when}. Key: batch-{key}. Red suites: {red_suites}. Branch: {br}. SPIRA_VERDICT_REPEAT_CONSIDERED was not set or was too short.\n\nTwo routes forward:\n1. Commit a fix — the new tree produces a new key and the cache does not apply.\n2. If the red was environmental (not a code defect), re-run with SPIRA_VERDICT_REPEAT_CONSIDERED set to a sentence describing why (min 10 chars): SPIRA_VERDICT_REPEAT_CONSIDERED=\"<reason>\" testenv --suites {csv} {br}\n"
        );
        if let Some(p) = prior_override {
            body.push_str(&format!("Prior override attempted: {p}\n"));
        }
        let env = [
            ("SPIRA_INCIDENT_REF", format!("repeat-refused:{br}")),
            ("SPIRA_INCIDENT_REPO", repo.name.clone()),
            ("SPIRA_INCIDENT_TYPE", "task".into()),
            ("SPIRA_INCIDENT_CAUSE", "repeat-refused".into()),
            ("SPIRA_INCIDENT_PRIORITY", "3".into()),
            ("SPIRA_INCIDENT_DELIVERS", "action".into()),
        ];
        let title = format!("repeat attempt: no change — {br}");
        let _ = helper(&incident, &["alarm", &title, "-"], &env, Some(&body));
    }
}

#[cfg(test)]
mod tests;
