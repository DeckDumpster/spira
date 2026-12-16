//! Unit tests: MANIFEST, build, verify, rendering, the atomic `current` swap, rollback when a
//! unit fails to come up, the hotfix supersede rule, and prune. Nothing here touches the
//! host's systemd or runs cargo: `FakeGit`, `FakeCargo` and `FakeSystemctl` stand in.

use crate::activate;
use crate::config::{Config, Env, Flags, Registered};
use crate::config_delta;
use crate::fsutil;
use crate::git::Git;
use crate::install::{self, InstallOpts, Unpack};
use crate::machine::ReleaseState;
use crate::manifest::{Entry, Manifest};
use crate::spira_env;
use crate::systemctl::{Events, Systemctl, UnitChange, UnitState};
use crate::units;
use crate::verify::{self};
use runtime::ports::{Clock as _, VirtualClock};
use runtime::units::{ScriptedUnits, UnitHandle, UnitProps, UnitSpec, Units};
use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;
use testkit::TempDir;

/// The adapter of a test that names none: nothing asks it.
struct NoAdapter;
impl crate::deploy::Adapter for NoAdapter {
    fn render(&self, _program: &Path, _request: &str) -> Result<String, String> {
        Err("this test names no deployment adapter".into())
    }
    fn ready(&self, _: &Path, _: &str, _: Duration) -> Result<(), String> {
        Err("this test names no deployment adapter".into())
    }
}

const A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
/// The activation of a box with no broker, which is every activation here that is not about
/// what it publishes.
fn no_broker() -> Result<spira_pub::Publisher, spira_pub::PubError> {
    Err(spira_pub::PubError::Config(
        "this test has no broker".into(),
    ))
}

/// A scratch root whose read-only releases are made writable before `TempDir` removes it.
struct Sandbox(TempDir);
impl Drop for Sandbox {
    fn drop(&mut self) {
        fsutil::make_writable(&self.0);
    }
}
impl Sandbox {
    fn new() -> Sandbox {
        Sandbox(TempDir::new("release-test"))
    }
    fn p(&self) -> &Path {
        &self.0
    }
}

fn exe(path: &Path, body: &str) {
    // testkit::write_exe, never fs::write + set_permissions (sp-os3of).
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    testkit::write_exe(path, body);
}

fn file(path: &Path, body: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, body).unwrap();
}

const SVC: &str = "[Service]\nType=simple\nExecStart=@SPIRA_TOOL_BIN@ --serve\nStandardOutput=append:@SPIRA_RUN@/tool.log\n";
const JOB: &str = "[Service]\nType=oneshot\nExecStart=@SPIRA_PROD@/job.sh\n";
const JOB_TIMER: &str = "[Timer]\nOnCalendar=hourly\nUnit=spira-job.service\n";
const SHARED: &str = "[Service]\nType=oneshot\nExecStart=@SPIRA_PROD_ROOT@/shared.sh start\n";
const SUB: &str = "[Service]\nType=simple\nExecStart=@SPIRA_PROD@/sub.sh run %i\n";

/// A git that "archives" a small workspace: one binary crate `tool`, unit templates, and the
/// scripts they run. `extra` adds files; `ancestors` answers is-ancestor.
#[derive(Default)]
struct FakeGit {
    extra: Vec<(String, String, bool)>,
    /// Add a `spira-config` binary crate to the workspace, for a release that validates config.
    validator: bool,
    /// Add a `unit-ensure` binary crate to the workspace, for a release that installs its own units.
    unit_ensure: bool,
    /// A config delta that only the release built from this sha carries.
    delta_for: Option<(String, String)>,
    /// Files only the release built from the given sha carries: `(sha, path, body)`.
    extra_only: Vec<(String, String, String)>,
    ancestors: RefCell<BTreeSet<(String, String)>>,
}

impl FakeGit {}

impl Git for FakeGit {
    fn resolve(&self, _repo: &Path, rev: &str) -> Result<String, String> {
        if crate::is_sha(rev) {
            Ok(rev.into())
        } else {
            Err(format!("{rev} is not a commit"))
        }
    }
    fn archive(&self, _repo: &Path, sha: &str, into: &Path) -> Result<(), String> {
        let members = match (self.validator, self.unit_ensure) {
            (true, _) => "[\"tool\", \"spira-config\"]",
            (false, true) => "[\"tool\", \"unit-ensure\"]",
            (false, false) => "[\"tool\"]",
        };
        if self.unit_ensure {
            file(
                &into.join("unit-ensure/Cargo.toml"),
                "[package]\nname = \"unit-ensure\"\nversion = \"0.0.0\"\n",
            );
            file(&into.join("unit-ensure/src/main.rs"), "fn main() {}\n");
        }
        file(
            &into.join("Cargo.toml"),
            &format!("[workspace]\nmembers = {members}\n"),
        );
        if self.validator {
            file(
                &into.join("spira-config/Cargo.toml"),
                "[package]\nname = \"spira-config\"\nversion = \"0.0.0\"\n",
            );
            file(&into.join("spira-config/src/main.rs"), "fn main() {}\n");
        }
        file(
            &into.join("tool/Cargo.toml"),
            "[package]\nname = \"tool\"\nversion = \"0.0.0\"\n",
        );
        file(&into.join("tool/src/main.rs"), "fn main() {}\n");
        file(&into.join("systemd/spira-tool.service"), SVC);
        file(&into.join("systemd/spira-job.service"), JOB);
        file(&into.join("systemd/spira-job.timer"), JOB_TIMER);
        file(&into.join("systemd/shared.service"), SHARED);
        file(&into.join("systemd/spira-sub@.service"), SUB);
        exe(&into.join("spira/job.sh"), &format!("#!/bin/sh\n# {sha}\n"));
        exe(&into.join("spira/sub.sh"), "#!/bin/sh\n");
        exe(&into.join("shared.sh"), "#!/bin/sh\n");
        std::os::unix::fs::symlink("CLAUDE.md", into.join("AGENTS.md")).unwrap();
        file(&into.join("CLAUDE.md"), "hi\n");
        if let Some((only, body)) = &self.delta_for {
            if only == sha {
                file(&into.join("spira/config-delta.toml"), body);
            }
        }
        for (only, p, body) in &self.extra_only {
            if only == sha {
                file(&into.join(p), body);
            }
        }
        for (p, body, x) in &self.extra {
            if *x {
                exe(&into.join(p), body)
            } else {
                file(&into.join(p), body)
            }
        }
        Ok(())
    }
    fn is_ancestor(&self, _repo: &Path, ancestor: &str, of: &str) -> Result<bool, String> {
        Ok(ancestor == of
            || self
                .ancestors
                .borrow()
                .contains(&(ancestor.into(), of.into())))
    }
    fn tree_id(&self, repo: &Path, sha: &str) -> Result<String, String> {
        let at = testkit::TempDir::new("fake-tree");
        self.archive(repo, sha, &at)?;
        self.tree_of_dir(&at)
    }
    fn tree_of_dir(&self, dir: &Path) -> Result<String, String> {
        use crate::fsutil::Node;
        let mut seen = String::new();
        for (rel, node) in fsutil::walk(dir)? {
            let at = dir.join(&rel);
            match node {
                Node::Dir => {}
                Node::Link(t) => seen.push_str(&format!("{rel} link {t}\n")),
                Node::File => seen.push_str(&format!(
                    "{rel} file {} {}\n",
                    fsutil::is_executable(&at),
                    fsutil::sha256_file(&at)?
                )),
            }
        }
        Ok(fsutil::sha256_bytes(seen.as_bytes())[..40].to_string())
    }
}
struct World {
    _sb: Sandbox,
    cfg: Config,
    _git: FakeGit,
}

impl World {
    fn with_git(git: FakeGit) -> World {
        World::with_git_and_reg(git, Registered::default())
    }
    /// [`World::with_git`] with extra registered config (sp-xtdqi-2) — for a case that needs
    /// a host key `with_git` never sets (e.g. `SPIRA_SCCACHE_DAV_ADDR`) without touching
    /// every other test's fixed config. `reg.instance` is always overridden to `"prod"`
    /// regardless of what the caller passes — every other test's unit names depend on it.
    fn with_git_and_reg(git: FakeGit, reg: Registered) -> World {
        let sb = Sandbox::new();
        let mut env = Env::new();
        env.insert("HOME".into(), sb.p().join("home").display().to_string());
        env.insert(
            "SPIRA_UNIT_DIR".into(),
            sb.p().join("units").display().to_string(),
        );
        env.insert(
            "SPIRA_TOML".into(),
            sb.p().join("cfg.toml").display().to_string(),
        );
        let tailscale = if reg.tailscale.is_empty() {
            "false".into()
        } else {
            reg.tailscale.clone()
        };
        let reg = Registered {
            instance: "prod".into(),
            tailscale,
            ..reg
        };
        let flags = Flags {
            releases: Some(sb.p().join("rel")),
            run: Some(sb.p().join("run")),
            keep: Some(2),
        };
        let cfg = Config::resolve_with(&flags, &env, None, &reg).unwrap();
        fs::create_dir_all(sb.p().join("units")).unwrap();
        World {
            _sb: sb,
            cfg,
            _git: git,
        }
    }
}

/// systemd, as far as activation can tell: each unit's state, and what restarting it does.
/// A restarted unit whose installed ExecStart names `poison` fails to come up.
struct FakeSystemctl {
    unit_dir: PathBuf,
    states: RefCell<BTreeMap<String, UnitState>>,
    restarts: RefCell<Vec<String>>,
    /// `start_no_block` calls, in order; it fails for a unit named in `start_fails`.
    starts: RefCell<Vec<String>>,
    order: RefCell<Vec<String>>,
    start_fails: BTreeSet<String>,
    kills: RefCell<Vec<String>>,
    resets: RefCell<Vec<String>>,
    reloads: RefCell<usize>,
    /// The first daemon-reload fails; the undo's own succeeds.
    reload_fails_once: Cell<bool>,
    /// How many of the next daemon-reloads end at their call limit.
    reload_timeouts: Cell<usize>,
    /// What the manager reports of the rewritten unit files.
    manager_loaded: RefCell<Option<crate::systemctl::Loaded>>,
    poison: Option<String>,
    /// Unit names `list_active` must never return, mirroring a `systemd-run` transient
    /// unit (no file of its own).
    transient: BTreeSet<String>,
    /// When set, `restart` fails for this unit name instead of updating its state.
    restart_fails: BTreeSet<String>,
    /// `disable_now` calls, in order — sp-xtdqi-2's retire path.
    disabled: RefCell<Vec<String>>,
    /// The units enabled to start on their own; `enable_now` also brings the unit up.
    enabled: RefCell<BTreeSet<String>>,
    /// Every change of enablement or run state the plan path asks for, in order.
    changes: RefCell<Vec<String>>,
    /// When set, `disable_now` fails for this unit name.
    disable_fails: BTreeSet<String>,
    /// Run at every daemon-reload — after `current` flips, before dropped keys are removed.
    probe: Option<Box<dyn Fn() -> String>>,
    probes: RefCell<Vec<String>>,
    /// Run at every restart, before it takes effect.
    on_restart: Option<Box<dyn Fn() -> String>>,
    at_restart: RefCell<Vec<String>>,
    /// Units that go inactive once `state` has been asked about them this many more times.
    exits_after: RefCell<BTreeMap<String, usize>>,
    /// Where a unit's process executes from; a restart moves it to `restart_lands` unless pinned.
    exes: RefCell<BTreeMap<String, PathBuf>>,
    restart_lands: Option<PathBuf>,
    pinned: BTreeSet<String>,
    /// Restarts of a unit that leave its process where it was, before one that moves it.
    stays_for: RefCell<BTreeMap<String, usize>>,
    /// Restarts of a unit that leave it `activating`, as a slow boot does, before one that comes up.
    slow_starts: RefCell<BTreeMap<String, usize>>,
    start_budgets: BTreeMap<String, std::time::Duration>,
    /// How long after a restart a unit stays `activating` before it is `active`.
    holds: BTreeMap<String, Duration>,
    /// What the manager has yet to say, by the virtual-clock millisecond it says it at.
    said: RefCell<Vec<Said>>,
    /// Each unit's current invocation, as the manager would name it; `inv-0` until one is cycled.
    invocations: RefCell<BTreeMap<String, String>>,
    /// What `kill` leaves to be said of a unit, as offsets from the kill; none says it at once.
    kill_says: RefCell<BTreeMap<String, VecDeque<Script>>>,
    /// Each kill and restart with the virtual-clock millisecond it was issued at, in order.
    stamps: RefCell<Vec<(String, u64)>>,
    stop_bounds: BTreeMap<String, Duration>,
    /// The event subscription cannot be opened.
    events_refused: bool,
    /// How far a unit's restart advances `clock`, standing for how long its command takes.
    restart_takes: BTreeMap<String, Duration>,
    clock: VirtualClock,
    /// The units whose state was asked by a spawned `systemctl`, which activation must not do.
    spawned_reads: RefCell<Vec<String>>,
    /// How many connections to the manager were opened, and the units each state read asked of.
    opened: Cell<usize>,
    conn_reads: RefCell<Vec<String>>,
    /// The connection's state read of a unit named here fails with this, after that many reads of
    /// it have answered.
    read_fails: BTreeMap<String, (usize, String)>,
    /// Units the manager says it does not have.
    absent: BTreeSet<String>,
    /// Run at every state read that finds a unit `activating`, as the activation's wait does.
    on_activating_read: Option<Box<dyn Fn() -> String>>,
    at_activating_read: RefCell<Vec<String>>,
}

impl FakeSystemctl {
    fn new(unit_dir: PathBuf) -> FakeSystemctl {
        let mut s = BTreeMap::new();
        let st = |a: &str, k: &str| UnitState {
            active: a.into(),
            result: "success".into(),
            kind: k.into(),
        };
        s.insert("spira-tool-prod.service".into(), st("active", "simple"));
        s.insert(
            "spira-sub-concierge-prod.service".into(),
            st("active", "simple"),
        );
        s.insert("spira-job-prod.service".into(), st("active", "oneshot"));
        s.insert("shared.service".into(), st("inactive", "oneshot"));
        FakeSystemctl {
            unit_dir,
            states: RefCell::new(s),
            restarts: RefCell::new(vec![]),
            starts: RefCell::new(vec![]),
            order: RefCell::new(vec![]),
            start_fails: BTreeSet::new(),
            kills: RefCell::new(vec![]),
            resets: RefCell::new(vec![]),
            reloads: RefCell::new(0),
            reload_fails_once: Cell::new(false),
            reload_timeouts: Cell::new(0),
            manager_loaded: RefCell::new(None),
            poison: None,
            transient: BTreeSet::new(),
            restart_fails: BTreeSet::new(),
            disabled: RefCell::new(vec![]),
            enabled: RefCell::new(BTreeSet::new()),
            changes: RefCell::new(vec![]),
            disable_fails: BTreeSet::new(),
            probe: None,
            probes: RefCell::new(vec![]),
            on_restart: None,
            at_restart: RefCell::new(vec![]),
            exits_after: RefCell::new(BTreeMap::new()),
            exes: RefCell::new(BTreeMap::new()),
            restart_lands: None,
            pinned: BTreeSet::new(),
            stays_for: RefCell::new(BTreeMap::new()),
            slow_starts: RefCell::new(BTreeMap::new()),
            start_budgets: BTreeMap::new(),
            holds: BTreeMap::new(),
            said: RefCell::new(vec![]),
            invocations: RefCell::new(BTreeMap::new()),
            kill_says: RefCell::new(BTreeMap::new()),
            stamps: RefCell::new(vec![]),
            stop_bounds: BTreeMap::new(),
            events_refused: false,
            restart_takes: BTreeMap::new(),
            clock: VirtualClock::default(),
            spawned_reads: RefCell::new(vec![]),
            opened: Cell::new(0),
            conn_reads: RefCell::new(vec![]),
            read_fails: BTreeMap::new(),
            absent: BTreeSet::new(),
            on_activating_read: None,
            at_activating_read: RefCell::new(vec![]),
        }
    }
}

/// What a kill leaves the manager to say: each change at an offset from the kill, in ms.
type Script = Vec<(u64, UnitChange)>;

/// What the manager says of a unit at a virtual-clock millisecond. A change that `sets_state`
/// also moves the unit's state when it is said.
struct Said {
    at: u64,
    change: UnitChange,
    sets_state: bool,
}

thread_local! {
    /// Milliseconds the fake manager has made a wait skip: the activation's clock runs ahead of
    /// the real one by this much.
    static SKIPPED_MS: Cell<u64> = const { Cell::new(0) };
}

fn skewed_now() -> std::time::Instant {
    std::time::Instant::now() + Duration::from_millis(SKIPPED_MS.with(Cell::get))
}

struct FakeEvents<'a>(&'a FakeSystemctl);

impl Events for FakeEvents<'_> {
    fn read(&mut self, unit: &str) -> Result<UnitChange, String> {
        let st = self
            .0
            .states
            .borrow()
            .get(unit)
            .cloned()
            .unwrap_or_default();
        Ok(UnitChange {
            unit: unit.into(),
            invocation: Some(self.0.invocation(unit)),
            active: Some(if st.active.is_empty() {
                "inactive".into()
            } else {
                st.active
            }),
        })
    }
    fn state(&mut self, unit: &str) -> Result<Option<UnitState>, String> {
        let sc = self.0;
        let answered = sc.reads_of(unit);
        sc.conn_reads.borrow_mut().push(unit.into());
        if let Some((_, e)) = sc.read_fails.get(unit).filter(|f| answered >= f.0) {
            return Err(e.clone());
        }
        if sc.absent.contains(unit) {
            return Ok(None);
        }
        if let Some(n) = sc.exits_after.borrow_mut().get_mut(unit) {
            if *n == 0 {
                sc.states
                    .borrow_mut()
                    .entry(unit.into())
                    .or_default()
                    .active = "inactive".into();
            } else {
                *n -= 1;
            }
        }
        let st = sc.shown(unit);
        if let (Some(p), "activating") = (&sc.on_activating_read, st.active.as_str()) {
            sc.at_activating_read.borrow_mut().push(p());
        }
        Ok(Some(st))
    }
    fn stop_bound(&mut self, unit: &str) -> Result<Option<Duration>, String> {
        Ok(Some(
            self.0
                .stop_bounds
                .get(unit)
                .copied()
                .unwrap_or(Duration::from_secs(90)),
        ))
    }
    fn next(&mut self, wait: Duration) -> Result<Option<UnitChange>, String> {
        let sc = self.0;
        let now = sc.clock.now_ms();
        let until = now + wait.as_micros().div_ceil(1000) as u64;
        let mut said = sc.said.borrow_mut();
        let first = said
            .iter()
            .enumerate()
            .filter(|(_, s)| s.at <= until)
            .min_by_key(|(_, s)| s.at)
            .map(|(i, _)| i);
        let (to, out) = match first {
            Some(i) => {
                let s = said.remove(i);
                (s.at.max(now), Some(s))
            }
            None => (until, None),
        };
        sc.clock.advance(to - now);
        SKIPPED_MS.with(|k| k.set(k.get() + (to - now)));
        let Some(s) = out else { return Ok(None) };
        if s.sets_state {
            let mut states = sc.states.borrow_mut();
            let st = states.entry(s.change.unit.clone()).or_default();
            if let Some(a) = &s.change.active {
                st.active = a.clone();
                st.result = if a == "failed" {
                    "exit-code"
                } else {
                    "success"
                }
                .into();
            }
            if let Some(i) = &s.change.invocation {
                sc.invocations
                    .borrow_mut()
                    .insert(s.change.unit.clone(), i.clone());
            }
        }
        Ok(Some(s.change))
    }
}

impl FakeSystemctl {
    fn shown(&self, unit: &str) -> UnitState {
        self.states
            .borrow()
            .get(unit)
            .cloned()
            .unwrap_or_else(|| UnitState {
                active: "inactive".into(),
                result: "success".into(),
                kind: "simple".into(),
            })
    }

    fn reads_of(&self, unit: &str) -> usize {
        self.conn_reads
            .borrow()
            .iter()
            .filter(|u| *u == unit)
            .count()
    }

    fn invocation(&self, unit: &str) -> String {
        self.invocations
            .borrow()
            .get(unit)
            .cloned()
            .unwrap_or_else(|| "inv-0".into())
    }

    /// A new invocation of the unit: the old one ends and the new one is `activating`, said now.
    fn cycle(&self, unit: &str) {
        let n = self
            .invocation(unit)
            .trim_start_matches("inv-")
            .parse::<u32>()
            .unwrap_or(0)
            + 1;
        let new = format!("inv-{n}");
        self.invocations
            .borrow_mut()
            .insert(unit.into(), new.clone());
        self.say_now(unit, None, "deactivating");
        self.say_now(unit, Some(new), "activating");
    }

    fn say_now(&self, unit: &str, invocation: Option<String>, active: &str) {
        self.said.borrow_mut().push(Said {
            at: self.clock.now_ms(),
            change: UnitChange {
                unit: unit.into(),
                invocation,
                active: Some(active.into()),
            },
            sets_state: false,
        });
    }
}

impl Systemctl for FakeSystemctl {
    fn reload(&self) -> Result<(), crate::systemctl::ReloadFailure> {
        if self.reload_timeouts.get() > 0 {
            self.reload_timeouts.set(self.reload_timeouts.get() - 1);
            *self.reloads.borrow_mut() += 1;
            return Err(crate::systemctl::ReloadFailure::TimedOut(
                "simulated daemon-reload (exit status: 124)".into(),
            ));
        }
        self.daemon_reload()
            .map_err(crate::systemctl::ReloadFailure::Failed)
    }
    fn loaded(&self, _units: &[String]) -> crate::systemctl::Loaded {
        self.manager_loaded
            .borrow()
            .clone()
            .unwrap_or(crate::systemctl::Loaded::CannotTell("not modelled".into()))
    }
    fn daemon_reload(&self) -> Result<(), String> {
        *self.reloads.borrow_mut() += 1;
        if self.reload_fails_once.replace(false) {
            return Err("simulated daemon-reload failure".into());
        }
        if let Some(p) = &self.probe {
            self.probes.borrow_mut().push(p());
        }
        Ok(())
    }
    fn state(&self, unit: &str) -> Result<UnitState, String> {
        self.spawned_reads.borrow_mut().push(unit.into());
        Ok(self.shown(unit))
    }
    fn open_events(&self) -> Result<Box<dyn Events + '_>, String> {
        if self.events_refused {
            return Err("cannot subscribe to the user manager's events: simulated".into());
        }
        self.opened.set(self.opened.get() + 1);
        Ok(Box::new(FakeEvents(self)))
    }
    fn start_budget(&self, unit: &str) -> Option<std::time::Duration> {
        self.start_budgets.get(unit).copied()
    }
    fn executables(&self, unit: &str) -> Vec<PathBuf> {
        self.exes.borrow().get(unit).cloned().into_iter().collect()
    }
    fn cat(&self, _unit: &str) -> Result<String, String> {
        Err("cat: not modelled by this fake — activate/rollback never call it".into())
    }
    fn is_enabled(&self, unit: &str) -> Result<bool, String> {
        Ok(self.enabled.borrow().contains(unit))
    }
    fn enable(&self, unit: &str) -> Result<(), String> {
        self.changes.borrow_mut().push(format!("enable {unit}"));
        self.enabled.borrow_mut().insert(unit.into());
        Ok(())
    }
    fn enable_now(&self, unit: &str) -> Result<(), String> {
        self.changes
            .borrow_mut()
            .push(format!("enable --now {unit}"));
        self.enabled.borrow_mut().insert(unit.into());
        let up = self.restart(unit);
        self.restarts.borrow_mut().pop();
        self.order.borrow_mut().pop();
        up
    }
    fn disable_now(&self, unit: &str) -> Result<(), String> {
        self.changes
            .borrow_mut()
            .push(format!("disable --now {unit}"));
        self.enabled.borrow_mut().remove(unit);
        self.disabled.borrow_mut().push(unit.into());
        if self.disable_fails.contains(unit) {
            return Err(format!("{unit}: simulated disable failure"));
        }
        let mut s = self.states.borrow_mut();
        let e = s.entry(unit.into()).or_default();
        e.active = "inactive".into();
        e.result = "success".into();
        Ok(())
    }
    fn reset_failed(&self, unit: &str) -> Result<(), String> {
        self.resets.borrow_mut().push(unit.into());
        Ok(())
    }
    fn kill(&self, unit: &str) -> Result<(), String> {
        self.kills.borrow_mut().push(unit.into());
        self.order.borrow_mut().push(format!("kill {unit}"));
        self.stamps
            .borrow_mut()
            .push((format!("kill {unit}"), self.clock.now_ms()));
        let scripted = self
            .kill_says
            .borrow_mut()
            .get_mut(unit)
            .and_then(VecDeque::pop_front);
        match scripted {
            Some(says) => {
                let now = self.clock.now_ms();
                self.said
                    .borrow_mut()
                    .extend(says.into_iter().map(|(after, change)| Said {
                        at: now + after,
                        change,
                        sets_state: true,
                    }));
            }
            None => {
                self.cycle(unit);
                self.say_now(unit, None, "active");
            }
        }
        Ok(())
    }
    fn start_no_block(&self, unit: &str) -> Result<(), String> {
        self.starts.borrow_mut().push(unit.into());
        self.order.borrow_mut().push(format!("start {unit}"));
        if self.start_fails.contains(unit) {
            return Err(format!("{unit}: simulated start failure"));
        }
        Ok(())
    }
    fn restart(&self, unit: &str) -> Result<(), String> {
        if unit == "dolt-beads.service" {
            return Err(format!("{unit}: RefuseManualStop=yes denies a restart job"));
        }
        self.restarts.borrow_mut().push(unit.into());
        self.order.borrow_mut().push(format!("restart {unit}"));
        self.stamps
            .borrow_mut()
            .push((format!("restart {unit}"), self.clock.now_ms()));
        if let Some(took) = self.restart_takes.get(unit) {
            self.clock.advance(took.as_millis() as u64);
        }
        let stays = self
            .stays_for
            .borrow_mut()
            .get_mut(unit)
            .is_some_and(|n| std::mem::replace(n, n.saturating_sub(1)) > 0);
        if let (Some(to), false) = (&self.restart_lands, stays || self.pinned.contains(unit)) {
            self.exes.borrow_mut().insert(unit.into(), to.clone());
        }
        if let Some(p) = &self.on_restart {
            self.at_restart.borrow_mut().push(p());
        }
        if self.restart_fails.contains(unit) {
            return Err(format!("{unit}: simulated restart failure"));
        }
        self.cycle(unit);
        let text = fs::read_to_string(self.unit_dir.join(unit)).unwrap_or_default();
        for l in text.lines() {
            if let Some(dep) = l.strip_prefix("Requires=") {
                if !self.unit_dir.join(dep).exists() {
                    return Err(format!("Unit {dep} not found"));
                }
            }
        }
        let bad = self
            .poison
            .as_ref()
            .map(|p| {
                units::exec_lines(&text)
                    .iter()
                    .any(|l| l.contains(p.as_str()))
            })
            .unwrap_or(false);
        let slow = self
            .slow_starts
            .borrow_mut()
            .get_mut(unit)
            .is_some_and(|n| std::mem::replace(n, n.saturating_sub(1)) > 0);
        let mut s = self.states.borrow_mut();
        let e = s.entry(unit.into()).or_default();
        if slow {
            e.active = "activating".into();
            e.result = "success".into();
        } else if bad {
            e.active = "failed".into();
            e.result = "exit-code".into();
        } else if let Some(hold) = self.holds.get(unit) {
            self.said.borrow_mut().push(Said {
                at: self.clock.now_ms() + hold.as_millis() as u64,
                change: UnitChange {
                    unit: unit.into(),
                    invocation: None,
                    active: Some("active".into()),
                },
                sets_state: true,
            });
            e.active = "activating".into();
            e.result = "success".into();
        } else {
            e.active = "active".into();
            e.result = "success".into();
        }
        let ended = e.active.clone();
        drop(s);
        if matches!(ended.as_str(), "active" | "failed") {
            self.say_now(unit, None, &ended);
        }
        Ok(())
    }
    fn list_failed(&self, glob: &str) -> Result<Vec<String>, String> {
        let (pre, suf) = glob.split_once('*').unwrap_or((glob, ""));
        Ok(self
            .states
            .borrow()
            .iter()
            .filter(|(n, st)| st.active == "failed" && n.starts_with(pre) && n.ends_with(suf))
            .map(|(n, _)| n.clone())
            .collect())
    }
    fn list_active(&self, glob: &str) -> Result<Vec<String>, String> {
        // The only glob shapes install-tarball ever passes: "<prefix>*<suffix>".
        let (pre, suf) = glob.split_once('*').unwrap_or((glob, ""));
        Ok(self
            .states
            .borrow()
            .iter()
            .filter(|(name, st)| {
                st.active == "active"
                    && name.starts_with(pre)
                    && name.ends_with(suf)
                    && !self.transient.contains(name.as_str())
            })
            .map(|(name, _)| name.clone())
            .collect())
    }
}

// ---------------------------------------------------------------- MANIFEST

#[test_id(tzuugjt)]
#[test]
fn manifest_round_trips_and_keeps_the_self_test_line_shape() {
    let mut m = Manifest {
        commit: A.into(),
        built: Some("2026-09-29T00:00:00Z".into()),
        repo: Some("spira".into()),
        entries: BTreeMap::new(),
    };
    m.entries
        .insert("bin/tool".into(), Entry::File("0".repeat(64)));
    m.entries
        .insert("a dir/with space.txt".into(), Entry::File("1".repeat(64)));
    m.entries
        .insert("AGENTS.md".into(), Entry::Link("CLAUDE.md".into()));
    let text = m.render();
    assert!(text.starts_with(&format!("commit {A}\n")));
    // spira/self-test.sh reads `bin/<name> <sha256>`; conf.sh reads `repo <name>`.
    assert!(text.contains(&format!("bin/tool {}\n", "0".repeat(64))));
    assert!(text.contains("repo spira\n"));
    assert_eq!(Manifest::parse(&text).unwrap(), m);
}

#[test_id(tqci9by)]
#[test]
fn manifest_without_a_commit_or_with_garbage_does_not_parse() {
    assert!(Manifest::parse("bin/x 00\n").is_err());
    assert!(Manifest::parse(&format!("commit {A}\nbin/x nothex\n")).is_err());
    assert!(Manifest::parse("commit short\n").is_err());
}

// ---------------------------------------------------------------- build
// ---------------------------------------------------------------- verify

/// sp-vrn3v: `pre_activate_env` names the release **under verification**, plus the box's own
/// tool tail appended after the system directories, with the spira-env bin ahead of them —
/// the same shape `host_values` renders into `Environment=PATH=` (sp-31gtu,
/// sp-c7b85), reused here for a process this crate spawns directly instead of a unit.
#[test_id(tu69lzx)]
#[test]
fn pre_activate_env_builds_the_release_own_path_and_release_var() {
    let mut env = Env::new();
    env.insert("SPIRA_UNIT_DIR".into(), "units".into());
    env.insert("HOME".into(), "h".into());
    let reg = Registered {
        releases: "e".into(),
        releases_keep: "10".into(),
        path: "h/.local/bin:h/.cargo/bin".into(),
        ..Default::default()
    };
    let cfg = Config::resolve_with(&Flags::default(), &env, None, &reg).unwrap();
    let rel = PathBuf::from("e").join(A);
    let envs = verify::pre_activate_env(&cfg, &rel).unwrap();
    assert_eq!(
        envs[0],
        (
            spira_config::RELEASE_ENV.to_string(),
            rel.display().to_string()
        )
    );
    assert_eq!(
        envs[1],
        ("SPIRA_HOME".to_string(), format!("{}/spira", rel.display()))
    );
    assert_eq!(envs[2], ("PATH".to_string(), format!("{}/bin:{}/spira:h/.local/lib/spira-env/bin:/usr/local/bin:/usr/bin:/bin:h/.local/bin:h/.cargo/bin", rel.display(), rel.display())));

    // No tail configured: PATH ends at the system directories.
    let reg = Registered {
        releases: "e".into(),
        releases_keep: "10".into(),
        ..Default::default()
    };
    let cfg = Config::resolve_with(&Flags::default(), &env, None, &reg).unwrap();
    let envs = verify::pre_activate_env(&cfg, &rel).unwrap();
    assert_eq!(
        envs[2].1,
        format!(
            "{}/bin:{}/spira:h/.local/lib/spira-env/bin:/usr/local/bin:/usr/bin:/bin",
            rel.display(),
            rel.display()
        )
    );
}

/// The same refusal `host_values` gives a tail inside a release or a checkout (sp-c7b85)
/// applies here too: `pre_activate_env` must not hand pre-activate a `PATH` that could
/// resolve back into a release or a checked-out tree instead of the one under verification.
#[test_id(tvxy6c6)]
#[test]
fn pre_activate_env_refuses_a_tail_inside_a_release_or_checkout() {
    let mut env = Env::new();
    env.insert("SPIRA_UNIT_DIR".into(), "units".into());
    let reg = Registered {
        releases: "e".into(),
        releases_keep: "10".into(),
        path: "x/spira-releases/def/bin".into(),
        ..Default::default()
    };
    let cfg = Config::resolve_with(&Flags::default(), &env, None, &reg).unwrap();
    let rel = PathBuf::from("e").join(A);
    let e = verify::pre_activate_env(&cfg, &rel).unwrap_err();
    assert!(e.contains("spira-releases"), "{e}");
}

/// The acceptance in the bead's own words: "verifying release B from a shell whose PATH
/// points at release A uses B's binaries." Two releases are built side by side, each with
/// its own `bin/tool`; the *caller's* real `PATH` is pointed at A's `bin/` before verifying
/// B, and the probe script (same as above) still finds B's own `tool` and names B as
/// `SPIRA_RELEASE` — proving the child's env is built from the release passed to `verify`,
/// not inherited. Its `PATH` edit goes through `testkit::env`.

// ---------------------------------------------------------------- render

#[test_id(tv3ox10)]
#[test]
fn installed_units_map_back_to_their_templates() {
    let t: BTreeSet<String> = [
        "spira-tool.service",
        "spira-job.timer",
        "shared.service",
        "spira-sub@.service",
        "spira-notify.service",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    let m = |n: &str| units::template_for(n, &t, "prod").map(|m| (m.template, m.watcher));
    assert_eq!(
        m("spira-tool-prod.service"),
        Some(("spira-tool.service".into(), None))
    );
    assert_eq!(
        m("spira-job-prod.timer"),
        Some(("spira-job.timer".into(), None))
    );
    assert_eq!(m("shared.service"), Some(("shared.service".into(), None)));
    assert_eq!(
        m("spira-notify-prod.service"),
        Some(("spira-notify.service".into(), None))
    );
    assert_eq!(
        m("spira-sub-concierge-prod.service"),
        Some(("spira-sub@.service".into(), Some("concierge".into())))
    );
    assert_eq!(
        m("spira-tool-test.service"),
        None,
        "another instance's unit is not ours"
    );
    assert_eq!(m("local-overrides.service"), None);
    assert_eq!(m("spira-suites-prod.service"), None);
}

#[test_id(tbqx5gk)]
#[test]
fn render_names_the_release_and_refuses_what_it_cannot_fill() {
    let rel = Path::new("r/spira-releases").join(A);
    let mut host = BTreeMap::new();
    host.insert("SPIRA_RUN".to_string(), "run/x".to_string());
    host.insert("SPIRA_DB".to_string(), String::new());
    let out = units::render("spira-tool.service", SVC, &rel, &host, None, "prod").unwrap();
    assert!(
        out.contains(&format!("ExecStart=r/spira-releases/{A}/bin/tool --serve")),
        "{out}"
    );
    assert!(out.contains("append:run/x/tool.log"));
    assert!(out.ends_with("--serve\nStandardOutput=append:run/x/tool.log\n"));
    let t = units::render("spira-job.timer", JOB_TIMER, &rel, &host, None, "prod").unwrap();
    assert!(t.contains("Unit=spira-job-prod.service"), "{t}");
    let wt = units::render(
        "spira-sub@.service",
        SUB,
        &rel,
        &host,
        Some("concierge"),
        "prod",
    )
    .unwrap();
    assert!(wt.contains("sub.sh run concierge"));
    let e =
        units::render("y.service", "ExecStart=@NOPE@\n", &rel, &host, None, "prod").unwrap_err();
    assert!(e.contains("nothing fills: NOPE"), "{e}");
    let e = units::render(
        "z.service",
        "Environment=SPIRA_DB=@SPIRA_DB@\n",
        &rel,
        &host,
        None,
        "prod",
    )
    .unwrap_err();
    assert!(e.contains("uses SPIRA_DB but no value"), "{e}");
}

#[test_id(t04kdj8)]
#[test]
fn gate_open_is_true_without_a_gate_and_checks_the_host_key_when_there_is_one() {
    let mut host = BTreeMap::new();
    assert!(
        units::gate_open("spira-tool.service", &host),
        "no gate at all"
    );
    assert!(
        !units::gate_open("sccache-dav.service", &host),
        "gated, key absent"
    );
    host.insert("SPIRA_SCCACHE_DAV_ADDR".to_string(), "  ".to_string());
    assert!(
        !units::gate_open("sccache-dav.service", &host),
        "gated, key blank"
    );
    host.insert(
        "SPIRA_SCCACHE_DAV_ADDR".to_string(),
        "192.168.1.56:9431".to_string(),
    );
    assert!(units::gate_open("sccache-dav.service", &host));
    assert_eq!(
        units::gate_key("sccache-dav.service"),
        Some(units::SCCACHE_DAV_ADDR_KEY)
    );
    assert_eq!(units::gate_key("spira-tool.service"), None);
}

// ---------------------------------------------------------------- activate

// ---------------------------------------------------------------- rollback

/// History `[A, B]`, current `B`, the installed unit B's text: rolling back to `A` rewrites and
/// restarts `spira-tool-prod.service`.
fn world_rolling_back_to_a() -> World {
    let w = world_activating_a_changed_unit();
    fs::create_dir_all(w.cfg.releases.join(B)).unwrap();
    std::os::unix::fs::symlink(B, w.cfg.releases.join("current")).unwrap();
    let state = w.cfg.state_dir().unwrap();
    fs::create_dir_all(&state).unwrap();
    fs::write(state.join("history"), format!("{A} landed\n{B} landed\n")).unwrap();
    w
}

fn rollback_with(w: &World, sc: &FakeSystemctl) -> Result<String, String> {
    let reads = FakeReads::serving();
    let nix = FakeNix::default();
    let ctx = activate::Ctx {
        cfg: &w.cfg,
        reads: &reads,
        sc,
        nix: &nix,
        git: &w._git,
        repo: None,
        landed_ref: "main".into(),
        adapter: &NoAdapter,
        unit_ensure: &activate::ensure_new_units,
        channel_plugin: &no_channel_plugin,
        world: &no_world,
        settle: Duration::from_millis(10),
        steady: Duration::from_secs(60),
        warm_wait: Duration::from_secs(60),
        warm_pause: Duration::from_millis(1),
        now: &skewed_now,
        report: &|_| {},
        gc: None,
        publisher: &no_broker,
        retained: &|_| Err("this test has no broker".into()),
        downtime: None,
    };
    activate::rollback(&ctx)
}

fn no_world(_: &Config, _: &Path, args: &[&str]) -> Result<(), String> {
    Err(format!("this test drains nothing: {args:?}"))
}

/// The broker world, with `B` shipping a saga version `A` does not.
fn world_changing_the_saga_version() -> World {
    let w = world_with_a_broker_on_a("broker.sock");
    let rel = w.cfg.releases.join(B);
    file(&rel.join(crate::sessions::VERSION_FILE), "2\n");
    let m = Manifest {
        commit: B.into(),
        built: None,
        repo: None,
        entries: Manifest::scan(&rel).unwrap(),
    };
    fs::write(rel.join("MANIFEST"), m.render()).unwrap();
    w
}

/// Activates `B`, recording each `world` verb with the release current when it was asked.
fn activate_over_a_saga_change(
    w: &World,
    drain: Result<(), String>,
) -> (Result<activate::Switched, String>, Vec<(String, String)>) {
    let asked = RefCell::new(Vec::new());
    let sc = broker_running(w);
    let out = activate_sha_in_world(w, &sc, B, &|_, from, args| {
        assert_eq!(from, w.cfg.releases.join(A));
        asked
            .borrow_mut()
            .push((args[0].to_string(), current_of(w)));
        match args[0] {
            "drain" => drain.clone(),
            _ => Ok(()),
        }
    });
    (out, asked.into_inner())
}

fn asked_when(verb: &str, current: &str) -> (String, String) {
    (verb.to_string(), current.to_string())
}

#[test_id(ta2cwzf)]
#[test]
fn a_change_of_saga_version_drains_the_world_before_the_switch_and_resumes_after() {
    let w = world_changing_the_saga_version();
    let (out, asked) = activate_over_a_saga_change(&w, Ok(()));
    out.unwrap();
    assert_eq!(asked, [asked_when("drain", A), asked_when("resume", B)]);
}

#[test_id(tl35u0y)]
#[test]
fn sessions_that_do_not_finish_leave_the_running_release_current() {
    let w = world_changing_the_saga_version();
    let (out, asked) = activate_over_a_saga_change(&w, Err("one dwarf still live".into()));
    let why = out.expect_err("activation must refuse");
    assert!(why.contains("one dwarf still live"), "{why}");
    assert_eq!(current_of(&w), A);
    assert_eq!(asked, [asked_when("drain", A), asked_when("resume", A)]);
}

#[test_id(ty6wstr)]
#[test]
fn a_drain_already_in_force_is_left_in_force() {
    let w = world_changing_the_saga_version();
    file(
        &w.cfg.run.as_ref().unwrap().join("world.draining"),
        "held\n",
    );
    let (out, asked) = activate_over_a_saga_change(&w, Ok(()));
    out.unwrap();
    assert_eq!(asked, [asked_when("drain", A)]);
}

fn current_of(w: &World) -> String {
    fs::read_link(w.cfg.releases.join("current"))
        .unwrap()
        .to_string_lossy()
        .to_string()
}

#[test_id(tnnh3mo)]
#[test]
fn a_rollback_whose_unit_is_slow_to_start_stays_on_the_target_and_names_what_is_down() {
    let w = world_rolling_back_to_a();
    let sc = FakeSystemctl::new(w.cfg.unit_dir.clone());
    sc.slow_starts
        .borrow_mut()
        .insert("spira-tool-prod.service".into(), 2);
    let e = rollback_with(&w, &sc).unwrap_err();
    assert_eq!(current_of(&w), A, "{e}");
    assert!(
        e.starts_with(&format!("rolled back to {A}; 1 unit(s) not up")),
        "{e}"
    );
    assert!(
        e.contains("spira-tool-prod.service")
            && e.contains("activating")
            && e.contains("systemctl --user start spira-tool-prod.service"),
        "{e}"
    );
    assert!(!e.contains("UNDO INCOMPLETE"), "{e}");
    assert_eq!(
        activate::read_history(&w.cfg.state_dir().unwrap())
            .unwrap()
            .iter()
            .map(|h| h.sha.as_str())
            .collect::<Vec<_>>(),
        vec![A]
    );
    assert_eq!(
        sc.restarts.borrow().len(),
        2,
        "restarted once more under the target, and no more"
    );
}

#[test_id(tmrwgrx)]
#[test]
fn a_rollback_whose_unit_cannot_be_restarted_at_all_still_stays_on_the_target_and_names_it() {
    let w = world_rolling_back_to_a();
    let mut sc = FakeSystemctl::new(w.cfg.unit_dir.clone());
    sc.restart_fails.insert("spira-tool-prod.service".into());
    let e = rollback_with(&w, &sc).unwrap_err();
    assert_eq!(current_of(&w), A, "{e}");
    assert!(
        e.contains("spira-tool-prod.service (restart failed")
            && e.contains("systemctl --user start spira-tool-prod.service"),
        "{e}"
    );
    assert!(!e.contains("UNDO INCOMPLETE"), "{e}");
}

#[test_id(th1m1lr)]
#[test]
fn a_rollback_whose_slow_unit_comes_up_on_the_second_restart_succeeds() {
    let w = world_rolling_back_to_a();
    let sc = FakeSystemctl::new(w.cfg.unit_dir.clone());
    sc.slow_starts
        .borrow_mut()
        .insert("spira-tool-prod.service".into(), 1);
    assert_eq!(rollback_with(&w, &sc), Ok(A.to_string()));
    assert_eq!(current_of(&w), A);
}

// ---------------------------------------------------------------- broker config

const BROKER: &str = "spira-broker-prod.service";
const BROKER_UNIT: &str =
    "[Service]\nType=notify\nExecStart=@SPIRA_ENV_PATH@/mosquitto -c @SPIRA_RUN@/mosquitto.conf\n";
const C: &str = "cccccccccccccccccccccccccccccccccccccccc";

/// Releases `A`, `B` and `C` ship one broker unit; `B`'s `mosquitto.conf` differs from `A`'s and
/// `C`'s matches `B`'s. `current` is `A`, with its unit installed and its config in the run dir.
fn world_with_a_broker_on_a(socket: &str) -> World {
    let w = World::with_git_and_reg(
        FakeGit::default(),
        Registered {
            broker_socket: socket.into(),
            ..Default::default()
        },
    );
    for (sha, note) in [(A, "first"), (B, "second"), (C, "second")] {
        let rel = w.cfg.releases.join(sha);
        file(&rel.join("systemd/spira-broker.service"), BROKER_UNIT);
        file(
            &rel.join("systemd/mosquitto.conf"),
            &format!("# {note}\nlistener 0 @SPIRA_BROKER_SOCKET@\n"),
        );
        let m = Manifest {
            commit: sha.into(),
            built: None,
            repo: None,
            entries: Manifest::scan(&rel).unwrap(),
        };
        fs::write(rel.join("MANIFEST"), m.render()).unwrap();
    }
    let run = w.cfg.run.clone().unwrap();
    let home = w.cfg.home().unwrap().display().to_string();
    let unit = BROKER_UNIT
        .replace("@SPIRA_ENV_PATH@", &spira_config::spira_env_bin(&home))
        .replace("@SPIRA_RUN@", &run.display().to_string());
    file(&w.cfg.unit_dir.join(BROKER), &unit);
    file(&run.join("mosquitto.conf"), &broker_conf_of(&w, "first"));
    std::os::unix::fs::symlink(A, w.cfg.releases.join("current")).unwrap();
    let state = w.cfg.state_dir().unwrap();
    fs::create_dir_all(&state).unwrap();
    fs::write(state.join("history"), format!("{A} landed\n")).unwrap();
    w
}

fn broker_conf_of(w: &World, note: &str) -> String {
    format!(
        "# {note}\nlistener 0 {}\n",
        w.cfg.run.as_ref().unwrap().join("sock/b.sock").display()
    )
}

fn placed_broker_conf(w: &World) -> String {
    fs::read_to_string(w.cfg.run.as_ref().unwrap().join("mosquitto.conf")).unwrap()
}

fn broker_running(w: &World) -> FakeSystemctl {
    let sc = FakeSystemctl::new(w.cfg.unit_dir.clone());
    sc.states.borrow_mut().insert(
        BROKER.into(),
        UnitState {
            active: "active".into(),
            result: "success".into(),
            kind: "notify".into(),
        },
    );
    sc
}

fn activate_sha(w: &World, sc: &FakeSystemctl, sha: &str) -> Result<activate::Switched, String> {
    activate_sha_in_world(w, sc, sha, &no_world)
}

fn activate_sha_in_world(
    w: &World,
    sc: &FakeSystemctl,
    sha: &str,
    world: &activate::World<'_>,
) -> Result<activate::Switched, String> {
    let reads = FakeReads::serving();
    let nix = FakeNix::default();
    let ctx = activate::Ctx {
        cfg: &w.cfg,
        reads: &reads,
        sc,
        nix: &nix,
        git: &w._git,
        repo: None,
        landed_ref: "main".into(),
        adapter: &NoAdapter,
        unit_ensure: &activate::ensure_new_units,
        channel_plugin: &no_channel_plugin,
        world,
        settle: Duration::from_millis(10),
        steady: Duration::from_secs(60),
        warm_wait: Duration::from_secs(60),
        warm_pause: Duration::from_millis(1),
        now: &skewed_now,
        report: &|_| {},
        gc: None,
        publisher: &no_broker,
        retained: &|_| Err("this test has no broker".into()),
        downtime: None,
    };
    activate::activate(&ctx, sha, None)
}

fn restarts_of_the_broker(sc: &FakeSystemctl) -> usize {
    sc.restarts.borrow().iter().filter(|u| *u == BROKER).count()
}

/// A stand-in `incident` in `sha`'s release that appends its arguments to the answered file and
/// exits `status`.
fn incident_recording(w: &World, sha: &str, status: i32) -> PathBuf {
    let record = w.cfg.releases.join(format!("incident-ran-{sha}"));
    exe(
        &w.cfg.releases.join(sha).join("bin/incident"),
        &format!(
            "#!/bin/sh\necho \"$SPIRA_RELEASE $*\" >> '{}'\nexit {status}\n",
            record.display()
        ),
    );
    let rel = w.cfg.releases.join(sha);
    file(&rel.join("spira/retired-alarms"), "");
    fs::remove_file(rel.join("MANIFEST")).unwrap();
    let manifest = Manifest {
        commit: sha.into(),
        built: None,
        repo: None,
        entries: Manifest::scan(&rel).unwrap(),
    };
    fs::write(rel.join("MANIFEST"), manifest.render()).unwrap();
    record
}

#[test_id(tkzb4op)]
#[test]
fn activation_and_rollback_each_have_the_release_in_force_clear_its_retired_alarms() {
    let w = world_with_a_broker_on_a("sock/b.sock");
    let (ran_a, ran_b) = (incident_recording(&w, A, 0), incident_recording(&w, B, 0));
    let ran = |record: &Path| fs::read_to_string(record).unwrap_or_default();
    let line = |sha: &str| format!("{} clear-retired\n", w.cfg.releases.join(sha).display());

    activate_sha(&w, &broker_running(&w), B).unwrap();
    assert_eq!((ran(&ran_a), ran(&ran_b)), (String::new(), line(B)));

    rollback_with(&w, &broker_running(&w)).unwrap();
    assert_eq!((ran(&ran_a), ran(&ran_b)), (line(A), line(B)));
}

#[test_id(t5kjvek)]
#[test]
fn a_retired_alarm_clear_that_fails_does_not_undo_the_activation() {
    let w = world_with_a_broker_on_a("sock/b.sock");
    let ran = incident_recording(&w, B, 1);

    activate_sha(&w, &broker_running(&w), B).unwrap();

    assert!(ran.exists());
    assert_eq!(current_of(&w), B);
}

#[test_id(tih5swv)]
#[test]
fn an_activation_that_cannot_shed_its_dropped_keys_still_clears_its_retired_alarms() {
    let mut w = world_with_a_broker_on_a("sock/b.sock");
    w._git.delta_for = Some((B.to_string(), "removed = [\"spira.old_key\"]\n".into()));
    exe(
        &w.cfg.releases.join(B).join("bin/spira-config"),
        "#!/bin/sh\nexit 0\n",
    );
    let ran = incident_recording(&w, B, 0);
    // Left by the previous activation, so this one removes it once the switch stands.
    let state = w.cfg.state_dir().unwrap();
    config_delta::save_retired(&state, &["spira.old_key".into()]).unwrap();
    let spec = PathBuf::from(w.cfg.toml_spec().unwrap());
    file(&spec, "[spira]\nid_prefix = \"sp\"\nold_key = 1\n");
    let mut sc = broker_running(&w);
    sc.on_restart = Some(Box::new(move || {
        fs::write(&spec, "not a config [").unwrap();
        String::new()
    }));

    let e = activate_sha(&w, &sc, B).unwrap_err();

    assert!(e.contains("could not be removed"), "{e}");
    assert!(ran.exists());
}

#[test_id(t41imub)]
#[test]
fn a_release_that_ships_no_retired_list_is_not_asked_to_clear_one() {
    let w = world_with_a_broker_on_a("sock/b.sock");
    let ran = incident_recording(&w, A, 0);
    let rel = w.cfg.releases.join(A);
    fs::remove_file(rel.join("spira/retired-alarms")).unwrap();
    fs::remove_file(rel.join("MANIFEST")).unwrap();
    let manifest = Manifest {
        commit: A.into(),
        built: None,
        repo: None,
        entries: Manifest::scan(&rel).unwrap(),
    };
    fs::write(rel.join("MANIFEST"), manifest.render()).unwrap();
    activate_sha(&w, &broker_running(&w), B).unwrap();

    rollback_with(&w, &broker_running(&w)).unwrap();

    assert!(!ran.exists());
}

#[test_id(tp5ewbe)]
#[test]
fn activate_and_rollback_each_place_their_releases_broker_config_and_restart_the_broker() {
    let w = world_with_a_broker_on_a("sock/b.sock");
    let sc = broker_running(&w);
    let seen = {
        let conf = w.cfg.run.clone().unwrap().join("mosquitto.conf");
        move || fs::read_to_string(&conf).unwrap()
    };
    let sc = FakeSystemctl {
        on_restart: Some(Box::new(seen)),
        ..sc
    };

    let out = activate_sha(&w, &sc, B).unwrap();
    assert_eq!(out.restarted, [BROKER], "no restart");
    assert_eq!(placed_broker_conf(&w), broker_conf_of(&w, "second"));
    assert!(
        w.cfg.run.as_ref().unwrap().join("sock").is_dir(),
        "the socket's directory is made"
    );

    rollback_with(&w, &sc).unwrap();
    assert_eq!(placed_broker_conf(&w), broker_conf_of(&w, "first"));
    assert_eq!(restarts_of_the_broker(&sc), 2);
    assert_eq!(
        *sc.at_restart.borrow(),
        [broker_conf_of(&w, "second"), broker_conf_of(&w, "first")],
        "each restart finds its release's config in place"
    );
}

/// `~/.local/bin` holding, in this order: a link through `current` the new release lacks, a link
/// into the tool environment the new env lacks, one through `current` that resolves, one to a
/// path outside the harness. Returns each link and the target it was made with.
fn bin_links(w: &World) -> Vec<(PathBuf, PathBuf)> {
    let bin = home_of(w).join(".local/bin");
    fs::create_dir_all(&bin).unwrap();
    let current = w.cfg.releases.join("current");
    let targets = [
        ("gone-release", current.join("cockpit/remote/gone")),
        ("gone-env", env_link(w).join("bin/gone")),
        ("live-release", current.join("systemd/mosquitto.conf")),
        ("outside", w._sb.p().join("elsewhere/gone")),
    ];
    targets
        .into_iter()
        .map(|(name, target)| {
            std::os::unix::fs::symlink(&target, bin.join(name)).unwrap();
            (bin.join(name), target)
        })
        .collect()
}

fn present(links: &[(PathBuf, PathBuf)]) -> Vec<bool> {
    links
        .iter()
        .map(|(l, _)| fs::symlink_metadata(l).is_ok())
        .collect()
}

#[test_id(t6d0dff)]
#[test]
fn an_activation_removes_the_bin_links_it_leaves_dangling_and_names_each_with_its_old_target() {
    let w = world_with_a_broker_on_a("sock/b.sock");
    let links = bin_links(&w);
    let sc = broker_running(&w);
    let out = activate_sha(&w, &sc, B).unwrap();
    assert_eq!(present(&links), [false, false, true, true]);
    assert_eq!(
        out.unlinked,
        [
            format!("{} -> {}", links[1].0.display(), links[1].1.display()),
            format!("{} -> {}", links[0].0.display(), links[0].1.display()),
        ]
    );
}

#[test_id(t43v8vl)]
#[test]
fn a_rolled_back_activation_leaves_every_bin_link_as_it_was() {
    let w = world_with_a_broker_on_a("sock/b.sock");
    let links = bin_links(&w);
    let mut sc = broker_running(&w);
    sc.restart_fails.insert(BROKER.into());
    let e = activate_sha(&w, &sc, B).unwrap_err();
    assert!(e.contains("rolled back"), "{e}");
    assert_eq!(present(&links), [true; 4]);
    for (link, target) in &links {
        assert_eq!(&fs::read_link(link).unwrap(), target);
    }
}

#[test_id(tixqeuj)]
#[test]
fn the_broker_is_restarted_though_the_new_releases_unit_ensure_writes_the_same_config() {
    let w = world_with_a_broker_on_a("sock/b.sock");
    let sc = broker_running(&w);
    // What the release's unit-ensure does to this file: the same renderer, the same values.
    let unit_ensure = |cfg: &Config, sha: &str| {
        let socket = cfg.host_values()?["SPIRA_BROKER_SOCKET"].clone();
        crate::broker::place_conf(
            &cfg.releases.join(sha).join("systemd"),
            &socket,
            cfg.run.as_ref().unwrap(),
        )
        .map(|_| ())
    };
    let reads = FakeReads::serving();
    let nix = FakeNix::default();
    let ctx = activate::Ctx {
        cfg: &w.cfg,
        reads: &reads,
        sc: &sc,
        nix: &nix,
        git: &w._git,
        repo: None,
        landed_ref: "main".into(),
        adapter: &NoAdapter,
        unit_ensure: &unit_ensure,
        channel_plugin: &no_channel_plugin,
        world: &no_world,
        settle: Duration::from_millis(10),
        steady: Duration::from_secs(60),
        warm_wait: Duration::from_secs(60),
        warm_pause: Duration::from_millis(1),
        now: &skewed_now,
        report: &|_| {},
        gc: None,
        publisher: &no_broker,
        retained: &|_| Err("this test has no broker".into()),
        downtime: None,
    };
    assert_eq!(
        activate::activate(&ctx, B, None).unwrap().restarted,
        [BROKER]
    );
}

#[test_id(tf7q2dn)]
#[test]
fn an_activation_that_adds_a_unit_leaves_the_outgoing_process_no_release_in_force_until_it_is_the_new_one(
) {
    let w = world_with_a_broker_on_a("sock/b.sock");
    let outgoing_exe = w.cfg.releases.join(A).join("bin/sentinel");
    file(&outgoing_exe, "");
    let incoming_exe = w.cfg.releases.join(B).join("bin/sentinel");
    let sc = broker_running(&w);
    let seen = std::rc::Rc::new(RefCell::new(
        Vec::<(&str, Option<String>, Option<String>)>::new(),
    ));
    let probe = |at: &'static str, cfg: &Config, exe: &Path| {
        (
            at,
            activate::release_of_exe(cfg, exe),
            activate::current(cfg),
        )
    };
    let unit_ensure = {
        let (seen, cfg, exe) = (seen.clone(), w.cfg.clone(), outgoing_exe.clone());
        move |c: &Config, sha: &str| {
            file(&c.unit_dir.join("spira-new-prod.service"), NEW_UNIT);
            seen.borrow_mut().push(probe("installed", &cfg, &exe));
            let socket = c.host_values()?["SPIRA_BROKER_SOCKET"].clone();
            crate::broker::place_conf(
                &c.releases.join(sha).join("systemd"),
                &socket,
                c.run.as_ref().unwrap(),
            )
            .map(|_| ())
        }
    };
    let mut sc = sc;
    {
        let (seen, cfg, exe) = (seen.clone(), w.cfg.clone(), outgoing_exe.clone());
        sc.on_restart = Some(Box::new(move || {
            seen.borrow_mut().push(probe("before-restart", &cfg, &exe));
            String::new()
        }));
    }
    let reads = FakeReads::serving();
    let nix = FakeNix::default();
    let ctx = activate::Ctx {
        cfg: &w.cfg,
        reads: &reads,
        sc: &sc,
        nix: &nix,
        git: &w._git,
        repo: None,
        landed_ref: "main".into(),
        adapter: &NoAdapter,
        unit_ensure: &unit_ensure,
        channel_plugin: &no_channel_plugin,
        world: &no_world,
        settle: Duration::from_millis(10),
        steady: Duration::from_secs(60),
        warm_wait: Duration::from_secs(60),
        warm_pause: Duration::from_millis(1),
        now: &skewed_now,
        report: &|_| {},
        gc: None,
        publisher: &no_broker,
        retained: &|_| Err("this test has no broker".into()),
        downtime: None,
    };
    activate::activate(&ctx, B, None).unwrap();
    file(&incoming_exe, "");
    assert!(!seen.borrow().is_empty());
    for (at, own, in_force) in seen.borrow().iter() {
        assert_eq!(own.as_deref(), Some(A), "{at}");
        assert_eq!(
            in_force.as_deref(),
            Some(B),
            "{at}: the flip precedes the unit install"
        );
    }
    assert_eq!(
        activate::release_of_exe(&w.cfg, &incoming_exe),
        activate::current(&w.cfg)
    );
    assert_eq!(activate::release_of_exe(&w.cfg, &w.cfg.unit_dir), None);
}

#[test_id(tko63ff)]
#[test]
fn an_undone_activation_restores_the_broker_config_before_restarting_the_broker_on_it() {
    let w = world_with_a_broker_on_a("sock/b.sock");
    let conf = w.cfg.run.clone().unwrap().join("mosquitto.conf");
    let mut sc = broker_running(&w);
    sc.restart_fails.insert(BROKER.into());
    sc.on_restart = Some(Box::new(move || fs::read_to_string(&conf).unwrap()));
    let e = activate_sha(&w, &sc, B).unwrap_err();
    assert_eq!(current_of(&w), A, "{e}");
    assert_eq!(placed_broker_conf(&w), broker_conf_of(&w, "first"), "{e}");
    assert_eq!(
        *sc.at_restart.borrow(),
        [broker_conf_of(&w, "second"), broker_conf_of(&w, "first")],
        "{e}"
    );
}

#[test_id(tl3vtys)]
#[test]
fn a_broker_config_that_cannot_be_placed_undoes_the_activation_naming_the_key() {
    let w = world_with_a_broker_on_a("");
    let sc = broker_running(&w);
    let e = activate_sha(&w, &sc, B).unwrap_err();
    assert!(
        e.contains("SPIRA_BROKER_SOCKET") && e.contains("rolled back"),
        "{e}"
    );
    assert_eq!(current_of(&w), A, "{e}");
    assert!(sc.restarts.borrow().is_empty(), "{e}");
}

#[test_id(tlgbn0x)]
#[test]
fn a_registry_that_refuses_the_socket_key_resolves_and_the_refused_placing_says_why() {
    let w = world_with_a_broker_on_a("");
    let reg = Registered {
        instance: "prod".into(),
        broker_socket_refusal: "fixture registry refusal".into(),
        ..Default::default()
    };
    let mut env = Env::new();
    env.insert("HOME".into(), w.cfg.home().unwrap().display().to_string());
    env.insert(
        "SPIRA_UNIT_DIR".into(),
        w.cfg.unit_dir.display().to_string(),
    );
    env.insert("SPIRA_TOML".into(), w.cfg.toml_spec().unwrap());
    let flags = Flags {
        releases: Some(w.cfg.releases.clone()),
        run: w.cfg.run.clone(),
        keep: Some(2),
    };
    let w = World {
        cfg: Config::resolve_with(&flags, &env, None, &reg).unwrap(),
        ..w
    };
    let e = activate_sha(&w, &broker_running(&w), B).unwrap_err();
    assert!(
        e.contains("SPIRA_BROKER_SOCKET is empty") && e.contains("fixture registry refusal"),
        "{e}"
    );
}

#[test_id(t99geib)]
#[test]
fn a_box_without_the_broker_unit_gets_no_broker_config_from_activation() {
    let w = world_with_a_broker_on_a("");
    fs::remove_file(w.cfg.unit_dir.join(BROKER)).unwrap();
    activate_sha(&w, &broker_running(&w), B).unwrap();
    assert!(placed_broker_conf(&w).starts_with("# first\n"));
}

// ---------------------------------------------------------------- release/active

#[cfg(feature = "integration")]
fn publisher_to(socket: &Path) -> Result<spira_pub::Publisher, spira_pub::PubError> {
    let clock = std::sync::Arc::new(runtime::ports::VirtualClock::new(0));
    let mut options =
        spira_pub::Options::new(socket, clock, Box::new(runtime::ports::SeededRng::new(1)));
    options.connect_deadline = Duration::from_secs(30);
    spira_pub::Publisher::with("release", options)
}

/// [`rollback_with`] publishing to the broker at `socket`.
#[cfg(feature = "integration")]
fn rollback_publishing(w: &World, sc: &FakeSystemctl, socket: &Path) -> Result<String, String> {
    let reads = FakeReads::serving();
    let nix = FakeNix::default();
    let publisher = || publisher_to(socket);
    let ctx = activate::Ctx {
        cfg: &w.cfg,
        reads: &reads,
        sc,
        nix: &nix,
        git: &w._git,
        repo: None,
        landed_ref: "main".into(),
        adapter: &NoAdapter,
        unit_ensure: &activate::ensure_new_units,
        channel_plugin: &no_channel_plugin,
        world: &no_world,
        settle: Duration::from_millis(10),
        steady: Duration::from_secs(60),
        warm_wait: Duration::from_secs(60),
        warm_pause: Duration::from_millis(1),
        now: &skewed_now,
        report: &|_| {},
        gc: None,
        publisher: &publisher,
        retained: &|filter| retained_on(socket, filter),
        downtime: None,
    };
    activate::rollback(&ctx)
}

#[cfg(feature = "integration")]
fn retained_on(socket: &Path, filter: &str) -> Result<spira_pub::Values, String> {
    spira_pub::Retained::on(
        socket,
        filter,
        &format!("release-test-{}", std::process::id()),
    )?
    .values(Duration::from_secs(5))
}

/// [`activate_sha`] publishing to the broker at `socket`.
#[cfg(feature = "integration")]
fn activate_publishing(
    w: &World,
    sc: &FakeSystemctl,
    sha: &str,
    socket: &Path,
) -> Result<activate::Switched, String> {
    let reads = FakeReads::serving();
    let nix = FakeNix::default();
    let publisher = || publisher_to(socket);
    let ctx = activate::Ctx {
        cfg: &w.cfg,
        reads: &reads,
        sc,
        nix: &nix,
        git: &w._git,
        repo: None,
        landed_ref: "main".into(),
        adapter: &NoAdapter,
        unit_ensure: &activate::ensure_new_units,
        channel_plugin: &no_channel_plugin,
        world: &no_world,
        settle: Duration::from_millis(10),
        steady: Duration::from_secs(60),
        warm_wait: Duration::from_secs(60),
        warm_pause: Duration::from_millis(1),
        now: &skewed_now,
        report: &|_| {},
        gc: None,
        publisher: &publisher,
        retained: &|filter| retained_on(socket, filter),
        downtime: None,
    };
    activate::activate(&ctx, sha, None)
}

#[cfg(feature = "integration")]
#[test_id(tv9496a)]
#[test]
fn a_completed_activation_publishes_release_active_with_its_sha() {
    let broker = testkit::broker::Broker::up();
    let w = world_with_a_broker_on_a("sock/b.sock");
    let out = activate_publishing(&w, &broker_running(&w), B, broker.socket()).unwrap();
    let held = broker.retained("release/active");
    let said: serde_json::Value = serde_json::from_str(&held[0].1).unwrap();
    assert_eq!(
        (said["sha"].as_str(), &said["restarted"]),
        (Some(B), &serde_json::json!(out.restarted)),
        "{said}"
    );
    assert!(said["at"].as_u64().is_some_and(|at| at > 0), "{said}");
}

#[cfg(feature = "integration")]
#[test_id(t5oq1uo)]
#[test]
fn every_retained_topic_present_before_an_activation_that_restarts_the_broker_is_present_after_with_its_current_value(
) {
    let broker = std::rc::Rc::new(std::cell::RefCell::new(testkit::broker::Broker::up()));
    let socket = broker.borrow().socket().to_path_buf();
    let seeded: Vec<_> = [
        ("gate/spira/main", "red"),
        ("incident/inc-1", "open"),
        ("release/active", "{\"sha\":\"old\"}"),
    ]
    .map(|(t, v)| (t.to_string(), v.to_string()))
    .to_vec();
    testkit::broker::retain(&socket, &seeded);
    let listed = |b: &testkit::broker::Broker| {
        let mut held: Vec<_> = b
            .retained("#")
            .into_iter()
            .filter(|(t, _)| !t.starts_with("publisher/"))
            .collect();
        held.sort();
        held
    };
    let before = listed(&broker.borrow());
    assert_eq!(before.len(), seeded.len(), "{before:?}");

    let w = world_with_a_broker_on_a("sock/b.sock");
    let mut sc = broker_running(&w);
    let restarter = std::rc::Rc::clone(&broker);
    sc.on_restart = Some(Box::new(move || {
        restarter.borrow_mut().restart_clean();
        String::new()
    }));
    let out = activate_publishing(&w, &sc, B, &socket).unwrap();
    assert_eq!(
        *sc.restarts.borrow(),
        [BROKER],
        "the broker was restarted by the activation"
    );
    assert!(out.restarted.contains(&BROKER.to_string()));

    let after = listed(&broker.borrow());
    let (active, others): (Vec<_>, Vec<_>) =
        after.into_iter().partition(|(t, _)| t == "release/active");
    let unchanged: Vec<_> = before
        .into_iter()
        .filter(|(t, _)| t != "release/active")
        .collect();
    assert_eq!(
        others, unchanged,
        "every other retained topic kept its value"
    );
    let said: serde_json::Value = serde_json::from_str(&active[0].1).unwrap();
    assert_eq!(
        said["sha"].as_str(),
        Some(B),
        "release/active is the activation's own, published after the broker came back"
    );
}

#[cfg(feature = "integration")]
#[test_id(tfgt1xj)]
#[test]
fn a_failed_activation_publishes_nothing() {
    let broker = testkit::broker::Broker::up();
    let w = world_with_a_broker_on_a("");
    activate_publishing(&w, &broker_running(&w), B, broker.socket()).unwrap_err();
    assert!(broker.retained("release/active").is_empty());
}

#[cfg(feature = "integration")]
#[test_id(tngsm9n)]
#[test]
fn with_the_broker_stopped_an_activation_succeeds_as_before() {
    let mut broker = testkit::broker::Broker::up();
    broker.stop();
    let w = world_with_a_broker_on_a("sock/b.sock");
    let out = activate_publishing(&w, &broker_running(&w), B, broker.socket()).unwrap();
    assert_eq!(
        (out.restarted, current_of(&w)),
        (vec![BROKER.to_string()], B.to_string())
    );
}

#[cfg(feature = "integration")]
#[test_id(ttkzrbi)]
#[test]
fn activation_clears_the_conditions_publish_backlog_still_holds_and_no_other() {
    let broker = testkit::broker::Broker::up();
    let seeded: Vec<_> = [
        ("watch/publish-backlog/spira", "{}"),
        ("watch/publish-backlog/other", "{}"),
        ("watch/bead-sweep/sp-1", "{}"),
    ]
    .map(|(t, v)| (t.to_string(), v.to_string()))
    .to_vec();
    testkit::broker::retain(broker.socket(), &seeded);
    assert_eq!(
        broker.retained("watch/publish-backlog/#").len(),
        2,
        "planted"
    );
    let w = world_with_a_broker_on_a("sock/b.sock");
    activate_publishing(&w, &broker_running(&w), B, broker.socket()).unwrap();
    assert_eq!(broker.retained("watch/publish-backlog/#"), vec![]);
    assert_eq!(broker.retained("watch/bead-sweep/#").len(), 1);
}

#[cfg(feature = "integration")]
#[test_id(tslj7p2)]
#[test]
fn a_rollback_republishes_release_active_with_the_restored_sha() {
    let broker = testkit::broker::Broker::up();
    let w = world_with_a_broker_on_a("sock/b.sock");
    activate_publishing(&w, &broker_running(&w), B, broker.socket()).unwrap();
    let sc = broker_running(&w);
    assert_eq!(
        rollback_publishing(&w, &sc, broker.socket()),
        Ok(A.to_string())
    );
    let held = broker.retained("release/active");
    let said: serde_json::Value = serde_json::from_str(&held[0].1).unwrap();
    assert_eq!(
        (said["sha"].as_str(), &said["restarted"]),
        (Some(A), &serde_json::json!([BROKER])),
        "{said}"
    );
}

#[cfg(feature = "integration")]
#[test_id(tr8d9z6)]
#[test]
fn a_rollback_with_a_unit_not_up_still_publishes_the_restored_sha() {
    let broker = testkit::broker::Broker::up();
    let w = world_rolling_back_to_a();
    let sc = FakeSystemctl::new(w.cfg.unit_dir.clone());
    sc.slow_starts
        .borrow_mut()
        .insert("spira-tool-prod.service".into(), 2);
    let e = rollback_publishing(&w, &sc, broker.socket()).unwrap_err();
    assert!(
        e.starts_with(&format!("rolled back to {A}; 1 unit(s) not up")),
        "{e}"
    );
    let held = broker.retained("release/active");
    let said: serde_json::Value =
        serde_json::from_str(&held.first().expect("release/active is not retained").1).unwrap();
    assert_eq!(said["sha"].as_str(), Some(A), "{said}");
}

#[cfg(feature = "integration")]
#[test_id(t2olnz9)]
#[test]
fn a_rollback_that_cannot_switch_leaves_release_active_as_it_was() {
    let broker = testkit::broker::Broker::up();
    let w = world_with_a_broker_on_a("sock/b.sock");
    activate_publishing(&w, &broker_running(&w), B, broker.socket()).unwrap();
    let before = broker.retained("release/active");
    fs::remove_dir_all(w.cfg.releases.join(A)).unwrap();
    rollback_publishing(&w, &broker_running(&w), broker.socket()).unwrap_err();
    assert_eq!(
        (current_of(&w), broker.retained("release/active")),
        (B.to_string(), before)
    );
}

// ---------------------------------------------------------------- hotfix

const STANDING_HOTFIX: &str = "sha cccccccccccccccccccccccccccccccccccccccc\nreason r\nat t\n";

fn world_activating_over_a_landed_hotfix() -> World {
    let w = world_activating_a_changed_unit();
    let h = "c".repeat(40);
    w._git
        .ancestors
        .borrow_mut()
        .extend([(h.clone(), A.to_string()), (h, "main".to_string())]);
    let state = w.cfg.state_dir().unwrap();
    fs::create_dir_all(&state).unwrap();
    fs::write(state.join("hotfix"), STANDING_HOTFIX).unwrap();
    w
}

fn activate_as_the_batcher(w: &World, sc: &FakeSystemctl) -> Result<activate::Switched, String> {
    let reads = FakeReads::serving();
    let nix = FakeNix::default();
    let ctx = activate::Ctx {
        cfg: &w.cfg,
        reads: &reads,
        sc,
        nix: &nix,
        git: &w._git,
        repo: Some(w.cfg.releases.clone()),
        landed_ref: "main".into(),
        adapter: &NoAdapter,
        unit_ensure: &activate::ensure_new_units,
        channel_plugin: &no_channel_plugin,
        world: &no_world,
        settle: Duration::from_millis(10),
        steady: Duration::from_secs(60),
        warm_wait: Duration::from_secs(60),
        warm_pause: Duration::from_millis(5),
        now: &skewed_now,
        report: &|_| {},
        gc: None,
        publisher: &no_broker,
        retained: &|_| Err("this test has no broker".into()),
        downtime: None,
    };
    activate::activate(&ctx, A, None)
}

#[test_id(t2gtgqd)]
#[test]
fn a_superseded_hotfix_is_cleared_before_the_first_restart() {
    let w = world_activating_over_a_landed_hotfix();
    let path = w.cfg.state_dir().unwrap().join("hotfix");
    let mut sc = FakeSystemctl::new(w.cfg.unit_dir.clone());
    sc.on_restart = Some(Box::new(move || path.exists().to_string()));
    activate_as_the_batcher(&w, &sc).unwrap();
    assert_eq!(*sc.at_restart.borrow(), vec!["false".to_string()]);
    assert!(!w.cfg.state_dir().unwrap().join("hotfix").exists());
}

#[test_id(t6hl11m)]
#[test]
fn a_failed_restart_puts_the_superseded_hotfix_record_back() {
    let w = world_activating_over_a_landed_hotfix();
    let mut sc = FakeSystemctl::new(w.cfg.unit_dir.clone());
    sc.restart_fails.insert("spira-tool-prod.service".into());
    activate_as_the_batcher(&w, &sc).unwrap_err();
    assert_eq!(
        fs::read_to_string(w.cfg.state_dir().unwrap().join("hotfix")).unwrap(),
        STANDING_HOTFIX
    );
}

// ---------------------------------------------------------------- build

/// A cargo that records the target directory it was given and leaves `tool` there, or fails.
struct FakeCargo {
    targets: RefCell<Vec<PathBuf>>,
    fails: bool,
}

impl crate::build::Cargo for FakeCargo {
    fn build(&self, _tree: &Path, target: &Path) -> Result<(), String> {
        self.targets.borrow_mut().push(target.to_path_buf());
        if self.fails {
            return Err("cargo said no".into());
        }
        exe(&target.join("release/tool"), "#!/bin/sh\n# cargo's\n");
        Ok(())
    }
}

fn build_a(
    w: &World,
    cargo: &FakeCargo,
    bin_dir: Option<PathBuf>,
) -> Result<crate::build::Built, String> {
    let o = crate::build::BuildOpts {
        repo: Path::new("repo"),
        commit: A,
        target_dir: None,
        system_dirs: Vec::new(),
        clean_worker: None,
        bin_dir,
    };
    crate::build::build(&w.cfg, &w._git, cargo, &o).map_err(String::from)
}

#[test_id(tvid6zu)]
#[test]
fn a_build_without_a_bin_dir_releases_what_cargo_built_in_the_run_target() {
    let w = World::with_git(FakeGit::default());
    let cargo = FakeCargo {
        targets: RefCell::default(),
        fails: false,
    };
    let built = build_a(&w, &cargo, None).unwrap();
    assert_eq!(
        *cargo.targets.borrow(),
        [w.cfg.run.as_ref().unwrap().join("release/target")]
    );
    assert_eq!(
        fs::read_to_string(built.dir.join("bin/tool")).unwrap(),
        "#!/bin/sh\n# cargo's\n"
    );
}

#[test_id(t1nfx76)]
#[test]
fn a_failed_cargo_build_is_returned_and_leaves_no_release() {
    let w = World::with_git(FakeGit::default());
    let cargo = FakeCargo {
        targets: RefCell::default(),
        fails: true,
    };
    assert_eq!(build_a(&w, &cargo, None).unwrap_err(), "cargo said no");
    assert_eq!(fs::read_dir(&w.cfg.releases).unwrap().count(), 0);
}

#[test_id(t06bnft)]
#[test]
fn a_build_with_a_bin_dir_releases_those_binaries_and_runs_no_cargo() {
    let w = World::with_git(FakeGit::default());
    let tested = w._sb.p().join("tested");
    exe(&tested.join("tool"), "#!/bin/sh\n# tested\n");
    let cargo = FakeCargo {
        targets: RefCell::default(),
        fails: true,
    };
    let built = build_a(&w, &cargo, Some(tested)).unwrap();
    assert!(cargo.targets.borrow().is_empty());
    assert_eq!(
        fs::read_to_string(built.dir.join("bin/tool")).unwrap(),
        "#!/bin/sh\n# tested\n"
    );
}

// ---------------------------------------------------------------- prune

// ---------------------------------------------------------------- config

#[test_id(t8dh09w)]
#[test]
fn config_resolves_roots_from_flags_then_config_and_refuses_when_nothing_does() {
    let mut env = Env::new();
    env.insert("HOME".into(), "h".into());
    assert!(
        Config::resolve_with(&Flags::default(), &env, None, &Registered::default())
            .unwrap_err()
            .contains("no releases directory")
    );
    // `reg.releases` is already fully resolved here (as `cfg("SPIRA_RELEASES")` would hand
    // it — the `workspaces`-derived default is `spira_config`'s own job, not this crate's).
    let reg = Registered {
        releases: "w/spira-releases".into(),
        run: "r".into(),
        releases_keep: "7".into(),
        ..Default::default()
    };
    let c = Config::resolve_with(&Flags::default(), &env, None, &reg).unwrap();
    assert_eq!(
        (c.releases.clone(), c.run.clone(), c.keep),
        (
            PathBuf::from("w/spira-releases"),
            Some(PathBuf::from("r")),
            7
        )
    );
    assert_eq!(c.unit_dir, PathBuf::from("h/.config/systemd/user"));
    let reg2 = Registered {
        releases: "e".into(),
        ..reg.clone()
    };
    assert_eq!(
        Config::resolve_with(&Flags::default(), &env, None, &reg2)
            .unwrap()
            .releases,
        PathBuf::from("e")
    );
    let f = Flags {
        releases: Some("f".into()),
        ..Default::default()
    };
    assert_eq!(
        Config::resolve_with(&f, &env, None, &reg2)
            .unwrap()
            .releases,
        PathBuf::from("f")
    );
}

#[test_id(tpesolv)]
#[test]
fn host_values_carries_the_configured_path_tail_and_refuses_a_bad_one() {
    let mut env = Env::new();
    env.insert("HOME".into(), "h".into());
    // Nothing configured: the tail is empty, not an error.
    let reg = Registered {
        releases: "e".into(),
        releases_keep: "10".into(),
        ..Default::default()
    };
    let c = Config::resolve_with(&Flags::default(), &env, None, &reg).unwrap();
    assert_eq!(
        c.host_values()
            .unwrap()
            .get("SPIRA_PATH_TAIL")
            .map(String::as_str),
        Some("")
    );
    // The configured key.
    let reg = Registered {
        releases: "e".into(),
        releases_keep: "10".into(),
        path: "h/.local/bin:h/.cargo/bin".into(),
        ..Default::default()
    };
    let c = Config::resolve_with(&Flags::default(), &env, None, &reg).unwrap();
    assert_eq!(
        c.host_values()
            .unwrap()
            .get("SPIRA_PATH_TAIL")
            .map(String::as_str),
        Some(":h/.local/bin:h/.cargo/bin")
    );
    // A tail entry inside a release is refused, naming it.
    let bad = Registered {
        releases: "e".into(),
        releases_keep: "10".into(),
        path: "x/spira-releases/def/bin".into(),
        ..Default::default()
    };
    let c = Config::resolve_with(&Flags::default(), &env, None, &bad).unwrap();
    let e = c.host_values().unwrap_err();
    assert!(e.contains("spira-releases"), "{e}");
}

#[test_id(tbtirv8)]
#[test]
fn host_values_carries_the_cache_store_root_the_sccache_dav_unit_renders() {
    // The unit template reads @SPIRA_SCCACHE_DAV_ROOT@; activation refused every release
    // ("placeholders nothing fills") while this map lacked it.
    let mut env = Env::new();
    env.insert("HOME".into(), "h".into());
    let reg = Registered {
        releases: "e".into(),
        run: "h/run".into(),
        releases_keep: "10".into(),
        ..Default::default()
    };
    let c = Config::resolve_with(&Flags::default(), &env, None, &reg).unwrap();
    assert_eq!(
        c.host_values()
            .unwrap()
            .get("SPIRA_SCCACHE_DAV_ROOT")
            .map(String::as_str),
        Some("h/run/sccache-dav"),
        "empty means the run directory's store"
    );
    let reg = Registered {
        releases: "e".into(),
        run: "h/run".into(),
        releases_keep: "10".into(),
        sccache_dav_root: "mnt/other/store".into(),
        ..Default::default()
    };
    let c = Config::resolve_with(&Flags::default(), &env, None, &reg).unwrap();
    assert_eq!(
        c.host_values()
            .unwrap()
            .get("SPIRA_SCCACHE_DAV_ROOT")
            .map(String::as_str),
        Some("mnt/other/store")
    );
    let unit = std::fs::read_to_string(
        spira_config::resolve::checkout_root_for_process()
            .unwrap()
            .join("systemd/sccache-dav.service"),
    )
    .unwrap();
    let rendered = units::render(
        "sccache-dav.service",
        &unit,
        std::path::Path::new("e/0123"),
        &c.host_values().unwrap(),
        None,
        "",
    );
    assert!(
        !rendered
            .as_ref()
            .err()
            .is_some_and(|e| e.contains("SPIRA_SCCACHE_DAV_ROOT")),
        "{rendered:?}"
    );
}

#[test_id(tp5onbz)]
#[test]
fn activation_renders_the_store_server_unit_conditioned_on_the_configured_control_store() {
    let mut env = Env::new();
    env.insert("HOME".into(), "h".into());
    env.insert("SPIRA_TOML".into(), "h/cfg.toml".into());
    let reg = Registered {
        releases: "e".into(),
        run: "h/run".into(),
        releases_keep: "10".into(),
        db: "h/db".into(),
        lc_store_path: "s/control.db".into(),
        ..Default::default()
    };
    let host = Config::resolve_with(&Flags::default(), &env, None, &reg)
        .unwrap()
        .host_values()
        .unwrap();
    assert_eq!(
        host.get("SPIRA_LC_STORE_PATH").map(String::as_str),
        Some("s/control.db")
    );
    let rendered = units::render(
        "lc-serve.service",
        &shipped_unit("lc-serve.service"),
        Path::new("e/0123"),
        &host,
        None,
        "prod",
    )
    .unwrap();
    assert!(
        rendered
            .lines()
            .any(|l| l == "ConditionPathExists=s/control.db"),
        "{rendered}"
    );
}

#[test_id(t6bnbe0)]
#[test]
fn rfc3339_is_correct() {
    assert_eq!(fsutil::rfc3339(0), "1970-01-01T00:00:00Z");
    assert_eq!(fsutil::rfc3339(1_790_640_000), "2026-09-29T00:00:00Z");
}

#[test_id(tyltge5)]
#[test]
fn parse_rfc3339_round_trips_through_rfc3339() {
    for secs in [
        0u64,
        1,
        59,
        60,
        3599,
        3600,
        86_399,
        86_400,
        1_790_640_000,
        4_102_444_799,
        253_402_300_799,
    ] {
        let s = fsutil::rfc3339(secs);
        assert_eq!(fsutil::parse_rfc3339(&s), Some(secs), "round-trip of {s:?}");
    }
}

#[test_id(thmpqcy)]
#[test]
fn parse_rfc3339_refuses_anything_it_did_not_write() {
    for bad in [
        "",
        "not a date",
        "2026-09-29T00:00:00",
        "2026-09-29 00:00:00Z",
        "2026-13-01T00:00:00Z",
        "2026-09-29T24:00:00Z",
        "2026-09-29T00:00:00Zx",
    ] {
        assert_eq!(fsutil::parse_rfc3339(bad), None, "{bad:?} must not parse");
    }
}

// ---------------------------------------------------------------- hotfix alert threshold

// ---------------------------------------------------------------- install-tarball

/// An `Unpack` that ignores the tarball's actual bytes (tests never build a real
/// `.tar.gz`) and materialises `into/<name>/` with the given files, mirroring what
/// `spira/build-tarball.sh`'s tarball contains: `git archive` output plus `bin/`.
struct FakeUnpack {
    name: &'static str,
    files: Vec<(&'static str, &'static str, bool)>,
    fails: bool,
}

impl Unpack for FakeUnpack {
    fn extract(&self, _tarball: &Path, into: &Path) -> Result<(), String> {
        if self.fails {
            return Err("simulated extract failure".into());
        }
        let root = into.join(self.name);
        for (p, body, x) in &self.files {
            if *x {
                exe(&root.join(p), body)
            } else {
                file(&root.join(p), body)
            }
        }
        Ok(())
    }

    fn peek_manifest(&self, _tarball: &Path) -> Option<String> {
        None
    }
}

fn tarball_bins() -> Vec<(&'static str, &'static str, bool)> {
    vec![("bin/loom", "#!/bin/sh\n", true), ("bin/broker", "#!/bin/sh\n", true), ("MANIFEST", "commit aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\ntimestamp 20260101T000000Z\nrepo spira\n", false)]
}

/// A releases-dir World with no build/verify machinery involved — install-tarball never
/// touches `cfg.run`'s history/hotfix state, so `run` is left unset here on purpose.
fn install_world() -> (Sandbox, Config) {
    let sb = Sandbox::new();
    let mut env = Env::new();
    env.insert(
        "SPIRA_UNIT_DIR".into(),
        sb.p().join("units").display().to_string(),
    );
    let flags = Flags {
        releases: Some(sb.p().join("rel")),
        run: None,
        keep: Some(2),
    };
    let reg = Registered {
        instance: "prod".into(),
        ..Default::default()
    };
    let cfg = Config::resolve_with(&flags, &env, None, &reg).unwrap();
    fs::create_dir_all(sb.p().join("units")).unwrap();
    (sb, cfg)
}

fn touch_tarball(sb: &Sandbox, name: &str) -> PathBuf {
    let tb = sb.p().join(format!("{name}.tar.gz"));
    file(&tb, "");
    tb
}

#[test_id(tuu1v1x)]
#[test]
fn release_name_from_tarball_accepts_the_naming_convention_and_refuses_the_rest() {
    assert_eq!(
        install::release_name_from_tarball(Path::new("spira-20260101T000000Z.tar.gz")).unwrap(),
        "spira-20260101T000000Z"
    );
    assert_eq!(
        install::release_name_from_tarball(Path::new("tmp/x/spira-1.tgz")).unwrap(),
        "spira-1"
    );
    assert!(install::release_name_from_tarball(Path::new("spira-1.zip")).is_err());
    assert!(install::release_name_from_tarball(Path::new("release.tar.gz")).is_err());
    assert!(install::release_name_from_tarball(Path::new("spira-.tar.gz")).is_err());
}

#[test_id(tj8w0nb)]
#[test]
fn install_tarball_is_idempotent_when_the_release_already_exists() {
    let (sb, cfg) = install_world();
    let sc = FakeSystemctl::new(cfg.unit_dir.clone());
    fs::create_dir_all(cfg.releases.join("spira-20260101T000000Z")).unwrap();
    let tb = touch_tarball(&sb, "spira-20260101T000000Z");
    // Extraction must never be attempted for an already-present release (releases are
    // immutable); this Unpack always errors, so a call would fail the install.
    let un = FakeUnpack {
        name: "spira-20260101T000000Z",
        files: vec![],
        fails: true,
    };

    let r = install::install(
        &cfg,
        &sc,
        &un,
        &tb,
        &InstallOpts {
            dry_run: false,
            settle: Duration::ZERO,
            skip_restart: false,
        },
    )
    .unwrap();
    assert!(!r.fresh);
    assert_eq!(
        fs::read_link(cfg.releases.join("current"))
            .unwrap()
            .to_string_lossy(),
        "spira-20260101T000000Z"
    );
}

// covers: UC-instance-lifecycle-15
#[test_id(thc2rp1)]
#[test]
fn install_tarball_makes_the_just_unpacked_release_live_over_a_stale_one_and_leaves_it_read_only() {
    let (sb, cfg) = install_world();
    let sc = FakeSystemctl::new(cfg.unit_dir.clone());
    let stale = cfg.releases.join("spira-20200101T000000Z");
    file(&stale.join("bin/loom"), "stale-marker");
    std::os::unix::fs::symlink("spira-20200101T000000Z", cfg.releases.join("current")).unwrap();
    assert_eq!(
        fs::read_to_string(cfg.releases.join("current/bin/loom")).unwrap(),
        "stale-marker"
    );

    let tb = touch_tarball(&sb, "spira-20260925T000000Z");
    let un = FakeUnpack {
        name: "spira-20260925T000000Z",
        files: vec![("bin/loom", "sp-x.fixed", true)],
        fails: false,
    };
    let r = install::install(
        &cfg,
        &sc,
        &un,
        &tb,
        &InstallOpts {
            dry_run: false,
            settle: Duration::ZERO,
            skip_restart: true,
        },
    )
    .unwrap();

    assert!(r.fresh);
    assert_eq!(
        fs::read_to_string(cfg.releases.join("current/bin/loom")).unwrap(),
        "sp-x.fixed"
    );
    let meta = fs::metadata(cfg.releases.join("spira-20260925T000000Z/bin/loom")).unwrap();
    assert!(
        meta.permissions().readonly(),
        "an installed release is a read-only tree"
    );
}

const EMPTY_SHA: &str = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";

#[test_id(tkz2llk)]
#[test]
fn install_tarball_release_can_be_pinned_and_still_matches_its_manifest() {
    let (sb, cfg) = install_world();
    let sc = FakeSystemctl::new(cfg.unit_dir.clone());
    let tb = touch_tarball(&sb, "spira-20260101T000000Z");
    let manifest: &'static str = Box::leak(format!("commit {A}\nbin/loom {EMPTY_SHA}\n").into());
    let un = FakeUnpack {
        name: "spira-20260101T000000Z",
        files: vec![("bin/loom", "", true), ("MANIFEST", manifest, false)],
        fails: false,
    };
    let o = InstallOpts {
        skip_restart: true,
        ..Default::default()
    };
    install::install(&cfg, &sc, &un, &tb, &o).unwrap();

    let rel = cfg.releases.join("spira-20260101T000000Z");
    let guard = spira_config::pin::pin(&rel).unwrap();
    assert!(spira_config::pin::pinned(&rel).unwrap());
    drop(guard);
    assert_eq!(
        Manifest::load(&rel).unwrap().check(&rel).unwrap(),
        Vec::<String>::new()
    );
    assert_eq!(fsutil::writable_paths(&rel).unwrap(), Vec::<String>::new());
}

#[test_id(tpndw28)]
#[test]
fn install_tarball_prune_keeps_a_release_a_live_process_pinned() {
    let (sb, cfg) = install_world();
    let sc = FakeSystemctl::new(cfg.unit_dir.clone());
    let [pinned, idle, newer] = [
        "spira-20200101T000000Z",
        "spira-20200102T000000Z",
        "spira-20200103T000000Z",
    ];
    for n in [pinned, idle, newer] {
        file(&cfg.releases.join(n).join("bin/loom"), "");
    }
    let guard = spira_config::pin::pin(&cfg.releases.join(pinned)).unwrap();
    let tb = touch_tarball(&sb, "spira-20260101T000000Z");
    let un = FakeUnpack {
        name: "spira-20260101T000000Z",
        files: vec![("bin/loom", "", true)],
        fails: false,
    };
    let o = InstallOpts {
        skip_restart: true,
        ..Default::default()
    };

    let r = install::install(&cfg, &sc, &un, &tb, &o).unwrap();

    assert_eq!(r.pruned, [idle]);
    assert!(cfg.releases.join(pinned).is_dir());
    drop(guard);
}

#[test_id(tdo8lvd)]
#[test]
fn install_tarball_prune_keeps_and_names_a_release_whose_pin_cannot_be_read() {
    let (sb, cfg) = install_world();
    let sc = FakeSystemctl::new(cfg.unit_dir.clone());
    let unreadable = "spira-20200101T000000Z";
    for n in [unreadable, "spira-20200102T000000Z"] {
        file(&cfg.releases.join(n).join("bin/loom"), "");
    }
    let pin = cfg
        .releases
        .join(unreadable)
        .join(spira_config::pin::PIN_FILE);
    std::os::unix::fs::symlink(spira_config::pin::PIN_FILE, &pin).unwrap();
    let tb = touch_tarball(&sb, "spira-20260101T000000Z");
    let un = FakeUnpack {
        name: "spira-20260101T000000Z",
        files: vec![("bin/loom", "", true)],
        fails: false,
    };
    let o = InstallOpts {
        skip_restart: true,
        ..Default::default()
    };

    let r = install::install(&cfg, &sc, &un, &tb, &o).unwrap();

    assert!(cfg.releases.join(unreadable).is_dir());
    assert!(
        r.prune_failed
            .iter()
            .any(|f| f.contains(unreadable) && f.contains("cannot read its pin")),
        "{:?}",
        r.prune_failed
    );
}

#[test_id(tfh7930)]
#[test]
fn install_tarball_that_cannot_make_the_pin_file_leaves_no_release_behind() {
    let (sb, cfg) = install_world();
    let sc = FakeSystemctl::new(cfg.unit_dir.clone());
    let tb = touch_tarball(&sb, "spira-20260101T000000Z");
    let un = FakeUnpack {
        name: "spira-20260101T000000Z",
        files: vec![(".pinned/in-the-way", "", false)],
        fails: false,
    };

    let err = install::install(&cfg, &sc, &un, &tb, &InstallOpts::default()).unwrap_err();

    assert!(err.contains("pin file"), "{err}");
    assert!(!cfg.releases.join("spira-20260101T000000Z").exists());
    assert!(!cfg.releases.join("current").exists());
}

#[test_id(tic9jq2)]
#[test]
fn install_tarball_refuses_when_the_archive_does_not_produce_the_promised_directory() {
    let (sb, cfg) = install_world();
    let sc = FakeSystemctl::new(cfg.unit_dir.clone());
    let tb = touch_tarball(&sb, "spira-20260101T000000Z");
    // The archive unpacks to a DIFFERENT top-level name than the tarball promised.
    let un = FakeUnpack {
        name: "spira-99999999T999999Z",
        files: vec![("MANIFEST", "commit a\n", false)],
        fails: false,
    };

    let err = install::install(
        &cfg,
        &sc,
        &un,
        &tb,
        &InstallOpts {
            dry_run: false,
            settle: Duration::ZERO,
            skip_restart: false,
        },
    )
    .unwrap_err();
    assert!(
        err.contains("did not unpack to the expected directory"),
        "{err}"
    );
    assert!(!cfg.releases.join("current").exists());
    assert!(!cfg.releases.join("spira-20260101T000000Z").exists());
}

#[test_id(tgsfrx4)]
#[test]
fn install_tarball_refuses_a_missing_file_or_a_bad_name_before_touching_anything() {
    let (sb, cfg) = install_world();
    let sc = FakeSystemctl::new(cfg.unit_dir.clone());
    let un = FakeUnpack {
        name: "x",
        files: vec![],
        fails: true,
    };

    let missing = sb.p().join("spira-1.tar.gz");
    let e1 = install::install(&cfg, &sc, &un, &missing, &InstallOpts::default()).unwrap_err();
    assert!(e1.contains("not found"), "{e1}");

    let bad_name = touch_tarball(&sb, "notspira");
    let e2 = install::install(&cfg, &sc, &un, &bad_name, &InstallOpts::default()).unwrap_err();
    assert!(e2.contains("must be named"), "{e2}");
    assert!(!cfg.releases.exists() || fs::read_dir(&cfg.releases).unwrap().next().is_none());
}

#[test_id(t8vcacx)]
#[test]
fn install_tarball_dry_run_reports_intent_and_changes_nothing() {
    let (sb, cfg) = install_world();
    let sc = FakeSystemctl::new(cfg.unit_dir.clone());
    let tb = touch_tarball(&sb, "spira-20260101T000000Z");
    let un = FakeUnpack {
        name: "spira-20260101T000000Z",
        files: tarball_bins(),
        fails: true,
    };

    let r = install::install(
        &cfg,
        &sc,
        &un,
        &tb,
        &InstallOpts {
            dry_run: true,
            settle: Duration::ZERO,
            skip_restart: false,
        },
    )
    .unwrap();
    assert_eq!(r.name, "spira-20260101T000000Z");
    assert!(!cfg.releases.join("spira-20260101T000000Z").exists());
    assert!(!cfg.releases.join("current").exists());
    assert_eq!(*sc.reloads.borrow(), 0);
    assert!(sc.restarts.borrow().is_empty());
}

// ---------------------------------------------------------------- config delta

fn delta_git(delta: &str) -> FakeGit {
    FakeGit {
        validator: true,
        delta_for: Some((B.to_string(), delta.to_string())),
        ..Default::default()
    }
}

#[test_id(thscx9w)]
#[test]
fn a_staged_config_refusal_names_every_undeclared_key() {
    let w = World::with_git(delta_git(""));
    file(
        Path::new(&w.cfg.toml_spec().unwrap()),
        "[spira]\nid_prefix = \"sp\"\n",
    );
    let rel = w.cfg.releases.join("new");
    fs::create_dir_all(rel.join("bin")).unwrap();
    testkit::write_exe(
        rel.join("bin/spira-config"),
        "#!/bin/sh\nfor k in 1 2 3 4 5 6 7; do echo \"K$k is not declared\" >&2; done\nexit 1\n",
    );
    tree_declaring(&rel, &["SPIRA_OTHER_SECS"]);
    let delta = config_delta::Delta::parse("[spira]\nother_secs = 1\n").unwrap();
    let e = config_delta::prepare(&w.cfg, &rel, &delta, true)
        .map(|_| ())
        .unwrap_err();
    assert!(
        (1..=7).all(|k| e.contains(&format!("K{k} is not declared"))),
        "{e}"
    );
}

const DELTA_BOTH: &str = "removed = [\"spira.old_key\"]\n[spira]\nnew_key = 300\n";

#[test_id(tln20ij)]
#[test]
fn a_rename_mixing_a_persona_and_a_config_key_is_refused() {
    let e = config_delta::Delta::parse("[renamed]\n\"persona.a\" = \"spira.b\"\n").unwrap_err();
    assert!(e.contains("a rename is persona"), "{e}");
}

// ---------------------------------------------------------------- activation installs new units

#[test_id(tx0ef8p)]
#[test]
fn config_for_a_tree_has_its_delta_applied_and_a_key_without_an_entry_stays_absent() {
    let w = World::with_git(delta_git(DELTA_BOTH));
    let spec = w.cfg.toml_spec().unwrap();
    file(
        Path::new(&spec),
        "[spira]\nid_prefix = \"sp\"\nold_key = 1\n",
    );
    let tree = w.cfg.releases.join("head-tree");
    file(
        &tree.join(config_delta::DELTA_PATH),
        "[spira]\nnew_key = 7\n",
    );
    let (dir, staged) = config_delta::staged_for_tree(&spec, &tree)
        .unwrap()
        .expect("the tree has a delta");
    let text = fs::read_to_string(&staged).unwrap();
    assert!(
        text.contains("new_key = 7") && !text.contains("other_key"),
        "{text}"
    );
    let _ = fs::remove_dir_all(dir);
    let bare = w.cfg.releases.join("bare-tree");
    fs::create_dir_all(&bare).unwrap();
    assert!(
        config_delta::staged_for_tree(&spec, &bare)
            .unwrap()
            .is_none(),
        "no delta, nothing staged"
    );
}

#[test_id(t5kf912)]
#[test]
fn a_key_a_tree_adds_reaches_a_config_that_lacks_it_only_through_its_delta() {
    let w = World::with_git(delta_git(""));
    let spec = w.cfg.toml_spec().unwrap();
    let releases = w.cfg.releases.display().to_string();
    let base = format!("[spira]\nid_prefix = \"sp\"\nreleases = \"{releases}\"\n");
    file(Path::new(&spec), &base);
    let tree = w.cfg.releases.join("head-tree");
    file(
        &tree.join("spira/conf.d/SPIRA_NEW_PING_URL"),
        "TYPE=string\nDOC=a key with no default\nDEFAULT<<'SPIRA_CONF_DEFAULT_EOF'\n    # NO DEFAULT.\nSPIRA_CONF_DEFAULT_EOF\n",
    );
    fs::create_dir_all(tree.join("spira/conf.toml.d")).unwrap();
    let registry = spira_config::registry::Registry::from_dirs(&tree.join("spira")).unwrap();
    // The head's own registry, as the head's release resolves: this binary's does not know the key.
    let refusals = |spec: &str| {
        let text = fs::read_to_string(spec).unwrap();
        let (doc, _) = spira_config::validate_with(&text, &registry).unwrap();
        spira_config::resolve::undeclared_refusals(&doc, &registry.keys).unwrap()
    };
    let entry = tree.join("spira/config-delta.d/a.toml");
    file(&entry, "[spira]\nnew_ping_url = \"\"\n");
    let (dir, staged) = config_delta::staged_for_tree(&spec, &tree)
        .unwrap()
        .expect("the tree has a delta");
    let left = refusals(&staged);
    let _ = fs::remove_dir_all(dir);
    assert!(left.is_empty(), "{left:?}");

    fs::remove_file(&entry).unwrap();
    let staged = config_delta::staged_for_tree(&spec, &tree).unwrap();
    let left = refusals(staged.as_ref().map_or(&spec, |(_, s)| s));
    if let Some((dir, _)) = staged {
        let _ = fs::remove_dir_all(dir);
    }
    assert!(
        left.iter()
            .any(|l| l.contains("SPIRA_NEW_PING_URL is not declared")),
        "{left:?}"
    );
}

#[test_id(tfxagql)]
#[test]
fn a_key_the_delta_removes_still_resolves_under_the_registry_that_requires_it() {
    let w = World::with_git(delta_git(""));
    let spec = w.cfg.toml_spec().unwrap();
    file(
        Path::new(&spec),
        "[spira]\nid_prefix = \"sp\"\nunit_test_slow_secs = 9\n",
    );
    let tree = w.cfg.releases.join("head-tree");
    file(
        &tree.join(config_delta::DELTA_PATH),
        "removed = [\"spira.unit_test_slow_secs\"]\n",
    );
    let (dir, staged) = config_delta::staged_for_tree(&spec, &tree)
        .unwrap()
        .expect("the tree has a delta");
    let text = fs::read_to_string(&staged).unwrap();
    let predecessor = tree_declaring(&w.cfg.releases.join("old"), &["SPIRA_UNIT_TEST_SLOW_SECS"]);
    fs::create_dir_all(predecessor.join("spira/conf.toml.d")).unwrap();
    let reg = spira_config::registry::Registry::from_dirs(&predecessor.join("spira")).unwrap();
    let (doc, _) = spira_config::validate_with(&text, &reg).unwrap();
    assert!(
        doc.spira.unwrap().0.contains_key("unit_test_slow_secs"),
        "the predecessor's registry requires it, so the resolver must still see it: {text}"
    );
    let _ = fs::remove_dir_all(dir);
}

#[test_id(t8pzamw)]
#[test]
fn activation_holds_a_retired_key_the_release_being_replaced_still_declares() {
    let w = World::with_git(delta_git(""));
    file(
        Path::new(&w.cfg.toml_spec().unwrap()),
        "[spira]\nid_prefix = \"sp\"\nround_vm_disk_need_gib = 0\n",
    );
    let rel = w.cfg.releases.join("new");
    fs::create_dir_all(rel.join("bin")).unwrap();
    testkit::write_exe(rel.join("bin/spira-config"), "#!/bin/sh\nexit 0\n");
    tree_declaring(&rel, &["SPIRA_OTHER_SECS"]);
    let old = tree_declaring(
        &w.cfg.releases.join("old"),
        &["SPIRA_ROUND_VM_DISK_NEED_GIB"],
    );
    std::os::unix::fs::symlink(&old, w.cfg.releases.join("current")).unwrap();
    let state = w.cfg.state_dir().unwrap();
    fs::create_dir_all(&state).unwrap();
    config_delta::save_retired(&state, &["spira.round_vm_disk_need_gib".to_string()]).unwrap();
    let txn = config_delta::prepare(&w.cfg, &rel, &config_delta::Delta::default(), true).unwrap();
    let scratch = w.cfg.releases.join("scratch");
    fs::create_dir_all(&scratch).unwrap();
    let staged = fs::read_to_string(txn.stage(&scratch).unwrap()).unwrap();
    assert!(
        staged.contains("round_vm_disk_need_gib = 0"),
        "the replaced release's registry still requires it: {staged}"
    );
    assert_eq!(
        txn.deferred,
        vec!["spira.round_vm_disk_need_gib".to_string()],
        "held for the activation after this one"
    );

    fs::remove_file(w.cfg.releases.join("current")).unwrap();
    let old = tree_declaring(&w.cfg.releases.join("old2"), &["SPIRA_OTHER_SECS"]);
    std::os::unix::fs::symlink(&old, w.cfg.releases.join("current")).unwrap();
    let txn = config_delta::prepare(&w.cfg, &rel, &config_delta::Delta::default(), true).unwrap();
    let staged = fs::read_to_string(txn.stage(&scratch).unwrap()).unwrap();
    assert!(
        !staged.contains("round_vm_disk_need_gib"),
        "control: a registry that no longer declares it lets the retired key go: {staged}"
    );
    assert!(txn.deferred.is_empty());
}

#[test_id(tkwmzx5)]
#[test]
fn a_box_holding_the_reviewer_persona_keeps_it_through_the_retiring_activation_and_loses_it_at_the_next(
) {
    let w = World::with_git(delta_git(""));
    let spec = w.cfg.toml_spec().unwrap();
    file(
        Path::new(&spec),
        "[spira]\nid_prefix = \"sp\"\n[persona.reviewer]\nmodel = \"claude-opus-5-5\"\n[persona.steward]\nmodel = \"claude-opus-5-5\"\n",
    );
    let root = spira_config::resolve::checkout_root_for_process().unwrap();
    let text = spira_config::delta::delta_text(&root.join("spira"))
        .unwrap()
        .unwrap();
    let shipped = config_delta::Delta::parse(&text).unwrap();
    let state = w.cfg.state_dir().unwrap();
    fs::create_dir_all(&state).unwrap();
    let live = || {
        fs::read_to_string(&spec)
            .unwrap()
            .parse::<toml::Table>()
            .unwrap()
    };
    let activate = |rel: &Path, delta: &config_delta::Delta| {
        let txn = config_delta::prepare(&w.cfg, rel, delta, true).unwrap();
        txn.apply_pre().unwrap();
        config_delta::save_retired(&state, &txn.deferred).unwrap();
        txn.apply_post().unwrap();
        txn
    };
    fs::create_dir_all(&w.cfg.releases).unwrap();
    let switch = |to: &Path| {
        let _ = fs::remove_file(w.cfg.releases.join("current"));
        std::os::unix::fs::symlink(to, w.cfg.releases.join("current")).unwrap();
    };
    let previous = tree_declaring(&w.cfg.releases.join("previous"), &[]);
    switch(&previous);

    let release = |name: &str| {
        let rel = tree_declaring(&w.cfg.releases.join(name), &[]);
        fs::create_dir_all(rel.join("bin")).unwrap();
        testkit::write_exe(rel.join("bin/spira-config"), "#!/bin/sh\nexit 0\n");
        rel
    };
    let first = release("first");
    let txn = activate(&first, &shipped);
    assert!(
        live()["persona"]
            .as_table()
            .unwrap()
            .contains_key("reviewer"),
        "the previous release's gate still reads it: {:?}",
        live()
    );
    assert!(
        txn.deferred.contains(&"persona.reviewer".to_string()),
        "{:?}",
        txn.deferred
    );

    switch(&first);
    let second = release("second");
    activate(&second, &config_delta::Delta::default());
    let after = live();
    let personas = after["persona"].as_table().unwrap();
    assert!(!personas.contains_key("reviewer"), "{after:?}");
    assert_eq!(
        personas["steward"]["model"].as_str(),
        Some("claude-opus-5-5")
    );
}

#[test_id(t9wvj3w)]
#[test]
fn activation_keeps_a_retired_key_the_release_being_activated_declares_again() {
    let w = World::with_git(delta_git(""));
    file(
        Path::new(&w.cfg.toml_spec().unwrap()),
        "[spira]\nid_prefix = \"sp\"\nround_vm_disk_need_gib = 7\n",
    );
    let rel = w.cfg.releases.join("new");
    fs::create_dir_all(rel.join("bin")).unwrap();
    testkit::write_exe(rel.join("bin/spira-config"), "#!/bin/sh\nexit 0\n");
    let state = w.cfg.state_dir().unwrap();
    fs::create_dir_all(&state).unwrap();
    let scratch = w.cfg.releases.join("scratch");
    fs::create_dir_all(&scratch).unwrap();
    let retire = || {
        config_delta::save_retired(&state, &["spira.round_vm_disk_need_gib".to_string()]).unwrap()
    };
    let activate = |delta: &config_delta::Delta| {
        retire();
        let txn = config_delta::prepare(&w.cfg, &rel, delta, true).unwrap();
        let staged = fs::read_to_string(txn.stage(&scratch).unwrap()).unwrap();
        (staged, txn)
    };
    for old_declares in [false, true] {
        let _ = fs::remove_file(w.cfg.releases.join("current"));
        let old = tree_declaring(
            &w.cfg.releases.join(format!("old-{old_declares}")),
            if old_declares {
                &["SPIRA_ROUND_VM_DISK_NEED_GIB"]
            } else {
                &["SPIRA_OTHER_SECS"]
            },
        );
        std::os::unix::fs::symlink(&old, w.cfg.releases.join("current")).unwrap();

        let declares = config_delta::Delta::parse("[spira]\nround_vm_disk_need_gib = 0\n").unwrap();
        let (staged, txn) = activate(&declares);
        assert!(
            staged.contains("round_vm_disk_need_gib = 7"),
            "the delta declares it again: {staged}"
        );
        assert!(
            txn.deferred.is_empty() && txn.undo.is_empty(),
            "{:?} {:?}",
            txn.deferred,
            txn.undo
        );
    }

    tree_declaring(&rel, &["SPIRA_ROUND_VM_DISK_NEED_GIB"]);
    fs::remove_file(w.cfg.releases.join("current")).unwrap();
    std::os::unix::fs::symlink(
        w.cfg.releases.join("old-false"),
        w.cfg.releases.join("current"),
    )
    .unwrap();
    let (staged, txn) = activate(&config_delta::Delta::default());
    assert!(
        staged.contains("round_vm_disk_need_gib = 7"),
        "the new release's registry declares it again: {staged}"
    );
    assert!(txn.deferred.is_empty(), "{:?}", txn.deferred);
}

#[test_id(tn52767)]
#[test]
fn a_release_whose_fragment_revives_a_removed_key_declares_it_added() {
    let d = testkit::TempDir::new("release-delta-revive");
    file(
        &d.path().join(config_delta::DELTA_PATH),
        "removed = [\"spira.k\"]\n",
    );
    file(
        &d.path().join("spira/config-delta.d/sp-a.toml"),
        "[spira]\nk = \"v\"\n",
    );
    let delta = config_delta::load(d.path()).unwrap().unwrap();
    assert_eq!(
        delta.added.get("spira.k").and_then(|v| v.as_str()),
        Some("v"),
        "{delta:?}"
    );
    assert!(delta.removed.is_empty(), "{delta:?}");
}

#[test_id(tn5ziug)]
#[test]
fn systemd_timespans_parse_into_a_start_budget() {
    use crate::systemctl::parse_timespan;
    assert_eq!(parse_timespan("5s"), Some(Duration::from_secs(5)));
    assert_eq!(parse_timespan("15min"), Some(Duration::from_secs(900)));
    assert_eq!(parse_timespan("1min 30s"), Some(Duration::from_secs(90)));
    assert_eq!(parse_timespan("100ms"), Some(Duration::from_millis(100)));
    assert_eq!(parse_timespan("infinity"), None);
    assert_eq!(
        crate::systemctl::budget_from_show("RestartUSec=5s\nTimeoutStartUSec=15min\n"),
        Some(Duration::from_secs(905))
    );
}

#[test_id(tme1593)]
#[test]
fn a_documentation_line_names_current_so_two_releases_render_one_unit() {
    let text = "[Unit]\nDocumentation=file://@SPIRA_HOME@/README.md\n[Service]\nExecStart=@SPIRA_RELEASE@/bin/x\n";
    let host = BTreeMap::new();
    let a = units::render(
        "x.service",
        text,
        Path::new("r/spira-releases/aaa"),
        &host,
        None,
        "prod",
    )
    .unwrap();
    let b = units::render(
        "x.service",
        text,
        Path::new("r/spira-releases/bbb"),
        &host,
        None,
        "prod",
    )
    .unwrap();
    assert!(
        a.contains("Documentation=file://r/spira-releases/current/spira/README.md\n"),
        "{a}"
    );
    assert!(
        a.contains("ExecStart=r/spira-releases/aaa/bin/x"),
        "Exec lines still name the sha: {a}"
    );
    assert_eq!(
        units::without_documentation(&a).replace("aaa", "R"),
        units::without_documentation(&b).replace("bbb", "R")
    );
    let stale = a.replace("current", "0ldsha");
    assert_eq!(
        units::without_documentation(&stale),
        units::without_documentation(&a),
        "a Documentation-only difference is not a change"
    );
}

// ---------------------------------------------------------------- restart budget

#[test_id(them4wr)]
#[test]
fn a_delta_naming_a_placeholder_path_is_refused_and_the_shipped_one_is_clean() {
    let bad = "[spira]\nbatch_ledger = \"/placeholder/run/batch-timing.tsv\"\n";
    let err = config_delta::Delta::parse(bad).unwrap_err();
    assert!(err.contains("placeholder path"), "{err}");
    let ok = config_delta::Delta::parse("[spira]\nbatch_ledger = \"/srv/run/batch-timing.tsv\"\ngroom_gate_label = \"placeholder-gate\"\n");
    assert!(ok.is_ok(), "{ok:?}");
    let shipped = std::fs::read_to_string(
        spira_config::resolve::locate_home_for_process()
            .unwrap()
            .join("config-delta.toml"),
    )
    .unwrap();
    let d = config_delta::Delta::parse(&shipped).unwrap();
    assert!(
        !d.added.contains_key("spira.batch_ledger"),
        "the ledger path derives from the install's run dir"
    );
}
#[test_id(tv75ar0)]
#[test]
fn a_release_whose_two_changes_each_retire_a_key_in_their_own_fragment_loads_both() {
    let tmp = TempDir::new("delta-fragments");
    let tree = tmp.path().to_path_buf();
    file(&tree.join(config_delta::DELTA_PATH), "[spira]\nk = 1\n");
    file(
        &tree.join("spira/config-delta.d/sp-a.toml"),
        "removed = [\"spira.x\"]\n",
    );
    file(
        &tree.join("spira/config-delta.d/sp-b.toml"),
        "removed = [\"spira.y\"]\n",
    );
    let d = config_delta::load(&tree)
        .unwrap()
        .expect("the tree ships a delta");
    assert_eq!(d.removed, ["spira.x", "spira.y"]);
    file(
        &tree.join("spira/config-delta.d/sp-c.toml"),
        "[spira]\nk = 2\n",
    );
    let d = config_delta::load(&tree)
        .unwrap()
        .expect("the tree ships a delta");
    assert_eq!(
        d.added["spira.k"].as_integer(),
        Some(2),
        "a fragment's value replaces the base's"
    );
    file(
        &tree.join("spira/config-delta.d/sp-d.toml"),
        "[spira]\nk = 3\n",
    );
    let e = config_delta::load(&tree).unwrap_err();
    assert!(e.contains("sp-c.toml") && e.contains("sp-d.toml"), "{e}");
}

#[test_id(talreuc)]
#[test]
fn a_delta_value_of_the_wrong_type_is_refused_at_load_naming_the_key_and_file() {
    let shipped = spira_config::resolve::locate_home_for_process().unwrap();
    let tmp = TempDir::new("delta-type");
    let rel = tmp.path().to_path_buf();
    let spira = rel.join("spira");
    fs::create_dir_all(&spira).unwrap();
    for d in ["conf.d", "conf.toml.d", "testlib"] {
        let _ = std::os::unix::fs::symlink(shipped.join(d), spira.join(d));
    }
    fs::write(
        spira.join("config-delta.toml"),
        "[spira]\nbatch_maxpar = 3600\n",
    )
    .unwrap();
    assert!(
        config_delta::load(&rel).unwrap().is_some(),
        "control: the integer form loads"
    );
    fs::write(
        spira.join("config-delta.toml"),
        "[spira]\nbatch_maxpar = \"3600\"\n",
    )
    .unwrap();
    let e = config_delta::load(&rel).unwrap_err();
    assert!(
        e.contains("config-delta.toml") && e.contains("spira.batch_maxpar") && e.contains("u32"),
        "{e}"
    );
}

/// The scheduler consolidation's production delta: activation carries every key a task pins.
/// A box whose config and running release know none of this tree's keys still converges, so
/// every REQUIRED key is declared (`complete` refuses one that is not), the values pass the
/// release's own validation, no task is overridden and the units run on systemd.
#[test_id(t2nx2di)]
#[test]
fn the_shipped_delta_carries_every_required_key_on_systemd_with_no_task_overridden() {
    let tree = spira_config::resolve::checkout_root_for_process().unwrap();
    let d = config_delta::load(&tree)
        .unwrap()
        .expect("the tree ships a delta");
    let nothing_known = TempDir::new("no-active-release");
    let done = config_delta::complete(
        &[toml::map::Map::new()],
        &tree,
        Some(nothing_known.path()),
        Some(d.clone()),
    );
    let done = done
        .unwrap_or_else(|e| panic!("{e}"))
        .expect("a completed delta");
    assert_eq!(
        d.added.get("spira.units"),
        Some(&toml::Value::String("systemd".into()))
    );
    assert_eq!(
        done.added.get("spira.task_mode_overrides"),
        Some(&toml::Value::String(String::new())),
        "no task is overridden unless the operator says so"
    );
}

#[test_id(txbvjzk)]
#[test]
fn an_undo_record_in_the_old_added_shape_still_loads_for_a_rollback() {
    let tmp = TempDir::new("legacy-undo");
    let p = config_delta::undo_path(tmp.path(), "abc");
    fs::create_dir_all(p.parent().unwrap()).unwrap();
    fs::write(&p, "removed = [\"spira.k\"]\n[added]\n\"spira.old\" = 5\n").unwrap();
    let d = config_delta::load_undo(tmp.path(), "abc").unwrap().unwrap();
    assert_eq!(d.removed, vec!["spira.k".to_string()]);
    assert_eq!(d.added.get("spira.old"), Some(&toml::Value::Integer(5)));
}

#[test_id(tvbn4yk)]
#[test]
fn an_activation_that_adds_and_drops_one_key_writes_an_undo_a_rollback_reads() {
    let tmp = TempDir::new("both-ways-undo");
    let layers =
        vec![
            toml::from_str::<toml::map::Map<String, toml::Value>>("[spira]\nother = 1\n").unwrap(),
        ];
    let delta = config_delta::Delta::parse("[spira]\nk = 7\n").unwrap();
    let (_, post, undo) =
        config_delta::apply(&layers, &delta, &["spira.k".to_string()], true).unwrap();
    assert!(
        post[0]["spira"].get("k").is_none(),
        "the retired key is dropped"
    );
    config_delta::save_undo(tmp.path(), "abc", &undo, &Default::default()).unwrap();
    let loaded = config_delta::load_undo(tmp.path(), "abc").unwrap().unwrap();
    let (_, back, _) = config_delta::apply(&post, &loaded, &[], false).unwrap();
    assert_eq!(
        back, layers,
        "the key is absent again, as before the activation"
    );
}

#[test_id(t464bf9)]
#[test]
fn an_undo_record_naming_a_key_both_ways_restores_the_dropped_value() {
    let tmp = TempDir::new("both-ways-record");
    let p = config_delta::undo_path(tmp.path(), "abc");
    fs::create_dir_all(p.parent().unwrap()).unwrap();
    fs::write(&p, "removed = [\"spira.k\"]\n[spira]\nk = 5\n").unwrap();
    let d = config_delta::load_undo(tmp.path(), "abc").unwrap().unwrap();
    let layers = vec![toml::map::Map::new()];
    let (_, back, _) = config_delta::apply(&layers, &d, &[], false).unwrap();
    assert_eq!(back[0]["spira"]["k"], toml::Value::Integer(5));
}

#[test_id(t11wawa)]
#[test]
fn a_delta_with_a_nested_table_round_trips_through_render() {
    let d = config_delta::Delta::parse("[persona.x]\nmodel = \"m\"\n[spira]\nk = 1\n").unwrap();
    assert!(d.added.contains_key("persona.x.model") && d.added.contains_key("spira.k"));
    assert_eq!(config_delta::Delta::parse(&d.render()).unwrap(), d);
}

fn tree_declaring(root: &Path, names: &[&str]) -> PathBuf {
    let dir = root.join("spira/conf.d");
    for n in names {
        file(&dir.join(n), &format!("TYPE=u32\nDOC={n}\nDEFAULT<<'SPIRA_CONF_DEFAULT_EOF'\n    : \"${{{n}:=600}}\"\nSPIRA_CONF_DEFAULT_EOF\n"));
    }
    root.to_path_buf()
}

#[test_id(t6lgheb)]
#[test]
fn completion_adds_a_key_the_active_registry_declares_and_the_config_lacks_at_its_default() {
    let tmp = TempDir::new("complete");
    let new = tree_declaring(&tmp.path().join("new"), &["SPIRA_ORPHAN_SECS"]);
    let active = tree_declaring(&tmp.path().join("old"), &["SPIRA_ORPHAN_SECS"]);
    let cfg: toml::Table = "[spira]\nid_prefix = \"sp\"\n".parse().unwrap();
    let d = config_delta::complete(&[cfg], &new, Some(&active), None)
        .unwrap()
        .expect("a delta");
    assert_eq!(
        d.added.get("spira.orphan_secs"),
        Some(&toml::Value::Integer(600))
    );
}

#[test_id(tqud8lr)]
#[test]
fn completion_adds_a_newly_shipped_persona_to_an_explicit_roster_and_no_other() {
    let tmp = TempDir::new("complete-roster");
    let tree = |name: &str, runes: &[(&str, &str)]| {
        let root = tree_declaring(&tmp.path().join(name), &[]);
        std::fs::create_dir_all(root.join("spira/runes")).unwrap();
        for (rune, text) in runes {
            std::fs::write(root.join(format!("spira/runes/{rune}.rune")), text).unwrap();
        }
        root
    };
    let active = tree("old", &[("builder", ""), ("spike", "")]);
    let new = tree(
        "new",
        &[
            ("builder", ""),
            ("spike", ""),
            ("steward", ""),
            ("chat", "RUNE_CALL=operator\n"),
        ],
    );
    let roster = |cfg: &str| {
        let cfg: toml::Table = cfg.parse().unwrap();
        config_delta::complete(&[cfg], &new, Some(&active), None)
            .unwrap()
            .and_then(|d| d.replaced.get("spira.runes").cloned())
    };
    assert_eq!(
        roster("[spira]\nrunes = [\"builder\"]\n"),
        Some(toml::Value::Array(vec!["builder".into(), "steward".into()])),
        "spike was already shipped and the operator left it out"
    );
    assert_eq!(
        roster("[spira]\nrunes = [\"builder\", \"steward\"]\n"),
        None
    );
    assert_eq!(roster("[spira]\nid_prefix = \"sp\"\n"), None);
}

#[test_id(tsblfcw)]
#[test]
fn completion_takes_a_retired_persona_off_an_explicit_roster() {
    let tmp = TempDir::new("complete-unroster");
    let new = tree_declaring(&tmp.path().join("new"), &[]);
    std::fs::create_dir_all(new.join("spira/runes")).unwrap();
    file(&new.join("spira/runes/builder.rune"), "");
    let roster = |cfg: &str| {
        let cfg: toml::Table = cfg.parse().unwrap();
        config_delta::complete(&[cfg], &new, None, None)
            .unwrap()
            .and_then(|d| d.replaced.get("spira.runes").cloned())
    };
    assert_eq!(
        roster("[spira]\nrunes = [\"builder\", \"ops\"]\n"),
        Some(toml::Value::Array(vec!["builder".into()]))
    );
    assert_eq!(
        roster("[spira]\nrunes = \"ops builder\"\n"),
        Some(toml::Value::String("builder".into()))
    );
    assert_eq!(roster("[spira]\nrunes = [\"builder\"]\n"), None);
}

#[test_id(tcbo04k)]
#[test]
fn a_release_shipping_source_check_over_one_that_does_not_rosters_it_and_gives_it_a_model() {
    let root = spira_config::resolve::checkout_root_for_process().unwrap();
    let tmp = TempDir::new("complete-source-check");
    let active = tree_declaring(&tmp.path().join("old"), &[]);
    fs::create_dir_all(active.join("spira/runes")).unwrap();
    file(&active.join("spira/runes/builder.rune"), "");
    let shipped = config_delta::load(&root).unwrap();
    let cfg: toml::Table = "[spira]\nrunes = [\"builder\"]\n".parse().unwrap();
    let d = config_delta::complete(&[cfg], &root, Some(&active), shipped)
        .unwrap()
        .expect("a delta");
    let roster = d.replaced.get("spira.runes").expect("a roster").to_string();
    assert!(
        roster.contains("source-check") && roster.contains("builder"),
        "{roster}"
    );
    assert!(
        d.added.contains_key("persona.source-check.model")
            || d.replaced.contains_key("persona.source-check.model"),
        "{d:?}"
    );
    let text = fs::read_to_string(root.join("spira/testlib/complete.toml")).unwrap();
    let mut doc: toml::Table = text.parse().unwrap();
    doc["persona"]
        .as_table_mut()
        .unwrap()
        .remove("source-check");
    for (key, value) in d.added.iter().chain(d.replaced.iter()) {
        let mut at = &mut doc;
        let parts: Vec<&str> = key.split('.').collect();
        for part in &parts[..parts.len() - 1] {
            at = at
                .entry(part.to_string())
                .or_insert_with(|| toml::Value::Table(Default::default()))
                .as_table_mut()
                .unwrap();
        }
        at.insert(parts[parts.len() - 1].to_string(), value.clone());
    }
    let out = tmp.path().join("activated.toml");
    fs::write(&out, doc.to_string()).unwrap();
    spira_config::load(&out).expect("the strict load of the activated config passes");
}

#[test_id(t3g74g0)]
#[test]
fn a_release_shipping_root_cause_over_one_that_does_not_rosters_it_and_gives_it_a_model() {
    let root = spira_config::resolve::checkout_root_for_process().unwrap();
    let tmp = TempDir::new("complete-root-cause");
    let active = tree_declaring(&tmp.path().join("old"), &[]);
    fs::create_dir_all(active.join("spira/runes")).unwrap();
    file(&active.join("spira/runes/builder.rune"), "");
    let shipped = config_delta::load(&root).unwrap();
    let cfg: toml::Table = "[spira]\nrunes = [\"builder\"]\n".parse().unwrap();
    let d = config_delta::complete(&[cfg], &root, Some(&active), shipped)
        .unwrap()
        .expect("a delta");
    let roster = d.replaced.get("spira.runes").expect("a roster").to_string();
    assert!(
        roster.contains("root-cause") && roster.contains("builder"),
        "{roster}"
    );
    assert!(
        d.added.contains_key("persona.root-cause.model")
            || d.replaced.contains_key("persona.root-cause.model"),
        "{d:?}"
    );
    let text = fs::read_to_string(root.join("spira/testlib/complete.toml")).unwrap();
    let mut doc: toml::Table = text.parse().unwrap();
    doc["persona"].as_table_mut().unwrap().remove("root-cause");
    for (key, value) in d.added.iter().chain(d.replaced.iter()) {
        let mut at = &mut doc;
        let parts: Vec<&str> = key.split('.').collect();
        for part in &parts[..parts.len() - 1] {
            at = at
                .entry(part.to_string())
                .or_insert_with(|| toml::Value::Table(Default::default()))
                .as_table_mut()
                .unwrap();
        }
        at.insert(parts[parts.len() - 1].to_string(), value.clone());
    }
    let out = tmp.path().join("activated.toml");
    fs::write(&out, doc.to_string()).unwrap();
    spira_config::load(&out).expect("the strict load of the activated config passes");
}

#[test_id(t9tj0m4)]
#[test]
fn activation_with_an_explicit_roster_that_lacks_source_check_says_so_in_one_line_and_still_succeeds(
) {
    let w = world_with_a_broker_on_a("sock/b.sock");
    let sc = broker_running(&w);
    let spec = w.cfg.toml_spec().unwrap();
    file(
        Path::new(&spec),
        "[spira]\nid_prefix = \"sp\"\nrunes = [\"builder\", \"skuld\"]\n",
    );
    let rel = w.cfg.releases.join(B);
    file(
        &rel.join("spira/runes/source-check.rune"),
        "RUNE_NAME=source-check\n",
    );
    let m = Manifest {
        commit: B.into(),
        built: None,
        repo: None,
        entries: Manifest::scan(&rel).unwrap(),
    };
    fs::write(rel.join("MANIFEST"), m.render()).unwrap();

    let out = activate_sha(&w, &sc, B).unwrap();
    assert_eq!(out.notices.len(), 1, "{:?}", out.notices);
    let line = &out.notices[0];
    assert!(
        line.contains(&format!(
            "spira-config set spira.runes '[\"builder\",\"skuld\",\"source-check\"]' {spec}"
        )),
        "{line}"
    );
    file(
        Path::new(&spec),
        "[spira]\nid_prefix = \"sp\"\nrunes = [\"builder\", \"source-check\"]\n",
    );
    let on = config_delta::source_check_notice(&w.cfg, &rel, None);
    assert_eq!(on, None, "a roster that holds it is told nothing");
    file(Path::new(&spec), "[spira]\nid_prefix = \"sp\"\n");
    assert_eq!(
        config_delta::source_check_notice(&w.cfg, &rel, None),
        None,
        "an empty roster holds every rune the release ships"
    );
}

#[test_id(tuijdjm)]
#[test]
fn completion_leaves_a_key_the_config_already_sets() {
    let w = World::with_git(FakeGit::default());
    let new = tree_declaring(
        &w.cfg.releases.join("new"),
        &["SPIRA_ORPHAN_SECS", "SPIRA_OTHER_SECS"],
    );
    std::os::unix::fs::symlink("new", w.cfg.releases.join("current")).unwrap();
    file(
        Path::new(&w.cfg.toml_spec().unwrap()),
        "[spira]\norphan_secs = 5\n",
    );
    let (d, kept) = config_delta::complete_for(&w.cfg, &new, None).unwrap();
    let d = d.expect("a delta");
    assert!(!d.added.contains_key("spira.orphan_secs"));
    assert!(d.converged.is_empty(), "{:?}", d.converged);
    assert!(kept.is_empty(), "{kept:?}");
    assert_eq!(
        d.added.get("spira.other_secs"),
        Some(&toml::Value::Integer(600))
    );
}

/// What verify hands pre-activate is what activation would write: a live override naming a task
/// the release does not declare is gone from the staged config, and one naming a declared task stays.
#[test_id(t1lzjx5)]
#[test]
fn verify_stages_the_task_mode_overrides_activation_would_write() {
    let w = World::with_git(FakeGit::default());
    let rel = w.cfg.releases.join("new");
    declare_overrides_key(&rel);
    declare_task(&rel, "heartbeat");
    exe(&rel.join("bin/spira-config"), "#!/bin/sh\nexit 0\n");
    let toml = Path::new(&w.cfg.toml_spec().unwrap()).to_path_buf();
    file(
        &toml,
        "[spira]\nid_prefix = \"sp\"\ntask_mode_overrides = \"heartbeat=observe gone.task=act\"\n",
    );
    let (dir, spec) = verify::staged_config(&w.cfg, &rel)
        .unwrap()
        .expect("a staged config");
    let staged: Vec<String> = spec
        .split(':')
        .map(|p| fs::read_to_string(p).unwrap())
        .collect();
    let _ = fs::remove_dir_all(dir);
    let staged: toml::Table = staged
        .iter()
        .map(|t| t.parse::<toml::Table>().unwrap())
        .find(|t| t.get("spira").is_some())
        .unwrap();
    assert_eq!(
        staged["spira"]["task_mode_overrides"].as_str(),
        Some("heartbeat=observe")
    );
}

#[test_id(tcn3xvl)]
#[test]
fn a_live_override_in_a_tree_that_declares_no_task_refuses_the_stage() {
    let w = World::with_git(FakeGit::default());
    let rel = w.cfg.releases.join("no-tasks");
    declare_overrides_key(&rel);
    exe(&rel.join("bin/spira-config"), "#!/bin/sh\nexit 0\n");
    let toml = Path::new(&w.cfg.toml_spec().unwrap()).to_path_buf();
    file(
        &toml,
        "[spira]\nid_prefix = \"sp\"\ntask_mode_overrides = \"heartbeat=observe\"\n",
    );
    let e = verify::staged_config(&w.cfg, &rel).unwrap_err();
    assert!(e.contains("declares no task"), "{e}");
}

#[test_id(t1pvvdo)]
#[test]
fn a_blank_override_stages_without_reading_the_tree_for_tasks() {
    use std::os::unix::fs::PermissionsExt;
    let w = World::with_git(FakeGit::default());
    let rel = w.cfg.releases.join("sealed");
    declare_overrides_key(&rel);
    exe(&rel.join("bin/spira-config"), "#!/bin/sh\nexit 0\n");
    let toml = Path::new(&w.cfg.toml_spec().unwrap()).to_path_buf();
    file(
        &toml,
        "[spira]\nid_prefix = \"sp\"\ntask_mode_overrides = \"\"\n",
    );
    let sealed = rel.join("sealed");
    fs::create_dir_all(&sealed).unwrap();
    let open = fs::metadata(&sealed).unwrap().permissions();
    fs::set_permissions(&sealed, fs::Permissions::from_mode(0o000)).unwrap();
    let readable = fs::read_dir(&sealed).is_ok();
    let staged = verify::staged_config(&w.cfg, &rel);
    fs::set_permissions(&sealed, open).unwrap();
    assert!(
        !readable,
        "the directory must be unreadable for this test to mean anything"
    );
    if let Some((dir, _)) = staged.unwrap_or_else(|e| panic!("{e}")) {
        let _ = fs::remove_dir_all(dir);
    }
}

#[test_id(tr1okwi)]
#[test]
fn a_tree_whose_tasks_still_name_a_group_or_lie_outside_deciders_is_read_by_name_and_keeps_its_overrides(
) {
    let w = World::with_git(FakeGit::default());
    let rel = w.cfg.releases.join("old-shape");
    declare_overrides_key(&rel);
    file(
        &rel.join("tasks/held/task.toml"),
        "name = \"held\"\nmode = \"act\"\ngroup = \"c::G\"\n",
    );
    file(
        &rel.join("deciders/own/task.toml"),
        "name = \"own\"\nmode = \"act\"\n",
    );
    exe(&rel.join("bin/spira-config"), "#!/bin/sh\nexit 0\n");
    let toml = Path::new(&w.cfg.toml_spec().unwrap()).to_path_buf();
    file(
        &toml,
        "[spira]\nid_prefix = \"sp\"\ntask_mode_overrides = \"held=observe own=observe gone.task=act\"\n",
    );
    let (dir, spec) = verify::staged_config(&w.cfg, &rel)
        .unwrap()
        .expect("a staged config");
    let staged: toml::Table = spec
        .split(':')
        .map(|p| {
            fs::read_to_string(p)
                .unwrap()
                .parse::<toml::Table>()
                .unwrap()
        })
        .find(|t| t.get("spira").is_some())
        .unwrap();
    let _ = fs::remove_dir_all(dir);
    assert_eq!(
        staged["spira"]["task_mode_overrides"].as_str(),
        Some("held=observe own=observe")
    );
}

#[test_id(tzq2m5a)]
#[test]
fn differing_removed_tasks_lists_in_a_tree_do_not_stop_staging_and_the_overrides_follow_its_tasks()
{
    let w = World::with_git(FakeGit::default());
    let spec = w.cfg.toml_spec().unwrap();
    file(
        Path::new(&spec),
        "[spira]\nid_prefix = \"sp\"\ntask_mode_overrides = \"heartbeat=observe t.one=act t.two=act t.three=act\"\n",
    );
    let tree = w.cfg.releases.join("head-tree");
    declare_overrides_key(&tree);
    declare_task(&tree, "heartbeat");
    file(
        &tree.join("spira/config-delta.toml"),
        "removed_tasks = [\"t.one\"]\n",
    );
    file(
        &tree.join("spira/config-delta.d/a.toml"),
        "removed_tasks = [\"t.one\", \"t.two\"]\n",
    );
    file(
        &tree.join("spira/config-delta.d/b.toml"),
        "removed_tasks = [\"t.one\", \"t.three\"]\n",
    );
    let (dir, staged) = config_delta::staged_for_tree(&spec, &tree)
        .unwrap()
        .expect("the tree has a delta");
    let layers: Vec<toml::Table> = staged
        .split(':')
        .map(|p| fs::read_to_string(p).unwrap().parse().unwrap())
        .collect();
    let _ = fs::remove_dir_all(dir);
    let layer = layers.iter().find(|t| t.get("spira").is_some()).unwrap();
    assert_eq!(
        layer["spira"]["task_mode_overrides"].as_str(),
        Some("heartbeat=observe")
    );
}

#[test_id(t3al6og)]
#[test]
fn a_release_declaring_no_task_refuses_a_live_override_by_name_and_changes_nothing() {
    let w = world_dropping_a_task();
    let rel = w.cfg.releases.join(A);
    fs::remove_dir_all(rel.join("tasks")).unwrap();
    let sc = FakeSystemctl::new(w.cfg.unit_dir.clone());
    let e = activate_with(&w, &sc).unwrap_err();
    assert!(
        e.contains("task_mode_overrides") && e.contains("repo-events=observe"),
        "{e}"
    );
    assert!(
        fs::read_to_string(w.cfg.toml_spec().unwrap())
            .unwrap()
            .contains("repo-events=observe"),
        "the host value is untouched"
    );
}

fn declare_overrides_key(rel: &Path) {
    file(
        &rel.join("spira/conf.d/SPIRA_TASK_MODE_OVERRIDES"),
        "TYPE=string\nDOC=overrides\nDEFAULT<<'SPIRA_CONF_DEFAULT_EOF'\n    : \"${SPIRA_TASK_MODE_OVERRIDES:=}\"\nSPIRA_CONF_DEFAULT_EOF\n",
    );
}

fn declare_task(rel: &Path, name: &str) {
    file(
        &rel.join(format!("tasks/{name}/task.toml")),
        &format!("name = \"{name}\"\nmode = \"act\"\n"),
    );
}

fn shipped_unit(name: &str) -> String {
    std::fs::read_to_string(
        spira_config::resolve::checkout_root_for_process()
            .unwrap()
            .join("systemd")
            .join(name),
    )
    .unwrap()
}

#[test_id(tclwmck)]
#[test]
fn the_unit_run_watcher_is_restarted_by_activation_like_any_service() {
    let unit = shipped_unit("spira-unit-run-dbus.service");
    assert!(unit.lines().any(|l| l.trim() == "RestartSec=1"));
}

const OLD_UNIT: &str = "[Service]\nType=simple\nExecStart=/bin/true old\n";
const NEW_UNIT: &str = "[Service]\nType=simple\nExecStart=/bin/true new\n";

/// A release `A` whose only template differs from the installed unit, so activating it restarts
/// that unit. Returns the world with `current` unset.
fn world_activating_a_changed_unit() -> World {
    let w = World::with_git(FakeGit::default());
    let rel = w.cfg.releases.join(A);
    file(&rel.join("systemd/spira-tool.service"), NEW_UNIT);
    let entries = Manifest::scan(&rel).unwrap();
    let m = Manifest {
        commit: A.into(),
        built: None,
        repo: None,
        entries,
    };
    fs::write(rel.join("MANIFEST"), m.render()).unwrap();
    file(&w.cfg.unit_dir.join("spira-tool-prod.service"), OLD_UNIT);
    w
}

/// The new release's `spira-lc`: one READY bead, and a content read that is refused when
/// `refuses` names it (the argv's words, joined).
struct FakeReads {
    refuses: Option<&'static str>,
    /// The exit status a refused read carries.
    refused_status: i32,
    asked: RefCell<Vec<String>>,
    /// How many `dwell` reads answer "deadline" before the server is warm.
    cold_dwells: Cell<u32>,
    /// Advanced by [`REFUSAL_TAKES`] at each of those refusals.
    clock: VirtualClock,
    /// The time bound the index step was asked under.
    index_bound: Cell<Option<Duration>>,
}

impl FakeReads {
    fn serving() -> FakeReads {
        FakeReads {
            refuses: None,
            refused_status: 2,
            asked: RefCell::new(vec![]),
            cold_dwells: Cell::new(0),
            clock: VirtualClock::default(),
            index_bound: Cell::new(None),
        }
    }
}

impl activate::Reads for FakeReads {
    fn lc_within(
        &self,
        _rel: &Path,
        bound: Duration,
        args: &[&str],
    ) -> Result<String, activate::ReadError> {
        let call = args.join(" ");
        self.asked.borrow_mut().push(call.clone());
        if call == "admin-ensure-indexes" {
            self.index_bound.set(Some(bound));
        }
        if call.starts_with("dwell") && self.cold_dwells.get() > 0 {
            self.cold_dwells.set(self.cold_dwells.get() - 1);
            self.clock.advance(REFUSAL_TAKES.as_millis() as u64);
            return Err(activate::ReadError {
                said: "dwell (exit status: 2): spira-lc: cannot tell: deadline".into(),
                status: Some(2),
            });
        }
        if self.refuses.is_some_and(|r| call.starts_with(r)) {
            let status = self.refused_status;
            return Err(activate::ReadError {
                said: format!("{call} (exit status: {status}): spira-lc content: cannot tell: the beads database spira does not have the layout the content reads query (missing events.issue_id, ...)"),
                status: Some(status),
            });
        }
        if call == "admin-ensure-indexes" {
            return Ok(
                "admin-ensure-indexes: the window indexes are present: nothing changed".into(),
            );
        }
        Ok(if call.starts_with("list") {
            r#"[{"bead_id":"sp-first"},{"bead_id":"sp-second"}]"#.into()
        } else {
            "[]".into()
        })
    }
}

fn activate_with(w: &World, sc: &FakeSystemctl) -> Result<activate::Switched, String> {
    activate_reading(w, sc, &FakeReads::serving())
}

fn activate_reading(
    w: &World,
    sc: &FakeSystemctl,
    reads: &FakeReads,
) -> Result<activate::Switched, String> {
    activate_reading_within(
        w,
        sc,
        reads,
        Duration::from_secs(60),
        Duration::from_secs(60),
    )
}

fn activate_reading_within(
    w: &World,
    sc: &FakeSystemctl,
    reads: &FakeReads,
    steady: Duration,
    warm_wait: Duration,
) -> Result<activate::Switched, String> {
    activate_reporting(w, sc, reads, steady, warm_wait, &|_| {})
}

fn activate_reporting(
    w: &World,
    sc: &FakeSystemctl,
    reads: &FakeReads,
    steady: Duration,
    warm_wait: Duration,
    report: &dyn Fn(&str),
) -> Result<activate::Switched, String> {
    let nix = FakeNix::default();
    let ctx = activate::Ctx {
        cfg: &w.cfg,
        reads,
        sc,
        nix: &nix,
        git: &w._git,
        repo: None,
        landed_ref: "main".into(),
        adapter: &NoAdapter,
        unit_ensure: &activate::ensure_new_units,
        channel_plugin: &no_channel_plugin,
        world: &no_world,
        settle: Duration::from_millis(10),
        steady,
        warm_wait,
        warm_pause: Duration::from_millis(5),
        now: &skewed_now,
        report,
        gc: None,
        publisher: &no_broker,
        retained: &|_| Err("this test has no broker".into()),
        downtime: None,
    };
    activate::activate(&ctx, A, None)
}

fn no_channel_plugin(_: &Config, _: &str) -> Result<(), String> {
    Ok(())
}

const MARKETPLACE_FILE: &str = "spira/claude-plugins/.claude-plugin/marketplace.json";

/// Activates `A`, shipping `files` besides a changed unit, with `answer` as what the channel
/// plugin step returns: the activation, each sha the step was handed, and what was reported.
fn activate_shipping(
    files: &[&str],
    answer: Result<(), &str>,
) -> (
    Result<activate::Switched, String>,
    Vec<String>,
    Vec<String>,
    Option<String>,
) {
    let w = world_activating_a_changed_unit();
    release_gains(&w, A, files);
    activate_with_plugin_step(w, answer)
}

/// Activates `A` over a current `B`, each shipping the plugin tree holding its files (path
/// under `spira/claude-plugins`, text) besides the marketplace both have.
fn activate_over_plugin_tree(
    before: &[(&str, &str)],
    after: &[(&str, &str)],
) -> (Vec<String>, Vec<String>) {
    let w = world_activating_a_changed_unit();
    for (sha, files) in [(B, before), (A, after)] {
        for (path, text) in files {
            file(
                &w.cfg
                    .releases
                    .join(sha)
                    .join("spira/claude-plugins")
                    .join(path),
                text,
            );
        }
        release_gains(&w, sha, &[MARKETPLACE_FILE]);
    }
    std::os::unix::fs::symlink(B, w.cfg.releases.join("current")).unwrap();
    let (out, asked, said, _) = activate_with_plugin_step(w, Ok(()));
    out.unwrap();
    (asked, said)
}

fn activate_with_plugin_step(
    w: World,
    answer: Result<(), &str>,
) -> (
    Result<activate::Switched, String>,
    Vec<String>,
    Vec<String>,
    Option<String>,
) {
    let (sc, reads, nix) = (
        FakeSystemctl::new(w.cfg.unit_dir.clone()),
        FakeReads::serving(),
        FakeNix::default(),
    );
    let (asked, said) = (RefCell::new(vec![]), RefCell::new(vec![]));
    let channel_plugin = |_: &Config, sha: &str| {
        asked.borrow_mut().push(sha.to_string());
        answer.map_err(str::to_string)
    };
    let report = |line: &str| said.borrow_mut().push(line.to_string());
    let ctx = activate::Ctx {
        channel_plugin: &channel_plugin,
        world: &no_world,
        report: &report,
        ..ctx_with_nix(&w, &sc, &nix, &reads)
    };
    let out = activate::activate(&ctx, A, None);
    let current = activate::current(&w.cfg);
    (out, asked.into_inner(), said.into_inner(), current)
}

#[test_id(tay6uhu)]
#[test]
fn activating_a_release_that_ships_the_channel_plugin_installs_it_once() {
    let (out, asked, _, _) = activate_shipping(&[MARKETPLACE_FILE], Ok(()));
    out.unwrap();
    assert_eq!(
        asked,
        [A],
        "the plugin step runs once, for the activated release"
    );
}

const PLUGIN_UNCHANGED: &str = "release: spira-sub channel plugin unchanged; not reinstalled";

#[test_id(tyqmxyo)]
#[test]
fn an_unchanged_channel_plugin_is_not_reinstalled() {
    let tree = [("spira-sub/.mcp.json", "{}\n")];
    let (asked, said) = activate_over_plugin_tree(&tree, &tree);
    assert_eq!(asked, Vec::<String>::new());
    assert!(said.iter().any(|l| l == PLUGIN_UNCHANGED), "{said:?}");
}

#[test_id(tjfp1bd)]
#[test]
fn a_changed_channel_plugin_file_reinstalls_the_plugin_and_names_the_change() {
    let (asked, said) = activate_over_plugin_tree(
        &[("spira-sub/.mcp.json", "{}\n")],
        &[("spira-sub/.mcp.json", "{\"a\": 1}\n")],
    );
    assert_eq!(asked, [A]);
    assert!(
        said.iter().any(|l| l
            == "release: installing the spira-sub channel plugin: spira/claude-plugins changed"),
        "{said:?}"
    );
}

#[test_id(tsyv52x)]
#[test]
fn an_added_channel_plugin_file_reinstalls_the_plugin() {
    let (asked, _) = activate_over_plugin_tree(&[], &[("spira-sub/.mcp.json", "{}\n")]);
    assert_eq!(asked, [A]);
}

#[test_id(t7mdezx)]
#[test]
fn a_release_that_ships_no_channel_plugin_runs_no_plugin_step() {
    let (out, asked, _, _) = activate_shipping(&[], Ok(()));
    out.unwrap();
    assert_eq!(asked, Vec::<String>::new());
}

#[test_id(tvudcw9)]
#[test]
fn a_failed_plugin_step_is_warned_of_and_the_activation_stands() {
    let (out, _, said, current) = activate_shipping(&[MARKETPLACE_FILE], Err("claude exited 3"));
    out.unwrap();
    assert_eq!(current.as_deref(), Some(A));
    assert!(
        said.iter()
            .any(|l| l.starts_with("release: WARN: ") && l.contains("claude exited 3")),
        "{said:?}"
    );
}

// Exception to law-a-unit-test-calls-no-binary: running the new release's own binary under its
// environment is the code under test, so this spawns only the stub it writes into that release.
#[test_id(ts1deyi)]
#[test]
fn the_real_plugin_step_runs_the_new_releases_installer_and_reports_its_failure() {
    let w = world_activating_a_changed_unit();
    let (rel, calls) = (w.cfg.releases.join(A), w.cfg.releases.join("calls"));
    let installer = |rc: u8| {
        exe(
            &rel.join("bin/spira-install"),
            &format!(
                "#!/bin/sh\necho \"$* $SPIRA_RELEASE\" >> '{}'\nexit {rc}\n",
                calls.display()
            ),
        )
    };
    installer(0);
    assert_eq!(activate::install_channel_plugin(&w.cfg, A), Ok(()));
    assert_eq!(
        fs::read_to_string(&calls).unwrap(),
        format!("--channel-plugin {}\n", rel.display())
    );
    installer(3);
    let why = activate::install_channel_plugin(&w.cfg, A).unwrap_err();
    assert!(
        why.contains("spira-install --channel-plugin") && why.contains('3'),
        "{why}"
    );
}

fn recorded_state(w: &World) -> Option<String> {
    crate::machine::load(&w.cfg.state_dir().unwrap(), A)
        .unwrap()
        .and_then(|r| r.state())
        .map(|s| s.as_str().to_string())
}

fn published(w: &World) {
    crate::machine::enter(
        &w.cfg.state_dir().unwrap(),
        A,
        crate::machine::ReleaseState::Published,
        "activation started",
    )
    .unwrap();
}

fn activated_entries(w: &World) -> usize {
    crate::machine::load(&w.cfg.state_dir().unwrap(), A)
        .unwrap()
        .map_or(0, |r| {
            r.events
                .iter()
                .filter(|e| e.to == crate::machine::ReleaseState::Activated)
                .count()
        })
}

#[test_id(t9cp7f6)]
#[test]
fn the_activation_is_recorded_only_after_the_restarted_units_are_checked_up() {
    let w = world_activating_a_changed_unit();
    published(&w);
    let state = w.cfg.state_dir().unwrap();
    let seen = {
        let state = state.clone();
        move || {
            format!(
                "{:?} {}",
                crate::machine::load(&state, A)
                    .unwrap()
                    .and_then(|r| r.state())
                    .map(|s| s.as_str().to_string()),
                fs::read_to_string(state.join("history"))
                    .unwrap_or_default()
                    .trim()
            )
        }
    };
    let mut sc = FakeSystemctl::new(w.cfg.unit_dir.clone());
    sc.on_restart = Some(Box::new(seen));
    activate_with(&w, &sc).unwrap();
    assert_eq!(
        *sc.at_restart.borrow(),
        vec!["Some(\"published\") ".to_string()]
    );
    assert_eq!(recorded_state(&w).as_deref(), Some("activated"));
    assert!(fs::read_to_string(state.join("history"))
        .unwrap()
        .contains(A));
}

#[test_id(tftory4)]
#[test]
fn a_scheduler_that_keeps_going_back_to_activating_is_rolled_back_and_never_recorded_activated() {
    let w = world_activating_a_changed_unit();
    published(&w);
    let sc = FakeSystemctl::new(w.cfg.unit_dir.clone());
    sc.slow_starts
        .borrow_mut()
        .insert("spira-tool-prod.service".into(), usize::MAX);
    let e = activate_with(&w, &sc).unwrap_err();
    assert!(
        e.contains("spira-tool-prod.service")
            && e.contains("did not come up")
            && e.contains("rolled back"),
        "{e}"
    );
    assert!(
        !w.cfg.releases.join("current").exists(),
        "current is put back"
    );
    assert_eq!(
        fs::read_to_string(w.cfg.unit_dir.join("spira-tool-prod.service")).unwrap(),
        OLD_UNIT
    );
    assert_eq!(recorded_state(&w).as_deref(), Some("rolled_back"));
    assert_eq!(activated_entries(&w), 0);
    assert!(
        !fs::read_to_string(w.cfg.state_dir().unwrap().join("history"))
            .unwrap_or_default()
            .contains(A)
    );
}

#[test_id(thdq77o)]
#[test]
fn the_waiting_query_names_the_restarted_unit_and_sha_during_the_wait_and_answers_none_once_rolled_back(
) {
    let w = world_activating_a_changed_unit();
    published(&w);
    let state = w.cfg.state_dir().unwrap();
    let mut sc = FakeSystemctl::new(w.cfg.unit_dir.clone());
    sc.slow_starts
        .borrow_mut()
        .insert("spira-tool-prod.service".into(), usize::MAX);
    let asked = state.clone();
    sc.on_activating_read = Some(Box::new(move || {
        format!("{:?}", crate::waiting::query(&asked))
    }));
    let e = activate_reading_within(
        &w,
        &sc,
        &FakeReads::serving(),
        Duration::from_millis(50),
        Duration::from_millis(50),
    )
    .unwrap_err();
    assert!(
        e.contains("did not come up") && e.contains("rolled back"),
        "{e}"
    );
    assert_eq!(
        sc.states.borrow()["spira-tool-prod.service"].active,
        "activating"
    );
    let waiting = format!(
        "{:?}",
        Ok::<_, String>(Some(crate::waiting::Waiting {
            sha: A.into(),
            units: vec!["spira-tool-prod.service".into()]
        }))
    );
    let during = sc.at_activating_read.borrow();
    assert!(
        !during.is_empty() && during.iter().all(|d| *d == waiting),
        "{during:?}"
    );
    assert_eq!(crate::waiting::query(&state), Ok(None));
}

#[test_id(t7o7umc)]
#[test]
fn a_record_left_by_a_dead_activation_answers_none_and_an_unreadable_held_one_is_an_error() {
    let d = TempDir::new("waiting");
    assert_eq!(crate::waiting::query(d.path()), Ok(None));
    fs::write(
        d.path().join("activating"),
        r#"{"sha":"x","units":["u.service"]}"#,
    )
    .unwrap();
    assert_eq!(crate::waiting::query(d.path()), Ok(None), "nobody holds it");
    let held = crate::waiting::begin(d.path(), A, &["u.service".into()]).unwrap();
    assert!(
        crate::waiting::begin_in(
            d.path(),
            "other",
            &[],
            Box::new(|| 0),
            &crate::waiting::Wait::within(Duration::from_millis(20))
        )
        .is_err(),
        "one activation at a time"
    );
    assert_eq!(
        crate::waiting::query(d.path()).unwrap().unwrap().units,
        ["u.service"]
    );
    fs::write(d.path().join("activating"), "garbage").unwrap();
    assert!(crate::waiting::query(d.path()).is_err());
    drop(held);
    assert_eq!(crate::waiting::query(d.path()), Ok(None));
}

#[test_id(ti2l7el)]
#[test]
fn a_rollback_records_the_span_of_its_restarts() {
    let w = world_rolling_back_to_a();
    let sc = FakeSystemctl::new(w.cfg.unit_dir.clone());
    rollback_with(&w, &sc).unwrap();
    let spans = crate::waiting::spans(&w.cfg.state_dir().unwrap()).unwrap();
    assert!(
        matches!(spans[..], [(from, Some(to))] if from <= to),
        "{spans:?}"
    );
}

#[test_id(tx6y1dy)]
#[test]
fn a_dead_wait_gives_no_span_and_does_not_stretch_the_next_one() {
    let d = TempDir::new("waiting-spans");
    fs::write(d.path().join("activation-spans"), "start 100\n").unwrap();
    assert_eq!(
        crate::waiting::spans(d.path()),
        Ok(vec![]),
        "nobody holds it"
    );
    let at = std::rc::Rc::new(std::cell::Cell::new(500));
    let clock = at.clone();
    let held = crate::waiting::begin_with(
        d.path(),
        A,
        &["u.service".into()],
        Box::new(move || clock.get()),
    )
    .unwrap();
    assert_eq!(crate::waiting::spans(d.path()), Ok(vec![(500, None)]));
    at.set(600);
    drop(held);
    assert_eq!(crate::waiting::spans(d.path()), Ok(vec![(500, Some(600))]));
}

#[test_id(toxbaix)]
#[test]
fn a_damaged_span_line_hides_no_later_span_and_the_log_stays_bounded() {
    let d = TempDir::new("waiting-damaged");
    let path = d.path().join("activation-spans");
    fs::write(&path, "star\nstart 1\n").unwrap();
    let wait =
        |at: u64| drop(crate::waiting::begin_with(d.path(), A, &[], Box::new(move || at)).unwrap());
    wait(7);
    assert_eq!(crate::waiting::spans(d.path()), Ok(vec![(7, Some(7))]));
    (0..60).for_each(wait);
    assert_eq!(fs::read_to_string(&path).unwrap().lines().count(), 100);
    assert_eq!(
        crate::waiting::spans(d.path()).unwrap().last(),
        Some(&(59, Some(59)))
    );
}

#[test_id(t6t2071)]
#[test]
fn an_activation_that_cannot_record_its_wait_restarts_nothing_and_is_rolled_back() {
    let w = world_activating_a_changed_unit();
    published(&w);
    let state = w.cfg.state_dir().unwrap();
    let _other = crate::waiting::begin(&state, "other", &["x.service".into()]).unwrap();
    let sc = FakeSystemctl::new(w.cfg.unit_dir.clone());
    let e = activate_with(&w, &sc).unwrap_err();
    assert!(
        e.contains("cannot record that")
            && e.contains("nothing was restarted")
            && e.contains("rolled back"),
        "{e}"
    );
    assert!(sc.restarts.borrow().is_empty());
    assert!(
        !w.cfg.releases.join("current").exists(),
        "current is put back"
    );
    assert_eq!(
        fs::read_to_string(w.cfg.unit_dir.join("spira-tool-prod.service")).unwrap(),
        OLD_UNIT
    );
}

#[test_id(t8e4tar)]
#[test]
fn a_held_record_with_nothing_written_is_an_error_not_none() {
    let d = TempDir::new("waiting-empty");
    let path = d.path().join("activating");
    let file = fs::File::create(&path).unwrap();
    assert_eq!(
        unsafe { libc::flock(std::os::fd::AsRawFd::as_raw_fd(&file), libc::LOCK_EX) },
        0
    );
    let err = crate::waiting::query_in(
        d.path(),
        &crate::waiting::Wait::within(Duration::from_millis(20)),
    )
    .unwrap_err();
    assert!(
        err.contains("activating") && err.contains("waiting for the holder to write"),
        "{err}"
    );
    let err = crate::waiting::activating_in(
        d.path(),
        &crate::waiting::Wait::within(Duration::from_millis(20)),
    )
    .unwrap_err();
    assert!(err.contains("waiting for the holder to write"), "{err}");
}

#[test_id(tv8kat3)]
#[test]
fn an_activator_stopped_right_after_the_last_restart_leaves_no_activated_entry() {
    let w = world_activating_a_changed_unit();
    published(&w);
    let mut sc = FakeSystemctl::new(w.cfg.unit_dir.clone());
    sc.on_restart = Some(Box::new(|| {
        panic!("the activator is killed with the unit it restarted")
    }));
    let died = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| activate_with(&w, &sc)));
    assert!(died.is_err());
    assert_eq!(activated_entries(&w), 0);
    assert_eq!(recorded_state(&w).as_deref(), Some("published"));
}

#[test_id(t8sfnym)]
#[test]
fn an_activation_whose_record_cannot_be_written_after_the_units_are_up_is_undone_and_names_it() {
    let w = world_activating_a_changed_unit();
    published(&w);
    let path = w
        .cfg
        .state_dir()
        .unwrap()
        .join("machine")
        .join(format!("{A}.json"));
    let mut sc = FakeSystemctl::new(w.cfg.unit_dir.clone());
    sc.on_restart = Some(Box::new(move || {
        if path.is_file() {
            fs::remove_file(&path).unwrap();
            fs::create_dir(&path).unwrap();
        }
        String::new()
    }));
    let e = activate_with(&w, &sc).unwrap_err();
    assert!(
        e.contains("cannot record the activation of") && e.contains("rolled back"),
        "{e}"
    );
    assert!(
        !w.cfg.releases.join("current").exists(),
        "current is put back"
    );
    assert!(
        !fs::read_to_string(w.cfg.state_dir().unwrap().join("history"))
            .unwrap_or_default()
            .contains(A),
        "history is put back"
    );
}

#[test_id(t88ns1j)]
#[test]
fn an_activation_whose_restart_fails_is_undone_in_the_record_as_in_the_link() {
    let w = world_activating_a_changed_unit();
    let mut sc = FakeSystemctl::new(w.cfg.unit_dir.clone());
    sc.restart_fails.insert("spira-tool-prod.service".into());
    let e = activate_with(&w, &sc).unwrap_err();
    assert!(e.contains("rolled back"), "{e}");
    let state = w.cfg.state_dir().unwrap();
    let record = crate::machine::load(&state, A).unwrap().unwrap();
    assert_eq!(record.state().map(|s| s.as_str()), Some("rolled_back"));
    assert!(!fs::read_to_string(state.join("history"))
        .unwrap_or_default()
        .contains(A));
}

const CACHE_UNIT: &str = "[Service]\nType=simple\nEnvironment=PATH=@SPIRA_RELEASE@/bin:/usr/bin\nExecStart=@SPIRA_PROD@/sccache-dav.sh\n";

/// Release `A` over a previous release `P` (current), each with its own `sccache-dav` binary
/// and launcher script; the installed unit names `P`. Returns the world.
fn world_activating_over_a_running_cache(binary_changes: bool) -> World {
    let w = World::with_git_and_reg(
        FakeGit::default(),
        Registered {
            sccache_dav_addr: "192.0.2.7:9431".into(),
            ..Default::default()
        },
    );
    let prev = "p".repeat(40);
    for (name, bin) in [
        (prev.as_str(), "backend v1"),
        (
            A,
            if binary_changes {
                "backend v2"
            } else {
                "backend v1"
            },
        ),
    ] {
        let rel = w.cfg.releases.join(name);
        file(&rel.join("systemd/sccache-dav.service"), CACHE_UNIT);
        file(&rel.join("bin/sccache-dav"), bin);
        file(
            &rel.join("spira/sccache-dav.sh"),
            "#!/bin/sh\nexec sccache-dav\n",
        );
        file(&rel.join("sccache-dav/Cargo.toml"), "[dependencies]\ndep = { path = \"../dep\" }\n\n[dev-dependencies]\ndevdep = { path = \"../devdep\" }\n");
        file(&rel.join("dep/Cargo.toml"), "[package]\nname = \"dep\"\n");
        file(&rel.join("dep/src/lib.rs"), "pub fn f() {}\n");
        file(&rel.join("devdep/src/lib.rs"), "pub fn g() {}\n");
        file(&rel.join("Cargo.lock"), "# lock\n");
    }
    let rel = w.cfg.releases.join(A);
    let m = Manifest {
        commit: A.into(),
        built: None,
        repo: None,
        entries: Manifest::scan(&rel).unwrap(),
    };
    fs::write(rel.join("MANIFEST"), m.render()).unwrap();
    std::os::unix::fs::symlink(&prev, w.cfg.releases.join("current")).unwrap();
    let old = CACHE_UNIT
        .replace(
            "@SPIRA_RELEASE@",
            &w.cfg.releases.join(&prev).display().to_string(),
        )
        .replace(
            "@SPIRA_PROD@",
            &format!("{}/spira", w.cfg.releases.join(&prev).display()),
        );
    file(&w.cfg.unit_dir.join("sccache-dav.service"), &old);
    w
}

/// The backend and the host's compiler-cache server both running.
fn run_cache_units(sc: &FakeSystemctl) {
    for unit in ["sccache-dav.service", SERVER] {
        sc.states.borrow_mut().insert(
            unit.into(),
            UnitState {
                active: "active".into(),
                result: "success".into(),
                kind: "simple".into(),
            },
        );
    }
}

const SERVER: &str = "spira-sccache-server.service";

#[test_id(trn0ehd)]
#[test]
fn an_activation_that_changes_the_cache_backends_binary_restarts_it_and_stops_the_sccache_server() {
    let w = world_activating_over_a_running_cache(true);
    change_new_release_file(&w, "Cargo.lock", "# lock v2\n");
    let sc = FakeSystemctl::new(w.cfg.unit_dir.clone());
    run_cache_units(&sc);
    activate_with(&w, &sc).unwrap();
    assert_eq!(*sc.restarts.borrow(), ["sccache-dav.service", SERVER]);
}

#[test_id(tbkuk4i)]
#[test]
fn an_activation_that_changes_the_cache_backends_unit_restarts_it_and_stops_the_sccache_server() {
    let w = world_activating_over_a_running_cache(false);
    let changed = format!("{CACHE_UNIT}Environment=SCCACHE_DAV_EXTRA=1\n");
    file(
        &w.cfg.releases.join(A).join("systemd/sccache-dav.service"),
        &changed,
    );
    let rel = w.cfg.releases.join(A);
    let m = Manifest {
        commit: A.into(),
        built: None,
        repo: None,
        entries: Manifest::scan(&rel).unwrap(),
    };
    fs::write(rel.join("MANIFEST"), m.render()).unwrap();
    let sc = FakeSystemctl::new(w.cfg.unit_dir.clone());
    run_cache_units(&sc);
    activate_with(&w, &sc).unwrap();
    assert_eq!(*sc.restarts.borrow(), ["sccache-dav.service", SERVER]);
}

#[test_id(tetqy5h)]
#[test]
fn a_cache_backend_restart_leaves_an_inactive_server_unit_for_the_next_build_to_start() {
    let w = world_activating_over_a_running_cache(false);
    change_new_release_file(
        &w,
        "spira/sccache-dav.sh",
        "#!/bin/sh\nexec sccache-dav --x\n",
    );
    let sc = FakeSystemctl::new(w.cfg.unit_dir.clone());
    sc.states.borrow_mut().insert(
        "sccache-dav.service".into(),
        UnitState {
            active: "active".into(),
            result: "success".into(),
            kind: "simple".into(),
        },
    );
    activate_with(&w, &sc).unwrap();
    assert_eq!(*sc.restarts.borrow(), ["sccache-dav.service"]);
}

#[test_id(tae5d22)]
#[test]
fn a_server_unit_that_fails_to_restart_does_not_fail_the_cache_backends_restart() {
    let w = world_activating_over_a_running_cache(false);
    change_new_release_file(
        &w,
        "spira/sccache-dav.sh",
        "#!/bin/sh\nexec sccache-dav --x\n",
    );
    let mut sc = FakeSystemctl::new(w.cfg.unit_dir.clone());
    sc.restart_fails.insert(SERVER.into());
    run_cache_units(&sc);
    let out = activate_with(&w, &sc).unwrap();
    assert!(
        out.restarted.iter().any(|u| u == "sccache-dav.service"),
        "{:?}",
        out.restarted
    );
    assert_eq!(*sc.restarts.borrow(), ["sccache-dav.service", SERVER]);
    assert_eq!(
        activate::cycle_cache_server(
            &sc,
            &mut crate::systemctl::Watch::open(&sc, &skewed_now).unwrap()
        ),
        Some(format!(
            "release: {SERVER} did not restart: {SERVER}: simulated restart failure"
        ))
    );
}

fn change_new_release_file(w: &World, path: &str, content: &str) {
    let rel = w.cfg.releases.join(A);
    file(&rel.join(path), content);
    let m = Manifest {
        commit: A.into(),
        built: None,
        repo: None,
        entries: Manifest::scan(&rel).unwrap(),
    };
    fs::write(rel.join("MANIFEST"), m.render()).unwrap();
}

const LC_UNIT: &str = "[Service]\nType=simple\nExecStart=@SPIRA_PROD_ROOT@/bin/spira-lc serve\n";

/// Release `A` whose `spira-lc` differs from the previous release `P`'s, with `current`
/// already on `A` and the installed unit already naming `A`: nothing in the unit or the
/// links says the running server is old. Returns the world and where the old server runs.
fn world_with_an_lc_serve_left_on_the_previous_release() -> (World, PathBuf) {
    let w = World::with_git(FakeGit::default());
    let prev = "p".repeat(40);
    for (name, bin) in [
        (prev.as_str(), "spira-lc v1"),
        (A, "spira-lc v2 with holds"),
    ] {
        file(
            &w.cfg.releases.join(name).join("systemd/lc-serve.service"),
            LC_UNIT,
        );
        exe(&w.cfg.releases.join(name).join("bin/spira-lc"), bin);
    }
    let rel = w.cfg.releases.join(A);
    let m = Manifest {
        commit: A.into(),
        built: None,
        repo: None,
        entries: Manifest::scan(&rel).unwrap(),
    };
    fs::write(rel.join("MANIFEST"), m.render()).unwrap();
    std::os::unix::fs::symlink(A, w.cfg.releases.join("current")).unwrap();
    file(
        &w.cfg.unit_dir.join("lc-serve.service"),
        &LC_UNIT.replace("@SPIRA_PROD_ROOT@", &rel.display().to_string()),
    );
    let old = w.cfg.releases.join(&prev).join("bin/spira-lc");
    (w, old)
}

fn lc_serve_running(sc: &FakeSystemctl, from: &Path) {
    sc.states.borrow_mut().insert(
        "lc-serve.service".into(),
        UnitState {
            active: "active".into(),
            result: "success".into(),
            kind: "simple".into(),
        },
    );
    sc.exes
        .borrow_mut()
        .insert("lc-serve.service".into(), from.to_path_buf());
}

#[test_id(tiz99kk)]
#[test]
fn an_activation_restarts_an_lc_serve_still_executing_the_superseded_releases_binary() {
    let (w, old_bin) = world_with_an_lc_serve_left_on_the_previous_release();
    let mut sc = FakeSystemctl::new(w.cfg.unit_dir.clone());
    sc.restart_lands = Some(w.cfg.releases.join(A).join("bin/spira-lc"));
    lc_serve_running(&sc, &old_bin);
    let out = activate_with(&w, &sc).unwrap();
    assert_eq!(*sc.restarts.borrow(), vec!["lc-serve.service".to_string()]);
    assert!(
        out.restarted.contains(&"lc-serve.service".to_string()),
        "{:?}",
        out.restarted
    );
    assert!(sc
        .executables("lc-serve.service")
        .iter()
        .all(|e| e.starts_with(w.cfg.releases.join(A))));
}

#[test_id(tfe6ako)]
#[test]
fn an_activation_that_cannot_move_lc_serve_off_the_superseded_binary_is_rolled_back() {
    let (w, old_bin) = world_with_an_lc_serve_left_on_the_previous_release();
    let mut sc = FakeSystemctl::new(w.cfg.unit_dir.clone());
    sc.restart_lands = Some(w.cfg.releases.join(A).join("bin/spira-lc"));
    sc.pinned.insert("lc-serve.service".into());
    lc_serve_running(&sc, &old_bin);
    let e = activate_with(&w, &sc).unwrap_err();
    assert!(
        e.contains("lc-serve.service") && e.contains("rolled back"),
        "{e}"
    );
}

#[test_id(tl1tuqy)]
#[test]
fn a_running_process_is_found_executing_the_binary_it_was_started_from() {
    let seen = crate::systemctl::exes_of(&[std::process::id(), u32::MAX]);
    assert_eq!(
        seen,
        vec![fs::canonicalize(std::env::current_exe().unwrap()).unwrap()],
        "a pid that is gone is left out"
    );
}

#[test_id(te1wve6)]
#[test]
fn an_activation_reads_the_lifecycle_and_the_first_beads_content_through_the_new_release() {
    let w = world_activating_a_changed_unit();
    let sc = FakeSystemctl::new(w.cfg.unit_dir.clone());
    let reads = FakeReads::serving();
    activate_reading(&w, &sc, &reads).unwrap();
    assert_eq!(
        *reads.asked.borrow(),
        vec![
            "list --state READY".to_string(),
            "content show sp-first".to_string(),
            "dwell".to_string(),
            "list --state READY".to_string(),
            "admin-ensure-indexes".to_string()
        ]
    );
}

#[test_id(t7cfryh)]
#[test]
fn a_refused_index_step_is_warned_of_with_its_words_and_the_activation_stands() {
    let w = world_activating_a_changed_unit();
    let sc = FakeSystemctl::new(w.cfg.unit_dir.clone());
    let reads = FakeReads {
        refuses: Some("admin-ensure-indexes"),
        ..FakeReads::serving()
    };
    let said = RefCell::new(Vec::new());
    activate_reporting(
        &w,
        &sc,
        &reads,
        Duration::from_secs(60),
        Duration::from_secs(60),
        &|l| said.borrow_mut().push(l.to_string()),
    )
    .unwrap();
    assert_eq!(activate::current(&w.cfg).as_deref(), Some(A));
    let said = said.into_inner();
    let prefix = format!("release: WARN: {A} is active; the window indexes were not ensured: ");
    assert!(
        said.iter().any(|l| l.starts_with(&prefix)
            && l.contains("admin-ensure-indexes (exit status: 2)")
            && l.contains("missing events.issue_id")),
        "{said:?}"
    );
}

#[test_id(tvr5i4s)]
#[test]
fn the_index_verbs_answer_is_reported_as_one_release_line() {
    let w = world_activating_a_changed_unit();
    let said = RefCell::new(Vec::new());
    activate_reporting(
        &w,
        &FakeSystemctl::new(w.cfg.unit_dir.clone()),
        &FakeReads::serving(),
        Duration::from_secs(60),
        Duration::from_secs(60),
        &|l| said.borrow_mut().push(l.to_string()),
    )
    .unwrap();
    let said = said.into_inner();
    let about: Vec<&String> = said
        .iter()
        .filter(|l| l.contains("window indexes"))
        .collect();
    assert_eq!(
        about,
        ["release: admin-ensure-indexes: the window indexes are present: nothing changed"],
        "{said:?}"
    );
}

#[test_id(t2uyxbn)]
#[test]
fn the_index_step_gets_the_two_minutes_install_allows_it() {
    let w = world_activating_a_changed_unit();
    let reads = FakeReads::serving();
    activate_reading(&w, &FakeSystemctl::new(w.cfg.unit_dir.clone()), &reads).unwrap();
    assert_eq!(reads.index_bound.get(), Some(Duration::from_secs(120)));
}

/// Activates `A` on a box `set_up` has altered: what the new release was asked, and what was reported.
fn activate_on_a_box(set_up: impl FnOnce(World) -> World) -> (Vec<String>, Vec<String>) {
    let w = set_up(world_activating_a_changed_unit());
    let (sc, reads, said) = (
        FakeSystemctl::new(w.cfg.unit_dir.clone()),
        FakeReads::serving(),
        RefCell::new(vec![]),
    );
    activate_reporting(
        &w,
        &sc,
        &reads,
        Duration::from_secs(60),
        Duration::from_secs(60),
        &|l| said.borrow_mut().push(l.to_string()),
    )
    .unwrap();
    (reads.asked.into_inner(), said.into_inner())
}

fn assert_index_step_skipped(asked: &[String], said: &[String], why: &str) {
    assert!(
        !asked.iter().any(|a| a == "admin-ensure-indexes"),
        "{asked:?}"
    );
    assert!(
        said.iter().filter(|l| l.contains("window indexes")).count() == 1
            && said
                .iter()
                .any(|l| l.starts_with("release: window indexes not ensured: ") && l.contains(why)),
        "{said:?}"
    );
}

#[test_id(tc8rxqn)]
#[test]
fn a_system_mode_box_skips_the_index_step_and_says_why() {
    let (asked, said) = activate_on_a_box(|mut w| {
        w.cfg.lc_system_mode = true;
        w
    });
    assert_index_step_skipped(&asked, &said, "system service");
}

#[test_id(toirc0a)]
#[test]
fn a_run_that_leaves_the_lifecycle_store_alone_skips_the_index_step_and_says_why() {
    let (asked, said) = activate_on_a_box(|w| {
        let mut env = Env::new();
        env.insert("HOME".into(), w.cfg.home().unwrap().display().to_string());
        env.insert(
            "SPIRA_UNIT_DIR".into(),
            w.cfg.unit_dir.display().to_string(),
        );
        env.insert("SPIRA_TOML".into(), w.cfg.toml_spec().unwrap());
        env.insert("SPIRA_INSTALL_LC_STORE_CONSIDERED".into(), "1".into());
        let flags = Flags {
            releases: Some(w.cfg.releases.clone()),
            run: w.cfg.run.clone(),
            keep: Some(2),
        };
        let reg = Registered {
            instance: "prod".into(),
            ..Default::default()
        };
        World {
            cfg: Config::resolve_with(&flags, &env, None, &reg).unwrap(),
            ..w
        }
    });
    assert_index_step_skipped(&asked, &said, "SPIRA_INSTALL_LC_STORE_CONSIDERED");
}

#[test_id(tv0sw8v)]
#[test]
fn a_rollback_never_asks_for_the_window_indexes() {
    let w = world_rolling_back_to_a();
    let sc = FakeSystemctl::new(w.cfg.unit_dir.clone());
    let (reads, nix) = (FakeReads::serving(), FakeNix::default());
    activate::rollback(&ctx_with_nix(&w, &sc, &nix, &reads)).unwrap();
    assert_eq!(activate::current(&w.cfg).as_deref(), Some(A));
    assert!(
        !reads
            .asked
            .borrow()
            .iter()
            .any(|a| a == "admin-ensure-indexes"),
        "{:?}",
        reads.asked.borrow()
    );
}

#[test_id(t1r5ccu)]
#[test]
fn an_activation_waits_for_a_cold_store_server_to_answer_a_dwell_and_a_list_before_it_is_done() {
    let w = world_activating_a_changed_unit();
    let sc = FakeSystemctl::new(w.cfg.unit_dir.clone());
    let reads = FakeReads::serving();
    reads.cold_dwells.set(3);
    activate_reading(&w, &sc, &reads).unwrap();
    let asked = reads.asked.borrow();
    assert_eq!(
        asked.iter().filter(|a| a.starts_with("dwell")).count(),
        4,
        "{asked:?}"
    );
    let warm = asked.iter().rposition(|a| a == "dwell").unwrap();
    assert_eq!(
        asked.get(warm + 1).map(String::as_str),
        Some("list --state READY"),
        "the list read follows the warm dwell: {asked:?}"
    );
}

#[test_id(t8fsycc)]
#[test]
fn an_activation_whose_store_server_stays_cold_is_done_and_not_rolled_back() {
    let w = world_activating_a_changed_unit();
    let sc = FakeSystemctl::new(w.cfg.unit_dir.clone());
    let reads = FakeReads::serving();
    reads.cold_dwells.set(u32::MAX);
    activate_reading_within(
        &w,
        &sc,
        &reads,
        Duration::from_millis(500),
        Duration::from_millis(200),
    )
    .unwrap();
}

fn store_restart_report(reads: &FakeReads, warm_wait: Duration) -> Vec<String> {
    let (w, old_bin) = world_with_an_lc_serve_left_on_the_previous_release();
    let mut sc = FakeSystemctl::new(w.cfg.unit_dir.clone());
    sc.restart_lands = Some(w.cfg.releases.join(A).join("bin/spira-lc"));
    lc_serve_running(&sc, &old_bin);
    let said = RefCell::new(Vec::new());
    activate_reporting(
        &w,
        &sc,
        reads,
        Duration::from_millis(500),
        warm_wait,
        &|l| said.borrow_mut().push(l.to_string()),
    )
    .unwrap();
    said.into_inner()
}

#[test_id(tee48hu)]
#[test]
fn an_activation_that_restarts_the_store_states_how_long_it_took_to_answer() {
    let reads = FakeReads::serving();
    reads.cold_dwells.set(2);
    let said = store_restart_report(&reads, Duration::from_secs(60));
    let ms: u128 = said
        .iter()
        .find_map(|l| {
            l.strip_prefix("release: the store answered ")?
                .split(' ')
                .next()?
                .parse()
                .ok()
        })
        .unwrap_or_else(|| panic!("no store answered line: {said:?}"));
    assert!(ms >= 10, "two refused asks 5 ms apart: {ms} ms");
    assert!(said.iter().any(|l| l.ends_with("(bound 60 s)")), "{said:?}");
}

#[test_id(tlietp8)]
#[test]
fn an_activation_whose_restarted_store_never_answers_warns_and_still_is_not_rolled_back() {
    let reads = FakeReads::serving();
    reads.cold_dwells.set(u32::MAX);
    let mut said = store_restart_report(&reads, Duration::from_millis(200));
    said.retain(|l| l.contains("the store"));
    assert_eq!(said.len(), 1, "{said:?}");
    assert!(
        said[0].starts_with("release: WARN: the store did not answer inside ")
            && said[0].ends_with(" s of its restart"),
        "{said:?}"
    );
}

#[test_id(t6va949)]
#[test]
fn a_release_whose_content_read_is_refused_is_rolled_back_and_the_error_names_the_read() {
    let w = world_activating_a_changed_unit();
    let sc = FakeSystemctl::new(w.cfg.unit_dir.clone());
    let reads = FakeReads {
        refuses: Some("content show"),
        ..FakeReads::serving()
    };
    let e = activate_reading(&w, &sc, &reads).unwrap_err();
    assert!(
        e.contains("content read refused")
            && e.contains("missing events.issue_id")
            && e.contains("rolled back"),
        "{e}"
    );
    let state = w.cfg.state_dir().unwrap();
    assert_eq!(
        crate::machine::load(&state, A)
            .unwrap()
            .unwrap()
            .state()
            .map(|s| s.as_str()),
        Some("rolled_back")
    );
    assert_eq!(
        fs::read_to_string(w.cfg.unit_dir.join("spira-tool-prod.service")).unwrap(),
        OLD_UNIT,
        "the unit file is put back"
    );
    assert!(
        !w.cfg.releases.join("current").exists(),
        "current is put back"
    );
}

/// Release `A` declaring only `heartbeat`, over a host whose `spira.task_mode_overrides` also names
/// `repo-events`.
fn world_dropping_a_task() -> World {
    let w = world_activating_a_changed_unit();
    let rel = w.cfg.releases.join(A);
    declare_overrides_key(&rel);
    declare_task(&rel, "heartbeat");
    exe(&rel.join("bin/spira-config"), "#!/bin/sh\nexit 0\n");
    let m = Manifest {
        commit: A.into(),
        built: None,
        repo: None,
        entries: Manifest::scan(&rel).unwrap(),
    };
    fs::write(rel.join("MANIFEST"), m.render()).unwrap();
    file(
        Path::new(&w.cfg.toml_spec().unwrap()),
        "[spira]\nid_prefix = \"sp\"\ntask_mode_overrides = \"heartbeat=observe repo-events=observe\"\n",
    );
    w
}

#[test_id(tlrsyow)]
#[test]
fn a_release_that_drops_a_task_the_host_overrides_name_activates_with_the_entry_gone_and_says_so() {
    let w = world_dropping_a_task();
    let sc = FakeSystemctl::new(w.cfg.unit_dir.clone());
    activate_with(&w, &sc).unwrap();
    let cfg = fs::read_to_string(w.cfg.toml_spec().unwrap()).unwrap();
    assert!(
        cfg.contains("task_mode_overrides = \"heartbeat=observe\"") && !cfg.contains("repo-events"),
        "{cfg}"
    );
    assert_eq!(
        sc.state("spira-tool-prod.service").unwrap().active,
        "active"
    );
}

#[test_id(t7lgjr4)]
#[test]
fn a_release_whose_restarted_scheduler_comes_up_then_exits_is_rolled_back_onto_the_previous_one() {
    let w = world_activating_a_changed_unit();
    let sc = FakeSystemctl::new(w.cfg.unit_dir.clone());
    sc.exits_after
        .borrow_mut()
        .insert("spira-tool-prod.service".into(), 2);
    let e = activate_with(&w, &sc).unwrap_err();
    assert!(
        e.contains("spira-tool-prod.service")
            && e.contains("did not stay up")
            && e.contains("rolled back"),
        "{e}"
    );
    assert_eq!(
        *sc.restarts.borrow(),
        vec!["spira-tool-prod.service".to_string(); 2],
        "restarted again on the previous release"
    );
    assert_eq!(
        fs::read_to_string(w.cfg.unit_dir.join("spira-tool-prod.service")).unwrap(),
        OLD_UNIT
    );
    assert!(
        !w.cfg.releases.join("current").exists(),
        "current is put back"
    );
    sc.exits_after.borrow_mut().clear();
    assert_eq!(
        sc.state("spira-tool-prod.service").unwrap().active,
        "active",
        "the previous release's unit is running"
    );
}

#[test_id(tiul5yx)]
#[test]
fn a_release_whose_lifecycle_read_is_refused_is_rolled_back() {
    let w = world_activating_a_changed_unit();
    let sc = FakeSystemctl::new(w.cfg.unit_dir.clone());
    let reads = FakeReads {
        refuses: Some("list"),
        ..FakeReads::serving()
    };
    let e = activate_reading(&w, &sc, &reads).unwrap_err();
    assert!(
        e.contains("lifecycle read refused") && e.contains("rolled back"),
        "{e}"
    );
}

#[test_id(tctnrc3)]
#[test]
fn a_release_whose_content_read_cannot_reach_the_store_is_rolled_back_with_that_cause_and_a_refused_one_with_none(
) {
    let cause_of = |status: i32| {
        let w = world_activating_a_changed_unit();
        let sc = FakeSystemctl::new(w.cfg.unit_dir.clone());
        let reads = FakeReads {
            refuses: Some("content show"),
            refused_status: status,
            ..FakeReads::serving()
        };
        let e = activate_reading(&w, &sc, &reads).unwrap_err();
        assert!(e.contains("content read refused"), "{e}");
        let release = crate::machine::load(&w.cfg.state_dir().unwrap(), A)
            .unwrap()
            .unwrap();
        let last = release.events.last().unwrap();
        assert_eq!(last.to, ReleaseState::RolledBack);
        last.cause
    };
    assert_eq!(cause_of(2), Some(crate::machine::Cause::StoreCannotTell));
    assert_eq!(cause_of(3), None);
}

#[test_id(tdfysfz)]
#[test]
fn the_real_reads_run_the_releases_own_spira_lc_and_carry_a_refusal_in_its_words() {
    let w = World::with_git(FakeGit::default());
    let rel = w.cfg.releases.join(A);
    exe(&rel.join("bin/spira-lc"), "#!/bin/sh\ncase \"$1\" in list) echo '[{\"bead_id\":\"sp-q\"}]';; *) echo 'spira-lc content: cannot tell: layout' >&2; exit 2;; esac\n");
    let reads = activate::RealReads(&w.cfg);
    let listed = activate::Reads::lc(&reads, &rel, &["list", "--state", "READY"]).unwrap();
    assert!(listed.contains("sp-q"), "{listed}");
    let e = activate::Reads::lc(&reads, &rel, &["content", "show", "sp-q"]).unwrap_err();
    assert!(
        e.said.contains("content show sp-q")
            && e.said.contains("cannot tell: layout")
            && e.status == Some(2),
        "{e}"
    );
    let missing = activate::Reads::lc(&reads, &w.cfg.releases.join(B), &["list"]).unwrap_err();
    assert!(!missing.said.is_empty());
}

// Exception to law-a-unit-test-calls-no-binary: the bound is only real in the command line the
// runner builds, so the stub it writes reads its parent's.
#[test_id(ttc1jc2)]
#[test]
fn the_real_reads_cut_each_call_at_the_bound_it_was_given() {
    let w = World::with_git(FakeGit::default());
    let rel = w.cfg.releases.join(A);
    exe(
        &rel.join("bin/spira-lc"),
        "#!/bin/sh\ntr '\\0' ' ' < /proc/$PPID/cmdline\n",
    );
    let reads = activate::RealReads(&w.cfg);
    let bounded = activate::Reads::lc_within(
        &reads,
        &rel,
        Duration::from_secs(120),
        &["admin-ensure-indexes"],
    )
    .unwrap();
    assert!(bounded.starts_with("timeout 120 "), "{bounded}");
    let read = activate::Reads::lc(&reads, &rel, &["list"]).unwrap();
    assert!(read.starts_with("timeout 20 "), "{read}");
}

/// `current` on the previous release `P`, whose installed `lc-serve` unit names it; release `A`
/// ships `spira-lc` with `new_bytes`, `P` with the bytes `spira-lc v1`.
fn world_switching_lc_serve_from_the_previous_release(new_bytes: &str) -> World {
    world_activating_over_unchanged(LC_UNIT, "prev", &[("bin/spira-lc", new_bytes)])
}

fn running_lc_serve(w: &World) -> FakeSystemctl {
    let sc = FakeSystemctl::new(w.cfg.unit_dir.clone());
    sc.states.borrow_mut().insert(
        "lc-serve.service".into(),
        UnitState {
            active: "active".into(),
            result: "success".into(),
            kind: "simple".into(),
        },
    );
    sc
}

fn recorded_restarts(w: &World) -> Vec<String> {
    let r = crate::machine::load(&w.cfg.state_dir().unwrap(), A)
        .unwrap()
        .unwrap();
    let e = r
        .events
        .iter()
        .rev()
        .find(|e| e.to == crate::machine::ReleaseState::Activated)
        .unwrap();
    e.restarted.clone()
}

#[test_id(tp8z6ba)]
#[test]
fn an_activation_that_changes_spira_lc_records_that_it_restarted_lc_serve() {
    let w = world_switching_lc_serve_from_the_previous_release("spira-lc v2 with holds");
    let sc = running_lc_serve(&w);
    activate_with(&w, &sc).unwrap();
    assert_eq!(*sc.restarts.borrow(), vec!["lc-serve.service".to_string()]);
    assert_eq!(recorded_restarts(&w), vec!["lc-serve.service".to_string()]);
}

/// `template`'s render against `root`, for the three keys the unchanged-unit templates use.
fn rendered_at(template: &str, root: &Path) -> String {
    let r = root.display().to_string();
    template
        .replace("@SPIRA_RELEASE@", &r)
        .replace("@SPIRA_PROD_ROOT@", &r)
        .replace("@SPIRA_PROD@", &format!("{r}/spira"))
        .replace("@SPIRA_HOME@", &format!("{r}/spira"))
}

/// A running `lc-serve.service` rendered from `template`, `current` on a previous release `P`:
/// `P` and `A` ship identical `files` except what `incoming` overwrites in `A`. The installed
/// unit names `installed_root`: `current`, as install writes it, or `P`.
fn world_activating_over_unchanged(
    template: &str,
    installed_root: &str,
    incoming: &[(&str, &str)],
) -> World {
    let w = World::with_git(FakeGit::default());
    let prev = "p".repeat(40);
    for name in [prev.as_str(), A] {
        let rel = w.cfg.releases.join(name);
        file(&rel.join("systemd/lc-serve.service"), template);
        exe(&rel.join("bin/spira-lc"), "spira-lc v1");
        file(
            &rel.join("spira/x.sh"),
            "#!/bin/sh\n. \"$(dirname \"$0\")/conf.sh\"\n",
        );
        file(&rel.join("spira/conf.sh"), "A=1\n");
        file(&rel.join("spira/conf.d.index"), &format!("stamp {name}\n"));
    }
    for (path, body) in incoming {
        file(&w.cfg.releases.join(A).join(path), body);
    }
    release_gains(&w, A, &[]);
    file(
        Path::new(&w.cfg.toml_spec().unwrap()),
        "[spira]\nid_prefix = \"sp\"\n",
    );
    std::os::unix::fs::symlink(&prev, w.cfg.releases.join("current")).unwrap();
    let root = match installed_root {
        "prev" => w.cfg.releases.join(&prev),
        name => w.cfg.releases.join(name),
    };
    file(
        &w.cfg.unit_dir.join("lc-serve.service"),
        &rendered_at(template, &root),
    );
    w
}

const DRILL_UNIT: &str = "[Unit]\nX-Spira-StartWhenChanged=spira/lc-backup.sh state-store-sqlite/src/durability/\n[Service]\nType=oneshot\nExecStart=@SPIRA_PROD@/lc-backup.sh drill\n";

/// Release `A` over a previous release `P` (current) when `with_previous`, each carrying the
/// listed paths at the content `(script, durability)` gives it, and an unlisted file.
fn world_activating_a_drill_unit(
    with_previous: bool,
    previous: (&str, &str),
    incoming: (&str, &str),
    unlisted_changes: bool,
) -> World {
    let w = World::with_git_and_reg(FakeGit::default(), Registered::default());
    let prev = "p".repeat(40);
    for (name, (script, dur), other) in [
        (prev.as_str(), previous, "v1"),
        (A, incoming, if unlisted_changes { "v2" } else { "v1" }),
    ] {
        let rel = w.cfg.releases.join(name);
        file(&rel.join("systemd/lc-backup-drill.service"), DRILL_UNIT);
        file(&rel.join("spira/lc-backup.sh"), script);
        file(&rel.join("state-store-sqlite/src/durability/ship.rs"), dur);
        file(&rel.join("state-store-sqlite/src/lib.rs"), other);
    }
    let rel = w.cfg.releases.join(A);
    let m = Manifest {
        commit: A.into(),
        built: None,
        repo: None,
        entries: Manifest::scan(&rel).unwrap(),
    };
    fs::write(rel.join("MANIFEST"), m.render()).unwrap();
    let old_root = w.cfg.releases.join(&prev);
    if with_previous {
        std::os::unix::fs::symlink(&prev, w.cfg.releases.join("current")).unwrap();
    }
    let installed = DRILL_UNIT.replace("@SPIRA_PROD@", &format!("{}/spira", old_root.display()));
    file(&w.cfg.unit_dir.join("lc-backup-drill.service"), &installed);
    w
}

const SAME: (&str, &str) = ("#!/bin/sh\nrun v1\n", "ship v1\n");

#[test_id(tcre2ic)]
#[test]
fn an_activation_that_changes_the_backup_script_starts_the_drill_once_after_restarts_settle() {
    let w = world_activating_a_drill_unit(true, SAME, ("#!/bin/sh\nrun v2\n", SAME.1), false);
    let sc = FakeSystemctl::new(w.cfg.unit_dir.clone());
    let out = activate_with(&w, &sc).unwrap();
    assert_eq!(
        *sc.starts.borrow(),
        vec!["lc-backup-drill.service".to_string()]
    );
    assert_eq!(out.started.len(), 1, "{:?}", out.started);
    assert!(
        out.started[0].contains("spira/lc-backup.sh changed"),
        "{:?}",
        out.started
    );
    let order = sc.order.borrow();
    let last_restart = order.iter().rposition(|c| c.starts_with("restart "));
    let start = order.iter().position(|c| c.starts_with("start ")).unwrap();
    assert!(last_restart.is_none_or(|r| r < start), "{order:?}");
}

#[test_id(txo9acr)]
#[test]
fn a_change_only_under_a_listed_directory_starts_the_drill() {
    let w = world_activating_a_drill_unit(true, SAME, (SAME.0, "ship v2\n"), false);
    let sc = FakeSystemctl::new(w.cfg.unit_dir.clone());
    activate_with(&w, &sc).unwrap();
    assert_eq!(
        *sc.starts.borrow(),
        vec!["lc-backup-drill.service".to_string()]
    );
}

#[test_id(td6fubo)]
#[test]
fn a_change_only_in_an_unlisted_file_starts_nothing() {
    let w = world_activating_a_drill_unit(true, SAME, SAME, true);
    let sc = FakeSystemctl::new(w.cfg.unit_dir.clone());
    let out = activate_with(&w, &sc).unwrap();
    assert!(
        sc.starts.borrow().is_empty() && out.started.is_empty(),
        "{:?}",
        sc.starts.borrow()
    );
}

#[test_id(ts8ysbn)]
#[test]
fn an_activation_with_no_previous_release_starts_the_drill() {
    let w = world_activating_a_drill_unit(false, SAME, SAME, false);
    let sc = FakeSystemctl::new(w.cfg.unit_dir.clone());
    activate_with(&w, &sc).unwrap();
    assert_eq!(
        *sc.starts.borrow(),
        vec!["lc-backup-drill.service".to_string()]
    );
}

#[test_id(t7osnkj)]
#[test]
fn a_drill_that_cannot_be_started_is_reported_and_the_activation_stands() {
    let w = world_activating_a_drill_unit(true, SAME, ("#!/bin/sh\nrun v2\n", SAME.1), false);
    let mut sc = FakeSystemctl::new(w.cfg.unit_dir.clone());
    sc.start_fails.insert("lc-backup-drill.service".into());
    let out = activate_with(&w, &sc).unwrap();
    assert!(out.started.is_empty());
    assert_eq!(sc.starts.borrow().len(), 1);
    assert_eq!(
        activate::current(&w.cfg).as_deref(),
        Some(A),
        "the release stays active"
    );
}

const SHIPPED_DRILL_FILES: [&str; 6] = [
    "spira/lc-backup.sh",
    "spira-lc/src/restore.rs",
    "spira-lc/src/durability.rs",
    "state-store-sqlite/src/durability/ship.rs",
    "state-store-sqlite/src/migrations.rs",
    "state-store-sqlite/src/lib.rs",
];

/// The shipped drill unit activated from a tree where only `changed` differs from the previous one.
fn started_by_a_change_to_shipped(changed: &str) -> Vec<String> {
    let root = spira_config::resolve::checkout_root_for_process().unwrap();
    let unit = fs::read_to_string(root.join("systemd/lc-backup-drill.service")).unwrap();
    let w = World::with_git_and_reg(FakeGit::default(), Registered::default());
    let prev = "p".repeat(40);
    for (name, version) in [(prev.as_str(), "v1"), (A, "v2")] {
        let rel = w.cfg.releases.join(name);
        file(&rel.join("systemd/lc-backup-drill.service"), &unit);
        for f in SHIPPED_DRILL_FILES {
            file(&rel.join(f), if f == changed { version } else { "v1" });
        }
    }
    let rel = w.cfg.releases.join(A);
    let m = Manifest {
        commit: A.into(),
        built: None,
        repo: None,
        entries: Manifest::scan(&rel).unwrap(),
    };
    fs::write(rel.join("MANIFEST"), m.render()).unwrap();
    std::os::unix::fs::symlink(&prev, w.cfg.releases.join("current")).unwrap();
    file(&w.cfg.unit_dir.join("lc-backup-drill.service"), &unit);
    let sc = FakeSystemctl::new(w.cfg.unit_dir.clone());
    let out = activate_with(&w, &sc).unwrap();
    assert_eq!(
        sc.starts.borrow().len(),
        out.started.len(),
        "{:?}",
        out.started
    );
    out.started
}

#[test_id(tdtn3bw)]
#[test]
fn the_restore_verbs_live_in_the_file_the_drill_unit_lists_and_the_shipper_thread_in_the_one_it_does_not(
) {
    let root = spira_config::resolve::checkout_root_for_process().unwrap();
    let unit = fs::read_to_string(root.join("systemd/lc-backup-drill.service")).unwrap();
    let listed = units::start_when_changed(&unit);
    let src = |f: &str| fs::read_to_string(root.join(f)).unwrap();
    let restore = "spira-lc/src/restore.rs";
    let shipper = "spira-lc/src/durability.rs";
    assert!(listed.iter().any(|p| p == restore) && !listed.iter().any(|p| p == shipper));
    for verb in [
        "fn admin_restore",
        "fn admin_drill",
        "fn admin_dolt_assemble",
    ] {
        assert!(src(restore).contains(verb), "{verb} is not in {restore}");
        assert!(!src(shipper).contains(verb), "{verb} is in {shipper}");
    }
    for plumbing in ["fn tick", "struct Shipping"] {
        assert!(
            src(shipper).contains(plumbing),
            "{plumbing} is not in {shipper}"
        );
    }
}

#[test_id(tdtn3bu)]
#[test]
fn a_change_to_the_shippers_plumbing_starts_no_drill_in_the_shipped_unit() {
    let started = started_by_a_change_to_shipped("spira-lc/src/durability.rs");
    assert!(started.is_empty(), "{started:?}");
}

#[test_id(tdtn3bv)]
#[test]
fn a_change_to_what_the_drill_or_restore_runs_starts_the_drill_in_the_shipped_unit() {
    for (path, named) in [
        ("spira-lc/src/restore.rs", "spira-lc/src/restore.rs"),
        ("spira/lc-backup.sh", "spira/lc-backup.sh"),
        (
            "state-store-sqlite/src/durability/ship.rs",
            "state-store-sqlite/src/durability/",
        ),
        (
            "state-store-sqlite/src/migrations.rs",
            "state-store-sqlite/src/migrations.rs",
        ),
    ] {
        let started = started_by_a_change_to_shipped(path);
        assert!(
            started.len() == 1
                && started[0].starts_with("lc-backup-drill.service")
                && started[0].contains(&format!("{named} changed")),
            "{path}: {started:?}"
        );
    }
}

#[test_id(t76q7h5)]
#[test]
fn start_when_changed_lists_the_paths_of_the_key_and_nothing_else() {
    assert_eq!(
        units::start_when_changed(DRILL_UNIT),
        ["spira/lc-backup.sh", "state-store-sqlite/src/durability/"]
    );
    assert!(units::start_when_changed("[Unit]\nX-Spira-Other=x\n").is_empty());
}

#[test_id(t8dtw9i)]
#[test]
fn the_drill_unit_runs_after_a_fresh_backup_and_names_live_trigger_paths() {
    let root = spira_config::resolve::checkout_root_for_process().unwrap();
    let text = fs::read_to_string(root.join("systemd/lc-backup-drill.service")).unwrap();
    let key = |k: &str| {
        text.lines()
            .find_map(|l| l.strip_prefix(k))
            .unwrap_or_default()
            .to_string()
    };
    assert!(
        key("Wants=")
            .split_whitespace()
            .any(|u| u == "lc-backup.service"),
        "{text}"
    );
    assert!(
        key("After=")
            .split_whitespace()
            .any(|u| u == "lc-backup.service"),
        "{text}"
    );
    let paths = units::start_when_changed(&text);
    assert!(!paths.is_empty(), "the key is absent");
    for p in paths {
        assert!(root.join(&p).exists(), "{p} does not exist in the tree");
    }
}

#[test_id(t1h85k8)]
#[test]
fn the_trees_delta_loads_and_replaces_the_backup_age_and_database_defaults() {
    let spira = spira_config::resolve::checkout_root_for_process()
        .unwrap()
        .join("spira");
    let text = spira_config::delta::delta_text(&spira)
        .unwrap()
        .expect("the tree ships a delta");
    let delta = crate::config_delta::Delta::parse(&text).unwrap();
    assert_eq!(
        delta
            .replaced
            .get("spira.lc_backup_max_age")
            .and_then(|v| v.as_integer()),
        Some(50_400)
    );
    assert_eq!(
        delta
            .replaced
            .get("spira.lc_backup_db")
            .and_then(|v| v.as_str()),
        Some("spira")
    );
}

#[test_id(tqqpp8f)]
#[test]
fn the_trees_delta_gives_the_runtime_overrides_backstop_the_registry_default() {
    let root = spira_config::resolve::checkout_root_for_process().unwrap();
    let text = spira_config::delta::delta_text(&root.join("spira"))
        .unwrap()
        .expect("the tree ships a delta");
    let delta = crate::config_delta::Delta::parse(&text).unwrap();
    let reg = spira_config::registry::Registry::load(&root.join("spira")).unwrap();
    let default = reg
        .by_field("runtime_overrides_secs")
        .unwrap()
        .default_expr()
        .unwrap()
        .trim()
        .parse::<i64>()
        .unwrap();
    assert_eq!(
        delta.added["spira.runtime_overrides_secs"].as_integer(),
        Some(default)
    );
}

#[test_id(t9c70ma)]
#[test]
fn activation_writes_the_runtime_overrides_backstop_only_where_the_config_lacks_it() {
    let root = spira_config::resolve::checkout_root_for_process().unwrap();
    let text = spira_config::delta::delta_text(&root.join("spira"))
        .unwrap()
        .unwrap();
    let delta = crate::config_delta::Delta::parse(&text).unwrap();
    let run = |live: &str| {
        let live: toml::Table = live.parse().unwrap();
        config_delta::apply(std::slice::from_ref(&live), &delta, &[], true)
            .unwrap()
            .1[0]["spira"]["runtime_overrides_secs"]
            .as_integer()
    };
    assert_eq!(run("[spira]\nruntime_overrides_secs = 60\n"), Some(60));
    assert_eq!(run("[spira]\n"), Some(3600));
}

#[test_id(t26g6e6)]
#[test]
fn a_release_ships_the_installed_units_its_templates_make_and_no_other() {
    let w = World::with_git(FakeGit::default());
    let rel = w.cfg.releases.join(A);
    file(&rel.join("systemd/spira-runtime.service"), SVC);
    file(&rel.join("systemd/shared.service"), SHARED);
    assert!(units::is_shipped_by(
        &rel,
        "prod",
        "spira-runtime-prod.service"
    ));
    assert!(units::is_shipped_by(&rel, "prod", "shared.service"));
    assert!(!units::is_shipped_by(
        &rel,
        "prod",
        "spira-run-landing_2dstart-landing.service"
    ));
    assert!(!units::is_shipped_by(
        &rel,
        "other",
        "spira-runtime-prod.service"
    ));
}

fn verify_symbol_problems(lc: &[u8]) -> Vec<String> {
    let w = World::with_git(FakeGit::default());
    let rel = w.cfg.releases.join(A);
    fs::create_dir_all(rel.join("bin")).unwrap();
    fs::write(rel.join("bin/spira-lc"), lc).unwrap();
    let m = Manifest {
        commit: A.into(),
        built: None,
        repo: None,
        entries: Manifest::scan(&rel).unwrap(),
    };
    fs::write(rel.join("MANIFEST"), m.render()).unwrap();
    let o = verify::VerifyOpts {
        pre_activate: false,
        system_dirs: vec![],
        clean_worker: None,
        nix: &FakeNix::default(),
    };
    verify::verify(&w.cfg, A, &o)
        .unwrap()
        .into_iter()
        .filter(|p| p.starts_with("bin/spira-lc"))
        .collect()
}

#[test_id(t4nqf84)]
#[test]
fn verify_refuses_a_spira_lc_whose_function_names_are_stripped() {
    let p = verify_symbol_problems(&crate::symbols::tests::elf_image(&[], false));
    assert!(p.iter().any(|p| p.contains("bin/spira-lc")), "{p:?}");
    let p = verify_symbol_problems(&crate::symbols::tests::elf_image(&["sqlite3_step"], false));
    assert!(p.iter().any(|p| p.contains("spira_lc::")), "{p:?}");
}

#[test_id(tnskqvr)]
#[test]
fn verify_accepts_a_spira_lc_that_keeps_its_function_names() {
    let p = verify_symbol_problems(&crate::symbols::tests::elf_image(
        &["_RNCNvCsiVYX3EDehpB_8spira_lc4mains0_0B3_", "sqlite3_step"],
        false,
    ));
    assert_eq!(p, Vec::<String>::new());
}

// ---------------------------------------------------------------- a failed unit's own last line

fn world_activating_a_logging_unit(log: &Path) -> World {
    let w = world_activating_a_changed_unit();
    let text = format!("{NEW_UNIT}StandardError=append:{}\n", log.display());
    file(
        &w.cfg.releases.join(A).join("systemd/spira-tool.service"),
        &text,
    );
    let entries = Manifest::scan(&w.cfg.releases.join(A)).unwrap();
    let m = Manifest {
        commit: A.into(),
        built: None,
        repo: None,
        entries,
    };
    fs::write(w.cfg.releases.join(A).join("MANIFEST"), m.render()).unwrap();
    w
}

fn append_to(log: PathBuf, line: &'static str) -> Box<dyn Fn() -> String> {
    Box::new(move || {
        use std::io::Write;
        fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&log)
            .unwrap()
            .write_all(line.as_bytes())
            .unwrap();
        String::new()
    })
}

#[test_id(t9oepx2)]
#[test]
fn a_unit_whose_restart_fails_is_named_with_the_last_line_it_wrote_to_its_own_log() {
    let d = TempDir::new("own-log");
    let log = d.path().join("u.log");
    fs::write(&log, "written before the restart\n").unwrap();
    let w = world_activating_a_logging_unit(&log);
    let mut sc = FakeSystemctl::new(w.cfg.unit_dir.clone());
    sc.restart_fails.insert("spira-tool-prod.service".into());
    sc.on_restart = Some(append_to(
        log.clone(),
        "boot: first\nboot: store not answering\n",
    ));
    let e = activate_with(&w, &sc).unwrap_err();
    assert!(
        e.contains("simulated restart failure — its own last line: \"boot: store not answering\""),
        "{e}"
    );
    assert!(
        !e.contains("written before the restart") && !e.contains("boot: first"),
        "{e}"
    );
}

#[test_id(tzxnylj)]
#[test]
fn a_unit_that_did_not_come_up_is_named_with_the_last_line_it_wrote_to_its_own_log() {
    let d = TempDir::new("own-log");
    let log = d.path().join("u.log");
    let w = world_activating_a_logging_unit(&log);
    let mut sc = FakeSystemctl::new(w.cfg.unit_dir.clone());
    sc.slow_starts
        .borrow_mut()
        .insert("spira-tool-prod.service".into(), usize::MAX);
    sc.on_restart = Some(append_to(log, "boot: still waiting\n"));
    let e = activate_reading_within(
        &w,
        &sc,
        &FakeReads::serving(),
        Duration::from_millis(50),
        Duration::from_millis(50),
    )
    .unwrap_err();
    assert!(
        e.contains("did not come up") && e.contains("its own last line: \"boot: still waiting\""),
        "{e}"
    );
}

#[test_id(t6yst8l)]
#[test]
fn a_unit_that_did_not_stay_up_is_named_with_the_last_line_it_wrote_to_its_own_log() {
    let d = TempDir::new("own-log");
    let log = d.path().join("u.log");
    let w = world_activating_a_logging_unit(&log);
    let mut sc = FakeSystemctl::new(w.cfg.unit_dir.clone());
    sc.on_restart = Some(append_to(log, "died: out of memory\n"));
    sc.exits_after
        .borrow_mut()
        .insert("spira-tool-prod.service".into(), 2);
    let e = activate_with(&w, &sc).unwrap_err();
    assert!(
        e.contains("did not stay up") && e.contains("its own last line: \"died: out of memory\""),
        "{e}"
    );
}

#[test_id(tnolcdn)]
#[test]
fn a_restarted_unit_whose_start_job_ends_failed_is_named_with_its_last_line_and_rolled_back() {
    let d = TempDir::new("own-log");
    let log = d.path().join("u.log");
    let w = world_activating_a_logging_unit(&log);
    let mut sc = FakeSystemctl::new(w.cfg.unit_dir.clone());
    sc.poison = Some("new".into());
    sc.on_restart = Some(append_to(
        log,
        "cannot create rule: UID is longer than 40 symbols\n",
    ));
    let e = activate_with(&w, &sc).unwrap_err();
    assert!(
        e.contains("spira-tool-prod.service") && e.contains("did not come up"),
        "{e}"
    );
    assert!(
        e.contains("its own last line: \"cannot create rule: UID is longer than 40 symbols\"")
            && e.contains("rolled back"),
        "{e}"
    );
    assert_eq!(
        fs::read_to_string(w.cfg.unit_dir.join("spira-tool-prod.service")).unwrap(),
        OLD_UNIT
    );
    assert!(
        !w.cfg.releases.join("current").exists(),
        "current is put back"
    );
}

#[test_id(t1tblnu)]
#[test]
fn a_failed_unit_whose_log_got_nothing_after_its_restart_says_so() {
    let d = TempDir::new("own-log");
    let log = d.path().join("u.log");
    fs::write(&log, "old line\n").unwrap();
    let w = world_activating_a_logging_unit(&log);
    let mut sc = FakeSystemctl::new(w.cfg.unit_dir.clone());
    sc.restart_fails.insert("spira-tool-prod.service".into());
    let e = activate_with(&w, &sc).unwrap_err();
    assert!(
        e.contains(&format!(
            "its own log {} got no line after its restart",
            log.display()
        )),
        "{e}"
    );
    assert!(!e.contains("old line"), "{e}");
}

#[test_id(taggpux)]
#[test]
fn a_failed_unit_with_no_append_log_reports_the_line_it_always_did() {
    let w = world_activating_a_changed_unit();
    let mut sc = FakeSystemctl::new(w.cfg.unit_dir.clone());
    sc.restart_fails.insert("spira-tool-prod.service".into());
    let e = activate_with(&w, &sc).unwrap_err();
    assert!(
        e.contains("simulated restart failure") && !e.contains("its own"),
        "{e}"
    );
}

#[test_id(t0yav2u)]
#[test]
fn an_over_long_last_line_is_cut_to_300_characters() {
    let d = TempDir::new("own-log");
    let log = d.path().join("u.log");
    let w = world_activating_a_logging_unit(&log);
    let mut sc = FakeSystemctl::new(w.cfg.unit_dir.clone());
    sc.restart_fails.insert("spira-tool-prod.service".into());
    let long = log.clone();
    sc.on_restart = Some(Box::new(move || {
        fs::write(&long, format!("{}\n", "x".repeat(900))).unwrap();
        String::new()
    }));
    let e = activate_with(&w, &sc).unwrap_err();
    assert!(
        e.contains(&format!("last line: \"{}\"", "x".repeat(300))) && !e.contains(&"x".repeat(301)),
        "{e}"
    );
}

#[test_id(t0ph2e0)]
#[test]
fn a_log_truncated_after_the_mark_is_read_from_its_start() {
    let d = TempDir::new("own-log");
    let log = d.path().join("u.log");
    fs::write(
        &log,
        "old line that is longer than what the restart writes\n".repeat(4),
    )
    .unwrap();
    let w = world_activating_a_logging_unit(&log);
    let mut sc = FakeSystemctl::new(w.cfg.unit_dir.clone());
    sc.restart_fails.insert("spira-tool-prod.service".into());
    let rotated = log.clone();
    sc.on_restart = Some(Box::new(move || {
        fs::write(&rotated, "fresh\n").unwrap();
        String::new()
    }));
    let e = activate_with(&w, &sc).unwrap_err();
    assert!(e.contains("its own last line: \"fresh\""), "{e}");
}

#[test_id(thc4r22)]
#[test]
fn a_unit_with_only_a_standard_output_append_log_is_named_with_its_last_line() {
    let d = TempDir::new("own-log");
    let log = d.path().join("u.log");
    let w = world_activating_a_logging_unit(&log);
    let text = format!("{NEW_UNIT}StandardOutput=append:{}\n", log.display());
    file(
        &w.cfg.releases.join(A).join("systemd/spira-tool.service"),
        &text,
    );
    let entries = Manifest::scan(&w.cfg.releases.join(A)).unwrap();
    fs::write(
        w.cfg.releases.join(A).join("MANIFEST"),
        Manifest {
            commit: A.into(),
            built: None,
            repo: None,
            entries,
        }
        .render(),
    )
    .unwrap();
    let mut sc = FakeSystemctl::new(w.cfg.unit_dir.clone());
    sc.restart_fails.insert("spira-tool-prod.service".into());
    sc.on_restart = Some(append_to(log, "out: refused\n"));
    let e = activate_with(&w, &sc).unwrap_err();
    assert!(e.contains("its own last line: \"out: refused\""), "{e}");
}

/// Release `A` shipping new templates for `a-early`, `lc-serve` and `spira-runtime`, each over an old installed copy.
fn world_activating_the_store_server_among_others() -> World {
    let w = World::with_git(FakeGit::default());
    let rel = w.cfg.releases.join(A);
    for n in [
        "a-early.service",
        "lc-serve.service",
        "spira-runtime.service",
    ] {
        file(&rel.join("systemd").join(n), NEW_UNIT);
    }
    let m = Manifest {
        commit: A.into(),
        built: None,
        repo: None,
        entries: Manifest::scan(&rel).unwrap(),
    };
    fs::write(rel.join("MANIFEST"), m.render()).unwrap();
    for n in [
        "a-early.service",
        "lc-serve.service",
        "spira-runtime-prod.service",
    ] {
        file(&w.cfg.unit_dir.join(n), OLD_UNIT);
    }
    w
}

fn run_the_three(sc: &FakeSystemctl) {
    for n in [
        "a-early.service",
        "lc-serve.service",
        "spira-runtime-prod.service",
    ] {
        sc.states.borrow_mut().insert(
            n.into(),
            UnitState {
                active: "active".into(),
                result: "success".into(),
                kind: "simple".into(),
            },
        );
    }
}

#[test_id(td9sikc)]
#[test]
fn an_activation_restarts_the_store_server_before_every_other_unit() {
    let w = world_activating_the_store_server_among_others();
    let sc = FakeSystemctl::new(w.cfg.unit_dir.clone());
    run_the_three(&sc);
    activate_with(&w, &sc).unwrap();
    let restarts = sc.restarts.borrow().clone();
    assert_eq!(
        restarts.first().map(String::as_str),
        Some("lc-serve.service"),
        "{restarts:?}"
    );
    assert!(
        restarts.contains(&"a-early.service".to_string())
            && restarts.contains(&"spira-runtime-prod.service".to_string()),
        "{restarts:?}"
    );
}

#[test_id(tqr8s7c)]
#[test]
fn a_store_server_restart_that_fails_names_its_start_bound_and_is_rolled_back() {
    let w = world_activating_the_store_server_among_others();
    let mut sc = FakeSystemctl::new(w.cfg.unit_dir.clone());
    run_the_three(&sc);
    sc.restart_fails.insert("lc-serve.service".into());
    sc.start_budgets.insert(
        "lc-serve.service".into(),
        std::time::Duration::from_secs(600),
    );
    let e = activate_with(&w, &sc).unwrap_err();
    assert!(e.contains("TimeoutStartSec=600s"), "{e}");
    assert!(e.contains("rolled back"), "{e}");
}

#[test_id(tvz55xh)]
#[test]
fn a_store_server_restart_that_fails_with_no_known_bound_gives_the_bare_error() {
    let w = world_activating_the_store_server_among_others();
    let mut sc = FakeSystemctl::new(w.cfg.unit_dir.clone());
    run_the_three(&sc);
    sc.restart_fails.insert("lc-serve.service".into());
    let e = activate_with(&w, &sc).unwrap_err();
    assert!(
        e.contains("lc-serve.service: simulated restart failure") && !e.contains("TimeoutStartSec"),
        "{e}"
    );
}

#[test_id(t0pih7i)]
#[test]
fn the_shipped_store_server_unit_is_notify_with_a_finite_start_bound() {
    let t = shipped_unit("lc-serve.service");
    assert!(
        t.lines().any(|l| l == "Type=notify") && t.lines().any(|l| l == "NotifyAccess=main"),
        "{t}"
    );
    let bound = t
        .lines()
        .find_map(|l| l.strip_prefix("TimeoutStartSec="))
        .expect("TimeoutStartSec");
    assert!(bound.parse::<u64>().is_ok_and(|n| n > 0), "{bound}");
}

// ---------------------------------------------------------------- verify: runtime dependencies from files

fn dep_row(name: &str, version_min: &str) -> String {
    format!("[[dep]]\nname = \"{name}\"\ntier = \"runtime\"\nversion_min = \"{version_min}\"\nversion_probe = \"{name} --version\"\n")
}

fn deps_problems(rel: &Path, path: &str) -> Vec<String> {
    crate::deps_check::problems(rel, path, crate::deps_check::SpiraEnv::Installed)
}

fn stub(path: &Path, body: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    testkit::write_exe(path, body);
}

#[test_id(tbmnuzu)]
#[test]
fn verify_names_a_runtime_program_missing_from_the_release_path_as_a_deps_problem() {
    let w = World::with_git(FakeGit::default());
    let rel = w.cfg.releases.join(A);
    file(
        &rel.join("spira/deps.toml"),
        &dep_row("spira-no-such-runtime-program", ""),
    );
    let m = Manifest {
        commit: A.into(),
        built: None,
        repo: None,
        entries: Manifest::scan(&rel).unwrap(),
    };
    fs::write(rel.join("MANIFEST"), m.render()).unwrap();
    let o = verify::VerifyOpts {
        pre_activate: true,
        system_dirs: vec![],
        clean_worker: None,
        nix: &FakeNix::default(),
    };
    let p = verify::verify(&w.cfg, A, &o).unwrap();
    assert!(
        p.iter()
            .any(|p| p.starts_with("deps: spira-no-such-runtime-program:")),
        "{p:?}"
    );
    stub(
        &rel.join("bin/spira-no-such-runtime-program"),
        "#!/bin/sh\n",
    );
    let m = Manifest {
        commit: A.into(),
        built: None,
        repo: None,
        entries: Manifest::scan(&rel).unwrap(),
    };
    fs::write(rel.join("MANIFEST"), m.render()).unwrap();
    let o = verify::VerifyOpts {
        pre_activate: true,
        system_dirs: vec![],
        clean_worker: None,
        nix: &FakeNix::default(),
    };
    let p = verify::verify(&w.cfg, A, &o).unwrap();
    assert!(
        !p.iter().any(|p| p.starts_with("deps:")),
        "a program on the release's own bin resolves: {p:?}"
    );
    let o = verify::VerifyOpts {
        pre_activate: false,
        system_dirs: vec![],
        clean_worker: None,
        nix: &FakeNix::default(),
    };
    let p = verify::verify(&w.cfg, A, &o).unwrap();
    assert!(
        !p.iter().any(|p| p.starts_with("deps:")),
        "--no-pre-activate skips the check: {p:?}"
    );
}

#[test_id(t5aaqcy)]
#[test]
fn the_shipped_manifest_verifies_on_a_path_with_no_bd() {
    let text = fs::read_to_string(
        spira_config::resolve::checkout_root_for_process()
            .unwrap()
            .join("spira/deps.toml"),
    )
    .unwrap();
    let d = TempDir::new("deps-no-bd");
    let bin = d.path().join("bin");
    let runtime: Vec<_> = spira_config::deps::parse(&text)
        .unwrap()
        .deps
        .into_iter()
        .filter(|d| d.tier == "runtime")
        .collect();
    assert!(
        runtime.iter().any(|d| d.name == "dolt"),
        "positive control: the shipped manifest loaded"
    );
    for dep in runtime.iter().filter(|d| !d.name.starts_with("bd")) {
        stub(&bin.join(&dep.name), "#!/bin/sh\n");
    }
    let rel = d.path().join("rel");
    file(&rel.join("spira/deps.toml"), &text);
    assert_eq!(
        deps_problems(&rel, &bin.display().to_string()),
        Vec::<String>::new()
    );
}

const ENV_PROG: &str = "spira-no-such-env-program";

/// Verifies release A, a flake release whose `spira-env` row names [`ENV_PROG`], plus any
/// `more_rows`, with `nix`, over an installed env on verify's PATH that ships `installed`. Asserts that verify
/// left the installed env alone, and returns its `deps:` problems.
fn verify_a_flake_release(nix: FakeNix, installed: &[&str], more_rows: &str) -> Vec<String> {
    let w = World::with_git(FakeGit::default());
    let held = installed_env(&w, "installed-spira-env");
    for prog in installed {
        stub(&held.join("bin").join(prog), "#!/bin/sh\n");
    }
    let linked = fs::read_link(env_link(&w)).unwrap();
    let rel = w.cfg.releases.join(A);
    file(
        &rel.join("spira/deps.toml"),
        &format!(
            "{}provider = \"spira-env\"\n{more_rows}",
            dep_row(ENV_PROG, "")
        ),
    );
    release_gains(&w, A, &FLAKE);
    let nix = FakeNix {
        store: w._sb.p().join("store"),
        ..nix
    };

    let o = verify::VerifyOpts {
        pre_activate: true,
        system_dirs: vec![],
        clean_worker: None,
        nix: &nix,
    };
    let p = verify::verify(&w.cfg, A, &o).unwrap();

    assert_eq!(
        fs::read_link(env_link(&w)).unwrap(),
        linked,
        "the installed env link moved"
    );
    assert!(!home_of(&w).join(spira_config::SPIRA_ENV_PREV_REL).exists());
    let log = nix.log.borrow();
    let [NixCall::Build { target, out, .. }] = &log[..] else {
        panic!("want one build and no root: {log:?}")
    };
    assert_eq!(target, &spira_env::target(&rel, false));
    assert_ne!(out, &env_link(&w));
    assert!(
        fs::symlink_metadata(out).is_err() && !out.parent().unwrap().exists(),
        "the scratch link is left: {}",
        out.display()
    );
    p.into_iter().filter(|p| p.starts_with("deps:")).collect()
}

#[test_id(t4962w5)]
#[test]
fn verify_finds_a_spira_env_program_only_the_releases_own_flake_ships() {
    let p = verify_a_flake_release(
        FakeNix {
            provides: vec![ENV_PROG],
            ..FakeNix::default()
        },
        &[],
        "",
    );
    assert_eq!(p, Vec::<String>::new());
}

#[test_id(ta4x16z)]
#[test]
fn verify_refuses_a_spira_env_program_the_releases_flake_drops_though_the_installed_env_has_it() {
    let p = verify_a_flake_release(FakeNix::default(), &[ENV_PROG], "");
    assert!(
        p.len() == 1 && p[0].starts_with(&format!("deps: {ENV_PROG}:")),
        "{p:?}"
    );
}

#[test_id(tv1gevw)]
#[test]
fn verify_reports_a_spira_env_that_does_not_build_as_one_problem_in_nixs_words() {
    let p = verify_a_flake_release(
        FakeNix {
            fails: Some("attribute 'spira-env' missing"),
            ..FakeNix::default()
        },
        &[],
        "",
    );
    assert_eq!(
        p,
        vec![
            "deps: cannot build the release's spira-env: attribute 'spira-env' missing".to_string()
        ]
    );
}

#[test_id(ts2irlh)]
#[test]
fn verify_judges_a_flake_releases_other_rows_on_its_path_whether_or_not_the_env_builds() {
    const HOST_PROG: &str = "spira-no-such-host-program";
    let host_row = dep_row(HOST_PROG, "");
    let built = FakeNix {
        provides: vec![ENV_PROG],
        ..FakeNix::default()
    };
    assert_eq!(
        verify_a_flake_release(built, &[HOST_PROG], &host_row),
        Vec::<String>::new()
    );
    let broken = FakeNix {
        fails: Some("boom"),
        ..FakeNix::default()
    };
    let p = verify_a_flake_release(broken, &[], &host_row);
    assert!(
        p.len() == 2 && p[1].starts_with(&format!("deps: {HOST_PROG}: not on PATH")),
        "{p:?}"
    );
}

#[test_id(tyq957n)]
#[test]
fn a_spira_env_program_below_version_min_in_the_built_env_points_at_the_flake() {
    let d = TempDir::new("deps-built-version");
    let bin = d.path().join("store/abc123-slowtool-1.4.2/bin");
    stub(&bin.join("slowtool"), "#!/bin/sh\n");
    let rel = d.path().join("rel");
    file(
        &rel.join("spira/deps.toml"),
        &format!("{}provider = \"spira-env\"\n", dep_row("slowtool", "1.10")),
    );
    let p = crate::deps_check::problems(&rel, "", crate::deps_check::SpiraEnv::Built(&bin));
    assert!(
        p.len() == 1
            && p[0].contains("1.4.2")
            && p[0].contains("flake.lock")
            && !p[0].contains("spira.path"),
        "{p:?}"
    );
}

#[test_id(tx2oupg)]
#[test]
fn verify_without_pre_activate_calls_no_nix_for_a_flake_release() {
    let w = World::with_git(FakeGit::default());
    file(
        &w.cfg.releases.join(A).join("spira/deps.toml"),
        &dep_row(ENV_PROG, ""),
    );
    release_gains(&w, A, &FLAKE);
    let nix = FakeNix::default();
    let o = verify::VerifyOpts {
        pre_activate: false,
        system_dirs: vec![],
        clean_worker: None,
        nix: &nix,
    };
    let p = verify::verify(&w.cfg, A, &o).unwrap();
    assert!(!p.iter().any(|p| p.starts_with("deps:")), "{p:?}");
    assert_eq!(*nix.log.borrow(), Vec::<NixCall>::new());
}

#[test_id(tfmpvdw)]
#[test]
fn verify_finds_a_spira_env_program_in_the_env_bin_without_a_link_or_a_tail() {
    let w = World::with_git(FakeGit::default());
    let prog = "spira-no-such-env-program";
    let rel = w.cfg.releases.join(A);
    file(
        &rel.join("spira/deps.toml"),
        &format!("{}provider = \"spira-env\"\n", dep_row(prog, "")),
    );
    let m = Manifest {
        commit: A.into(),
        built: None,
        repo: None,
        entries: Manifest::scan(&rel).unwrap(),
    };
    fs::write(rel.join("MANIFEST"), m.render()).unwrap();
    let home = w.cfg.home().unwrap();
    let in_env = PathBuf::from(spira_config::spira_env_bin(&home.display().to_string())).join(prog);
    stub(&in_env, "#!/bin/sh\n");
    let o = verify::VerifyOpts {
        pre_activate: true,
        system_dirs: vec![],
        clean_worker: None,
        nix: &FakeNix::default(),
    };
    let p = verify::verify(&w.cfg, A, &o).unwrap();
    assert!(!p.iter().any(|p| p.starts_with("deps:")), "{p:?}");
    fs::remove_file(&in_env).unwrap();
    let p = verify::verify(&w.cfg, A, &o).unwrap();
    assert!(
        p.iter().any(|p| p.starts_with(&format!("deps: {prog}:"))),
        "{p:?}"
    );
}

#[test_id(tqeytds)]
#[test]
fn the_shipped_pre_activate_script_starts_no_version_probe() {
    let script = spira_config::resolve::checkout_root_for_process()
        .unwrap()
        .join("spira/pre-activate.sh");
    let text = fs::read_to_string(&script).unwrap();
    assert!(
        text.contains("check_store"),
        "positive control: this is the script that runs"
    );
    assert!(!text.contains("version_probe"), "{}", script.display());
}

// The subject is the shipped script itself, so these tests spawn it: no in-process caller
// exists. Everything it calls is a stub inside the fixture release or on its PATH.
struct PreActivateRun {
    code: Option<i32>,
    out: String,
    err: String,
    seen: String,
}

fn run_pre_activate(
    tag: &str,
    layers: &[(&str, &str)],
    spec: impl Fn(&Path) -> String,
) -> (PreActivateRun, TempDir) {
    let d = TempDir::new(tag);
    let root = d.path().to_path_buf();
    let rel = root.join("rel");
    let record = root.join("record");
    let script = spira_config::resolve::checkout_root_for_process()
        .unwrap()
        .join("spira/pre-activate.sh");
    stub(
        &rel.join("bin/spira-config"),
        &format!(
            "#!/bin/sh\nlast=\nfor a; do last=$a; done\necho \"spira-config $*\" >> {}\nIFS=:\nfor f in $last; do grep -q INVALID \"$f\" && {{ echo \"invalid layer $f\"; exit 1; }}; done\nexit 0\n",
            record.display()
        ),
    );
    for b in ["queue", "spira-runtime"] {
        stub(
            &rel.join("bin").join(b),
            &format!(
                "#!/bin/sh\necho \"{b} $SPIRA_TOML\" >> {}\n",
                record.display()
            ),
        );
    }
    stub(&rel.join("bin/units-install"), "#!/bin/sh\nexit 0\n");
    stub(&rel.join("spira/self-test.sh"), "#!/bin/sh\nexit 0\n");
    file(&rel.join("systemd/spira-runtime.service"), "[Service]\n");
    stub(&root.join("path/spira-lc"), "#!/bin/sh\nexit 0\n");
    for (name, body) in layers {
        file(&root.join(name), body);
    }
    let home = root.join("home");
    let xdg = root.join("xdg");
    file(
        &xdg.join("spira").join(spira_config::FILE_NAME),
        "[spira]\n",
    );
    let spec = spec(&root);
    let out = std::process::Command::new("bash")
        .arg(&script)
        .arg(&rel)
        .env_clear()
        .env(
            "PATH",
            format!("{}:/usr/bin:/bin", root.join("path").display()),
        )
        .env("HOME", &home)
        .env("XDG_CONFIG_HOME", &xdg)
        .env("SPIRA_TOML", &spec)
        .output()
        .unwrap();
    let r = PreActivateRun {
        code: out.status.code(),
        out: String::from_utf8_lossy(&out.stdout).into(),
        err: String::from_utf8_lossy(&out.stderr).into(),
        seen: fs::read_to_string(&record).unwrap_or_default(),
    };
    (r, d)
}

fn layered(root: &Path) -> String {
    format!(
        "{}:{}",
        root.join("base.toml").display(),
        root.join("override.toml").display()
    )
}

#[test_id(t4vav52)]
#[test]
fn pre_activate_checks_config_and_registry_against_a_layered_spec() {
    let (r, d) = run_pre_activate(
        "pa-layered",
        &[("base.toml", "[spira]\n"), ("override.toml", "[spira]\n")],
        layered,
    );
    assert_eq!(r.code, Some(0), "{} {}", r.out, r.err);
    assert!(r.out.contains("pre-activate: ok   config\n"), "{}", r.out);
    assert!(r.out.contains("pre-activate: ok   registry\n"), "{}", r.out);
    assert!(!r.out.contains("nothing to validate"), "{}", r.out);
    let spec = layered(d.path());
    for b in ["queue", "spira-runtime"] {
        assert!(r.seen.contains(&format!("{b} {spec}\n")), "{b}: {}", r.seen);
    }
    for verb in ["validate", "resolve --sh-all"] {
        assert!(
            r.seen
                .lines()
                .any(|l| l.starts_with(&format!("spira-config {verb} ")) && l.ends_with(&spec)),
            "{verb}: {}",
            r.seen
        );
    }
    assert!(!r.seen.contains("xdg"), "{}", r.seen);
}

#[test_id(tp4nh9i)]
#[test]
fn pre_activate_fails_config_when_an_override_layer_is_invalid() {
    let (r, d) = run_pre_activate(
        "pa-invalid",
        &[("base.toml", "[spira]\n"), ("override.toml", "INVALID\n")],
        layered,
    );
    assert_eq!(r.code, Some(1), "{} {}", r.out, r.err);
    assert!(r.err.contains("pre-activate: FAIL config:"), "{}", r.err);
    assert!(
        r.err
            .contains(&d.path().join("override.toml").display().to_string()),
        "{}",
        r.err
    );
    assert!(!r.seen.contains("xdg"), "{}", r.seen);
}

#[test_id(tpufmnk)]
#[test]
fn pre_activate_fails_both_checks_when_a_named_layer_is_missing() {
    let (r, d) = run_pre_activate("pa-missing", &[("base.toml", "[spira]\n")], layered);
    let missing = d.path().join("override.toml").display().to_string();
    assert_eq!(r.code, Some(1), "{} {}", r.out, r.err);
    for check in ["config", "registry"] {
        let line = format!("pre-activate: FAIL {check}:");
        let l = r
            .err
            .lines()
            .find(|l| l.starts_with(&line))
            .unwrap_or_else(|| panic!("{check}: {}", r.err));
        assert!(l.contains(&missing), "{l}");
    }
    assert!(r.seen.is_empty(), "{}", r.seen);
    assert!(
        !r.out.contains("ok   config") && !r.out.contains("ok   registry"),
        "{}",
        r.out
    );
}

#[test_id(t9e2vau)]
#[test]
fn pre_activate_checks_a_single_file_spec_as_before() {
    let (r, d) = run_pre_activate("pa-single", &[("only.toml", "[spira]\n")], |root| {
        root.join("only.toml").display().to_string()
    });
    assert_eq!(r.code, Some(0), "{} {}", r.out, r.err);
    assert!(
        r.out.contains("pre-activate: ok   config\n")
            && r.out.contains("pre-activate: ok   registry\n"),
        "{}",
        r.out
    );
    let spec = d.path().join("only.toml").display().to_string();
    assert!(r.seen.contains(&format!("queue {spec}\n")), "{}", r.seen);
}

#[test_id(tbhmdm1)]
#[test]
fn deps_problems_never_start_the_program_they_resolve() {
    let d = TempDir::new("deps-stub");
    let marker = d.path().join("ran");
    let bin = d.path().join("bin");
    stub(
        &bin.join("slowtool"),
        &format!("#!/bin/sh\nsleep 30\ntouch {}\n", marker.display()),
    );
    let rel = d.path().join("rel");
    file(&rel.join("spira/deps.toml"), &dep_row("slowtool", ""));
    assert_eq!(
        deps_problems(&rel, &bin.display().to_string()),
        Vec::<String>::new()
    );
    assert!(!marker.exists());
}

#[test_id(th3nb25)]
#[test]
fn deps_problems_judge_version_min_by_the_store_directory_name() {
    let d = TempDir::new("deps-store");
    let store = d.path().join("store/abc123-slowtool-1.4.2");
    stub(&store.join("bin/slowtool"), "#!/bin/sh\n");
    let bin = d.path().join("bin");
    fs::create_dir_all(&bin).unwrap();
    std::os::unix::fs::symlink(store.join("bin/slowtool"), bin.join("slowtool")).unwrap();
    let path = bin.display().to_string();
    let rel = d.path().join("rel");
    file(&rel.join("spira/deps.toml"), &dep_row("slowtool", "1.4"));
    assert_eq!(deps_problems(&rel, &path), Vec::<String>::new());
    file(&rel.join("spira/deps.toml"), &dep_row("slowtool", "1.10"));
    let p = deps_problems(&rel, &path);
    assert!(
        p.len() == 1
            && p[0].starts_with("deps: slowtool:")
            && p[0].contains("1.4.2")
            && p[0].contains("spira.path"),
        "{p:?}"
    );
    let plain = d.path().join("plain");
    stub(&plain.join("slowtool"), "#!/bin/sh\n");
    let p = deps_problems(&rel, &plain.display().to_string());
    assert!(
        p.len() == 1 && p[0].contains(&plain.join("slowtool").display().to_string()),
        "no recorded version names the path: {p:?}"
    );
}

#[test_id(t74h76i)]
#[test]
fn deps_problems_refuse_a_dangling_link_and_an_unparseable_manifest() {
    let d = TempDir::new("deps-bad");
    let bin = d.path().join("bin");
    fs::create_dir_all(&bin).unwrap();
    std::os::unix::fs::symlink(d.path().join("gone"), bin.join("slowtool")).unwrap();
    let rel = d.path().join("rel");
    file(&rel.join("spira/deps.toml"), &dep_row("slowtool", ""));
    let p = deps_problems(&rel, &bin.display().to_string());
    assert!(p.len() == 1 && p[0].starts_with("deps: slowtool:"), "{p:?}");
    file(&rel.join("spira/deps.toml"), "[[dep\n");
    assert_eq!(deps_problems(&rel, &bin.display().to_string()).len(), 1);
    assert_eq!(
        deps_problems(&d.path().join("none"), "").len(),
        1,
        "unreadable is a problem"
    );
}

// ---------------------------------------------------------------- spira-env

/// One nix call, with how the installed unit and `current` stood when it was made.
#[derive(Debug, Clone, PartialEq, Eq)]
enum NixCall {
    Build {
        target: String,
        out: PathBuf,
        unit: String,
        current: Option<String>,
    },
    AddRoot {
        root: PathBuf,
        store_path: PathBuf,
    },
}

/// A nix that "builds" by linking `out` to a directory named for the target's release.
#[derive(Default)]
struct FakeNix {
    store: PathBuf,
    unit: PathBuf,
    current: PathBuf,
    fails: Option<&'static str>,
    root_fails: bool,
    /// Executables each built env ships in its `bin/`.
    provides: Vec<&'static str>,
    /// A failing root also leaves the env link impossible to repoint.
    restore_blocked: Option<PathBuf>,
    log: RefCell<Vec<NixCall>>,
}

impl FakeNix {
    fn watching(w: &World) -> FakeNix {
        FakeNix {
            store: w._sb.p().join("store"),
            unit: w.cfg.unit_dir.join("spira-tool-prod.service"),
            current: w.cfg.releases.join("current"),
            ..FakeNix::default()
        }
    }
    fn store_path(&self, release: &str) -> PathBuf {
        self.store.join(format!("{release}-spira-env"))
    }
}

impl spira_env::Nix for FakeNix {
    fn build(&self, target: &str, out: &Path) -> Result<(), String> {
        self.log.borrow_mut().push(NixCall::Build {
            target: target.into(),
            out: out.into(),
            unit: fs::read_to_string(&self.unit).unwrap_or_default(),
            current: fs::read_link(&self.current)
                .ok()
                .map(|t| t.display().to_string()),
        });
        if let Some(e) = self.fails {
            return Err(e.into());
        }
        let release = target
            .trim_end_matches("#spira-env")
            .rsplit('/')
            .next()
            .unwrap();
        let dest = self.store_path(release);
        fs::create_dir_all(&dest).unwrap();
        for prog in &self.provides {
            stub(&dest.join("bin").join(prog), "#!/bin/sh\n");
        }
        fsutil::atomic_symlink(out, &dest.display().to_string())
    }
    fn add_root(&self, root: &Path, store_path: &Path) -> Result<(), String> {
        self.log.borrow_mut().push(NixCall::AddRoot {
            root: root.into(),
            store_path: store_path.into(),
        });
        if let Some(link) = &self.restore_blocked {
            // A directory where the atomic swap writes its temporary link.
            fs::create_dir_all(
                link.with_file_name(format!(".spira-env.new.{}", std::process::id())),
            )
            .unwrap();
        }
        if self.root_fails {
            return Err("no root".into());
        }
        Ok(())
    }
}

fn home_of(w: &World) -> PathBuf {
    w._sb.p().join("home")
}

fn env_link(w: &World) -> PathBuf {
    home_of(w).join(spira_config::SPIRA_ENV_REL)
}

/// Points the env link at `store/<name>`, as an earlier build left it, and returns that path.
fn installed_env(w: &World, name: &str) -> PathBuf {
    let dest = w._sb.p().join("store").join(name);
    fs::create_dir_all(&dest).unwrap();
    fs::create_dir_all(env_link(w).parent().unwrap()).unwrap();
    fsutil::atomic_symlink(&env_link(w), &dest.display().to_string()).unwrap();
    fs::canonicalize(&dest).unwrap()
}

/// Adds `files` to release `sha` and rewrites its MANIFEST to match.
fn release_gains(w: &World, sha: &str, files: &[&str]) {
    let rel = w.cfg.releases.join(sha);
    for f in files {
        file(&rel.join(f), "{}\n");
    }
    let _ = fs::remove_file(rel.join("MANIFEST"));
    let entries = Manifest::scan(&rel).unwrap();
    let m = Manifest {
        commit: sha.into(),
        built: None,
        repo: None,
        entries,
    };
    fs::write(rel.join("MANIFEST"), m.render()).unwrap();
}

const FLAKE: [&str; 2] = ["flake.nix", "flake.lock"];

fn world_activating_a_flake_release() -> World {
    let w = world_activating_a_changed_unit();
    release_gains(&w, A, &FLAKE);
    w
}

fn ctx_with_nix<'a>(
    w: &'a World,
    sc: &'a FakeSystemctl,
    nix: &'a FakeNix,
    reads: &'a FakeReads,
) -> activate::Ctx<'a> {
    activate::Ctx {
        cfg: &w.cfg,
        reads,
        sc,
        nix,
        git: &w._git,
        repo: None,
        landed_ref: "main".into(),
        adapter: &NoAdapter,
        unit_ensure: &activate::ensure_new_units,
        channel_plugin: &no_channel_plugin,
        world: &no_world,
        settle: Duration::from_millis(10),
        steady: Duration::from_secs(60),
        warm_wait: Duration::from_secs(60),
        warm_pause: Duration::from_millis(1),
        now: &skewed_now,
        report: &|_| {},
        gc: None,
        publisher: &no_broker,
        retained: &|_| Err("this test has no broker".into()),
        downtime: None,
    }
}

fn activate_with_nix(
    w: &World,
    sc: &FakeSystemctl,
    nix: &FakeNix,
) -> Result<activate::Switched, String> {
    activate::activate(&ctx_with_nix(w, sc, nix, &FakeReads::serving()), A, None)
}

fn env_target_of(w: &World, sha: &str) -> String {
    format!(
        "path:{}#spira-env",
        fs::canonicalize(w.cfg.releases.join(sha))
            .unwrap()
            .display()
    )
}

#[test_id(tkuvner)]
#[test]
fn activation_builds_the_releases_env_once_before_a_unit_is_rewritten_or_current_moves() {
    let w = world_activating_a_flake_release();
    let nix = FakeNix::watching(&w);
    activate_with_nix(&w, &FakeSystemctl::new(w.cfg.unit_dir.clone()), &nix).unwrap();
    let want = NixCall::Build {
        target: env_target_of(&w, A),
        out: env_link(&w),
        unit: OLD_UNIT.into(),
        current: None,
    };
    assert_eq!(*nix.log.borrow(), vec![want]);
    assert_eq!(fs::read_link(env_link(&w)).unwrap(), nix.store_path(A));
    assert_eq!(current_of(&w), A);
}

#[test_id(tsmvun5)]
#[test]
fn a_failed_env_build_refuses_activation_with_nothing_changed() {
    let w = world_activating_a_flake_release();
    let before = installed_env(&w, "old-env");
    let nix = FakeNix {
        fails: Some("boom"),
        ..FakeNix::watching(&w)
    };
    let sc = FakeSystemctl::new(w.cfg.unit_dir.clone());
    let e = activate_with_nix(&w, &sc, &nix).unwrap_err();
    assert!(
        e.contains("cannot build spira-env")
            && e.contains(A)
            && e.contains("boom")
            && e.contains("nothing changed"),
        "{e}"
    );
    assert!(!w.cfg.releases.join("current").exists());
    assert_eq!(
        fs::read_to_string(w.cfg.unit_dir.join("spira-tool-prod.service")).unwrap(),
        OLD_UNIT
    );
    assert!(activate::read_history(&w.cfg.state_dir().unwrap())
        .unwrap()
        .is_empty());
    assert_eq!(fs::canonicalize(env_link(&w)).unwrap(), before);
    assert_eq!((*sc.reloads.borrow(), sc.restarts.borrow().len()), (0, 0));
}

#[test_id(tpd80yv)]
#[test]
fn an_activation_undone_at_daemon_reload_puts_the_env_back() {
    let w = world_activating_a_flake_release();
    let before = installed_env(&w, "old-env");
    let sc = FakeSystemctl::new(w.cfg.unit_dir.clone());
    sc.reload_fails_once.set(true);
    let e = activate_with_nix(&w, &sc, &FakeNix::watching(&w)).unwrap_err();
    assert!(
        e.contains("daemon-reload failed") && !e.contains("UNDO INCOMPLETE"),
        "{e}"
    );
    assert_eq!(fs::canonicalize(env_link(&w)).unwrap(), before);
}

#[test_id(tj60x1v)]
#[test]
fn an_activation_undone_by_a_failed_restart_puts_the_env_back_before_restarting_on_the_old_release()
{
    let w = world_activating_a_flake_release();
    let before = installed_env(&w, "old-env");
    let mut sc = FakeSystemctl::new(w.cfg.unit_dir.clone());
    sc.restart_fails.insert("spira-tool-prod.service".into());
    let link = env_link(&w);
    sc.on_restart = Some(Box::new(move || {
        fs::canonicalize(&link).unwrap().display().to_string()
    }));
    let nix = FakeNix::watching(&w);
    activate_with_nix(&w, &sc, &nix).unwrap_err();
    assert_eq!(
        sc.at_restart.borrow().last(),
        Some(&before.display().to_string()),
        "{:?}",
        sc.at_restart.borrow()
    );
    assert_eq!(fs::canonicalize(env_link(&w)).unwrap(), before);
}

#[test_id(tnd1rv6)]
#[test]
fn a_replaced_env_is_rooted_and_an_unchanged_one_is_not() {
    let w = world_activating_a_flake_release();
    let before = installed_env(&w, "old-env");
    let nix = FakeNix::watching(&w);
    activate_with_nix(&w, &FakeSystemctl::new(w.cfg.unit_dir.clone()), &nix).unwrap();
    let root = NixCall::AddRoot {
        root: home_of(&w).join(".local/lib/spira-env.prev"),
        store_path: before,
    };
    assert_eq!(nix.log.borrow()[1..], [root]);

    nix.log.borrow_mut().clear();
    activate_with_nix(&w, &FakeSystemctl::new(w.cfg.unit_dir.clone()), &nix).unwrap();
    assert!(
        matches!(nix.log.borrow()[..], [NixCall::Build { .. }]),
        "{:?}",
        nix.log.borrow()
    );
}

#[test_id(tuvs3zl)]
#[test]
fn an_env_that_cannot_be_rooted_refuses_activation_and_stays_linked() {
    let w = world_activating_a_flake_release();
    let before = installed_env(&w, "old-env");
    let nix = FakeNix {
        root_fails: true,
        ..FakeNix::watching(&w)
    };
    let e = activate_with_nix(&w, &FakeSystemctl::new(w.cfg.unit_dir.clone()), &nix).unwrap_err();
    assert!(
        e.contains("cannot root the previous spira-env")
            && e.contains("no root")
            && e.contains("nothing changed"),
        "{e}"
    );
    assert!(!w.cfg.releases.join("current").exists());
    assert_eq!(fs::canonicalize(env_link(&w)).unwrap(), before);
}

/// A scripted unit backend that records what `current` read as each unit started.
struct WatchingUnits {
    scripted: ScriptedUnits,
    current: PathBuf,
    current_at_start: std::sync::Mutex<Vec<Option<String>>>,
}

impl WatchingUnits {
    fn new(w: &World) -> WatchingUnits {
        let scripted =
            ScriptedUnits::new(std::sync::Arc::new(runtime::ports::VirtualClock::new(0)));
        scripted.script(
            spira_env::NIX_GC_UNIT_TASK,
            1_000,
            runtime::units::Exit::Code(0),
        );
        WatchingUnits {
            scripted,
            current: w.cfg.releases.join("current"),
            current_at_start: Default::default(),
        }
    }
}

impl Units for WatchingUnits {
    fn start(&self, spec: &UnitSpec) -> runtime::Result<UnitHandle> {
        self.scripted.start(spec)
    }
    fn start_with(&self, spec: &UnitSpec, props: &UnitProps) -> runtime::Result<UnitHandle> {
        self.current_at_start.lock().unwrap().push(
            fs::read_link(&self.current)
                .ok()
                .map(|t| t.display().to_string()),
        );
        self.scripted.start_with(spec, props)
    }
    fn stop(&self, h: &UnitHandle) -> runtime::Result<()> {
        self.scripted.stop(h)
    }
    fn restart(&self, h: &UnitHandle) -> runtime::Result<()> {
        self.scripted.restart(h)
    }
    fn facts(&self, h: &UnitHandle) -> runtime::Result<runtime::units::UnitFacts> {
        self.scripted.facts(h)
    }
}

/// `ctx_with_nix` with a collector over `units`, finding `nix-collect-garbage` in a fake profile.
fn ctx_collecting<'a>(
    w: &'a World,
    sc: &'a FakeSystemctl,
    nix: &'a FakeNix,
    reads: &'a FakeReads,
    units: &'a dyn Units,
) -> activate::Ctx<'a> {
    let profile_bin = w._sb.p().join("profile/bin");
    fs::create_dir_all(&profile_bin).unwrap();
    testkit::write_exe(profile_bin.join("nix-collect-garbage"), "#!/bin/sh\n");
    let gc = spira_env::Collector {
        units,
        profile_bin,
        run_dir: w._sb.p().join("run"),
    };
    activate::Ctx {
        gc: Some(gc),
        ..ctx_with_nix(w, sc, nix, reads)
    }
}

fn activate_collecting(
    w: &World,
    sc: &FakeSystemctl,
    nix: &FakeNix,
    units: &dyn Units,
) -> Result<activate::Switched, String> {
    activate::activate(
        &ctx_collecting(w, sc, nix, &FakeReads::serving(), units),
        A,
        None,
    )
}

fn gc_unit_for(sha: &str) -> String {
    UnitHandle::of(spira_env::NIX_GC_UNIT_TASK, sha)
        .unwrap()
        .name
}

#[test_id(tb1b72s)]
#[test]
fn an_activation_that_replaced_the_env_starts_one_idle_collection_once_current_has_moved() {
    let w = world_activating_a_flake_release();
    installed_env(&w, "old-env");
    let units = WatchingUnits::new(&w);
    activate_collecting(
        &w,
        &FakeSystemctl::new(w.cfg.unit_dir.clone()),
        &FakeNix::watching(&w),
        &units,
    )
    .unwrap();
    let name = gc_unit_for(A);
    assert_eq!(units.scripted.calls(), [format!("start {name}")]);
    assert_eq!(
        *units.current_at_start.lock().unwrap(),
        [Some(A.to_string())]
    );
    let p = units.scripted.props(&name);
    assert_eq!(
        (
            p.cpu_quota_pct,
            p.nice,
            p.io_class.as_deref(),
            p.runtime_max_ms
        ),
        (Some(20), Some(10), Some("idle"), Some(1_800_000))
    );
    assert_eq!(p.output_append, Some(w._sb.p().join("run/nix-gc.log")));
}

#[test_id(t31fcrs)]
#[test]
fn an_activation_that_left_the_env_as_it_was_starts_no_collection() {
    let w = world_activating_a_flake_release();
    let nix = FakeNix::watching(&w);
    let same = nix.store_path(A);
    installed_env(&w, same.file_name().unwrap().to_str().unwrap());
    let units = WatchingUnits::new(&w);
    activate_collecting(
        &w,
        &FakeSystemctl::new(w.cfg.unit_dir.clone()),
        &nix,
        &units,
    )
    .unwrap();
    assert_eq!(fs::read_link(env_link(&w)).unwrap(), same);
    assert!(
        units.scripted.calls().is_empty(),
        "{:?}",
        units.scripted.calls()
    );
}

#[test_id(tarbjj5)]
#[test]
fn an_activation_undone_after_replacing_the_env_starts_no_collection() {
    let w = world_activating_a_flake_release();
    let before = installed_env(&w, "old-env");
    let sc = FakeSystemctl::new(w.cfg.unit_dir.clone());
    sc.reload_fails_once.set(true);
    let units = WatchingUnits::new(&w);
    activate_collecting(&w, &sc, &FakeNix::watching(&w), &units).unwrap_err();
    assert_eq!(fs::canonicalize(env_link(&w)).unwrap(), before);
    assert!(
        units.scripted.calls().is_empty(),
        "{:?}",
        units.scripted.calls()
    );
}

#[test_id(t1awlgt)]
#[test]
fn an_activation_undone_by_a_failed_restart_starts_no_collection() {
    let w = world_activating_a_flake_release();
    let before = installed_env(&w, "old-env");
    let mut sc = FakeSystemctl::new(w.cfg.unit_dir.clone());
    sc.restart_fails.insert("spira-tool-prod.service".into());
    let units = WatchingUnits::new(&w);
    activate_collecting(&w, &sc, &FakeNix::watching(&w), &units).unwrap_err();
    assert_eq!(fs::canonicalize(env_link(&w)).unwrap(), before);
    assert!(
        units.scripted.calls().is_empty(),
        "{:?}",
        units.scripted.calls()
    );
}

#[test_id(t665nic)]
#[test]
fn a_release_with_no_flake_starts_no_collection() {
    let w = world_activating_a_changed_unit();
    installed_env(&w, "old-env");
    let units = WatchingUnits::new(&w);
    activate_collecting(
        &w,
        &FakeSystemctl::new(w.cfg.unit_dir.clone()),
        &FakeNix::watching(&w),
        &units,
    )
    .unwrap();
    assert!(
        units.scripted.calls().is_empty(),
        "{:?}",
        units.scripted.calls()
    );
}

#[test_id(tr57upk)]
#[test]
fn a_collection_that_cannot_start_leaves_the_activation_succeeding() {
    let w = world_activating_a_flake_release();
    installed_env(&w, "old-env");
    let units = WatchingUnits {
        scripted: ScriptedUnits::new(std::sync::Arc::new(runtime::ports::VirtualClock::new(0))),
        ..WatchingUnits::new(&w)
    };
    activate_collecting(
        &w,
        &FakeSystemctl::new(w.cfg.unit_dir.clone()),
        &FakeNix::watching(&w),
        &units,
    )
    .unwrap();
    assert_eq!(
        units.current_at_start.lock().unwrap().len(),
        1,
        "the start was attempted"
    );
    assert!(units.scripted.calls().is_empty());
    assert_eq!(current_of(&w), A);
}

#[test_id(tif9z6r)]
#[test]
fn a_rollback_that_replaced_the_env_collects_under_the_release_it_returns_to() {
    let w = world_rolling_back_to_a();
    release_gains(&w, A, &FLAKE);
    installed_env(&w, "old-env");
    let units = WatchingUnits::new(&w);
    let sc = FakeSystemctl::new(w.cfg.unit_dir.clone());
    let nix = FakeNix::watching(&w);
    activate::rollback(&ctx_collecting(
        &w,
        &sc,
        &nix,
        &FakeReads::serving(),
        &units,
    ))
    .unwrap();
    assert_eq!(
        units.scripted.calls(),
        [format!("start {}", gc_unit_for(A))]
    );
}

#[test_id(trczhfq)]
#[test]
fn rollback_builds_the_env_of_the_release_it_returns_to() {
    let w = world_rolling_back_to_a();
    release_gains(&w, A, &FLAKE);
    let nix = FakeNix::watching(&w);
    let sc = FakeSystemctl::new(w.cfg.unit_dir.clone());
    activate::rollback(&ctx_with_nix(&w, &sc, &nix, &FakeReads::serving())).unwrap();
    let want = NixCall::Build {
        target: env_target_of(&w, A),
        out: env_link(&w),
        unit: OLD_UNIT.into(),
        current: Some(B.into()),
    };
    assert_eq!(*nix.log.borrow(), vec![want]);
}

#[test_id(trjozvx)]
#[test]
fn a_release_without_a_flake_lock_activates_without_calling_nix() {
    let w = world_activating_a_changed_unit();
    release_gains(&w, A, &["flake.nix"]);
    let nix = FakeNix::watching(&w);
    activate_with_nix(&w, &FakeSystemctl::new(w.cfg.unit_dir.clone()), &nix).unwrap();
    assert!(nix.log.borrow().is_empty());
    assert_eq!(current_of(&w), A);
}

#[test_id(tlfrwew)]
#[test]
fn spira_env_target_names_the_release_directory_not_the_symlink_to_it() {
    let td = TempDir::new("env-target");
    let real = td.path().join("spira-daily");
    fs::create_dir_all(&real).unwrap();
    std::os::unix::fs::symlink("spira-daily", td.path().join("current")).unwrap();
    let want = format!(
        "path:{}#spira-env",
        fs::canonicalize(&real).unwrap().display()
    );
    assert_eq!(spira_env::target(&td.path().join("current"), false), want);
}

#[test_id(t4uelnb)]
#[test]
fn the_env_target_names_the_tailscale_package_only_where_tailscale_is_on_and_an_unset_key_is_refused(
) {
    let td = TempDir::new("env-target-ts");
    assert!(spira_env::target(td.path(), true).ends_with("#spira-env-tailscale"));
    assert!(spira_env::target(td.path(), false).ends_with("#spira-env"));
    let flags = Flags {
        releases: Some(td.path().join("rel")),
        run: None,
        keep: Some(2),
    };
    let reg = Registered::default();
    let mut env = Env::new();
    env.insert("SPIRA_UNIT_DIR".into(), td.path().display().to_string());
    let cfg = Config::resolve_with(&flags, &env, None, &reg).unwrap();
    assert!(cfg.tailscale().unwrap_err().contains("SPIRA_TAILSCALE"));
    let on = Registered {
        tailscale: "true".into(),
        ..reg
    };
    let cfg = Config::resolve_with(&flags, &env, None, &on).unwrap();
    assert_eq!(cfg.tailscale(), Ok(true));
}

#[test_id(tgn1vo2)]
#[test]
fn a_deps_check_whose_tailscale_key_is_unreadable_reports_it_by_name_and_builds_nothing() {
    let t = TempDir::new("env-deps-ts");
    let (rel, _home, nix) = stamping(&t);
    let p = crate::verify::deps_problems(&rel, "", &nix, Err("SPIRA_TAILSCALE is not set".into()));
    assert!(
        p[0].contains("cannot build") && p[0].contains("SPIRA_TAILSCALE"),
        "{p:?}"
    );
    assert!(nix.log.borrow().is_empty());
}

const STAMP: &str = spira_config::SPIRA_ENV_SOURCE_REL;

/// A release root carrying a flake, and a home; the nix "builds" into the same scratch dir.
fn stamping(t: &TempDir) -> (PathBuf, PathBuf, FakeNix) {
    let (rel, home) = (t.path().join("spira-rel"), t.path().join("home"));
    file(&rel.join("flake.nix"), "{ }\n");
    file(&rel.join("flake.lock"), "{\"v\":1}\n");
    (
        rel,
        home,
        FakeNix {
            store: t.path().join("store"),
            ..FakeNix::default()
        },
    )
}

#[test_id(t9zupbj)]
#[test]
fn a_built_env_is_stamped_with_the_digest_of_the_releases_flake() {
    let t = TempDir::new("env-stamp");
    let (rel, home, nix) = stamping(&t);
    spira_env::build(&nix, &rel, &home, false).unwrap();
    let want = spira_env::flake_digest(&rel).unwrap();
    assert_eq!(
        fs::read_to_string(home.join(STAMP)).unwrap(),
        format!("{want}\n")
    );
}

#[test_id(tyjuert)]
#[test]
fn the_flake_digest_is_the_sha256_of_flake_nix_followed_by_flake_lock() {
    let t = TempDir::new("env-digest");
    file(&t.path().join("flake.nix"), "a");
    file(&t.path().join("flake.lock"), "bc");
    assert_eq!(
        spira_env::flake_digest(t.path()).unwrap(),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
}

#[test_id(t2fuix8)]
#[test]
fn a_failed_env_build_writes_no_stamp() {
    let t = TempDir::new("env-stamp-fail");
    let (rel, home, nix) = stamping(&t);
    let nix = FakeNix {
        fails: Some("boom"),
        ..nix
    };
    spira_env::build(&nix, &rel, &home, false).unwrap_err();
    assert!(!home.join(STAMP).exists());
}

#[test_id(telhj3w)]
#[test]
fn an_env_that_cannot_be_stamped_fails_the_build_and_stays_linked() {
    let w = world_activating_a_flake_release();
    let before = installed_env(&w, "old-env");
    fs::create_dir_all(home_of(&w).join(format!("{STAMP}.new"))).unwrap();
    let e = activate_with_nix(
        &w,
        &FakeSystemctl::new(w.cfg.unit_dir.clone()),
        &FakeNix::watching(&w),
    )
    .unwrap_err();
    assert!(
        e.contains("spira-env.source") && e.contains("nothing changed"),
        "{e}"
    );
    assert_eq!(fs::canonicalize(env_link(&w)).unwrap(), before);
}

#[test_id(txldtct)]
#[test]
fn an_undone_activation_puts_the_env_stamp_back_even_when_the_env_did_not_change() {
    let w = world_activating_a_flake_release();
    installed_env(&w, &format!("{A}-spira-env"));
    file(&home_of(&w).join(STAMP), "earlier\n");
    let sc = FakeSystemctl::new(w.cfg.unit_dir.clone());
    sc.reload_fails_once.set(true);
    let e = activate_with_nix(&w, &sc, &FakeNix::watching(&w)).unwrap_err();
    assert!(!e.contains("UNDO INCOMPLETE"), "{e}");
    assert_eq!(
        fs::read_to_string(home_of(&w).join(STAMP)).unwrap(),
        "earlier\n"
    );
}

#[test_id(t26u51w)]
#[test]
fn an_undone_activation_removes_the_stamp_an_unstamped_env_never_had() {
    let w = world_activating_a_flake_release();
    installed_env(&w, "old-env");
    let sc = FakeSystemctl::new(w.cfg.unit_dir.clone());
    sc.reload_fails_once.set(true);
    activate_with_nix(&w, &sc, &FakeNix::watching(&w)).unwrap_err();
    assert!(!home_of(&w).join(STAMP).exists());
}

#[test_id(tibjy95)]
#[test]
fn an_env_link_that_cannot_be_put_back_is_stamped_for_the_env_it_still_names() {
    let w = world_activating_a_flake_release();
    installed_env(&w, "old-env");
    file(&home_of(&w).join(STAMP), "earlier\n");
    let nix = FakeNix {
        root_fails: true,
        restore_blocked: Some(env_link(&w)),
        ..FakeNix::watching(&w)
    };
    activate_with_nix(&w, &FakeSystemctl::new(w.cfg.unit_dir.clone()), &nix).unwrap_err();
    let new = spira_env::flake_digest(&w.cfg.releases.join(A)).unwrap();
    assert_eq!(
        fs::read_to_string(home_of(&w).join(STAMP)).unwrap(),
        format!("{new}\n")
    );
}

#[test_id(t9smsl6)]
#[test]
fn an_undone_first_env_build_keeps_the_stamp_of_the_env_it_leaves_linked() {
    let w = world_activating_a_flake_release();
    let sc = FakeSystemctl::new(w.cfg.unit_dir.clone());
    sc.reload_fails_once.set(true);
    activate_with_nix(&w, &sc, &FakeNix::watching(&w)).unwrap_err();
    let new = spira_env::flake_digest(&w.cfg.releases.join(A)).unwrap();
    assert!(env_link(&w).exists());
    assert_eq!(
        fs::read_to_string(home_of(&w).join(STAMP)).unwrap(),
        format!("{new}\n")
    );
}

#[test_id(tdabs9l)]
#[test]
fn an_activation_that_cannot_move_current_puts_the_env_back() {
    let w = world_activating_a_flake_release();
    let before = installed_env(&w, "old-env");
    fs::create_dir_all(w.cfg.releases.join("current/occupied")).unwrap();
    let e = activate_with_nix(
        &w,
        &FakeSystemctl::new(w.cfg.unit_dir.clone()),
        &FakeNix::watching(&w),
    )
    .unwrap_err();
    assert!(
        e.contains("cannot swap") && !e.contains("UNDO INCOMPLETE"),
        "{e}"
    );
    assert_eq!(fs::canonicalize(env_link(&w)).unwrap(), before);
    assert_eq!(
        fs::read_to_string(w.cfg.unit_dir.join("spira-tool-prod.service")).unwrap(),
        OLD_UNIT
    );
}

#[test_id(tdhmlwl)]
#[test]
fn a_refusal_whose_env_link_could_not_be_put_back_does_not_say_nothing_changed() {
    let w = world_activating_a_flake_release();
    installed_env(&w, "old-env");
    let nix = FakeNix {
        root_fails: true,
        restore_blocked: Some(env_link(&w)),
        ..FakeNix::watching(&w)
    };
    let e = activate_with_nix(&w, &FakeSystemctl::new(w.cfg.unit_dir.clone()), &nix).unwrap_err();
    assert!(
        e.contains("the env link still names") && !e.contains("nothing changed"),
        "{e}"
    );
    assert_eq!(fs::read_link(env_link(&w)).unwrap(), nix.store_path(A));
}

#[test_id(t7zr92b)]
#[test]
fn an_activation_that_cannot_write_a_unit_puts_the_env_back() {
    let w = world_activating_a_flake_release();
    let before = installed_env(&w, "old-env");
    fs::create_dir_all(w.cfg.unit_dir.join("spira-tool-prod.service.new")).unwrap();
    let e = activate_with_nix(
        &w,
        &FakeSystemctl::new(w.cfg.unit_dir.clone()),
        &FakeNix::watching(&w),
    )
    .unwrap_err();
    assert!(
        e.contains("cannot write") && !e.contains("UNDO INCOMPLETE"),
        "{e}"
    );
    assert_eq!(fs::canonicalize(env_link(&w)).unwrap(), before);
    assert!(!w.cfg.releases.join("current").exists());
}

#[test_id(tolvf7h)]
#[test]
fn the_nix_commands_build_to_the_link_and_root_the_old_env_indirectly() {
    let calls = RefCell::new(Vec::new());
    let run = |prog: &str, args: &[&str]| {
        calls
            .borrow_mut()
            .push(format!("{prog} {}", args.join(" ")));
        Ok(())
    };
    let nix = spira_env::Argv(&run);
    spira_env::Nix::build(&nix, "path:r#spira-env", Path::new("h/env")).unwrap();
    spira_env::Nix::add_root(&nix, Path::new("h/env.prev"), Path::new("store/old")).unwrap();
    assert_eq!(
        *calls.borrow(),
        [
            "nix --extra-experimental-features nix-command flakes build path:r#spira-env -o h/env",
            "nix-store --add-root h/env.prev --indirect --realise store/old",
        ]
    );
}

#[test_id(tvkix2p)]
#[test]
fn a_failed_nix_run_reports_what_nix_wrote_to_stderr() {
    use std::os::unix::process::ExitStatusExt;
    let said = |code: i32| std::process::Output {
        status: std::process::ExitStatus::from_raw(code << 8),
        stdout: vec![],
        stderr: b"error: attribute 'spira-env' missing\n".to_vec(),
    };
    assert_eq!(spira_env::verdict(Path::new("p/nix"), &said(0)), Ok(()));
    let e = spira_env::verdict(Path::new("p/nix"), &said(1)).unwrap_err();
    assert!(
        e.contains("p/nix failed") && e.contains("attribute 'spira-env' missing"),
        "{e}"
    );
}

fn required_key_world(layer: &str) -> (World, PathBuf) {
    let w = World::with_git(delta_git(""));
    file(Path::new(&w.cfg.toml_spec().unwrap()), layer);
    let rel = w.cfg.releases.join("new");
    fs::create_dir_all(rel.join("bin")).unwrap();
    testkit::write_exe(
        rel.join("bin/spira-config"),
        &format!("#!/bin/sh\ntouch {}\nexit 0\n", rel.join("ran").display()),
    );
    file(
        &rel.join("spira/conf.d/SPIRA_METRICS_PODMAN_ROOT"),
        "TYPE=string\nGROUP=metrics\nDOC=podman store dir\nSCHEMA=REQUIRED: Absolute directory of the podman store. No default.\nDEFAULT<<'SPIRA_CONF_DEFAULT_EOF'\n    # NO DEFAULT. Resolves to an empty string unless the environment or the config sets it.\nSPIRA_CONF_DEFAULT_EOF\n",
    );
    (w, rel)
}

#[test_id(ti4z120)]
#[test]
fn activation_refuses_a_delta_that_leaves_a_required_key_empty() {
    let (w, rel) = required_key_world("[spira]\nid_prefix = \"sp\"\n");
    let empty = config_delta::Delta::parse("[spira]\nmetrics_podman_root = \"\"\n").unwrap();
    let err = config_delta::prepare(&w.cfg, &rel, &empty, true)
        .err()
        .expect("refused");
    assert!(
        err.contains("SPIRA_METRICS_PODMAN_ROOT") && err.contains("spira.metrics_podman_root"),
        "{err}"
    );
    assert!(
        !rel.join("ran").exists(),
        "no binary runs before the refusal"
    );
    let blank = config_delta::Delta::parse("[spira]\nmetrics_podman_root = \"  \"\n").unwrap();
    assert!(
        config_delta::prepare(&w.cfg, &rel, &blank, true).is_err(),
        "whitespace only is empty"
    );
    config_delta::prepare(&w.cfg, &rel, &empty, false).expect("rollback does not run the check");
    let set =
        config_delta::Delta::parse("[spira]\nmetrics_podman_root = \"/srv/x/storage\"\n").unwrap();
    config_delta::prepare(&w.cfg, &rel, &set, true).expect("a non-empty value is accepted");
}

#[test_id(tjyd6jv)]
#[test]
fn activation_refuses_a_required_key_a_layer_already_sets_empty() {
    let (w, rel) = required_key_world("[spira]\nid_prefix = \"sp\"\nmetrics_podman_root = \"\"\n");
    let err = config_delta::prepare(&w.cfg, &rel, &config_delta::Delta::default(), true)
        .err()
        .expect("refused");
    assert!(err.contains("spira.metrics_podman_root"), "{err}");
}

fn plant_margin_rows(rel: &Path) {
    let tree = spira_config::resolve::checkout_root_for_process().unwrap();
    for key in ["SPIRA_MARGIN_URL", "SPIRA_MARGIN_TOKEN_FILE"] {
        let row = fs::read_to_string(tree.join("spira/conf.d").join(key)).unwrap();
        file(&rel.join("spira/conf.d").join(key), &row);
    }
}

const MARGIN_OFF: &str = "margin_url = \"\"\nmargin_token_file = \"\"\n";

#[test_id(t8mg0ff)]
#[test]
fn activation_accepts_both_margin_keys_empty_and_still_names_another_empty_required_key() {
    let (w, rel) = required_key_world("[spira]\nid_prefix = \"sp\"\n");
    plant_margin_rows(&rel);
    let off = config_delta::Delta::parse(&format!(
        "[spira]\n{MARGIN_OFF}metrics_podman_root = \"/srv/x\"\n"
    ))
    .unwrap();
    config_delta::prepare(&w.cfg, &rel, &off, true).expect("Margin disabled is a valid config");
    let both = config_delta::Delta::parse(&format!(
        "[spira]\n{MARGIN_OFF}metrics_podman_root = \"\"\n"
    ))
    .unwrap();
    let err = config_delta::prepare(&w.cfg, &rel, &both, true)
        .err()
        .expect("the planted key is still refused");
    assert!(err.contains("SPIRA_METRICS_PODMAN_ROOT"), "{err}");
    assert!(
        !err.contains("SPIRA_MARGIN_URL") && !err.contains("SPIRA_MARGIN_TOKEN_FILE"),
        "{err}"
    );
}

#[test_id(t8mg0fv)]
#[test]
fn verify_stages_a_config_with_both_margin_keys_empty() {
    let (w, rel) = required_key_world(&format!(
        "[spira]\nid_prefix = \"sp\"\nmetrics_podman_root = \"/srv/x\"\n{MARGIN_OFF}"
    ));
    plant_margin_rows(&rel);
    file(
        &rel.join("spira/config-delta.toml"),
        &format!("[spira]\n{MARGIN_OFF}"),
    );
    let (dir, _) = verify::staged_config(&w.cfg, &rel)
        .unwrap_or_else(|e| panic!("{e}"))
        .expect("a staged config");
    let _ = fs::remove_dir_all(dir);
}

#[test_id(t8mg0fc)]
#[test]
fn completing_a_delta_does_not_demand_the_margin_keys_but_demands_another_required_key() {
    let (_w, rel) = required_key_world("[spira]\nid_prefix = \"sp\"\n");
    plant_margin_rows(&rel);
    let nothing_known = TempDir::new("no-active-release");
    let err = config_delta::complete(
        &[toml::map::Map::new()],
        &rel,
        Some(nothing_known.path()),
        None,
    )
    .expect_err("the planted key is demanded");
    assert!(err.contains("SPIRA_METRICS_PODMAN_ROOT"), "{err}");
    assert!(
        !err.contains("SPIRA_MARGIN_URL") && !err.contains("SPIRA_MARGIN_TOKEN_FILE"),
        "{err}"
    );
}

// ---------------------------------------------------------------- restart downtime

use spira_otel::metrics::fixture::{Capture, Sample};

fn downtime_to(addr: &str, bounds: Option<crate::downtime::Bounds>) -> crate::downtime::Downtime {
    crate::downtime::Downtime {
        sink: spira_otel::metrics::MetricsSink::new(
            Some(addr),
            "spira-release",
            Duration::from_millis(200),
        ),
        bounds,
    }
}

fn gauge(samples: &[Sample], name: &str, unit: &str) -> Option<f64> {
    samples
        .iter()
        .find(|s| s.name == name && s.label("unit") == Some(unit))
        .map(|s| s.value)
}

fn activate_pushing(
    w: &World,
    sc: &FakeSystemctl,
    d: &crate::downtime::Downtime,
) -> Result<activate::Switched, String> {
    let (nix, reads) = (FakeNix::default(), FakeReads::serving());
    let ctx = activate::Ctx {
        downtime: Some(d),
        ..ctx_with_nix(w, sc, &nix, &reads)
    };
    activate::activate(&ctx, A, None)
}

const THREE: [&str; 3] = [
    "a-early.service",
    "lc-serve.service",
    "spira-runtime-prod.service",
];

#[test_id(t5r65kr)]
#[test]
fn an_activation_pushes_each_restarted_units_downtime_labelled_by_unit_and_waits_for_a_held_one() {
    let w = world_activating_the_store_server_among_others();
    let mut sc = FakeSystemctl::new(w.cfg.unit_dir.clone());
    run_the_three(&sc);
    sc.holds.insert(
        "spira-runtime-prod.service".into(),
        Duration::from_millis(60),
    );
    sc.start_budgets
        .insert("spira-runtime-prod.service".into(), Duration::from_secs(5));
    let cap = Capture::start();
    let bounds = crate::downtime::Bounds::parse("60", "a-early.service=7").unwrap();
    activate_pushing(&w, &sc, &downtime_to(&cap.addr, Some(bounds))).unwrap();
    let got = cap.settled();
    for u in THREE {
        assert!(
            gauge(&got, crate::downtime::DOWNTIME, u).is_some(),
            "no downtime point for {u}: {got:?}"
        );
    }
    assert!(
        gauge(
            &got,
            crate::downtime::DOWNTIME,
            "spira-runtime-prod.service"
        )
        .unwrap()
            >= 0.06,
        "{got:?}"
    );
    assert_eq!(
        gauge(&got, crate::downtime::BOUND, "a-early.service"),
        Some(7.0),
        "{got:?}"
    );
    assert_eq!(
        gauge(&got, crate::downtime::BOUND, "lc-serve.service"),
        Some(60.0),
        "{got:?}"
    );
}

#[test_id(tidfuwe)]
#[test]
fn a_rollback_pushes_the_downtime_of_the_unit_it_restarted() {
    let w = world_rolling_back_to_a();
    let mut sc = FakeSystemctl::new(w.cfg.unit_dir.clone());
    sc.holds
        .insert("spira-tool-prod.service".into(), Duration::from_millis(60));
    sc.start_budgets
        .insert("spira-tool-prod.service".into(), Duration::from_secs(5));
    let (nix, reads) = (FakeNix::default(), FakeReads::serving());
    let cap = Capture::start();
    let d = downtime_to(&cap.addr, None);
    let ctx = activate::Ctx {
        downtime: Some(&d),
        ..ctx_with_nix(&w, &sc, &nix, &reads)
    };
    activate::rollback(&ctx).unwrap();
    let got = cap.settled();
    assert!(
        gauge(&got, crate::downtime::DOWNTIME, "spira-tool-prod.service").unwrap() >= 0.06,
        "{got:?}"
    );
}

#[test_id(tkl6xy2)]
#[test]
fn a_unit_that_never_comes_up_is_pushed_with_the_time_it_was_waited_for() {
    let w = world_activating_a_changed_unit();
    let mut sc = FakeSystemctl::new(w.cfg.unit_dir.clone());
    sc.holds
        .insert("spira-tool-prod.service".into(), Duration::from_secs(600));
    sc.start_budgets
        .insert("spira-tool-prod.service".into(), Duration::from_millis(80));
    let cap = Capture::start();
    assert!(activate_pushing(&w, &sc, &downtime_to(&cap.addr, None)).is_err());
    let got = cap.settled();
    assert!(
        gauge(&got, crate::downtime::DOWNTIME, "spira-tool-prod.service").unwrap() >= 0.08,
        "{got:?}"
    );
}

#[test_id(tbh42ip)]
#[test]
fn an_activation_whose_metrics_endpoint_never_answers_still_restarts_and_records() {
    let w = world_activating_a_changed_unit();
    let sc = FakeSystemctl::new(w.cfg.unit_dir.clone());
    let silent = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = silent.local_addr().unwrap().to_string();
    let out = activate_pushing(&w, &sc, &downtime_to(&addr, None)).unwrap();
    assert_eq!(out.restarted, vec!["spira-tool-prod.service".to_string()]);
    assert_eq!(
        *sc.restarts.borrow(),
        vec!["spira-tool-prod.service".to_string()]
    );
    assert_eq!(
        activate::read_history(&w.cfg.state_dir().unwrap())
            .unwrap()
            .last()
            .map(|h| h.sha.as_str()),
        Some(A)
    );
}

#[test_id(tpxaeu9)]
#[test]
fn the_restart_downtime_dashboard_panel_queries_the_pushed_metric_and_bound_by_unit() {
    let board: serde_json::Value = serde_json::from_str(include_str!(
        "../../spira/metrics/grafana/dashboards/restart-downtime.json"
    ))
    .unwrap();
    let exprs: Vec<&str> = board["panels"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|p| p["targets"].as_array().unwrap())
        .filter_map(|t| t["expr"].as_str())
        .collect();
    for (series, legend) in [
        (crate::downtime::DOWNTIME, "{{unit}}"),
        (crate::downtime::BOUND, "bound {{unit}}"),
    ] {
        let target = board["panels"]
            .as_array()
            .unwrap()
            .iter()
            .flat_map(|p| p["targets"].as_array().unwrap())
            .find(|t| t["expr"].as_str().is_some_and(|e| e.contains(series)))
            .unwrap_or_else(|| panic!("no query of {series}: {exprs:?}"));
        assert!(
            target["expr"].as_str().unwrap().contains("by (unit)"),
            "{target}"
        );
        assert_eq!(target["legendFormat"], legend);
    }
}

/// Whether the notification policy sends rule `uid` to the bus's contact point.
fn routed_to_the_bus(uid: &str) -> bool {
    let routes = std::fs::read_to_string(
        testkit::manifest_dir().join(format!("../spira/metrics/alert-routes/{uid}.yaml")),
    )
    .unwrap_or_default();
    routes.contains(&format!(
        "- receiver: spira-page\n  object_matchers: [[spira_rule, \"=\", {uid}]]"
    ))
}

#[test_id(tcq4npr)]
#[test]
fn the_restart_downtime_alert_pages_a_unit_over_its_bound_and_not_one_under_it() {
    let text =
        include_str!("../../spira/metrics/grafana/provisioning/alerting/restart-downtime.yaml");
    let rule = text
        .split("      - uid: ")
        .nth(1)
        .expect("the over-bound rule");
    let line = |prefix: &str| {
        rule.lines()
            .filter_map(|l| l.trim().strip_prefix(prefix))
            .map(str::trim)
            .collect::<Vec<_>>()
    };
    assert!(routed_to_the_bus("spira-restart-downtime-over-bound"));
    let expr = *line("expr:").first().expect("a query");
    let [left, right] = expr.split(" - on (unit) ").collect::<Vec<_>>()[..] else {
        panic!("downtime minus bound on unit: {expr}")
    };
    let reading = |side: &str| {
        side.split("last_over_time(")
            .nth(1)
            .and_then(|r| r.split('[').next())
            .unwrap_or_default()
            .to_string()
    };
    let (downtime_series, bound_series) = (reading(left), reading(right));
    assert_eq!(
        (downtime_series.as_str(), bound_series.as_str()),
        (crate::downtime::DOWNTIME, crate::downtime::BOUND)
    );
    let threshold: f64 = rule
        .split("evaluator: { type: gt, params: [")
        .nth(1)
        .and_then(|r| r.split(']').next())
        .expect("a gt threshold")
        .parse()
        .unwrap();
    let pages = |downtime: f64, bound: f64| downtime - bound > threshold;
    assert!(pages(90.0, 60.0), "over its bound");
    assert!(!pages(30.0, 60.0), "under its bound");
    assert!(!pages(60.0, 60.0), "at its bound");
    assert!(
        rule.contains("{{ $labels.unit }}")
            && rule.contains("$values.B.Value")
            && rule.contains("$values.A.Value"),
        "the page names the unit, its reading and its excess: {rule}"
    );
    let unbounded = text
        .split("      - uid: ")
        .nth(2)
        .expect("the rule for a unit pushed without a bound");
    assert!(
        routed_to_the_bus("spira-restart-downtime-without-bound")
            && unbounded.contains(" unless on (unit) ")
            && unbounded.contains("{{ $labels.unit }}"),
        "{unbounded}"
    );
}

#[test_id(teaednh)]
#[test]
fn the_forge_wake_alerts_go_to_the_contact_point_and_the_two_latency_alerts_fire_over_ten_seconds()
{
    let contact =
        include_str!("../../spira/metrics/grafana/provisioning/alerting/contact-points.yaml");
    let text = include_str!("../../spira/metrics/grafana/provisioning/alerting/forge-wakes.yaml");
    let rules: Vec<&str> = text.split("      - uid: ").skip(1).collect();
    assert_eq!(rules.len(), 2, "calls without a cause, delivery latency");
    assert!(contact.contains("name: spira-page\n"), "{contact}");
    for rule in &rules {
        let uid = rule.lines().next().unwrap_or_default();
        assert!(routed_to_the_bus(uid), "{uid}");
        assert!(
            rule.contains("noDataState: OK") && rule.contains("spira_page: \"true\""),
            "{rule}"
        );
    }
    let latency = rules[1];
    assert!(latency.starts_with("spira-forge-delivery-over-bound\n"));
    let expr = latency
        .lines()
        .find_map(|l| l.trim().strip_prefix("expr: "))
        .expect("a query");
    let by: Vec<&str> = expr
        .strip_prefix("max by (")
        .and_then(|r| {
            r.split_once(") (max_over_time(spira_runtime_forge_delivery_to_act_seconds[15m]))")
        })
        .filter(|(_, rest)| rest.is_empty())
        .map(|(by, _)| by.split(", ").collect())
        .unwrap_or_else(|| panic!("every series, grouped: {expr}"));
    let threshold: f64 = latency
        .split("evaluator: { type: gt, params: [")
        .nth(1)
        .and_then(|r| r.split(']').next())
        .expect("a gt threshold")
        .parse()
        .unwrap();
    // The labels of each firing series: what `max by` keeps of a series over the threshold.
    let fired = |series: &[(&str, &str, f64)]| -> Vec<Vec<(String, String)>> {
        series
            .iter()
            .filter(|(_, _, seconds)| *seconds > threshold)
            .map(|(task, kind, _)| {
                by.iter()
                    .map(|label| {
                        let value = if *label == "task" { task } else { kind };
                        (label.to_string(), value.to_string())
                    })
                    .collect()
            })
            .collect()
    };
    let labels = |task: &str, kind: &str| {
        vec![
            ("task".to_string(), task.to_string()),
            ("kind".to_string(), kind.to_string()),
        ]
    };
    assert_eq!(
        fired(&[("intake.gh", "issue", 10.5), ("queue.step", "check", 11.0)]),
        [labels("intake.gh", "issue"), labels("queue.step", "check")]
    );
    assert!(fired(&[("intake.gh", "issue", 10.0), ("queue.step", "check", 9.0)]).is_empty());
    assert!(
        latency.contains("{{ $labels.task }}") && latency.contains("{{ $labels.kind }}"),
        "{latency}"
    );
    let board: serde_json::Value = serde_json::from_str(include_str!(
        "../../spira/metrics/grafana/dashboards/harness-cost.json"
    ))
    .unwrap();
    let pushed = [
        "spira_gh_api_calls",
        "spira_forge_changed_received",
        "spira_forge_changed_refused",
        "spira_forge_changed_dropped",
        "spira_forge_changed_caught_up",
        "spira_runtime_forge_delivery_to_act_seconds",
        "spira_runtime_forge_delivery_parts_seconds",
        "spira_runtime_task_runs_total",
        "spira_archive_bytes_written",
    ];
    let strangers = |exprs: &str| -> Vec<String> {
        let ident = |c: char| c.is_ascii_alphanumeric() || c == '_';
        exprs
            .match_indices("spira_")
            .filter(|(i, _)| !exprs[..*i].ends_with(ident))
            .map(|(i, _)| {
                exprs[i..]
                    .chars()
                    .take_while(|c| ident(*c))
                    .collect::<String>()
            })
            .filter(|n| !pushed.contains(&n.as_str()))
            .collect()
    };
    assert_eq!(
        strangers("sum(rate(spira_planted_series_nothing_pushes[5m]))"),
        ["spira_planted_series_nothing_pushes"],
        "the matcher finds a series nothing pushes"
    );
    let alert_exprs: String = text.lines().filter(|l| l.contains("expr:")).collect();
    let panel_exprs: String = board["panels"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|p| p["id"].as_u64() >= Some(8))
        .flat_map(|p| p["targets"].as_array().unwrap())
        .filter_map(|t| t["expr"].as_str())
        .collect();
    assert!(
        panel_exprs.contains("spira_forge_changed_received"),
        "the new panels were found"
    );
    assert_eq!(
        (strangers(&alert_exprs), strangers(&panel_exprs)),
        (Vec::<String>::new(), Vec::<String>::new())
    );
    let ids: Vec<u64> = board["panels"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["id"].as_u64().unwrap())
        .collect();
    assert_eq!(
        ids.iter().collect::<std::collections::BTreeSet<_>>().len(),
        ids.len(),
        "panel ids are unique"
    );
}

#[test_id(th0ujl3)]
#[test]
fn the_calls_panel_counts_cached_calls_and_the_no_cause_alarm_excuses_only_forge_and_timer_runs() {
    let text = include_str!("../../spira/metrics/grafana/provisioning/alerting/forge-wakes.yaml");
    let board: serde_json::Value = serde_json::from_str(include_str!(
        "../../spira/metrics/grafana/dashboards/harness-cost.json"
    ))
    .unwrap();
    let outcome_filters = |expr: &str| -> Vec<String> {
        expr.match_indices("outcome")
            .map(|(i, _)| expr[i..].chars().take_while(|c| *c != '}').collect())
            .collect()
    };
    assert_eq!(
        outcome_filters("spira_gh_api_calls{outcome=~\"fresh|failed\"}"),
        ["outcome=~\"fresh|failed\""],
        "the matcher finds an outcome filter"
    );
    let panel = board["panels"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["title"] == "GitHub API calls per hour by forge task")
        .expect("the calls panel");
    let exprs: Vec<&str> = panel["targets"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|t| t["expr"].as_str())
        .collect();
    assert!(exprs.iter().any(|e| e.contains("spira_gh_api_calls")));
    let tasks = [
        "intake.gh",
        "batcher.forge",
        "queue.step",
        "landing",
        "hel.sweep",
        "publish",
        "deploy.verdict",
    ];
    let keeps_cached = |f: &str| {
        !f.starts_with("outcome!") && (f.starts_with("outcome=\"") || f.contains("cached"))
    };
    assert!(
        !keeps_cached("outcome!~\"cached\"")
            && !keeps_cached("outcome=~\"fresh|failed\"")
            && keeps_cached("outcome=~\"fresh|failed|cached\""),
        "the matcher tells filters apart"
    );
    for e in &exprs {
        assert!(
            tasks.iter().all(|t| e.contains(t)),
            "every forge task is charted: {e}"
        );
        for f in outcome_filters(e) {
            assert!(keeps_cached(&f), "the panel drops cached calls: {f}");
        }
    }
    let rule = text
        .split("      - uid: ")
        .find(|r| r.starts_with("spira-forge-calls-without-a-cause"))
        .expect("the rule");
    let expr = rule.lines().find(|l| l.contains("expr:")).unwrap();
    let excuses_only_forge_and_timer = |expr: &str| -> bool {
        let Some((_, subtracted)) = expr.split_once(" unless ") else {
            return false;
        };
        subtracted.contains("spira_runtime_task_runs_total")
            && subtracted.contains("cause=~\"forge|timer\"")
            && !subtracted.contains("cause!~")
            && tasks.iter().all(|t| subtracted.contains(t))
    };
    assert!(
        !excuses_only_forge_and_timer(
            &expr.replace("cause=~\"forge|timer\"", "cause!~\"period|timer\"")
        ),
        "the matcher finds the old exclusion"
    );
    assert!(excuses_only_forge_and_timer(expr), "{expr}");
}

#[test_id(tw8ltdk)]
#[test]
fn a_hotfix_activation_pushes_the_downtime_of_the_unit_it_restarted() {
    let w = world_activating_a_changed_unit();
    let sc = FakeSystemctl::new(w.cfg.unit_dir.clone());
    let (nix, reads) = (FakeNix::default(), FakeReads::serving());
    let cap = Capture::start();
    let d = downtime_to(&cap.addr, None);
    let ctx = activate::Ctx {
        downtime: Some(&d),
        ..ctx_with_nix(&w, &sc, &nix, &reads)
    };
    activate::activate(&ctx, A, Some("hotfix reason")).unwrap();
    assert!(gauge(
        &cap.settled(),
        crate::downtime::DOWNTIME,
        "spira-tool-prod.service"
    )
    .is_some());
}

#[test_id(tpxwo13)]
#[test]
fn the_store_servers_downtime_ends_when_its_first_read_answers() {
    let (w, old_bin) = world_with_an_lc_serve_left_on_the_previous_release();
    let mut sc = FakeSystemctl::new(w.cfg.unit_dir.clone());
    sc.restart_lands = Some(w.cfg.releases.join(A).join("bin/spira-lc"));
    lc_serve_running(&sc, &old_bin);
    let reads = FakeReads::serving();
    reads.cold_dwells.set(20);
    let nix = FakeNix::default();
    let cap = Capture::start();
    let d = downtime_to(&cap.addr, None);
    let ctx = activate::Ctx {
        downtime: Some(&d),
        warm_pause: Duration::from_millis(2),
        ..ctx_with_nix(&w, &sc, &nix, &reads)
    };
    activate::activate(&ctx, A, None).unwrap();
    let took = gauge(
        &cap.settled(),
        crate::downtime::DOWNTIME,
        "lc-serve.service",
    )
    .expect("a point for the store server");
    assert!(
        took >= 0.04,
        "twenty refused first reads 2 ms apart: {took} s"
    );
}

const LATER_RESTART: Duration = Duration::from_secs(600);
const REFUSAL_TAKES: Duration = Duration::from_secs(1);

/// Activates the store server and units after it, one of whose restarts takes [`LATER_RESTART`] on
/// the activation's clock, which only the fakes move: the store's pushed downtime and its reported
/// answer time, both in seconds.
fn store_figures_with_a_slow_later_unit(cold_dwells: u32) -> (f64, f64) {
    let w = world_activating_the_store_server_among_others();
    let mut sc = FakeSystemctl::new(w.cfg.unit_dir.clone());
    run_the_three(&sc);
    sc.restart_takes
        .insert("a-early.service".into(), LATER_RESTART);
    let reads = FakeReads {
        clock: sc.clock.clone(),
        ..FakeReads::serving()
    };
    reads.cold_dwells.set(cold_dwells);
    let nix = FakeNix::default();
    let cap = Capture::start();
    let d = downtime_to(&cap.addr, None);
    let said = RefCell::new(Vec::<String>::new());
    let report = |l: &str| said.borrow_mut().push(l.to_string());
    let (start, clock) = (std::time::Instant::now(), sc.clock.clone());
    let now = move || start + Duration::from_millis(clock.now_ms());
    let ctx = activate::Ctx {
        downtime: Some(&d),
        report: &report,
        now: &now,
        ..ctx_with_nix(&w, &sc, &nix, &reads)
    };
    activate::activate(&ctx, A, None).unwrap();
    assert_eq!(
        sc.restarts.borrow().first().map(String::as_str),
        Some("lc-serve.service")
    );
    assert!(sc
        .restarts
        .borrow()
        .contains(&"a-early.service".to_string()));
    assert_eq!(
        sc.clock.now_ms(),
        (LATER_RESTART + REFUSAL_TAKES * cold_dwells).as_millis() as u64,
        "the later restart and each refusal took their time"
    );
    let pushed = gauge(
        &cap.settled(),
        crate::downtime::DOWNTIME,
        "lc-serve.service",
    )
    .expect("a point for the store server");
    let said = said.into_inner();
    let ms: u32 = said
        .iter()
        .find_map(|l| {
            l.strip_prefix("release: the store answered ")?
                .split(' ')
                .next()?
                .parse()
                .ok()
        })
        .unwrap_or_else(|| panic!("no store answered line: {said:?}"));
    (pushed, f64::from(ms) / 1000.0)
}

#[test_id(thae9bk)]
#[test]
fn the_store_servers_figures_leave_out_the_restart_of_a_unit_restarted_after_it() {
    assert_eq!(store_figures_with_a_slow_later_unit(0), (0.0, 0.0));
}

#[test_id(thootif)]
#[test]
fn a_cold_stores_refused_reads_count_in_its_figures_and_a_later_units_restart_does_not() {
    let refused = (REFUSAL_TAKES * 20).as_secs_f64();
    assert_eq!(store_figures_with_a_slow_later_unit(20), (refused, refused));
}

#[test_id(tdf6dx4)]
#[test]
fn a_store_restarted_again_to_clear_a_superseded_binary_is_timed_from_that_restart() {
    let (w, old_bin) = world_with_an_lc_serve_left_on_the_previous_release();
    let mut sc = FakeSystemctl::new(w.cfg.unit_dir.clone());
    sc.restart_lands = Some(w.cfg.releases.join(A).join("bin/spira-lc"));
    sc.stays_for
        .borrow_mut()
        .insert("lc-serve.service".into(), 1);
    sc.restart_takes
        .insert("lc-serve.service".into(), Duration::from_secs(5));
    lc_serve_running(&sc, &old_bin);
    let (nix, reads) = (FakeNix::default(), FakeReads::serving());
    let cap = Capture::start();
    let d = downtime_to(&cap.addr, None);
    let said = RefCell::new(Vec::<String>::new());
    let report = |l: &str| said.borrow_mut().push(l.to_string());
    let (start, clock) = (std::time::Instant::now(), sc.clock.clone());
    let now = move || start + Duration::from_millis(clock.now_ms());
    let ctx = activate::Ctx {
        downtime: Some(&d),
        report: &report,
        now: &now,
        ..ctx_with_nix(&w, &sc, &nix, &reads)
    };
    activate::activate(&ctx, A, None).unwrap();
    assert_eq!(sc.restarts.borrow().len(), 2);
    let said: Vec<String> = said
        .into_inner()
        .into_iter()
        .filter(|l| l.contains("the store"))
        .collect();
    assert_eq!(
        said,
        vec!["release: the store answered 5000 ms after its restart (bound 60 s)".to_string(); 2]
    );
    assert_eq!(
        gauge(
            &cap.settled(),
            crate::downtime::DOWNTIME,
            "lc-serve.service"
        ),
        Some(5.0)
    );
}

#[test_id(thhe5py)]
#[test]
fn a_restarted_store_that_never_answers_is_waited_for_once_not_again_by_the_warm_reads() {
    let w = world_activating_the_store_server_among_others();
    let sc = FakeSystemctl::new(w.cfg.unit_dir.clone());
    run_the_three(&sc);
    let nix = FakeNix::default();
    let reads = FakeReads {
        clock: sc.clock.clone(),
        ..FakeReads::serving()
    };
    reads.cold_dwells.set(u32::MAX);
    let (start, clock) = (std::time::Instant::now(), sc.clock.clone());
    let now = move || start + Duration::from_millis(clock.now_ms());
    let ctx = activate::Ctx {
        now: &now,
        ..ctx_with_nix(&w, &sc, &nix, &reads)
    };
    activate::activate(&ctx, A, None).unwrap();
    let dwells = reads
        .asked
        .borrow()
        .iter()
        .filter(|a| *a == "dwell")
        .count();
    assert_eq!(
        dwells,
        60 + 1,
        "a warm_wait of 60 s of 1 s refusals, then the one ask the warm reads still make"
    );
}

// ---------------------------------------------------------------- every activation restarts every service

const FLEET: [(&str, &str); 5] = [
    ("lc-serve.service", "[Service]\nType=simple\nExecStart=/bin/true store\n"),
    ("spira-runtime.service", "[Unit]\nAfter=lc-serve.service\n[Service]\nType=simple\nExecStart=/bin/true runtime\n"),
    ("a-early.service", "[Unit]\nAfter=spira-runtime-prod.service\nWants=lc-serve.service\n[Service]\nType=simple\nExecStart=/bin/true early\n"),
    ("dolt-beads.service", "[Service]\nType=simple\nExecStart=/bin/true dolt\n"),
    ("spira-tool.service", "[Service]\nType=simple\nExecStart=/bin/true tool\n"),
];
const FLEET_INSTALLED: [&str; 5] = [
    "lc-serve.service",
    "spira-runtime-prod.service",
    "a-early.service",
    "dolt-beads.service",
    "spira-tool-prod.service",
];

/// Release `A` and the installed units carry the same text for every unit in [`FLEET`], and a running
/// oneshot `spira-job-prod.service` whose template differs from its installed text.
fn world_activating_over_an_unchanged_fleet() -> (World, FakeSystemctl) {
    let w = World::with_git(FakeGit::default());
    let rel = w.cfg.releases.join(A);
    for ((template, text), installed) in FLEET.iter().zip(FLEET_INSTALLED) {
        file(&rel.join("systemd").join(template), text);
        file(&w.cfg.unit_dir.join(installed), text);
    }
    file(
        &rel.join("systemd/spira-job.service"),
        "[Service]\nType=oneshot\nExecStart=/bin/true new\n",
    );
    file(
        &w.cfg.unit_dir.join("spira-job-prod.service"),
        "[Service]\nType=oneshot\nExecStart=/bin/true old\n",
    );
    let m = Manifest {
        commit: A.into(),
        built: None,
        repo: None,
        entries: Manifest::scan(&rel).unwrap(),
    };
    fs::write(rel.join("MANIFEST"), m.render()).unwrap();
    let sc = FakeSystemctl::new(w.cfg.unit_dir.clone());
    for u in FLEET_INSTALLED {
        sc.states.borrow_mut().insert(
            u.into(),
            UnitState {
                active: "active".into(),
                result: "success".into(),
                kind: "simple".into(),
            },
        );
    }
    (w, sc)
}

fn activate_as(
    w: &World,
    sc: &FakeSystemctl,
    hotfix: Option<&str>,
) -> Result<activate::Switched, String> {
    let reads = FakeReads::serving();
    let nix = FakeNix::default();
    let ctx = activate::Ctx {
        cfg: &w.cfg,
        reads: &reads,
        sc,
        nix: &nix,
        git: &w._git,
        repo: None,
        landed_ref: "main".into(),
        adapter: &NoAdapter,
        unit_ensure: &activate::ensure_new_units,
        channel_plugin: &no_channel_plugin,
        world: &no_world,
        settle: Duration::from_millis(10),
        steady: Duration::from_secs(60),
        warm_wait: Duration::from_secs(60),
        warm_pause: Duration::from_millis(5),
        now: &skewed_now,
        report: &|_| {},
        gc: None,
        publisher: &no_broker,
        retained: &|_| Err("this test has no broker".into()),
        downtime: None,
    };
    activate::activate(&ctx, A, hotfix)
}

fn assert_every_service_was_cycled(sc: &FakeSystemctl) {
    let mut cycled: Vec<String> = sc
        .restarts
        .borrow()
        .iter()
        .chain(sc.kills.borrow().iter())
        .cloned()
        .collect();
    cycled.sort();
    let mut want: Vec<String> = FLEET_INSTALLED.iter().map(|u| u.to_string()).collect();
    want.sort();
    assert_eq!(cycled, want);
    assert_eq!(
        *sc.kills.borrow(),
        ["dolt-beads.service"],
        "dolt-beads refuses a restart job"
    );
}

#[test_id(tatxqyh)]
#[test]
fn an_activation_that_changes_nothing_restarts_every_up_long_lived_service() {
    let (w, sc) = world_activating_over_an_unchanged_fleet();
    let out = activate_as(&w, &sc, None).unwrap();
    assert_every_service_was_cycled(&sc);
    assert_eq!(out.restarted.len(), FLEET_INSTALLED.len());
}

#[test_id(tknyvc3)]
#[test]
fn a_hotfix_activation_that_changes_nothing_restarts_every_up_long_lived_service() {
    let (w, sc) = world_activating_over_an_unchanged_fleet();
    activate_as(&w, &sc, Some("stop the bleeding")).unwrap();
    assert_every_service_was_cycled(&sc);
}

#[test_id(tjhfs25)]
#[test]
fn a_rollback_to_a_release_that_changes_nothing_restarts_every_up_long_lived_service() {
    let (w, sc) = world_activating_over_an_unchanged_fleet();
    fs::create_dir_all(w.cfg.releases.join(B)).unwrap();
    std::os::unix::fs::symlink(B, w.cfg.releases.join("current")).unwrap();
    let state = w.cfg.state_dir().unwrap();
    fs::create_dir_all(&state).unwrap();
    fs::write(state.join("history"), format!("{A} landed\n{B} landed\n")).unwrap();
    assert_eq!(rollback_with(&w, &sc), Ok(A.to_string()));
    assert_every_service_was_cycled(&sc);
}

#[test_id(tn7vlr4)]
#[test]
fn the_store_restarts_first_and_each_unit_after_every_restarted_unit_it_names() {
    let (w, sc) = world_activating_over_an_unchanged_fleet();
    activate_as(&w, &sc, None).unwrap();
    let at = |u: &str| sc.restarts.borrow().iter().position(|r| r == u).unwrap();
    assert_eq!(at("lc-serve.service"), 0);
    assert!(
        at("spira-runtime-prod.service") < at("a-early.service"),
        "After= names it"
    );
    assert!(
        at("lc-serve.service") < at("a-early.service"),
        "Wants= names it"
    );
}

#[test_id(tdf3pk0)]
#[test]
fn restart_order_follows_after_requires_and_wants_through_a_chain_and_survives_a_cycle() {
    let set = |v: &[(&str, &str)]| {
        v.iter()
            .map(|(n, t)| (n.to_string(), t.to_string()))
            .collect::<Vec<_>>()
    };
    let chain = set(&[
        ("c.service", "[Unit]\nRequires=b.service\n"),
        ("b.service", "[Unit]\nAfter=store.service a.service\n"),
        ("a.service", ""),
        ("store.service", ""),
    ]);
    assert_eq!(
        units::restart_order("store.service", &chain),
        ["store.service", "a.service", "b.service", "c.service"]
    );
    let cycle = set(&[
        ("x.service", "After=y.service\n"),
        ("y.service", "After=x.service\n"),
    ]);
    assert_eq!(
        units::restart_order("store.service", &cycle),
        ["x.service", "y.service"]
    );
    let outside = set(&[("x.service", "After=network.target\n")]);
    assert_eq!(
        units::restart_order("store.service", &outside),
        ["x.service"]
    );
}

/// How many times the fake was asked the state of the running oneshot during an activation.
fn polls_of_the_running_oneshot(oneshot_changes: bool) -> usize {
    let (w, sc) = world_activating_over_an_unchanged_fleet();
    if !oneshot_changes {
        file(
            &w.cfg.unit_dir.join("spira-job-prod.service"),
            "[Service]\nType=oneshot\nExecStart=/bin/true new\n",
        );
    }
    sc.exits_after
        .borrow_mut()
        .insert("spira-job-prod.service".into(), 1_000_000);
    let out = activate_as(&w, &sc, None).unwrap();
    assert!(!sc
        .restarts
        .borrow()
        .iter()
        .chain(sc.kills.borrow().iter())
        .any(|u| u == "spira-job-prod.service"));
    assert_eq!(
        out.deferred.contains(&"spira-job-prod.service".to_string()),
        oneshot_changes,
        "{out:?}"
    );
    assert_eq!(
        sc.states.borrow()["spira-job-prod.service"].active,
        "active"
    );
    let left = *sc
        .exits_after
        .borrow()
        .get("spira-job-prod.service")
        .unwrap();
    1_000_000 - left
}

#[test_id(t1cyqe2)]
#[test]
fn a_running_oneshot_is_neither_restarted_nor_waited_for() {
    assert_eq!(
        polls_of_the_running_oneshot(true),
        polls_of_the_running_oneshot(false),
        "a changed oneshot is read as often as an unchanged one: nothing waits on it"
    );
}

#[test_id(t6d49gl)]
#[test]
fn the_activation_record_is_unlocked_before_its_file_is_closed() {
    let d = testkit::TempDir::new("waiting-unlock");
    let held = crate::waiting::begin(d.path(), A, &["u.service".into()]).unwrap();
    let still_open = held.file().try_clone().unwrap();
    drop(held);
    assert_eq!(
        crate::waiting::query(d.path()),
        Ok(None),
        "a watcher woken by the close would still read an activation"
    );
    drop(still_open);
}

// covers: UC-operator-launchers-14
#[test_id(t2zhwec)]
#[test]
fn a_release_of_this_workspace_ships_cockpit_remote_in_bin() {
    let repo = testkit::manifest_dir().join("..").canonicalize().unwrap();
    let bins = crate::workspace::expected_bins(&repo).unwrap();
    assert!(bins.iter().any(|b| b == "cockpit-remote"), "{bins:?}");
}

// covers: UC-operator-launchers-16
#[test_id(tjgqxai)]
#[test]
fn a_built_release_holds_the_laptop_half_and_its_install_step_executable() {
    let repo = testkit::manifest_dir().join("..").canonicalize().unwrap();
    let halves = [
        "cockpit/remote/cockpit-spira",
        "cockpit/remote/cockpit-spira-install",
    ];
    let extra = halves
        .iter()
        .map(|p| {
            let at = repo.join(p);
            assert!(crate::fsutil::is_executable(&at), "{p} is not executable");
            (p.to_string(), fs::read_to_string(at).unwrap(), true)
        })
        .collect();
    let w = World::with_git(FakeGit {
        extra,
        ..Default::default()
    });
    let cargo = FakeCargo {
        targets: RefCell::default(),
        fails: false,
    };
    let built = build_a(&w, &cargo, None).unwrap();
    for p in halves {
        let held = built.dir.join(p);
        assert!(crate::fsutil::is_executable(&held), "{p}");
        assert_eq!(
            fs::read(held).unwrap(),
            fs::read(repo.join(p)).unwrap(),
            "{p}"
        );
    }
}

#[test_id(t4oe4c9)]
#[test]
fn a_pattern_member_list_ships_the_bins_of_each_crate_it_matches() {
    let t = testkit::TempDir::new("release-glob-members");
    for (rel, body) in [
        (
            "Cargo.toml",
            "[workspace]\nmembers = [\"[a-z]*\"]\nexclude = [\"skipped\"]\n",
        ),
        ("tool/Cargo.toml", "[package]\nname = \"tool\"\n"),
        ("tool/src/main.rs", ""),
        ("skipped/Cargo.toml", "[package]\nname = \"skipped\"\n"),
        ("skipped/src/main.rs", ""),
        ("docs/notes.md", ""),
    ] {
        let p = t.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, body).unwrap();
    }
    assert_eq!(crate::workspace::expected_bins(t.path()).unwrap(), ["tool"]);
}

#[test_id(tvp1ent)]
#[test]
fn verify_refuses_a_release_that_declares_a_program_it_does_not_ship_and_passes_one_that_declares_none(
) {
    let w = World::with_git(FakeGit::default());
    let rel = w.cfg.releases.join(A);
    fs::create_dir_all(&rel).unwrap();
    let seal = || {
        let m = Manifest {
            commit: A.into(),
            built: None,
            repo: None,
            entries: Manifest::scan(&rel).unwrap(),
        };
        fs::write(rel.join("MANIFEST"), m.render()).unwrap();
    };
    let o = verify::VerifyOpts {
        pre_activate: true,
        system_dirs: vec![],
        clean_worker: None,
        nix: &FakeNix::default(),
    };
    seal();
    let p = verify::verify(&w.cfg, A, &o).unwrap();
    assert!(!p.iter().any(|p| p.starts_with("programs:")), "{p:?}");
    file(
        &rel.join("source-fixture/program.json"),
        r#"{"program":"source-fixture"}"#,
    );
    seal();
    let p = verify::verify(&w.cfg, A, &o).unwrap();
    assert!(
        p.iter()
            .any(|p| p.starts_with("programs: source-fixture: cannot start")),
        "{p:?}"
    );
}

// ---------------------------------------------------------------- deployment adapter

use crate::deploy;
use serde_json::{json, Value};

/// An adapter that answers each release's plan from a table and keeps what it was asked. A
/// release is ready unless `not_ready` gives a reason for it.
#[derive(Default)]
struct PlanAdapter {
    plans: RefCell<BTreeMap<String, String>>,
    asked: RefCell<Vec<Value>>,
    verdicts: RefCell<BTreeMap<String, String>>,
    readied: RefCell<Vec<Value>>,
    deadlines: RefCell<Vec<Duration>>,
}

impl deploy::Adapter for PlanAdapter {
    fn render(&self, _program: &Path, request: &str) -> Result<String, String> {
        let ask: Value = serde_json::from_str(request).unwrap();
        let sha = ask["sha"].as_str().unwrap().to_string();
        self.asked.borrow_mut().push(ask);
        self.plans
            .borrow()
            .get(&sha)
            .cloned()
            .ok_or_else(|| format!("no plan for {sha}"))
    }

    fn ready(&self, _program: &Path, request: &str, deadline: Duration) -> Result<(), String> {
        let ask: Value = serde_json::from_str(request).unwrap();
        let sha = ask["sha"].as_str().unwrap().to_string();
        self.readied.borrow_mut().push(ask);
        self.deadlines.borrow_mut().push(deadline);
        match self.verdicts.borrow().get(&sha) {
            Some(why) => Err(why.clone()),
            None => Ok(()),
        }
    }
}

impl PlanAdapter {
    fn plan(&self, sha: &str, files: Vec<Value>) {
        self.answer(sha, &json!({ "files": files }).to_string());
    }
    fn answer(&self, sha: &str, text: &str) {
        self.plans.borrow_mut().insert(sha.into(), text.into());
    }
    fn not_ready(&self, sha: &str, why: &str) {
        self.verdicts.borrow_mut().insert(sha.into(), why.into());
    }
    fn readied_shas(&self) -> Vec<String> {
        self.readied
            .borrow()
            .iter()
            .map(|a| a["sha"].as_str().unwrap().to_string())
            .collect()
    }
}

fn unit_entry(path: &Path, content: &str, enabled: bool) -> Value {
    json!({"path": path, "kind": "unit", "content": content, "mode": "0644", "enabled": enabled})
}

fn env_entry(path: &Path, content: &str, mode: &str) -> Value {
    json!({"path": path, "kind": "environment", "content": content, "mode": mode})
}

const SECRET: &str = "TOKEN=hunter2-never-printed";

fn svc(tag: &str) -> String {
    format!("[Service]\nType=simple\nExecStart=/bin/true {tag}\n")
}

/// A world whose config names a deployment adapter, with releases `A` and `B` (each carrying an
/// unrelated built-in template no plan names) and an environment directory.
struct Planned {
    w: World,
    adapter: PlanAdapter,
    env_dir: PathBuf,
}

impl Planned {
    fn new() -> Planned {
        let mut w = World::with_git(FakeGit::default());
        let program = w._sb.p().join("adapter");
        exe(&program, "#!/bin/sh\nexit 1\n");
        w.cfg.deploy_adapter = program.display().to_string();
        w.cfg.deploy_ready_secs = "77".into();
        let env_dir = w._sb.p().join("env");
        fs::create_dir_all(&env_dir).unwrap();
        file(
            Path::new(&w.cfg.toml_spec().unwrap()),
            "[spira]\nid_prefix = \"sp\"\n",
        );
        let p = Planned {
            w,
            adapter: PlanAdapter::default(),
            env_dir,
        };
        p.release(A, &[]);
        p.release(B, &[]);
        p
    }

    fn release(&self, sha: &str, files: &[(&str, &str)]) {
        let rel = self.w.cfg.releases.join(sha);
        file(&rel.join("systemd/spira-extra.service"), SVC);
        exe(&rel.join("bin/spira-config"), "#!/bin/sh\nexit 0\n");
        for (p, body) in files {
            file(&rel.join(p), body);
        }
        let m = Manifest {
            commit: sha.into(),
            built: None,
            repo: None,
            entries: Manifest::scan(&rel).unwrap(),
        };
        fs::write(rel.join("MANIFEST"), m.render()).unwrap();
    }

    fn unit(&self, name: &str) -> PathBuf {
        self.w.cfg.unit_dir.join(name)
    }

    fn env(&self, name: &str) -> PathBuf {
        self.env_dir.join(name)
    }

    fn sc(&self) -> FakeSystemctl {
        let sc = FakeSystemctl::new(self.w.cfg.unit_dir.clone());
        sc.states.borrow_mut().clear();
        sc
    }

    fn run<T>(&self, sc: &FakeSystemctl, nix: &FakeNix, go: impl FnOnce(&activate::Ctx) -> T) -> T {
        self.run_with(&self.adapter, sc, nix, go)
    }

    fn run_with<T>(
        &self,
        adapter: &dyn deploy::Adapter,
        sc: &FakeSystemctl,
        nix: &FakeNix,
        go: impl FnOnce(&activate::Ctx) -> T,
    ) -> T {
        let reads = FakeReads::serving();
        let forbidden = |_: &Config, _: &str| Err("unit-ensure was called under an adapter".into());
        let ensure: &dyn Fn(&Config, &str) -> Result<(), String> =
            if self.w.cfg.deploy_adapter.is_empty() {
                &activate::ensure_new_units
            } else {
                &forbidden
            };
        let ctx = activate::Ctx {
            adapter,
            unit_ensure: ensure,
            ..ctx_with_nix(&self.w, sc, nix, &reads)
        };
        go(&ctx)
    }

    fn activate(&self, sc: &FakeSystemctl, sha: &str) -> Result<activate::Switched, String> {
        self.run(sc, &FakeNix::default(), |ctx| {
            activate::activate(ctx, sha, None)
        })
    }

    fn rollback(&self, sc: &FakeSystemctl) -> Result<String, String> {
        self.run(sc, &FakeNix::default(), activate::rollback)
    }

    /// Everything an activation may change: files with modes, config, `current`, the service
    /// manager's enabled set and each named unit's run state.
    fn standing(&self, sc: &FakeSystemctl, units: &[&str]) -> Value {
        let tree = |dir: &Path| -> Value {
            let mut m = serde_json::Map::new();
            for e in fs::read_dir(dir).into_iter().flatten().flatten() {
                let p = e.path();
                let mode = fs::metadata(&p).unwrap().permissions().mode() & 0o7777;
                m.insert(
                    e.file_name().to_string_lossy().into_owned(),
                    json!([fs::read_to_string(&p).unwrap_or_default(), mode]),
                );
            }
            Value::Object(m)
        };
        let state = |u: &&str| {
            sc.states
                .borrow()
                .get(*u)
                .is_some_and(|s| s.active == "active")
        };
        json!({
            "units": tree(&self.w.cfg.unit_dir),
            "env": tree(&self.env_dir),
            "config": fs::read_to_string(self.w.cfg.toml_spec().unwrap()).unwrap_or_default(),
            "current": fs::read_link(self.w.cfg.releases.join("current")).ok(),
            "enabled": sc.enabled.borrow().iter().collect::<Vec<_>>(),
            "active": units.iter().map(|u| (u.to_string(), state(u))).collect::<BTreeMap<_, _>>(),
        })
    }
}

use std::os::unix::fs::PermissionsExt;

fn up(sc: &FakeSystemctl, unit: &str, kind: &str) {
    sc.states.borrow_mut().insert(
        unit.into(),
        UnitState {
            active: "active".into(),
            result: "success".into(),
            kind: kind.into(),
        },
    );
}

#[test_id(tmq2nxw)]
#[test]
fn an_adapter_activation_installs_its_plan_with_modes_restarts_what_runs_and_starts_what_is_new() {
    let p = Planned::new();
    let sc = p.sc();
    file(&p.unit("web.service"), &svc("old"));
    up(&sc, "web.service", "simple");
    p.adapter.plan(
        A,
        vec![
            unit_entry(&p.unit("web.service"), &svc("a"), true),
            unit_entry(&p.unit("worker.service"), &svc("w"), true),
            env_entry(&p.env("web.env"), SECRET, "0600"),
        ],
    );

    let out = p.activate(&sc, A).unwrap();

    assert_eq!(fs::read_to_string(p.unit("web.service")).unwrap(), svc("a"));
    assert_eq!(fs::read_to_string(p.env("web.env")).unwrap(), SECRET);
    let mode = |f: &Path| fs::metadata(f).unwrap().permissions().mode() & 0o7777;
    assert_eq!(mode(&p.env("web.env")), 0o600);
    assert_eq!(mode(&p.unit("web.service")), 0o644);
    assert_eq!(current_of(&p.w), A);
    assert_eq!(
        *sc.restarts.borrow(),
        ["web.service"],
        "only what ran is restarted"
    );
    assert_eq!(out.restarted, ["web.service"]);
    assert_eq!(*sc.changes.borrow(), ["enable --now worker.service"]);
    assert_eq!(sc.state("worker.service").unwrap().active, "active");
    assert!(
        !p.unit("spira-extra-prod.service").exists(),
        "no built-in template is rendered"
    );
    let record = deploy::Record::read(&p.w.cfg.state_dir().unwrap()).unwrap();
    let placed: Vec<_> = record
        .files
        .iter()
        .map(|f| (f.kind, f.path.clone(), f.mode, f.enabled))
        .collect();
    assert_eq!(
        placed,
        [
            (deploy::Kind::Unit, p.unit("web.service"), 0o644, true),
            (deploy::Kind::Unit, p.unit("worker.service"), 0o644, true),
            (deploy::Kind::Environment, p.env("web.env"), 0o600, false),
        ]
    );
    assert_eq!(
        record.files[0].digest,
        fsutil::sha256_bytes(svc("a").as_bytes())
    );
    let ask = &p.adapter.asked.borrow()[0];
    assert_eq!(ask["sha"], A);
    assert_eq!(ask["instance"], "prod");
    assert_eq!(ask["unit_dir"], p.w.cfg.unit_dir.display().to_string());
    assert_eq!(
        ask["release"],
        p.w.cfg.releases.join(A).display().to_string()
    );
}

/// Release `B` of [`Planned::new`] over an active `A`: it changes `web.service` (which then
/// fails) and `web.env`, adds `added.service`, drops `dropped.service` and adds a config key.
fn planned_a_then_b() -> (Planned, FakeSystemctl) {
    let p = Planned::new();
    let mut sc = p.sc();
    sc.poison = Some("poisoned".into());
    p.release(B, &[("spira/config-delta.toml", "[spira]\nnew_key = 5\n")]);
    file(&p.unit("web.service"), &svc("old"));
    up(&sc, "web.service", "simple");
    p.adapter.plan(
        A,
        vec![
            unit_entry(&p.unit("web.service"), &svc("a"), true),
            unit_entry(&p.unit("dropped.service"), &svc("d"), true),
            env_entry(&p.env("web.env"), "TOKEN=a", "0600"),
        ],
    );
    p.adapter.plan(
        B,
        vec![
            unit_entry(&p.unit("web.service"), &svc("poisoned"), true),
            unit_entry(&p.unit("added.service"), &svc("n"), true),
            env_entry(&p.env("web.env"), "TOKEN=b", "0640"),
        ],
    );
    sc.enabled.borrow_mut().insert("dropped.service".into());
    (p, sc)
}

#[test_id(t4cjv8e)]
#[test]
fn an_adapter_activation_whose_service_fails_puts_back_every_file_mode_config_and_state() {
    let (p, sc) = planned_a_then_b();
    p.activate(&sc, A).unwrap();
    assert_eq!(sc.state("dropped.service").unwrap().active, "active");
    let units = ["web.service", "dropped.service", "added.service"];
    let before = p.standing(&sc, &units);

    let e = p.activate(&sc, B).unwrap_err();

    assert!(
        e.contains("web.service") && e.contains(&format!("rolled back to {A}")),
        "{e}"
    );
    assert!(!e.contains("UNDO INCOMPLETE"), "{e}");
    assert_eq!(p.standing(&sc, &units), before);
    assert!(
        !p.unit("added.service").exists() && sc.state("added.service").unwrap().active != "active"
    );
}

/// The record as the readers see it, which must describe the files in place and the enabled
/// units `enabled` names.
fn assert_record_describes(p: &Planned, enabled: &[&str], at: &str) {
    let record = deploy::Record::read(&p.w.cfg.state_dir().unwrap()).unwrap();
    assert_eq!(record.departures(), vec![], "{at}");
    assert_eq!(record.enabled_units(), enabled, "{at}");
}

#[test_id(t51nrc7)]
#[test]
fn the_record_describes_the_files_in_place_after_an_activation_and_after_a_failed_one_is_undone() {
    let (p, sc) = planned_a_then_b();

    p.activate(&sc, A).unwrap();
    assert_record_describes(&p, &["web.service", "dropped.service"], "after A");
    p.activate(&sc, B).unwrap_err();

    assert_record_describes(&p, &["web.service", "dropped.service"], "after B is undone");
}

#[test_id(twhtnqh)]
#[test]
fn the_record_describes_the_files_in_place_after_a_rollback() {
    let (p, sc) = planned_a_then_b();
    p.release(B, &[]);
    p.adapter.plan(
        B,
        vec![
            unit_entry(&p.unit("web.service"), &svc("b"), true),
            unit_entry(&p.unit("added.service"), &svc("n"), false),
            env_entry(&p.env("web.env"), "TOKEN=b", "0640"),
        ],
    );
    p.activate(&sc, A).unwrap();
    p.activate(&sc, B).unwrap();
    assert_record_describes(&p, &["web.service"], "after B");

    p.rollback(&sc).unwrap();

    assert_record_describes(
        &p,
        &["web.service", "dropped.service"],
        "after the rollback",
    );
}

#[test_id(t6pj7a1)]
#[test]
fn a_planned_file_that_is_gone_or_changed_afterwards_is_a_departure_named_by_path_without_content()
{
    let (p, sc) = planned_a_then_b();
    p.activate(&sc, A).unwrap();
    let record = deploy::Record::read(&p.w.cfg.state_dir().unwrap()).unwrap();
    assert_eq!(record.departures(), vec![], "positive control: clean first");

    fs::remove_file(p.unit("dropped.service")).unwrap();
    file(&p.unit("web.service"), &svc("edited by hand"));
    file(&p.env("web.env"), "TOKEN=hunter2-edited");
    let said: Vec<_> = record.departures().into_iter().collect();

    let paths: Vec<_> = said.iter().map(|(v, p, _)| (*v, p.clone())).collect();
    assert_eq!(
        paths,
        [
            ("DIFFERS", p.unit("web.service")),
            ("MISSING", p.unit("dropped.service")),
            ("DIFFERS", p.env("web.env")),
        ]
    );
    let held = fs::read_to_string(p.w.cfg.state_dir().unwrap().join("deployed")).unwrap();
    for text in said.iter().map(|(_, _, w)| w.clone()).chain([held]) {
        assert!(
            !text.contains("hunter2") && !text.contains("TOKEN"),
            "{text}"
        );
    }
}

#[test_id(tiyz63f)]
#[test]
fn a_host_that_names_an_adapter_with_no_readable_record_is_not_answered_from_the_builtin_manifest()
{
    let p = Planned::new();
    let state = p.w.cfg.state_dir().unwrap();
    let named = p.w.cfg.deploy_adapter.clone();
    fs::create_dir_all(&state).unwrap();

    assert_eq!(deploy::expected("", &state), Ok(deploy::Expected::Builtin));
    let missing = deploy::expected(&named, &state).unwrap_err();
    assert!(missing.contains("deployed"), "{missing}");
    file(&state.join("deployed"), "unit not a record\n");
    let unreadable = deploy::expected(&named, &state).unwrap_err();
    assert!(unreadable.contains("deployed"), "{unreadable}");
    file(&state.join("deployed"), "");
    assert!(deploy::expected(&named, &state).is_err(), "no unit listed");
}

/// A plan that is one problem: what it says, and what the refusal must name.
fn planned_problems(p: &Planned) -> Vec<(&'static str, String, &'static str)> {
    let good = |name: &str| unit_entry(&p.unit(name), &svc("x"), false);
    let plan = |files: Vec<Value>| json!({ "files": files }).to_string();
    let masked = p.unit("masked.service");
    std::os::unix::fs::symlink(system_paths::DEV_NULL, &masked).unwrap();
    let dir_target = p.unit("dir.service");
    fs::create_dir_all(&dir_target).unwrap();
    let locked = p.w._sb.p().join("locked");
    fs::create_dir_all(&locked).unwrap();
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o500)).unwrap();
    let cfg_file = PathBuf::from(p.w.cfg.toml_spec().unwrap());
    file(&p.unit("spira-keep-prod.service"), &svc("kept"));
    file(
        &p.w.cfg.releases.join(A).join("systemd/spira-keep.service"),
        SVC,
    );
    p.release(A, &[]);
    let real_dir = p.w._sb.p().join("real.d");
    fs::create_dir_all(&real_dir).unwrap();
    fs::create_dir_all(p.unit("web.service.d")).unwrap();
    let alias = p.w._sb.p().join("alias.d");
    std::os::unix::fs::symlink(p.unit("web.service.d"), &alias).unwrap();
    let sym_dir = p.unit("sym.service.d");
    std::os::unix::fs::symlink(&real_dir, &sym_dir).unwrap();
    file(&p.unit("reg.service.d"), "");
    fs::create_dir_all(p.unit("link.service.d")).unwrap();
    std::os::unix::fs::symlink(
        system_paths::DEV_NULL,
        p.unit("link.service.d/20-site.conf"),
    )
    .unwrap();
    vec![
        ("not JSON", "this is not a plan".into(), "not JSON"),
        ("no files", "{}".into(), "no \"files\""),
        (
            "no unit",
            plan(vec![env_entry(&p.env("a.env"), "A=1", "0600")]),
            "has no unit",
        ),
        (
            "a path twice",
            plan(vec![good("a.service"), good("a.service")]),
            "named twice",
        ),
        (
            "a unit outside the unit directory",
            plan(vec![unit_entry(&p.env("a.service"), &svc("x"), false)]),
            "not directly in the unit directory",
        ),
        (
            "a bad unit name",
            plan(vec![good("a.service"), good("not a unit")]),
            "not a valid unit name",
        ),
        (
            "content that is not a unit file",
            plan(vec![unit_entry(&p.unit("a.service"), "echo hi\n", false)]),
            "is not a unit file",
        ),
        (
            "an environment file in the unit directory",
            plan(vec![
                good("a.service"),
                env_entry(&p.unit("a.env"), "A=1", "0600"),
            ]),
            "is in the unit directory",
        ),
        (
            "an environment file in the releases directory",
            plan(vec![
                good("a.service"),
                env_entry(&p.w.cfg.releases.join("a.env"), "A=1", "0600"),
            ]),
            "is in the releases directory",
        ),
        (
            "an environment file in the run directory",
            plan(vec![
                good("a.service"),
                env_entry(&p.w.cfg.run.clone().unwrap().join("a.env"), "A=1", "0600"),
            ]),
            "is in the run directory",
        ),
        (
            "an environment file that is the operator's config",
            plan(vec![good("a.service"), env_entry(&cfg_file, "A=1", "0600")]),
            "file of the operator's config",
        ),
        (
            "a path with a newline, which the line-based record cannot hold",
            plan(vec![
                good("a.service"),
                env_entry(&p.env("a\nb.env"), "A=1", "0600"),
            ]),
            "not a normalised absolute path",
        ),
        (
            "a masked target",
            plan(vec![unit_entry(&masked, &svc("x"), false)]),
            "is a symlink",
        ),
        (
            "a target that is not a regular file",
            plan(vec![unit_entry(&dir_target, &svc("x"), false)]),
            "is not a regular file",
        ),
        (
            "a directory that cannot be written",
            plan(vec![
                good("a.service"),
                env_entry(&locked.join("a.env"), "A=1", "0600"),
            ]),
            "cannot be written",
        ),
        (
            "a drop-in directly in the unit directory",
            plan(vec![
                good("web.service"),
                dropin_entry(&p.unit("20-site.conf"), &frag("x"), "0644"),
            ]),
            "is not exactly",
        ),
        (
            "a drop-in one directory too deep",
            plan(vec![
                good("web.service"),
                dropin_entry(&p.unit("a/b.service.d/20-site.conf"), &frag("x"), "0644"),
            ]),
            "is not exactly",
        ),
        (
            "a drop-in outside the unit directory",
            plan(vec![
                good("web.service"),
                dropin_entry(&p.env("web.service.d/20-site.conf"), &frag("x"), "0644"),
            ]),
            "is not exactly",
        ),
        (
            "a drop-in directory that is not a unit name",
            plan(vec![
                good("web.service"),
                dropin_entry(&p.unit("not a unit.d/20-site.conf"), &frag("x"), "0644"),
            ]),
            "is not <valid unit name>.d",
        ),
        (
            "a fragment that is not .conf",
            plan(vec![
                good("web.service"),
                dropin_entry(&p.unit("web.service.d/20-site.txt"), &frag("x"), "0644"),
            ]),
            "is not a fragment name",
        ),
        (
            "a hidden fragment",
            plan(vec![
                good("web.service"),
                dropin_entry(&p.unit("web.service.d/.hidden.conf"), &frag("x"), "0644"),
            ]),
            "is not a fragment name",
        ),
        (
            "a fragment with no name",
            plan(vec![
                good("web.service"),
                dropin_entry(&p.unit("web.service.d/.conf"), &frag("x"), "0644"),
            ]),
            "is not a fragment name",
        ),
        (
            "a fragment name with a space",
            plan(vec![
                good("web.service"),
                dropin_entry(&p.unit("web.service.d/20 site.conf"), &frag("x"), "0644"),
            ]),
            "is not a fragment name",
        ),
        (
            "a drop-in directory that is a symlink",
            plan(vec![
                good("sym.service"),
                dropin_entry(&sym_dir.join("20-site.conf"), &frag("x"), "0644"),
            ]),
            "is a symlink",
        ),
        (
            "a drop-in directory that is a regular file",
            plan(vec![
                good("reg.service"),
                dropin_entry(&p.unit("reg.service.d/20-site.conf"), &frag("x"), "0644"),
            ]),
            "is not a directory",
        ),
        (
            "a drop-in that is a symlink",
            plan(vec![
                good("link.service"),
                dropin_entry(&p.unit("link.service.d/20-site.conf"), &frag("x"), "0644"),
            ]),
            "is a symlink (an operator's mask)",
        ),
        (
            "a drop-in whose content is not a unit file",
            plan(vec![
                good("web.service"),
                dropin_entry(&p.unit("web.service.d/20-site.conf"), "echo hi\n", "0644"),
            ]),
            "the content of drop-in",
        ),
        (
            "the intake drop-in",
            plan(vec![
                good("web.service"),
                dropin_entry(
                    &p.unit("web.service.d/50-spira-intake.conf"),
                    &frag("x"),
                    "0644",
                ),
            ]),
            "another Spira mechanism",
        ),
        (
            "the cadence drop-in",
            plan(vec![
                good("web.service"),
                dropin_entry(&p.unit("web.service.d/cadence.conf"), &frag("x"), "0644"),
            ]),
            "another Spira mechanism",
        ),
        (
            "the same drop-in twice",
            plan(vec![
                good("web.service"),
                dropin_entry(&p.unit("web.service.d/20-site.conf"), &frag("x"), "0644"),
                dropin_entry(&p.unit("web.service.d/20-site.conf"), &frag("y"), "0644"),
            ]),
            "named twice",
        ),
        (
            "a drop-in reached twice, once through a symlinked directory",
            plan(vec![
                good("web.service"),
                dropin_entry(&p.unit("web.service.d/20-site.conf"), &frag("x"), "0644"),
                dropin_entry(&alias.join("20-site.conf"), &frag("y"), "0644"),
            ]),
            "named twice",
        ),
        (
            "a unit and a drop-in naming the same file",
            plan(vec![
                good("web.service"),
                dropin_entry(&p.unit("web.service"), &frag("x"), "0644"),
            ]),
            "named twice",
        ),
        (
            "a drop-in whose parent is not in the plan",
            plan(vec![
                good("a.service"),
                dropin_entry(&p.unit("web.service.d/20-site.conf"), &frag("x"), "0644"),
            ]),
            "is not a unit of this plan",
        ),
        (
            "an installed unit the built-in renderer manages",
            plan(vec![good("a.service")]),
            "spira-keep-prod.service is installed",
        ),
    ]
}

#[test_id(tkd5hp3)]
#[test]
fn a_plan_with_a_problem_is_refused_naming_it_and_nothing_changes() {
    let p = Planned::new();
    let sc = p.sc();
    let cases = planned_problems(&p);
    for (what, answer, names) in cases {
        p.adapter.answer(A, &answer);
        let nix = FakeNix::default();
        let before = p.standing(&sc, &[]);
        let e = p
            .run(&sc, &nix, |ctx| activate::activate(ctx, A, None))
            .unwrap_err();
        assert!(e.contains(names), "{what}: {e}");
        assert!(e.contains("nothing changed"), "{what}: {e}");
        assert_eq!(p.standing(&sc, &[]), before, "{what}");
        assert!(nix.log.borrow().is_empty(), "{what}: the tool environment");
        let asked_to_change = sc.changes.borrow().len()
            + sc.restarts.borrow().len()
            + sc.disabled.borrow().len()
            + *sc.reloads.borrow();
        assert_eq!(asked_to_change, 0, "{what}: the service manager");
    }
}

#[test_id(t7zq6wb)]
#[test]
fn a_refusal_lists_every_problem_the_plan_has() {
    let p = Planned::new();
    let sc = p.sc();
    p.adapter.plan(
        A,
        vec![
            unit_entry(&p.unit("a.service"), "echo hi\n", false),
            unit_entry(&p.unit("a.service"), &svc("x"), false),
            env_entry(&p.unit("a.env"), "A=1", "0600"),
        ],
    );
    let e = p.activate(&sc, A).unwrap_err();
    for each in ["named twice", "is in the unit directory"] {
        assert!(e.contains(each), "{e}");
    }
    assert!(e.contains("is not a unit file"), "{e}");
}

#[test_id(t9hkw3c)]
#[test]
fn an_adapter_that_is_not_an_executable_path_is_refused_by_its_key_and_nothing_changes() {
    for relative in [true, false] {
        let mut p = Planned::new();
        let value = if relative {
            "relative/adapter".to_string()
        } else {
            p.w._sb.p().join("missing").display().to_string()
        };
        let value = value.as_str();
        p.w.cfg.deploy_adapter = value.into();
        let sc = p.sc();
        let before = p.standing(&sc, &[]);
        let e = p.activate(&sc, A).unwrap_err();
        assert!(
            e.contains("SPIRA_DEPLOY_ADAPTER") && e.contains(value),
            "{e}"
        );
        assert_eq!(p.standing(&sc, &[]), before);
        assert!(p.adapter.asked.borrow().is_empty());
    }
}

#[test_id(tg6s2da)]
#[test]
fn a_rollback_leaves_the_first_plans_files_and_removes_those_only_the_second_placed() {
    let (p, sc) = planned_a_then_b();
    p.release(B, &[]);
    p.adapter.plan(
        B,
        vec![
            unit_entry(&p.unit("web.service"), &svc("b"), true),
            unit_entry(&p.unit("added.service"), &svc("n"), true),
            env_entry(&p.env("web.env"), "TOKEN=b", "0640"),
            env_entry(&p.env("only-b.env"), "ONLY=b", "0600"),
        ],
    );
    p.activate(&sc, A).unwrap();
    p.activate(&sc, B).unwrap();
    assert!(p.unit("added.service").exists() && p.env("only-b.env").exists());

    assert_eq!(p.rollback(&sc).unwrap(), A);

    assert_eq!(current_of(&p.w), A);
    assert_eq!(fs::read_to_string(p.unit("web.service")).unwrap(), svc("a"));
    assert_eq!(
        fs::read_to_string(p.unit("dropped.service")).unwrap(),
        svc("d")
    );
    assert_eq!(fs::read_to_string(p.env("web.env")).unwrap(), "TOKEN=a");
    assert!(!p.unit("added.service").exists() && !p.env("only-b.env").exists());
    assert!(!sc.enabled.borrow().contains("added.service"));
    assert_eq!(sc.state("dropped.service").unwrap().active, "active");
    assert_eq!(p.adapter.asked.borrow().last().unwrap()["sha"], A);
}

#[test_id(tfs7e4k)]
#[test]
fn a_rollback_whose_plan_is_invalid_is_refused_before_anything_changes() {
    let (p, sc) = planned_a_then_b();
    p.release(B, &[]);
    p.adapter
        .plan(B, vec![unit_entry(&p.unit("web.service"), &svc("b"), true)]);
    p.activate(&sc, A).unwrap();
    p.activate(&sc, B).unwrap();
    p.adapter.answer(A, "{}");
    let units = ["web.service", "dropped.service"];
    let before = p.standing(&sc, &units);

    let e = p.rollback(&sc).unwrap_err();

    assert!(e.contains("nothing changed"), "{e}");
    assert_eq!(p.standing(&sc, &units), before);
}

fn dropin_entry(path: &Path, content: &str, mode: &str) -> Value {
    json!({"path": path, "kind": "drop-in", "content": content, "mode": mode})
}

fn frag(tag: &str) -> String {
    format!("[Service]\nEnvironment=SITE={tag}\n")
}

fn mode_of(f: &Path) -> u32 {
    fs::metadata(f).unwrap().permissions().mode() & 0o7777
}

/// `web.service` with a drop-in at `<unit_dir>/web.service.d/20-site.conf`.
fn web_with(p: &Planned, unit: &str, fragment: Option<(&str, &str)>) -> Vec<Value> {
    let mut files = vec![unit_entry(&p.unit("web.service"), &svc(unit), true)];
    files.extend(
        fragment.map(|(c, m)| dropin_entry(&p.unit("web.service.d/20-site.conf"), &frag(c), m)),
    );
    files
}

const SITE: &str = "web.service.d/20-site.conf";

#[test_id(trz2q89)]
#[test]
fn an_activation_places_a_drop_in_in_a_new_directory_records_it_and_restarts_only_its_parent() {
    let p = Planned::new();
    let sc = p.sc();
    file(&p.unit("web.service"), &svc("old"));
    up(&sc, "web.service", "simple");
    p.adapter.plan(A, web_with(&p, "a", Some(("a", "0640"))));
    assert!(
        !p.unit("web.service.d").exists(),
        "positive control: no directory yet"
    );

    p.activate(&sc, A).unwrap();

    let at = p.unit(SITE);
    assert_eq!(fs::read_to_string(&at).unwrap(), frag("a"));
    assert_eq!(mode_of(&at), 0o640);
    let record = deploy::Record::read(&p.w.cfg.state_dir().unwrap()).unwrap();
    let held: Vec<_> = record
        .drop_ins()
        .map(|d| (d.path.clone(), d.mode, d.digest.clone()))
        .collect();
    assert_eq!(
        held,
        [(at, 0o640, fsutil::sha256_bytes(frag("a").as_bytes()))]
    );
    assert_eq!(record.departures(), vec![]);
    assert_eq!(record.enabled_units(), ["web.service"]);
    assert!(*sc.reloads.borrow() > 0);
    assert_eq!(*sc.restarts.borrow(), ["web.service"]);
    assert!(
        sc.changes.borrow().is_empty(),
        "nothing is enabled for a fragment"
    );
    assert_eq!(
        p.adapter.readied.borrow()[0]["units"],
        json!(["web.service"])
    );
}

#[test_id(tjk743t)]
#[test]
fn a_release_that_changes_only_a_drop_ins_content_or_mode_restarts_its_running_parent_and_defers_one_that_is_down(
) {
    for (what, changed) in [("content", ("b", "0640")), ("mode", ("a", "0600"))] {
        for running in [true, false] {
            let p = Planned::new();
            let sc = p.sc();
            file(&p.unit("web.service"), &svc("old"));
            if running {
                up(&sc, "web.service", "simple");
            }
            p.adapter.plan(A, web_with(&p, "a", Some(("a", "0640"))));
            p.adapter.plan(B, web_with(&p, "a", Some(changed)));
            p.activate(&sc, A).unwrap();
            sc.restarts.borrow_mut().clear();

            let out = p.activate(&sc, B).unwrap();

            let at = format!("{what}, running {running}");
            assert_eq!(
                fs::read_to_string(p.unit(SITE)).unwrap(),
                frag(changed.0),
                "{at}"
            );
            assert_eq!(
                mode_of(&p.unit(SITE)),
                u32::from_str_radix(changed.1, 8).unwrap(),
                "{at}"
            );
            if running {
                assert_eq!(*sc.restarts.borrow(), ["web.service"], "{at}");
                assert!(out.deferred.is_empty(), "{at}");
            } else {
                assert!(sc.restarts.borrow().is_empty(), "{at}");
                assert_eq!(out.deferred, ["web.service"], "{at}");
            }
        }
    }
}

#[test_id(tof2kak)]
#[test]
fn a_release_that_omits_a_drop_in_removes_that_file_only_and_a_rollback_puts_it_back() {
    let p = Planned::new();
    let sc = p.sc();
    file(&p.unit("web.service"), &svc("old"));
    up(&sc, "web.service", "simple");
    p.adapter.plan(A, web_with(&p, "a", Some(("a", "0640"))));
    p.adapter.plan(B, web_with(&p, "a", None));
    p.activate(&sc, A).unwrap();
    let other = p.unit("web.service.d/30-unplanned.conf");
    file(&other, &frag("operator"));

    p.activate(&sc, B).unwrap();

    assert!(!p.unit(SITE).exists());
    assert!(other.exists() && p.unit("web.service.d").is_dir());
    assert!(sc.disabled.borrow().is_empty());
    assert!(!sc.changes.borrow().iter().any(|c| c.contains("disable")));
    p.rollback(&sc).unwrap();
    assert_eq!(fs::read_to_string(p.unit(SITE)).unwrap(), frag("a"));
    assert_eq!(mode_of(&p.unit(SITE)), 0o640);
}

#[test_id(tozxjh7)]
#[test]
fn a_failed_activation_puts_a_drop_in_back_whether_it_changed_went_or_was_added() {
    let a = Some(("a", "0640"));
    for (what, b) in [
        ("changed", Some(("b", "0600"))),
        ("omitted", None),
        ("added", a),
    ] {
        let p = Planned::new();
        let mut sc = p.sc();
        sc.poison = Some("poisoned".into());
        file(&p.unit("web.service"), &svc("old"));
        up(&sc, "web.service", "simple");
        let first = if what == "added" { None } else { a };
        p.adapter.plan(A, web_with(&p, "a", first));
        p.adapter.plan(B, web_with(&p, "poisoned", b));
        p.activate(&sc, A).unwrap();
        let record = fs::read_to_string(p.w.cfg.state_dir().unwrap().join("deployed")).unwrap();
        let before = first.map(|(c, _)| (frag(c), mode_of(&p.unit(SITE))));

        let e = p.activate(&sc, B).unwrap_err();

        assert!(e.contains(&format!("rolled back to {A}")), "{what}: {e}");
        assert!(!e.contains("UNDO INCOMPLETE"), "{what}: {e}");
        let after = p.unit(SITE).exists().then(|| {
            (
                fs::read_to_string(p.unit(SITE)).unwrap(),
                mode_of(&p.unit(SITE)),
            )
        });
        assert_eq!(after, before, "{what}");
        let held = fs::read_to_string(p.w.cfg.state_dir().unwrap().join("deployed")).unwrap();
        assert_eq!(held, record, "{what}");
    }
}

#[test_id(ti52sey)]
#[test]
fn a_recorded_drop_in_whose_directory_is_gone_is_nothing_to_remove() {
    let p = Planned::new();
    let sc = p.sc();
    file(&p.unit("web.service"), &svc("old"));
    p.adapter.plan(A, web_with(&p, "a", Some(("a", "0640"))));
    p.adapter.plan(B, web_with(&p, "a", None));
    p.activate(&sc, A).unwrap();
    assert!(p.unit(SITE).exists(), "positive control: it was placed");
    fs::remove_dir_all(p.unit("web.service.d")).unwrap();

    p.activate(&sc, B).unwrap();

    assert!(!p.unit("web.service.d").exists());
    let record = deploy::Record::read(&p.w.cfg.state_dir().unwrap()).unwrap();
    assert_eq!(record.drop_ins().count(), 0);
}

#[test_id(thoj2xd)]
#[test]
fn emptying_the_key_removes_a_recorded_drop_in() {
    let mut p = Planned::new();
    let sc = p.sc();
    file(&p.unit("web.service"), &svc("old"));
    p.adapter.plan(A, web_with(&p, "a", Some(("a", "0640"))));
    p.activate(&sc, A).unwrap();
    assert!(p.unit(SITE).exists(), "positive control: it was placed");
    p.w.cfg.deploy_adapter = String::new();
    p.release(B, &[]);

    p.activate(&sc, B).unwrap();

    assert!(!p.unit(SITE).exists());
}

#[test_id(tpeg918)]
#[test]
fn a_plan_that_the_operators_manifest_declares_a_drop_in_of_is_refused_naming_both_until_it_is_undeclared(
) {
    let mut p = Planned::new();
    let sc = p.sc();
    let manifest = p.w._sb.p().join("local-units.toml");
    p.w.cfg.local_units = manifest.display().to_string();
    file(&p.unit("web.service"), &svc("old"));
    file(&p.unit(SITE), &frag("operator"));
    p.adapter.plan(A, web_with(&p, "a", Some(("a", "0640"))));
    file(
        &manifest,
        &format!("[[unit]]\npath = \"{SITE}\"\nbead = \"sp-x\"\n"),
    );

    let e = p.activate(&sc, A).unwrap_err();

    assert!(
        e.contains(&p.unit(SITE).display().to_string())
            && e.contains(&manifest.display().to_string()),
        "{e}"
    );
    assert!(e.contains("nothing changed"), "{e}");
    assert_eq!(fs::read_to_string(p.unit(SITE)).unwrap(), frag("operator"));
    file(&manifest, "");
    p.adapter.plan(B, web_with(&p, "a", Some(("a", "0640"))));
    p.activate(&sc, B).unwrap();
    assert_eq!(fs::read_to_string(p.unit(SITE)).unwrap(), frag("a"));
}

#[test_id(tdrjbbu)]
#[test]
fn a_manifest_that_exists_and_cannot_be_read_refuses_a_plan_with_a_drop_in_and_an_absent_one_declares_nothing(
) {
    let mut p = Planned::new();
    let sc = p.sc();
    file(&p.unit("web.service"), &svc("old"));
    p.adapter.plan(A, web_with(&p, "a", Some(("a", "0640"))));
    p.w.cfg.local_units = p.w._sb.p().join("absent.toml").display().to_string();
    let unreadable = p.w._sb.p().join("unreadable");
    fs::create_dir_all(&unreadable).unwrap();

    p.w.cfg.local_units = unreadable.display().to_string();
    let e = p.activate(&sc, A).unwrap_err();
    assert!(
        e.contains(&unreadable.display().to_string()) && e.contains("nothing changed"),
        "{e}"
    );
    assert!(!p.unit(SITE).exists());
    p.adapter.plan(B, web_with(&p, "a", None));
    p.activate(&sc, B).unwrap();
    p.w.cfg.local_units = p.w._sb.p().join("absent.toml").display().to_string();
    let c = "cccccccccccccccccccccccccccccccccccccccc";
    p.release(c, &[]);
    p.adapter.plan(c, web_with(&p, "a", Some(("a", "0640"))));
    p.activate(&sc, c).unwrap();
    assert!(p.unit(SITE).exists());
}

#[test_id(t5bynke)]
#[test]
fn a_record_of_units_and_environment_files_loads_as_before_and_one_with_a_drop_in_round_trips() {
    let p = Planned::new();
    let state = p.w.cfg.state_dir().unwrap();
    fs::create_dir_all(&state).unwrap();
    let d = "a".repeat(64);
    let old = format!("unit {d} 0644 enabled /u/web.service\nenvironment {d} 0600 - /e/web.env\n");
    file(&state.join("deployed"), &old);
    let record = deploy::Record::load(&state).unwrap().unwrap();
    assert_eq!(record.files.len(), 2);
    assert!(record.drop_ins().next().is_none());
    record.save(&state).unwrap();
    assert_eq!(fs::read_to_string(state.join("deployed")).unwrap(), old);

    let with = format!("{old}drop-in {d} 0640 - /u/web.service.d/20-site.conf\n");
    file(&state.join("deployed"), &with);
    let record = deploy::Record::load(&state).unwrap().unwrap();
    assert_eq!(record.drop_ins().count(), 1);
    record.save(&state).unwrap();
    assert_eq!(fs::read_to_string(state.join("deployed")).unwrap(), with);
}

#[test_id(t3v9mqn)]
#[test]
fn emptying_the_key_removes_what_the_recorded_plan_placed_and_a_failed_activation_puts_it_back() {
    let mut p = Planned::new();
    let sc = p.sc();
    file(&p.unit("web.service"), &svc("old"));
    up(&sc, "web.service", "simple");
    p.adapter.plan(
        A,
        vec![
            unit_entry(&p.unit("web.service"), &svc("a"), true),
            unit_entry(&p.unit("worker.service"), &svc("w"), true),
            env_entry(&p.env("web.env"), SECRET, "0600"),
        ],
    );
    p.activate(&sc, A).unwrap();
    assert!(sc.enabled.borrow().contains("worker.service"));
    let units = ["web.service", "worker.service"];
    p.w.cfg.deploy_adapter = String::new();
    p.release(B, &[]);
    let before = p.standing(&sc, &units);
    sc.reload_fails_once.set(true);

    let e = p.activate(&sc, B).unwrap_err();

    assert!(e.contains("daemon-reload failed"), "{e}");
    assert_eq!(p.standing(&sc, &units), before, "a failure puts them back");

    let c = "cccccccccccccccccccccccccccccccccccccccc";
    p.release(c, &[]);
    p.activate(&sc, c).unwrap();

    assert!(!p.env("web.env").exists() && !p.unit("worker.service").exists());
    assert!(!sc.enabled.borrow().contains("worker.service"));
    assert!(
        !p.w.cfg.state_dir().unwrap().join("deployed").exists(),
        "no plan stands any more"
    );
}

#[test_id(tbn8x2r)]
#[test]
fn an_environment_files_content_appears_in_no_error_report_or_record() {
    let (p, sc) = planned_a_then_b();
    let said = RefCell::new(String::new());
    let reads = FakeReads::serving();
    let nix = FakeNix::default();
    let secret_env = |sha: &str, tag: &str| {
        p.adapter.plan(
            sha,
            vec![
                unit_entry(&p.unit("web.service"), &svc(tag), true),
                env_entry(&p.env("web.env"), SECRET, "0600"),
            ],
        );
    };
    let run = |sha: &str| {
        let report = |l: &str| said.borrow_mut().push_str(l);
        let ctx = activate::Ctx {
            adapter: &p.adapter,
            report: &report,
            unit_ensure: &|_, _| Err("unit-ensure was called under an adapter".into()),
            ..ctx_with_nix(&p.w, &sc, &nix, &reads)
        };
        activate::activate(&ctx, sha, None)
    };

    secret_env(A, "a");
    let ok = run(A);
    secret_env(B, "poisoned");
    let failed = run(B).unwrap_err();
    p.adapter
        .answer(B, &format!("{{\"files\": [{{\"path\": \"{SECRET}\"}}]}}"));
    let refused = run(B).unwrap_err();

    for text in [format!("{ok:?}"), failed, refused, said.into_inner()] {
        assert!(!text.contains("hunter2"), "{text}");
    }
    let state = p.w.cfg.state_dir().unwrap();
    for f in fs::read_dir(&state).unwrap().flatten() {
        let held = fs::read_to_string(f.path()).unwrap_or_default();
        assert!(!held.contains("hunter2"), "{}", f.path().display());
    }
    assert_eq!(
        fs::metadata(p.env("web.env")).unwrap().permissions().mode() & 0o7777,
        0o600
    );
}

#[test_id(t8wy5ph)]
#[test]
fn a_secret_is_created_with_its_planned_mode_and_never_wider_while_it_is_written() {
    let dir = TempDir::new("deploy-secret");
    let path = dir.join("web.env");
    let old = std::fs::read_dir(dir.path()).unwrap().count();
    assert_eq!(old, 0);
    deploy::write_file(&path, SECRET.as_bytes(), 0o600).unwrap();
    let mode = |f: &Path| fs::metadata(f).unwrap().permissions().mode() & 0o7777;
    assert_eq!(mode(&path), 0o600);
    deploy::write_file(&path, b"again", 0o640).unwrap();
    assert_eq!(mode(&path), 0o640);
    assert_eq!(
        fs::read_dir(dir.path()).unwrap().count(),
        1,
        "no temporary is left"
    );
}

// ---------------------------------------------------------------- readiness probe

use crate::machine::{self, Previous, Ready};

/// Wraps a [`PlanAdapter`] and keeps what the host looked like each time the probe was asked.
struct Watching<'a> {
    inner: &'a PlanAdapter,
    sc: &'a FakeSystemctl,
    p: &'a Planned,
    seen: RefCell<Vec<Value>>,
}

impl deploy::Adapter for Watching<'_> {
    fn render(&self, program: &Path, request: &str) -> Result<String, String> {
        self.inner.render(program, request)
    }

    fn ready(&self, program: &Path, request: &str, deadline: Duration) -> Result<(), String> {
        let state = self.p.w.cfg.state_dir().unwrap();
        let ask: Value = serde_json::from_str(request).unwrap();
        let sha = ask["sha"].as_str().unwrap();
        let history = fs::read_to_string(state.join("history")).unwrap_or_default();
        self.seen.borrow_mut().push(json!({
            "sha": sha,
            "restarts": self.sc.restarts.borrow().len(),
            "web_up": self.sc.states.borrow().get("web.service").is_some_and(|s| s.active == "active"),
            "current": fs::read_link(self.p.w.cfg.releases.join("current")).ok(),
            "waiting": crate::waiting::query(&state).unwrap().map(|w| w.sha),
            "recorded": machine::load(&state, sha).unwrap().and_then(|r| r.state()).map(|s| s.as_str()),
            "in_history": history.contains(sha),
        }));
        self.inner.ready(program, request, deadline)
    }
}

fn record_of(p: &Planned, sha: &str) -> machine::Release {
    machine::load(&p.w.cfg.state_dir().unwrap(), sha)
        .unwrap()
        .unwrap()
}

fn last_event(p: &Planned, sha: &str) -> machine::ReleaseEvent {
    record_of(p, sha).events.last().unwrap().clone()
}

/// `A` active, and `B` a release that changes `web.service` without breaking it, so only its probe
/// can fail it.
fn planned_a_then_a_sound_b() -> (Planned, FakeSystemctl) {
    let p = Planned::new();
    let sc = p.sc();
    file(&p.unit("web.service"), &svc("old"));
    up(&sc, "web.service", "simple");
    for (sha, tag) in [(A, "a"), (B, "b")] {
        p.adapter.plan(
            sha,
            vec![
                unit_entry(&p.unit("web.service"), &svc(tag), true),
                env_entry(&p.env("web.env"), &format!("TOKEN={tag}"), "0600"),
            ],
        );
    }
    (p, sc)
}

#[test_id(t9yt8g2)]
#[test]
fn a_release_whose_probe_passes_is_active_and_its_event_carries_the_ready_outcome() {
    let (p, sc) = planned_a_then_a_sound_b();
    let watch = Watching {
        inner: &p.adapter,
        sc: &sc,
        p: &p,
        seen: RefCell::new(vec![]),
    };

    p.run_with(&watch, &sc, &FakeNix::default(), |ctx| {
        activate::activate(ctx, A, None)
    })
    .unwrap();

    assert_eq!(
        *watch.seen.borrow(),
        [json!({
            "sha": A, "restarts": 1, "web_up": true, "current": A, "waiting": A,
            "recorded": null, "in_history": false,
        })],
        "the units are up, current is switched, nothing is recorded, and `release activating` names it"
    );
    let e = last_event(&p, A);
    assert_eq!(e.to, machine::ReleaseState::Activated);
    assert_eq!(e.ready, Some(Ready::Yes));
    assert_eq!(
        *p.adapter.deadlines.borrow(),
        [Duration::from_secs(77)],
        "the probe is given the configured deadline"
    );
    let ask = &p.adapter.readied.borrow()[0];
    assert_eq!(ask["instance"], "prod");
    assert_eq!(ask["units"], json!(["web.service"]));
    assert_eq!(
        ask["release"],
        p.w.cfg.releases.join(A).display().to_string()
    );
}

#[test_id(tcha66y)]
#[test]
fn a_release_whose_probe_fails_is_undone_and_the_restored_release_is_probed_after_its_units_restart(
) {
    let (p, sc) = planned_a_then_a_sound_b();
    p.activate(&sc, A).unwrap();
    let units = ["web.service"];
    let before = p.standing(&sc, &units);
    let restarts_before = sc.restarts.borrow().len();
    p.adapter.not_ready(B, "the database is not reachable");
    p.adapter.readied.borrow_mut().clear();
    let watch = Watching {
        inner: &p.adapter,
        sc: &sc,
        p: &p,
        seen: RefCell::new(vec![]),
    };

    let e = p
        .run_with(&watch, &sc, &FakeNix::default(), |ctx| {
            activate::activate(ctx, B, None)
        })
        .unwrap_err();

    assert_eq!(p.standing(&sc, &units), before);
    assert!(e.contains("the database is not reachable"), "{e}");
    assert!(
        e.contains(&format!("previous release {A} restored and ready")),
        "{e}"
    );
    assert_eq!(p.adapter.readied_shas(), [B, A]);
    let seen = watch.seen.borrow();
    assert_eq!(
        seen[1]["restarts"].as_u64().unwrap() - restarts_before as u64,
        2,
        "the previous release is asked after the undo restarted its units"
    );
    assert_eq!(seen[1]["current"], A);
    let rec = last_event(&p, B);
    assert_eq!(rec.to, machine::ReleaseState::RolledBack);
    assert!(
        rec.reason.contains("the database is not reachable"),
        "{}",
        rec.reason
    );
    assert_eq!(
        rec.ready,
        Some(Ready::No("the database is not reachable".into()))
    );
    assert_eq!(
        rec.previous,
        Some(Previous::Release {
            sha: A.into(),
            ready: Ready::Yes
        })
    );
}

#[test_id(t59439i)]
#[test]
fn a_failed_release_and_a_restored_one_that_are_both_not_ready_both_say_why() {
    let (p, sc) = planned_a_then_a_sound_b();
    p.activate(&sc, A).unwrap();
    p.adapter.not_ready(B, "queue is full");
    p.adapter.not_ready(A, "cache is cold");

    let e = p.activate(&sc, B).unwrap_err();

    assert!(
        e.contains("queue is full") && e.contains("cache is cold"),
        "{e}"
    );
    assert!(
        e.contains(&format!("previous release {A} restored and NOT READY")),
        "{e}"
    );
    assert_eq!(current_of(&p.w), A);
    let rec = last_event(&p, B);
    assert_eq!(rec.ready, Some(Ready::No("queue is full".into())));
    assert_eq!(
        rec.previous,
        Some(Previous::Release {
            sha: A.into(),
            ready: Ready::No("cache is cold".into())
        })
    );
}

#[test_id(tk41y85)]
#[test]
fn a_failed_first_release_says_there_was_no_previous_one_and_is_probed_once() {
    let (p, sc) = planned_a_then_a_sound_b();
    p.adapter.not_ready(A, "not yet");

    let e = p.activate(&sc, A).unwrap_err();

    assert!(e.contains("not yet"), "{e}");
    assert!(
        e.contains("there was no previous release to restore"),
        "{e}"
    );
    assert_eq!(p.adapter.readied_shas(), [A]);
    let rec = last_event(&p, A);
    assert_eq!(rec.previous, Some(Previous::NoRelease));
    assert_eq!(rec.ready, Some(Ready::No("not yet".into())));
}

#[test_id(tlfgjol)]
#[test]
fn a_release_whose_unit_fails_to_come_up_is_never_probed_and_the_restored_one_is() {
    let (p, mut sc) = planned_a_then_a_sound_b();
    sc.poison = Some("poisoned".into());
    p.activate(&sc, A).unwrap();
    p.adapter.plan(
        B,
        vec![unit_entry(&p.unit("web.service"), &svc("poisoned"), true)],
    );
    p.adapter.readied.borrow_mut().clear();

    let e = p.activate(&sc, B).unwrap_err();

    assert!(e.contains("web.service"), "{e}");
    assert_eq!(p.adapter.readied_shas(), [A]);
    let rec = last_event(&p, B);
    assert_eq!(rec.ready, None, "no probe was asked of the failed release");
    assert_eq!(
        rec.previous,
        Some(Previous::Release {
            sha: A.into(),
            ready: Ready::Yes
        })
    );
}

#[test_id(tgek48h)]
#[test]
fn a_probe_that_overran_or_could_not_be_run_undoes_the_activation_with_that_reason() {
    for why in [
        "adapter ready overran its deadline of 77 s",
        "cannot run adapter ready: No such file or directory",
    ] {
        let (p, sc) = planned_a_then_a_sound_b();
        p.activate(&sc, A).unwrap();
        p.adapter.not_ready(B, why);

        let e = p.activate(&sc, B).unwrap_err();

        assert!(e.contains(why), "{e}");
        assert_eq!(current_of(&p.w), A);
        assert_eq!(last_event(&p, B).ready, Some(Ready::No(why.into())));
    }
}

#[test_id(t07r4eu)]
#[test]
fn a_restored_release_whose_unit_is_not_up_is_reported_not_ready_without_a_probe() {
    let (p, mut sc) = planned_a_then_a_sound_b();
    sc.poison = Some("poisoned".into());
    p.activate(&sc, A).unwrap();
    p.adapter.plan(
        B,
        vec![unit_entry(&p.unit("web.service"), &svc("poisoned"), true)],
    );
    p.adapter.readied.borrow_mut().clear();
    sc.slow_starts
        .borrow_mut()
        .insert("web.service".into(), usize::MAX);

    let e = p.activate(&sc, B).unwrap_err();

    assert!(
        e.contains(&format!("previous release {A} restored and NOT READY")),
        "{e}"
    );
    assert!(p.adapter.readied.borrow().is_empty(), "{e}");
    assert!(matches!(
        last_event(&p, B).previous,
        Some(Previous::Release {
            ready: Ready::No(_),
            ..
        })
    ));
}

#[test_id(tcl9548)]
#[test]
fn a_rollback_whose_target_is_not_ready_stays_on_the_target_and_names_why() {
    let (p, sc) = planned_a_then_a_sound_b();
    p.activate(&sc, A).unwrap();
    p.activate(&sc, B).unwrap();
    p.adapter.not_ready(A, "the worker pool is empty");
    p.adapter.readied.borrow_mut().clear();

    let e = p.rollback(&sc).unwrap_err();

    assert!(
        e.contains("the worker pool is empty") && e.contains(A),
        "{e}"
    );
    assert_eq!(current_of(&p.w), A);
    assert_eq!(p.adapter.readied_shas(), [A]);
}

/// `A` then `B` activated, B's activation having changed a config key and saved its undo record.
fn planned_a_then_b_that_changed_a_key() -> (Planned, FakeSystemctl) {
    let (p, sc) = planned_a_then_a_sound_b();
    p.release(
        B,
        &[("spira/config-delta.toml", "[spira]\nb_only_key = \"b\"\n")],
    );
    p.activate(&sc, A).unwrap();
    p.run(&sc, &FakeNix::default(), |ctx| {
        activate::activate(ctx, B, Some("hold the line"))
    })
    .unwrap();
    let state = p.w.cfg.state_dir().unwrap();
    assert!(config_delta::load_undo(&state, B).unwrap().is_some());
    assert!(activate::read_hotfix(&state).unwrap().is_some());
    p.adapter.readied.borrow_mut().clear();
    (p, sc)
}

fn required_rollback(p: &Planned, sc: &FakeSystemctl) -> Result<String, String> {
    p.run(sc, &FakeNix::default(), activate::rollback_requiring_ready)
}

fn records(p: &Planned) -> Value {
    let state = p.w.cfg.state_dir().unwrap();
    json!({
        "history": activate::read_history(&state).unwrap().len(),
        "hotfix": activate::read_hotfix(&state).unwrap().map(|h| (h.sha, h.reason, h.at)),
        "retired": config_delta::load_retired(&state),
        "undo": config_delta::load_undo(&state, B).unwrap().is_some(),
        "deployed": format!("{:?}", deploy::read_record(&state).unwrap()),
        "b_state": record_of(p, B).state().map(|s| format!("{s:?}")),
    })
}

fn assert_refused_and_retained(
    p: &Planned,
    sc: &FakeSystemctl,
    before: &Value,
    records_before: &Value,
    probed: &[&str],
    e: &str,
) {
    assert!(e.contains(A) && e.contains("release rollback"), "{e}");
    assert!(
        e.contains(&format!("previous release {B} restored and ready")),
        "{e}"
    );
    assert_eq!(current_of(&p.w), B);
    assert_eq!(&p.standing(sc, &["web.service"]), before);
    assert_eq!(&records(p), records_before);
    assert_eq!(p.adapter.readied_shas(), probed);
}

#[test_id(tr1q7ke)]
#[test]
fn a_required_rollback_whose_target_is_not_ready_restores_the_starting_release_and_keeps_its_records(
) {
    let (p, sc) = planned_a_then_b_that_changed_a_key();
    let before = p.standing(&sc, &["web.service"]);
    let records_before = records(&p);
    p.adapter.not_ready(A, "the worker pool is empty");

    let e = required_rollback(&p, &sc).unwrap_err();

    assert!(e.contains("the worker pool is empty"), "{e}");
    assert_refused_and_retained(&p, &sc, &before, &records_before, &[A, B], &e);
}

#[test_id(t2d5vnm)]
#[test]
fn a_required_rollback_whose_unit_does_not_come_up_restores_the_starting_release_and_names_the_unit(
) {
    let (p, sc) = planned_a_then_b_that_changed_a_key();
    let before = p.standing(&sc, &["web.service"]);
    let records_before = records(&p);
    sc.slow_starts.borrow_mut().insert("web.service".into(), 1);

    let e = required_rollback(&p, &sc).unwrap_err();

    assert!(
        e.contains("web.service") && e.contains("did not come up"),
        "{e}"
    );
    assert_refused_and_retained(&p, &sc, &before, &records_before, &[B], &e);
}

#[test_id(tk8w3zc)]
#[test]
fn a_required_rollback_retried_once_the_target_is_ready_stands_and_pops_the_history() {
    let (p, sc) = planned_a_then_b_that_changed_a_key();
    p.adapter.not_ready(A, "the worker pool is empty");
    required_rollback(&p, &sc).unwrap_err();
    p.adapter.verdicts.borrow_mut().remove(A);

    let sha = required_rollback(&p, &sc).unwrap();

    let state = p.w.cfg.state_dir().unwrap();
    assert_eq!(activate::read_hotfix(&state).unwrap(), None);
    assert_eq!(sha, A);
    assert_eq!(current_of(&p.w), A);
    assert_eq!(activate::read_history(&state).unwrap().len(), 1);
    assert!(config_delta::load_undo(&state, B).unwrap().is_none());
    let config = fs::read_to_string(p.w.cfg.toml_spec().unwrap()).unwrap();
    assert!(!config.contains("b_only_key"), "{config}");
}

#[test_id(tz6b0hu)]
#[test]
fn a_required_rollback_with_no_adapter_and_units_up_behaves_as_a_plain_rollback() {
    let (mut p, sc) = planned_a_then_a_sound_b();
    p.w.cfg.deploy_adapter.clear();
    p.activate(&sc, A).unwrap();
    p.activate(&sc, B).unwrap();

    let sha = required_rollback(&p, &sc).unwrap();

    assert_eq!(sha, A);
    assert_eq!(current_of(&p.w), A);
    assert_eq!(
        activate::read_history(&p.w.cfg.state_dir().unwrap())
            .unwrap()
            .len(),
        1
    );
}

#[test_id(toihmki)]
#[test]
fn release_status_json_prints_both_outcomes_of_a_failed_activation_as_fields() {
    let (p, sc) = planned_a_then_a_sound_b();
    p.activate(&sc, A).unwrap();
    p.adapter.not_ready(B, "queue is full");
    p.adapter.not_ready(A, "cache is cold");
    p.activate(&sc, B).unwrap_err();

    let all = machine::status_all_json(&p.w.cfg.state_dir().unwrap(), Some(A)).unwrap();

    let b = all["releases"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["sha"] == B)
        .unwrap();
    let last = b["events"].as_array().unwrap().last().unwrap();
    assert_eq!(
        last["ready"],
        json!({"ready": false, "reason": "queue is full"})
    );
    assert_eq!(
        last["previous"],
        json!({"sha": A, "ready": false, "reason": "cache is cold"})
    );
    let a = all["releases"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["sha"] == A)
        .unwrap();
    assert_eq!(
        a["events"].as_array().unwrap().last().unwrap()["ready"],
        json!({"ready": true})
    );
}

#[test_id(t5lqasj)]
#[test]
fn a_probe_deadline_that_cannot_be_read_refuses_the_activation_before_anything_changes() {
    for (value, refusal) in [
        ("0", ""),
        ("soon", ""),
        ("", ""),
        ("", "unregistered in this release"),
    ] {
        let (mut p, sc) = planned_a_then_a_sound_b();
        p.w.cfg.deploy_ready_secs = value.into();
        p.w.cfg.deploy_ready_secs_refusal = refusal.into();
        let before = p.standing(&sc, &["web.service"]);

        let e = p.activate(&sc, A).unwrap_err();

        assert!(
            e.contains("SPIRA_DEPLOY_READY_SECS") && e.contains("nothing changed"),
            "{e}"
        );
        assert_eq!(p.standing(&sc, &["web.service"]), before);
        assert!(p.adapter.asked.borrow().is_empty() && p.adapter.readied.borrow().is_empty());
    }
}

#[test_id(tz4mo39)]
#[test]
fn an_activation_with_no_adapter_asks_no_probe_and_records_no_outcome() {
    let w = world_activating_a_changed_unit();
    let sc = FakeSystemctl::new(w.cfg.unit_dir.clone());

    activate_with(&w, &sc).unwrap();

    let rec = crate::machine::load(&w.cfg.state_dir().unwrap(), A)
        .unwrap()
        .unwrap();
    let last = rec.events.last().unwrap();
    assert_eq!((last.ready.clone(), last.previous.clone()), (None, None));
    let json = rec.status_json(0);
    let last = json["events"].as_array().unwrap().last().unwrap().clone();
    assert!(
        last.get("ready").is_none() && last.get("previous").is_none(),
        "{last}"
    );
}

/// A world whose one config layer holds `layer`, a delta adding `spira.runtime_intake_gh_secs`
/// and a validator that accepts anything.
fn prepared_layer(layer: &str, delta: &str) -> (World, config_delta::Txn, PathBuf) {
    let w = World::with_git(delta_git(""));
    let path = PathBuf::from(w.cfg.toml_spec().unwrap());
    file(&path, layer);
    let rel = w.cfg.releases.join("new");
    fs::create_dir_all(rel.join("bin")).unwrap();
    testkit::write_exe(rel.join("bin/spira-config"), "#!/bin/sh\nexit 0\n");
    tree_declaring(&rel, &["SPIRA_OTHER_SECS"]);
    let delta = config_delta::Delta::parse(delta).unwrap();
    let txn = config_delta::prepare(&w.cfg, &rel, &delta, false).unwrap();
    (w, txn, path)
}

const OPERATOR_LAYER: &str =
    "[spira]\nid_prefix = \"sp\"\nmax_dwarves = 0\nround_vm_disk_need_gib = 3\n";
const ADDS_A_KEY: &str = "[spira]\nruntime_intake_gh_secs = 60\n";

fn operator_sets_max_dwarves(path: &Path) {
    let text = fs::read_to_string(path).unwrap();
    file(path, &text.replace("max_dwarves = 0", "max_dwarves = 5"));
}

#[test_id(ta5st8b)]
#[test]
fn a_key_set_while_an_activation_runs_survives_its_writes() {
    let (_w, txn, path) = prepared_layer(OPERATOR_LAYER, ADDS_A_KEY);
    operator_sets_max_dwarves(&path);
    txn.apply_pre().unwrap();
    txn.apply_post().unwrap();
    let t: toml::Table = fs::read_to_string(&path).unwrap().parse().unwrap();
    assert_eq!(t["spira"]["max_dwarves"].as_integer(), Some(5));
    assert_eq!(t["spira"]["runtime_intake_gh_secs"].as_integer(), Some(60));
}

#[test_id(tyei95a)]
#[test]
fn a_key_set_while_an_activation_runs_survives_its_rollback_which_removes_only_the_added_key() {
    let (_w, txn, path) = prepared_layer(OPERATOR_LAYER, ADDS_A_KEY);
    txn.apply_pre().unwrap();
    operator_sets_max_dwarves(&path);
    assert!(txn.restore().is_empty());
    let t: toml::Table = fs::read_to_string(&path).unwrap().parse().unwrap();
    assert_eq!(t["spira"]["max_dwarves"].as_integer(), Some(5));
    assert!(t["spira"].get("runtime_intake_gh_secs").is_none());
}

fn record_writers(layer: &Path, keys: &[(&str, spira_config::writers::Writer)]) {
    let text = fs::read_to_string(layer).unwrap();
    spira_config::writers::record(layer, &text, keys).unwrap();
}

#[test_id(t0ruvb1)]
#[test]
fn a_renamed_key_takes_its_old_keys_writer_and_a_dropped_key_loses_its_own() {
    use spira_config::writers::{read, Writer};
    let (w, txn, path) = prepared_layer(OPERATOR_LAYER, ADDS_A_KEY);
    drop(txn);
    record_writers(
        &path,
        &[
            ("spira.max_dwarves", Writer::Operator),
            ("spira.round_vm_disk_need_gib", Writer::Install),
        ],
    );
    let delta = config_delta::Delta::parse(
        "removed = [\"spira.round_vm_disk_need_gib\"]\n[renamed]\n\"spira.max_dwarves\" = \"spira.other_secs\"\n",
    )
    .unwrap();
    let rel = w.cfg.releases.join("new");
    let txn = config_delta::prepare(&w.cfg, &rel, &delta, false).unwrap();

    txn.apply_pre().unwrap();
    txn.apply_post().unwrap();

    let after = read(&path).unwrap();
    assert_eq!(
        after.into_iter().collect::<Vec<_>>(),
        vec![("spira.other_secs".to_string(), Writer::Operator)]
    );

    let mut back = config_delta::prepare(&w.cfg, &rel, &txn.undo, false).unwrap();
    back.carry(txn.undo_writers.clone());
    back.apply_pre().unwrap();
    back.apply_post().unwrap();
    let restored = read(&path).unwrap();
    assert_eq!(restored.get("spira.max_dwarves"), Some(&Writer::Operator));
    assert_eq!(
        restored.get("spira.round_vm_disk_need_gib"),
        Some(&Writer::Install)
    );
    assert_eq!(restored.get("spira.other_secs"), None);
}

#[test_id(tqx3e06)]
#[test]
fn an_activation_that_fails_after_dropping_a_key_puts_its_writer_back() {
    use spira_config::writers::{read, Writer};
    let (w, txn, path) = prepared_layer(OPERATOR_LAYER, ADDS_A_KEY);
    drop(txn);
    record_writers(&path, &[("spira.max_dwarves", Writer::Operator)]);
    let delta = config_delta::Delta::parse("removed = [\"spira.max_dwarves\"]\n").unwrap();
    let txn = config_delta::prepare(&w.cfg, &w.cfg.releases.join("new"), &delta, false).unwrap();
    txn.apply_pre().unwrap();
    txn.apply_post().unwrap();
    assert!(
        read(&path).unwrap().is_empty(),
        "control: dropped with its key"
    );

    assert!(txn.restore().is_empty());

    assert_eq!(
        read(&path).unwrap().get("spira.max_dwarves"),
        Some(&Writer::Operator)
    );
}

#[test_id(t68f69h)]
#[test]
fn a_rename_onto_a_blank_key_replaces_its_record_with_the_old_keys() {
    use spira_config::writers::{read, Writer};
    let layer = format!("{OPERATOR_LAYER}other_secs = \"\"\n");
    let (w, txn, path) = prepared_layer(&layer, ADDS_A_KEY);
    drop(txn);
    record_writers(
        &path,
        &[
            ("spira.max_dwarves", Writer::Operator),
            ("spira.other_secs", Writer::Program),
        ],
    );
    let delta =
        config_delta::Delta::parse("[renamed]\n\"spira.max_dwarves\" = \"spira.other_secs\"\n")
            .unwrap();
    let txn = config_delta::prepare(&w.cfg, &w.cfg.releases.join("new"), &delta, false).unwrap();

    txn.apply_pre().unwrap();
    txn.apply_post().unwrap();

    assert_eq!(
        read(&path).unwrap().get("spira.other_secs"),
        Some(&Writer::Operator)
    );
}

#[test_id(txwv10y)]
#[test]
fn an_activation_that_changes_nothing_keeps_the_writers_an_earlier_one_saved() {
    use spira_config::writers::{Records, Writer};
    let t = testkit::TempDir::new("release-undo-writers");
    let undo = config_delta::Delta::parse("[spira]\nk = 1\n").unwrap();
    let writers = Records::from([("spira.k".to_string(), Writer::Operator)]);
    config_delta::save_undo(t.path(), "abc", &undo, &writers).unwrap();

    let nothing = config_delta::Delta::default();
    config_delta::save_undo(t.path(), "abc", &nothing, &Records::new()).unwrap();

    assert_eq!(
        config_delta::load_undo_writers(t.path(), "abc").unwrap(),
        writers
    );
}

#[test_id(t8eludf)]
#[test]
fn a_layer_nobody_touched_during_the_activation_ends_as_the_whole_layer_write_left_it() {
    let (_w, txn, path) = prepared_layer(OPERATOR_LAYER, ADDS_A_KEY);
    txn.apply_pre().unwrap();
    txn.apply_post().unwrap();
    let after = fs::read_to_string(&path).unwrap();
    let want: toml::Table = OPERATOR_LAYER.parse().unwrap();
    let mut want = want;
    want["spira"]
        .as_table_mut()
        .unwrap()
        .insert("runtime_intake_gh_secs".into(), 60.into());
    assert_eq!(after, toml::to_string_pretty(&want).unwrap());
    assert!(txn.restore().is_empty());
    assert_eq!(fs::read_to_string(&path).unwrap(), OPERATOR_LAYER);
}

#[test_id(tlba3ma)]
#[test]
fn a_key_set_between_the_pre_and_post_writes_survives_the_post_write() {
    let layer = OPERATOR_LAYER.to_string();
    let (_w, txn, path) = prepared_layer(&layer, "[spira]\nruntime_intake_gh_secs = 60\n");
    txn.apply_pre().unwrap();
    operator_sets_max_dwarves(&path);
    let text = fs::read_to_string(&path).unwrap();
    file(&path, &format!("{text}other_key = 9\n"));
    txn.apply_post().unwrap();
    let t: toml::Table = fs::read_to_string(&path).unwrap().parse().unwrap();
    assert_eq!(t["spira"]["max_dwarves"].as_integer(), Some(5));
    assert_eq!(t["spira"]["other_key"].as_integer(), Some(9));
}

#[test_id(taa4xhj)]
#[test]
fn a_key_the_delta_sets_outright_takes_the_deltas_value_over_a_concurrent_set() {
    let (_w, txn, path) = prepared_layer(OPERATOR_LAYER, "[spira]\nruntime_intake_gh_secs = 60\n");
    drop(txn);
    let mut delta = config_delta::Delta::default();
    delta
        .replaced
        .insert("spira.max_dwarves".into(), toml::Value::Integer(7));
    let rel = _w.cfg.releases.join("new");
    let txn = config_delta::prepare(&_w.cfg, &rel, &delta, false).unwrap();
    operator_sets_max_dwarves(&path);
    txn.apply_pre().unwrap();
    let t: toml::Table = fs::read_to_string(&path).unwrap().parse().unwrap();
    assert_eq!(t["spira"]["max_dwarves"].as_integer(), Some(7));
}

#[test_id(trtawdj)]
#[test]
fn a_layer_that_cannot_be_parsed_at_write_time_is_refused_not_overwritten() {
    let (_w, txn, path) = prepared_layer(OPERATOR_LAYER, ADDS_A_KEY);
    file(&path, "[spira\nbroken");
    let e = txn.apply_pre().unwrap_err();
    assert!(e.contains("cannot parse"), "{e}");
    assert_eq!(fs::read_to_string(&path).unwrap(), "[spira\nbroken");
}

#[test_id(tvnbyqa)]
#[test]
fn an_activation_run_is_seen_while_it_runs_and_for_the_window_it_ran_in() {
    let d = TempDir::new("waiting-run");
    let ask = |from, to| crate::waiting::ran_between(d.path(), from, to);
    assert_eq!(ask(0, u64::MAX), Ok(None), "no activation ever ran");
    let run = crate::waiting::begin_run(d.path(), A).expect("the run is recorded");
    assert_eq!(
        ask(0, u64::MAX),
        Ok(Some(A.to_string())),
        "running, though no unit wait is open"
    );
    drop(run);
    assert_eq!(
        ask(0, u64::MAX),
        Ok(Some(A.to_string())),
        "ended inside the window"
    );
    assert_eq!(ask(0, 1), Ok(None), "a window that closed before it began");
    assert_eq!(
        ask(u64::MAX - 1, u64::MAX),
        Ok(None),
        "a window that opened after it ended"
    );
}

#[test_id(tbex3cs)]
#[test]
fn an_activation_run_whose_process_died_is_not_a_run() {
    let d = TempDir::new("waiting-run-dead");
    fs::write(d.path().join("activation-runs"), "start 100 deadbeef\n").unwrap();
    assert_eq!(crate::waiting::ran_between(d.path(), 0, u64::MAX), Ok(None));
}

#[test_id(tei9c0s)]
#[test]
fn an_activation_is_recorded_as_running_from_its_first_step_to_its_last() {
    let w = world_activating_a_changed_unit();
    let state = w.cfg.state_dir().unwrap();
    let (sc, reads, nix) = (
        FakeSystemctl::new(w.cfg.unit_dir.clone()),
        FakeReads::serving(),
        FakeNix::default(),
    );
    let during = RefCell::new(vec![]);
    let report = |_: &str| {
        during
            .borrow_mut()
            .push(crate::waiting::ran_between(&state, 0, u64::MAX));
    };
    let ctx = activate::Ctx {
        report: &report,
        ..ctx_with_nix(&w, &sc, &nix, &reads)
    };
    crate::prune::activate_and_prune(&ctx, A, None).unwrap();
    assert!(!during.borrow().is_empty());
    assert!(during
        .borrow()
        .iter()
        .all(|r| r == &Ok(Some(A.to_string()))));
    assert_eq!(
        crate::waiting::ran_between(&state, u64::MAX - 1, u64::MAX),
        Ok(None)
    );
    assert!(
        std::fs::read_to_string(state.join("activation-runs"))
            .unwrap()
            .contains("end "),
        "the run is closed when the activation returns"
    );
}

// ---------------------------------------------------------------- the wait on a cycled unit is systemd's events

const STORE: &str = "dolt-beads.service";

fn says(unit: &str, invocation: Option<&str>, active: &str) -> UnitChange {
    UnitChange {
        unit: unit.into(),
        invocation: invocation.map(String::from),
        active: Some(active.into()),
    }
}

/// `lc-serve.service` runs after `dolt-beads.service`, which is cycled with a kill; both are up.
fn world_cycling_the_store_by_kill() -> (World, FakeSystemctl) {
    let w = World::with_git(FakeGit::default());
    let rel = w.cfg.releases.join(A);
    for (name, text) in [
        (
            "lc-serve.service",
            "[Unit]\nAfter=dolt-beads.service\n[Service]\nType=simple\nExecStart=/bin/true store\n",
        ),
        (STORE, "[Service]\nType=simple\nExecStart=/bin/true dolt\n"),
    ] {
        file(&rel.join("systemd").join(name), text);
        file(&w.cfg.unit_dir.join(name), text);
    }
    let m = Manifest {
        commit: A.into(),
        built: None,
        repo: None,
        entries: Manifest::scan(&rel).unwrap(),
    };
    fs::write(rel.join("MANIFEST"), m.render()).unwrap();
    let sc = FakeSystemctl::new(w.cfg.unit_dir.clone());
    for u in ["lc-serve.service", STORE] {
        sc.states.borrow_mut().insert(
            u.into(),
            UnitState {
                active: "active".into(),
                result: "success".into(),
                kind: "simple".into(),
            },
        );
    }
    (w, sc)
}

/// A kill after which the unit says nothing for `ends_after_ms`, then starts a new invocation
/// `inv` and, `starts_for_ms` later, has it `active`.
fn kill_then(sc: &FakeSystemctl, ends_after_ms: u64, inv: &str, starts_for_ms: u64) {
    sc.kill_says
        .borrow_mut()
        .entry(STORE.into())
        .or_default()
        .push_back(vec![
            (ends_after_ms, says(STORE, Some(inv), "activating")),
            (ends_after_ms + starts_for_ms, says(STORE, None, "active")),
        ]);
}

fn stamp(sc: &FakeSystemctl, what: &str, nth: usize) -> u64 {
    sc.stamps
        .borrow()
        .iter()
        .filter(|(w, _)| w == what)
        .nth(nth)
        .unwrap_or_else(|| panic!("no {what} #{nth} in {:?}", sc.stamps.borrow()))
        .1
}

#[test_id(tcqwlrc)]
#[test]
fn an_activation_that_kills_the_store_waits_for_the_old_invocation_to_end_and_a_new_one_to_be_active(
) {
    let (w, mut sc) = world_cycling_the_store_by_kill();
    kill_then(&sc, 10_000, "inv-1", 50);
    sc.start_budgets
        .insert(STORE.into(), Duration::from_secs(5));
    let out = activate_with(&w, &sc).unwrap();
    assert_eq!(out.restarted.first().map(String::as_str), Some(STORE));
    assert_eq!(*sc.kills.borrow(), [STORE]);
    assert!(
        stamp(&sc, "restart lc-serve.service", 0) >= 10_050,
        "a unit after the store was restarted before the store's new invocation was active: {:?}",
        sc.stamps.borrow()
    );
}

#[test_id(tuq0aph)]
#[test]
fn a_rollback_of_an_activation_cycles_the_store_and_restarts_the_next_unit_only_once_it_is_active()
{
    let (w, mut sc) = world_cycling_the_store_by_kill();
    kill_then(&sc, 1_000, "inv-1", 50);
    kill_then(&sc, 2_000, "inv-2", 50);
    sc.start_budgets
        .insert(STORE.into(), Duration::from_secs(5));
    let reads = FakeReads {
        refuses: Some("content show"),
        clock: sc.clock.clone(),
        ..FakeReads::serving()
    };
    let e = activate_reading(&w, &sc, &reads).unwrap_err();
    assert!(
        e.contains("content read refused") && e.contains("rolled back"),
        "{e}"
    );
    assert_eq!(
        *sc.kills.borrow(),
        [STORE, STORE],
        "the undo kills the store again"
    );
    assert!(
        stamp(&sc, "restart lc-serve.service", 1)
            >= stamp(&sc, &format!("kill {STORE}"), 1) + 2_050,
        "{:?}",
        sc.stamps.borrow()
    );
}

#[test_id(t8cuwyw)]
#[test]
fn a_killed_invocation_that_never_ends_fails_the_activation_naming_the_unit_and_its_stop_bound() {
    let (w, mut sc) = world_cycling_the_store_by_kill();
    sc.kill_says
        .borrow_mut()
        .entry(STORE.into())
        .or_default()
        .push_back(vec![]);
    sc.stop_bounds.insert(STORE.into(), Duration::from_secs(30));
    let e = activate_with(&w, &sc).unwrap_err();
    assert!(
        e.contains(STORE)
            && e.contains("its killed invocation had not ended after 30 s")
            && e.contains("rolled back"),
        "{e}"
    );
    assert!(
        !sc.restarts
            .borrow()
            .contains(&"lc-serve.service".to_string()),
        "the unit after the store was restarted: {:?}",
        sc.order.borrow()
    );
}

#[test_id(tkagqdt)]
#[test]
fn an_activation_that_cannot_subscribe_to_the_managers_events_restarts_nothing_and_is_refused() {
    let w = world_activating_a_changed_unit();
    published(&w);
    let mut sc = FakeSystemctl::new(w.cfg.unit_dir.clone());
    sc.events_refused = true;
    let e = activate_with(&w, &sc).unwrap_err();
    assert!(
        e.contains("cannot subscribe to the user manager's events")
            && e.contains("nothing was restarted"),
        "{e}"
    );
    assert!(sc.restarts.borrow().is_empty() && sc.kills.borrow().is_empty());
}

#[test_id(tnkvach)]
#[test]
fn a_new_invocation_of_the_store_that_never_comes_up_fails_the_activation_naming_the_unit_and_its_start_bound(
) {
    let (w, mut sc) = world_cycling_the_store_by_kill();
    kill_then(&sc, 1_000, "inv-1", 3_600_000);
    sc.start_budgets
        .insert(STORE.into(), Duration::from_secs(45));
    let e = activate_with(&w, &sc).unwrap_err();
    assert!(
        e.contains(STORE)
            && e.contains("the new invocation was not active by its start bound")
            && e.contains("rolled back"),
        "{e}"
    );
}

#[test_id(tsfcmbn)]
#[test]
fn a_restored_unit_whose_restart_failed_is_reported_as_it_stands_not_as_an_invocation_that_never_ended(
) {
    let (p, mut sc) = planned_a_then_a_sound_b();
    p.activate(&sc, A).unwrap();
    sc.restart_fails.insert("web.service".into());
    p.adapter.readied.borrow_mut().clear();
    let e = p.activate(&sc, B).unwrap_err();
    assert!(e.contains("web.service: restart failed"), "{e}");
    assert!(!e.contains("had not ended"), "{e}");
}

fn install_restarting_every_active_unit(sc: &FakeSystemctl, cfg: &Config, sb: &Sandbox) {
    let tb = touch_tarball(sb, "spira-20260925T000000Z");
    let un = FakeUnpack {
        name: "spira-20260925T000000Z",
        files: vec![("bin/loom", "sp-x.fixed", true)],
        fails: false,
    };
    install::install(
        cfg,
        sc,
        &un,
        &tb,
        &InstallOpts {
            dry_run: false,
            settle: Duration::from_millis(10),
            skip_restart: false,
        },
    )
    .unwrap();
}

#[test_id(tun5cfq)]
#[test]
fn install_restarts_each_active_unit_and_waits_on_its_new_invocation() {
    let (sb, cfg) = install_world();
    let sc = FakeSystemctl::new(cfg.unit_dir.clone());
    install_restarting_every_active_unit(&sc, &cfg, &sb);
    assert_eq!(
        *sc.restarts.borrow(),
        [
            "spira-job-prod.service",
            "spira-sub-concierge-prod.service",
            "spira-tool-prod.service"
        ]
    );
    assert!(
        sc.said.borrow().is_empty(),
        "the settle read every change the restarts made"
    );
}

#[test_id(tqnqj75)]
#[test]
fn install_that_cannot_subscribe_to_the_managers_events_restarts_nothing_and_still_installs() {
    let (sb, cfg) = install_world();
    let mut sc = FakeSystemctl::new(cfg.unit_dir.clone());
    sc.events_refused = true;
    install_restarting_every_active_unit(&sc, &cfg, &sb);
    assert!(sc.restarts.borrow().is_empty());
}

/// Release `A` places `web`, `worker`, `job` (a oneshot) and `dropped`; `B` changes the first
/// three and omits `dropped`. `A` is active and every unit is up.
fn planned_a_then_one_fewer_unit() -> (Planned, FakeSystemctl) {
    let p = Planned::new();
    let sc = p.sc();
    for (name, kind) in [
        ("web.service", "simple"),
        ("worker.service", "simple"),
        ("job.service", "oneshot"),
    ] {
        file(&p.unit(name), &svc("old"));
        up(&sc, name, kind);
    }
    let entries = |cmd: &str, names: &[&str]| {
        names
            .iter()
            .map(|n| unit_entry(&p.unit(n), &svc(cmd), true))
            .collect::<Vec<_>>()
    };
    let three = ["web.service", "worker.service", "job.service"];
    let mut a = entries("a", &three);
    a.push(unit_entry(&p.unit("dropped.service"), &svc("d"), true));
    p.adapter.plan(A, a);
    p.adapter.plan(B, entries("b", &three));
    p.activate(&sc, A).unwrap();
    assert_eq!(sc.shown("dropped.service").active, "active");
    sc.restarts.borrow_mut().clear();
    sc.spawned_reads.borrow_mut().clear();
    sc.conn_reads.borrow_mut().clear();
    sc.opened.set(0);
    (p, sc)
}

#[test_id(to3y8xm)]
#[test]
fn an_activation_reads_every_units_state_over_one_connection_and_spawns_none() {
    let (p, sc) = planned_a_then_one_fewer_unit();

    let out = p.activate(&sc, B).unwrap();

    assert_eq!(
        out.removed,
        [p.unit("dropped.service").display().to_string()]
    );
    assert_eq!(out.restarted, ["web.service", "worker.service"]);
    assert_eq!(out.deferred, ["job.service"]);
    assert_eq!(sc.shown("web.service").active, "active");
    assert_eq!(sc.shown("worker.service").active, "active");
    assert_eq!(*sc.spawned_reads.borrow(), Vec::<String>::new());
    assert_eq!(sc.opened.get(), 1);
    let read = sc.conn_reads.borrow();
    assert!(read.len() >= 4, "{read:?}");
    assert!(read.iter().any(|u| u == "dropped.service"), "{read:?}");
}

#[test_id(t6snc4b)]
#[test]
fn a_rollback_reads_every_units_state_over_its_one_connection_and_spawns_none() {
    let w = world_rolling_back_to_a();
    let sc = FakeSystemctl::new(w.cfg.unit_dir.clone());
    sc.slow_starts
        .borrow_mut()
        .insert("spira-tool-prod.service".into(), 1);

    let rolled = rollback_with(&w, &sc).unwrap();

    assert_eq!(rolled, A);
    assert_eq!(
        *sc.restarts.borrow(),
        vec!["spira-tool-prod.service".to_string(); 2],
        "it was restarted once more under the target"
    );
    assert_eq!(*sc.spawned_reads.borrow(), Vec::<String>::new());
    assert_eq!(sc.opened.get(), 1);
    assert!(!sc.conn_reads.borrow().is_empty());
}

fn activation_whose_read_fails_with(said: &str) {
    let w = world_activating_a_changed_unit();
    let mut sc = FakeSystemctl::new(w.cfg.unit_dir.clone());
    sc.read_fails
        .insert("spira-tool-prod.service".into(), (0, said.into()));

    let e = activate_with(&w, &sc).unwrap_err();

    assert!(
        e.contains(&format!(
            "cannot read the state of spira-tool-prod.service: {said}; rolled back"
        )),
        "{e}"
    );
    assert_eq!(
        *sc.reloads.borrow(),
        2,
        "the units changed and were put back"
    );
    assert!(sc.restarts.borrow().is_empty());
    assert!(!w.cfg.releases.join("current").exists());
    assert_eq!(*sc.spawned_reads.borrow(), Vec::<String>::new());
}

#[test_id(tglfjap)]
#[test]
fn a_state_read_past_its_deadline_rolls_the_activation_back_naming_the_unit() {
    activation_whose_read_fails_with("GetAll: no reply within 5s");
}

#[test_id(tjk932j)]
#[test]
fn a_state_read_the_bus_answers_with_an_error_rolls_the_activation_back_with_that_error() {
    activation_whose_read_fails_with("GetAll: org.freedesktop.DBus.Error.NoReply");
}

#[test_id(t4nc3nx)]
#[test]
fn a_failed_read_of_a_removed_unit_refuses_the_activation_before_anything_changes() {
    let (p, mut sc) = planned_a_then_one_fewer_unit();
    sc.read_fails.insert(
        "dropped.service".into(),
        (0, "LoadUnit: broken pipe".into()),
    );
    let units = ["web.service", "worker.service", "dropped.service"];
    let before = p.standing(&sc, &units);

    let e = p.activate(&sc, B).unwrap_err();

    assert!(
        e.contains("cannot read the state of dropped.service: LoadUnit: broken pipe"),
        "{e}"
    );
    assert_eq!(p.standing(&sc, &units), before);
    assert!(sc.restarts.borrow().is_empty());
}

#[test_id(thc3qoa)]
#[test]
fn a_removed_unit_the_manager_does_not_have_is_not_running_and_the_activation_goes_through() {
    let (p, mut sc) = planned_a_then_one_fewer_unit();
    sc.absent.insert("dropped.service".into());

    let out = p.activate(&sc, B).unwrap();

    assert_eq!(
        out.removed,
        [p.unit("dropped.service").display().to_string()]
    );
    let state = p.w.cfg.state_dir().unwrap();
    let record = crate::machine::load(&state, B).unwrap().unwrap();
    assert_eq!(record.state(), Some(ReleaseState::Activated));
    assert!(sc.reads_of("dropped.service") > 0);
    assert_eq!(*sc.spawned_reads.borrow(), Vec::<String>::new());
}

#[test_id(t0vnx1a)]
#[test]
fn a_cache_server_the_manager_does_not_have_is_left_alone_without_a_warning() {
    let w = world_activating_a_changed_unit();
    let mut sc = FakeSystemctl::new(w.cfg.unit_dir.clone());
    sc.absent.insert(SERVER.into());
    let mut watch = crate::systemctl::Watch::open(&sc, &skewed_now).unwrap();

    assert_eq!(activate::cycle_cache_server(&sc, &mut watch), None);
    assert!(sc.restarts.borrow().is_empty());
}

/// Both passes of the superseded-executable check: the one that finds lc-serve on the old binary
/// and the one that looks again after restarting it.
#[test_id(tx2y5k9)]
#[test]
fn a_failed_read_in_the_superseded_executable_check_rolls_the_activation_back() {
    let healing = |fails_after: Option<usize>| {
        let (w, old_bin) = world_with_an_lc_serve_left_on_the_previous_release();
        let mut sc = FakeSystemctl::new(w.cfg.unit_dir.clone());
        sc.restart_lands = Some(w.cfg.releases.join(A).join("bin/spira-lc"));
        lc_serve_running(&sc, &old_bin);
        if let Some(n) = fails_after {
            sc.read_fails
                .insert("lc-serve.service".into(), (n, "GetAll: broken".into()));
        }
        let done = activate_with(&w, &sc);
        (done, sc.reads_of("lc-serve.service"))
    };
    let (done, reads) = healing(None);
    done.unwrap();

    // The last read is the second look; the one before it is the settle, then the first look.
    for fails_after in [reads - 3, reads - 1] {
        let e = healing(Some(fails_after)).0.unwrap_err();
        assert!(
            e.contains("lc-serve.service: cannot read its state: GetAll: broken")
                && e.contains("rolled back"),
            "read {fails_after} of {reads}: {e}"
        );
    }
}

// ---------------------------------------------------------------- one activation or rollback at a time

/// Releases `A` and `B`, each shipping the changed unit.
fn world_with_releases_a_and_b() -> World {
    let w = world_activating_a_changed_unit();
    let rel = w.cfg.releases.join(B);
    file(&rel.join("systemd/spira-tool.service"), NEW_UNIT);
    let m = Manifest {
        commit: B.into(),
        built: None,
        repo: None,
        entries: Manifest::scan(&rel).unwrap(),
    };
    fs::write(rel.join("MANIFEST"), m.render()).unwrap();
    w
}

/// The activation `release activate` runs.
fn enter_activation(
    w: &World,
    sc: &FakeSystemctl,
    reads: &FakeReads,
    sha: &str,
) -> Result<(activate::Switched, crate::prune::Pruned), activate::Refusal> {
    let nix = FakeNix::default();
    crate::prune::activate_and_prune(&ctx_with_nix(w, sc, &nix, reads), sha, None)
}

/// The rollback `release rollback` runs.
fn enter_rollback(w: &World, sc: &FakeSystemctl) -> Result<String, activate::Refusal> {
    let (nix, reads) = (FakeNix::default(), FakeReads::serving());
    activate::rollback_recording(&ctx_with_nix(w, sc, &nix, &reads), false)
}

fn recorded(w: &World, sha: &str, to: ReleaseState) {
    crate::machine::enter(&w.cfg.state_dir().unwrap(), sha, to, "fixture").unwrap();
}

fn events_of(w: &World, sha: &str) -> Vec<(ReleaseState, String)> {
    crate::machine::load(&w.cfg.state_dir().unwrap(), sha)
        .unwrap()
        .map_or_else(Vec::new, |r| {
            r.events.into_iter().map(|e| (e.to, e.reason)).collect()
        })
}

fn link_current(w: &World, sha: &str) {
    std::os::unix::fs::symlink(sha, w.cfg.releases.join("current")).unwrap();
}

/// The bytes of every release record and the history, and the installed unit.
fn durable(w: &World) -> BTreeMap<PathBuf, Vec<u8>> {
    let state = w.cfg.state_dir().unwrap();
    let mut files = vec![
        state.join("history"),
        w.cfg.unit_dir.join("spira-tool-prod.service"),
    ];
    files.extend(
        fs::read_dir(crate::machine::dir(&state))
            .into_iter()
            .flatten()
            .map(|e| e.unwrap().path()),
    );
    files
        .into_iter()
        .filter_map(|p| Some((p.clone(), fs::read(p).ok()?)))
        .collect()
}

fn holding(w: &World, sha: &str) -> crate::waiting::Run {
    crate::waiting::begin_run(&w.cfg.state_dir().unwrap(), sha).expect("nothing else holds it")
}

fn assert_refused_as_busy(refused: &activate::Refusal, running: &str) {
    assert_eq!(refused.status, activate::BUSY_STATUS, "{}", refused.message);
    for needed in [
        running,
        "`release activating`",
        "run this again when it prints `none`",
    ] {
        assert!(refused.message.contains(needed), "{}", refused.message);
    }
}

#[test_id(ttdsx6i)]
#[test]
fn a_second_activation_is_refused_before_it_changes_anything() {
    let w = world_with_releases_a_and_b();
    recorded(&w, B, ReleaseState::Accepted);
    let _running = holding(&w, A);
    let sc = FakeSystemctl::new(w.cfg.unit_dir.clone());
    let before = durable(&w);
    let refused = enter_activation(&w, &sc, &FakeReads::serving(), B).unwrap_err();
    assert_refused_as_busy(&refused, A);
    assert!(sc.restarts.borrow().is_empty());
    assert_eq!(*sc.reloads.borrow(), 0);
    assert_eq!(durable(&w), before);
}

#[test_id(tk5qz80)]
#[test]
fn a_rollback_beside_a_running_activation_is_refused_and_records_nothing() {
    let w = world_rolling_back_to_a();
    recorded(&w, B, ReleaseState::Activated);
    let _running = holding(&w, B);
    let sc = FakeSystemctl::new(w.cfg.unit_dir.clone());
    let before = durable(&w);
    let refused = enter_rollback(&w, &sc).unwrap_err();
    assert_refused_as_busy(&refused, B);
    assert!(sc.restarts.borrow().is_empty());
    assert_eq!(current_of(&w), B);
    assert_eq!(durable(&w), before);
}

#[test_id(t4teqnz)]
#[test]
fn a_rollback_records_the_release_it_left_as_rolled_back() {
    let w = world_rolling_back_to_a();
    recorded(&w, B, ReleaseState::Activated);
    let sc = FakeSystemctl::new(w.cfg.unit_dir.clone());
    assert_eq!(enter_rollback(&w, &sc).unwrap(), A);
    assert_eq!(
        events_of(&w, B).last().unwrap(),
        &(ReleaseState::RolledBack, format!("rolled back to {A}"))
    );
}

/// What a second activation would be told at each restart.
fn refused_at_each_restart(w: &World) -> FakeSystemctl {
    let state = w.cfg.state_dir().unwrap();
    let mut sc = FakeSystemctl::new(w.cfg.unit_dir.clone());
    sc.on_restart = Some(Box::new(move || {
        match crate::waiting::begin_run(&state, B) {
            Ok(_) => "free".into(),
            Err(e) => format!("{e:?}"),
        }
    }));
    sc
}

#[test_id(tet73f7)]
#[test]
fn a_rollback_holds_the_exclusion_while_it_restarts_units() {
    let w = world_rolling_back_to_a();
    let sc = refused_at_each_restart(&w);
    enter_rollback(&w, &sc).unwrap();
    assert_eq!(*sc.at_restart.borrow(), [format!("Held(\"{A}\")")]);
}

#[test_id(trgmnls)]
#[test]
fn an_activation_holds_the_exclusion_while_it_restarts_units() {
    let w = world_activating_a_changed_unit();
    let sc = refused_at_each_restart(&w);
    enter_activation(&w, &sc, &FakeReads::serving(), A).unwrap();
    assert_eq!(*sc.at_restart.borrow(), [format!("Held(\"{A}\")")]);
}

#[test_id(tp1978z)]
#[test]
fn an_activation_beside_a_running_rollback_is_refused_before_any_restart() {
    let w = world_with_releases_a_and_b();
    let mut running =
        crate::waiting::claim(&w.cfg.state_dir().unwrap()).expect("nothing else holds it");
    running.start(A).unwrap();
    let sc = FakeSystemctl::new(w.cfg.unit_dir.clone());
    let refused = enter_activation(&w, &sc, &FakeReads::serving(), B).unwrap_err();
    assert_refused_as_busy(&refused, A);
    assert!(sc.restarts.borrow().is_empty());
}

#[test_id(t5ngsm1)]
#[test]
fn a_reader_looking_at_the_run_record_never_gets_a_run_refused() {
    let d = TempDir::new("waiting-reader");
    let reader = fs::File::create(d.path().join("activation-run")).unwrap();
    reader.lock_shared().unwrap();
    crate::waiting::claim_in(
        d.path(),
        &crate::waiting::Wait::default().on_waiting(&|| reader.unlock().unwrap()),
    )
    .expect("a share lock is not a run");
}

#[test_id(t33vpj6)]
#[test]
fn a_reader_that_never_lets_go_gets_claim_and_begin_a_deadline_error_naming_what_they_waited_for() {
    let d = TempDir::new("waiting-reader-stays");
    let within = crate::waiting::Wait::within(Duration::from_millis(20));
    let reader = fs::File::create(d.path().join("activation-run")).unwrap();
    reader.lock_shared().unwrap();
    let Err(crate::waiting::NotClaimed::Unusable(e)) = crate::waiting::claim_in(d.path(), &within)
    else {
        panic!("a reader that stays must not be a run")
    };
    assert!(
        e.contains("activation-run") && e.contains("a reader's share lock"),
        "{e}"
    );
    let reader = fs::File::create(d.path().join("activating")).unwrap();
    reader.lock_shared().unwrap();
    let e = crate::waiting::begin_in(d.path(), A, &[], Box::new(|| 0), &within)
        .err()
        .unwrap();
    assert!(
        e.contains("activating") && e.contains("a share lock"),
        "{e}"
    );
}

#[test_id(tkp5dw7)]
#[test]
fn a_begin_waits_for_a_reader_to_let_go_of_the_activating_record() {
    let d = TempDir::new("waiting-begin-reader");
    let reader = fs::File::create(d.path().join("activating")).unwrap();
    reader.lock_shared().unwrap();
    let held = crate::waiting::begin_in(
        d.path(),
        A,
        &["u.service".into()],
        Box::new(|| 0),
        &crate::waiting::Wait::default().on_waiting(&|| reader.unlock().unwrap()),
    )
    .expect("a share lock is not an activation");
    assert_eq!(
        crate::waiting::query(d.path()).unwrap().unwrap().units,
        ["u.service"]
    );
    drop(held);
}

#[test_id(tqaiack)]
#[test]
fn an_activating_answer_waits_for_a_run_to_write_its_sha() {
    let d = TempDir::new("waiting-run-write");
    let run = fs::File::create(d.path().join("activation-run")).unwrap();
    run.lock().unwrap();
    let answer = crate::waiting::activating_in(
        d.path(),
        &crate::waiting::Wait::default().on_waiting(&|| {
            use std::io::Write;
            (&run).write_all(A.as_bytes()).unwrap()
        }),
    );
    assert_eq!(
        answer,
        Ok(Some(crate::waiting::Waiting {
            sha: A.into(),
            units: Vec::new()
        }))
    );
    run.unlock().unwrap();
}

#[test_id(tj7ip44)]
#[test]
fn a_query_waits_for_a_holder_to_write_its_record() {
    let d = TempDir::new("waiting-query-write");
    let holder = fs::File::create(d.path().join("activating")).unwrap();
    holder.lock().unwrap();
    let answer = crate::waiting::query_in(
        d.path(),
        &crate::waiting::Wait::default().on_waiting(&|| {
            use std::io::Write;
            (&holder)
                .write_all(br#"{"sha":"x","units":["u.service"]}"#)
                .unwrap()
        }),
    );
    assert_eq!(
        answer,
        Ok(Some(crate::waiting::Waiting {
            sha: "x".into(),
            units: vec!["u.service".into()]
        }))
    );
}

#[test_id(tcc6vry)]
#[test]
fn release_activating_names_a_run_that_is_not_yet_waiting_on_units() {
    let d = TempDir::new("waiting-early");
    assert_eq!(crate::waiting::activating(d.path()), Ok(None));
    let run = crate::waiting::begin_run(d.path(), A).expect("nothing else holds it");
    assert_eq!(
        crate::waiting::activating(d.path()),
        Ok(Some(crate::waiting::Waiting {
            sha: A.into(),
            units: Vec::new()
        }))
    );
    drop(run);
    assert_eq!(crate::waiting::activating(d.path()), Ok(None));
}

/// Activates `A` once with a store that refuses its reads, so it is undone, then again.
fn fail_then_activate_again(w: &World) {
    let sc = FakeSystemctl::new(w.cfg.unit_dir.clone());
    let failing = FakeReads {
        refuses: Some("list"),
        ..FakeReads::serving()
    };
    enter_activation(w, &sc, &failing, A).unwrap_err();
    assert_eq!(recorded_state(w).as_deref(), Some("rolled_back"));
    enter_activation(w, &sc, &FakeReads::serving(), A).unwrap();
    let states: Vec<ReleaseState> = events_of(w, A).into_iter().map(|e| e.0).collect();
    assert!(
        states.ends_with(&[ReleaseState::Published, ReleaseState::Activated]),
        "{states:?}"
    );
}

#[test_id(tfwfxxt)]
#[test]
fn a_rolled_back_release_activates_again() {
    fail_then_activate_again(&world_activating_a_changed_unit());
}

#[test_id(tmedin9)]
#[test]
fn a_rolled_back_release_that_current_already_names_activates_again() {
    let w = world_activating_a_changed_unit();
    link_current(&w, A);
    fail_then_activate_again(&w);
}

#[test_id(tyx913e)]
#[test]
fn a_cut_release_is_refused_before_any_unit_changes_and_names_verify() {
    let w = world_activating_a_changed_unit();
    recorded(&w, A, ReleaseState::Cut);
    link_current(&w, A);
    let sc = FakeSystemctl::new(w.cfg.unit_dir.clone());
    let before = durable(&w);
    let refused = enter_activation(&w, &sc, &FakeReads::serving(), A).unwrap_err();
    assert_eq!(refused.status, 1, "{}", refused.message);
    assert_eq!(
        refused.message,
        format!("release {A} is cut; it cannot become activated; run `release verify {A}`, then activate it again")
    );
    assert!(sc.restarts.borrow().is_empty());
    assert_eq!(*sc.reloads.borrow(), 0);
    assert_eq!(durable(&w), before);
}

#[test_id(tg396ee)]
#[test]
fn an_accepted_release_that_current_already_names_ends_activated() {
    let w = world_activating_a_changed_unit();
    recorded(&w, A, ReleaseState::Accepted);
    link_current(&w, A);
    let sc = FakeSystemctl::new(w.cfg.unit_dir.clone());
    enter_activation(&w, &sc, &FakeReads::serving(), A).unwrap();
    assert_eq!(recorded_state(&w).as_deref(), Some("activated"));
}

#[test_id(tgzgbya)]
#[test]
fn re_activating_the_current_activated_release_restarts_its_services_and_adds_no_event() {
    let w = world_activating_a_changed_unit();
    recorded(&w, A, ReleaseState::Activated);
    link_current(&w, A);
    let sc = FakeSystemctl::new(w.cfg.unit_dir.clone());
    let before = events_of(&w, A);
    enter_activation(&w, &sc, &FakeReads::serving(), A).unwrap();
    assert_eq!(*sc.restarts.borrow(), ["spira-tool-prod.service"]);
    assert_eq!(events_of(&w, A), before);
}

#[test_id(tjqn3z8)]
#[test]
fn a_release_with_no_record_activates_and_is_backfilled() {
    let w = world_activating_a_changed_unit();
    let sc = FakeSystemctl::new(w.cfg.unit_dir.clone());
    enter_activation(&w, &sc, &FakeReads::serving(), A).unwrap();
    assert_eq!(*sc.restarts.borrow(), ["spira-tool-prod.service"]);
    assert_eq!(recorded_state(&w).as_deref(), Some("activated"));
    let events = events_of(&w, A);
    assert_eq!(
        events[0],
        (
            ReleaseState::Cut,
            "backfilled: the release predates its record".to_string()
        )
    );
}

// ---------------------------------------------------------------- config convergence

use spira_config::writers::Writer;

const TUNE: &str = "SPIRA_TUNE_SECS";
const TUNE_600: &str = "TYPE=u32\nDOC=t\nDEFAULT<<'SPIRA_CONF_DEFAULT_EOF'\n    : \"${SPIRA_TUNE_SECS:=600}\"\nSPIRA_CONF_DEFAULT_EOF\n";
const TUNE_900: &str = "TYPE=u32\nDOC=t\nDEFAULT<<'SPIRA_CONF_DEFAULT_EOF'\n    : \"${SPIRA_TUNE_SECS:=900}\"\nSPIRA_CONF_DEFAULT_EOF\n";

fn tune_layer(path: &Path, live: u32, by: Option<Writer>) {
    file(
        path,
        &format!("[spira]\nid_prefix = \"sp\"\ntune_secs = {live}\n"),
    );
    if let Some(by) = by {
        record_writers(path, &[("spira.tune_secs", by)]);
    }
}

fn tuned(path: &Path) -> i64 {
    let t: toml::Table = fs::read_to_string(path).unwrap().parse().unwrap();
    t["spira"]["tune_secs"].as_integer().unwrap()
}

fn about_tune(notices: &[String]) -> Vec<&String> {
    notices
        .iter()
        .filter(|n| n.contains("spira.tune_secs"))
        .collect()
}

fn assert_kept_and_named(notices: &[String], live: &str, record: &str) {
    let lines = about_tune(notices);
    assert_eq!(lines.len(), 1, "{notices:?}");
    for want in [live, "900", record] {
        assert!(lines[0].contains(want), "{want} is missing from {lines:?}");
    }
}

/// `current` is A, which ships 600; B and C ship 900.
fn converging_world(live: u32, by: Option<Writer>) -> (World, FakeSystemctl, PathBuf) {
    let w = world_with_a_broker_on_a("sock/b.sock");
    for (sha, default) in [(A, TUNE_600), (B, TUNE_900), (C, TUNE_900)] {
        let rel = w.cfg.releases.join(sha);
        file(&rel.join("spira/conf.d").join(TUNE), default);
        exe(&rel.join("bin/spira-config"), "#!/bin/sh\nexit 0\n");
        let m = Manifest {
            commit: sha.into(),
            built: None,
            repo: None,
            entries: Manifest::scan(&rel).unwrap(),
        };
        fs::write(rel.join("MANIFEST"), m.render()).unwrap();
    }
    let path = PathBuf::from(w.cfg.toml_spec().unwrap());
    tune_layer(&path, live, by);
    let sc = broker_running(&w);
    (w, sc, path)
}

#[test_id(tpkgoj6)]
#[test]
fn activation_moves_an_unrecorded_key_at_the_replaced_default_to_the_new_one() {
    let (w, sc, path) = converging_world(600, None);
    let out = activate_sha(&w, &sc, B).unwrap();
    assert_eq!(tuned(&path), 900);
    assert!(about_tune(&out.notices).is_empty(), "{:?}", out.notices);
}

#[test_id(tqtmkip)]
#[test]
fn activation_moves_a_key_a_program_wrote_to_the_new_default() {
    let (w, sc, path) = converging_world(42, Some(Writer::Program));
    let out = activate_sha(&w, &sc, B).unwrap();
    assert_eq!(tuned(&path), 900);
    assert!(about_tune(&out.notices).is_empty(), "{:?}", out.notices);
    let by = spira_config::writers::writer_of(std::slice::from_ref(&path), "spira.tune_secs");
    assert_ne!(by.unwrap(), Some(Writer::Operator));
}

#[test_id(t0jvz7l)]
#[test]
fn activation_keeps_an_operators_key_and_names_it_once_when_its_default_moves() {
    let (w, sc, path) = converging_world(42, Some(Writer::Operator));
    let out = activate_sha(&w, &sc, B).unwrap();
    assert_eq!(tuned(&path), 42);
    assert_kept_and_named(&out.notices, "42", "operator");
    let again = activate_sha(&w, &sc, C).unwrap();
    assert_eq!(tuned(&path), 42);
    assert!(about_tune(&again.notices).is_empty(), "{:?}", again.notices);
}

#[test_id(t6xvgcd)]
#[test]
fn activation_keeps_an_installs_key_and_names_it_when_its_default_moves() {
    let (w, sc, path) = converging_world(600, Some(Writer::Install));
    let out = activate_sha(&w, &sc, B).unwrap();
    assert_eq!(tuned(&path), 600);
    assert_kept_and_named(&out.notices, "600", "install");
}

#[test_id(t9qa660)]
#[test]
fn activation_keeps_an_unrecorded_key_at_neither_default_and_names_it() {
    let (w, sc, path) = converging_world(42, None);
    let out = activate_sha(&w, &sc, B).unwrap();
    assert_eq!(tuned(&path), 42);
    assert_kept_and_named(&out.notices, "42", "none");
}

#[test_id(t9cnw54)]
#[test]
fn rollback_after_a_converging_activation_restores_the_replaced_value() {
    let (w, sc, path) = converging_world(42, Some(Writer::Program));
    activate_sha(&w, &sc, B).unwrap();
    assert_eq!(tuned(&path), 900);
    rollback_with(&w, &sc).unwrap();
    assert_eq!(tuned(&path), 42);
}

#[test_id(tnh8qjk)]
#[test]
fn an_unreadable_writer_record_keeps_the_key_names_it_and_the_activation_completes() {
    let (w, sc, path) = converging_world(600, None);
    let record = spira_config::writers::record_path(&path);
    file(&record, "{broken");
    let out = activate_sha(&w, &sc, B).unwrap();
    assert_eq!(tuned(&path), 600);
    let lines = about_tune(&out.notices);
    assert_eq!(lines.len(), 1, "{:?}", out.notices);
    assert!(lines[0].contains("writer record"), "{lines:?}");
    assert_eq!(fs::read_to_string(&record).unwrap(), "{broken");
    assert_eq!(crate::activate::current(&w.cfg).as_deref(), Some(B));
}

#[test_id(t4meygi)]
#[test]
fn a_renamed_key_at_the_replaced_default_takes_the_new_default_and_rolls_back_to_its_old_name() {
    let (w, sc, path) = converging_world(1, None);
    let a = w.cfg.releases.join(A);
    fs::remove_file(a.join("spira/conf.d").join(TUNE)).unwrap();
    file(
        &a.join("spira/conf.d/SPIRA_OLD_SECS"),
        &TUNE_600.replace("TUNE_SECS", "OLD_SECS"),
    );
    let b = w.cfg.releases.join(B);
    file(
        &b.join("spira/config-delta.toml"),
        "[renamed]\n\"spira.old_secs\" = \"spira.tune_secs\"\n",
    );
    for (sha, rel) in [(A, &a), (B, &b)] {
        let _ = fs::remove_file(rel.join("MANIFEST"));
        let m = Manifest {
            commit: sha.into(),
            built: None,
            repo: None,
            entries: Manifest::scan(rel).unwrap(),
        };
        fs::write(rel.join("MANIFEST"), m.render()).unwrap();
    }
    let before = "[spira]\nid_prefix = \"sp\"\nold_secs = 600\n";
    file(&path, before);

    activate_sha(&w, &sc, B).unwrap();
    assert_eq!(tuned(&path), 900);

    rollback_with(&w, &sc).unwrap();
    let t: toml::Table = fs::read_to_string(&path).unwrap().parse().unwrap();
    assert_eq!(t, before.parse::<toml::Table>().unwrap());
}

const OLD_TARBALL: &str = "spira-20260101T000000Z";
const NEW_TARBALL: &str = "spira-20260102T000000Z";
const NEXT_TARBALL: &str = "spira-20260103T000000Z";

/// An installed box: `current` ships 600, and the config is `tune_layer`'s.
fn installed_box(live: u32, by: Option<Writer>) -> (Sandbox, Config, PathBuf) {
    let sb = Sandbox::new();
    let path = sb.p().join("cfg.toml");
    let mut env = Env::new();
    env.insert(
        "SPIRA_UNIT_DIR".into(),
        sb.p().join("units").display().to_string(),
    );
    env.insert("SPIRA_TOML".into(), path.display().to_string());
    let flags = Flags {
        releases: Some(sb.p().join("rel")),
        run: None,
        keep: Some(5),
    };
    let cfg = Config::resolve_with(&flags, &env, None, &Registered::default()).unwrap();
    file(
        &cfg.releases
            .join(OLD_TARBALL)
            .join("spira/conf.d")
            .join(TUNE),
        TUNE_600,
    );
    std::os::unix::fs::symlink(OLD_TARBALL, cfg.releases.join("current")).unwrap();
    tune_layer(&path, live, by);
    (sb, cfg, path)
}

fn install_shipping_900(sb: &Sandbox, cfg: &Config, name: &'static str) -> install::Installed {
    let un = FakeUnpack {
        name,
        files: vec![("spira/conf.d/SPIRA_TUNE_SECS", TUNE_900, false)],
        fails: false,
    };
    let sc = FakeSystemctl::new(cfg.unit_dir.clone());
    let o = InstallOpts {
        skip_restart: true,
        ..Default::default()
    };
    install::install(cfg, &sc, &un, &touch_tarball(sb, name), &o).unwrap()
}

#[test_id(tcggurs)]
#[test]
fn install_over_a_release_moves_an_unrecorded_key_at_the_replaced_default_to_the_new_one() {
    let (sb, cfg, path) = installed_box(600, None);
    let r = install_shipping_900(&sb, &cfg, NEW_TARBALL);
    assert_eq!(tuned(&path), 900);
    assert!(about_tune(&r.notices).is_empty(), "{:?}", r.notices);
}

#[test_id(t3dktci)]
#[test]
fn install_over_a_release_moves_a_key_a_program_wrote_to_the_new_default() {
    let (sb, cfg, path) = installed_box(42, Some(Writer::Program));
    install_shipping_900(&sb, &cfg, NEW_TARBALL);
    assert_eq!(tuned(&path), 900);
}

#[test_id(tf4ixe3)]
#[test]
fn install_over_a_release_keeps_an_operators_key_and_names_it_once_when_its_default_moves() {
    let (sb, cfg, path) = installed_box(42, Some(Writer::Operator));
    let r = install_shipping_900(&sb, &cfg, NEW_TARBALL);
    assert_eq!(tuned(&path), 42);
    assert_kept_and_named(&r.notices, "42", "operator");
    let again = install_shipping_900(&sb, &cfg, NEXT_TARBALL);
    assert_eq!(tuned(&path), 42);
    assert!(about_tune(&again.notices).is_empty(), "{:?}", again.notices);
}

#[test_id(t9jsxdo)]
#[test]
fn install_over_a_release_keeps_an_installs_key_and_names_it_when_its_default_moves() {
    let (sb, cfg, path) = installed_box(600, Some(Writer::Install));
    let r = install_shipping_900(&sb, &cfg, NEW_TARBALL);
    assert_eq!(tuned(&path), 600);
    assert_kept_and_named(&r.notices, "600", "install");
}

#[test_id(t1q6ibx)]
#[test]
fn install_over_a_release_keeps_an_unrecorded_key_at_neither_default_and_names_it() {
    let (sb, cfg, path) = installed_box(42, None);
    let r = install_shipping_900(&sb, &cfg, NEW_TARBALL);
    assert_eq!(tuned(&path), 42);
    assert_kept_and_named(&r.notices, "42", "none");
}

#[test_id(ty6np55)]
#[test]
fn install_over_a_release_keeps_a_key_whose_writer_record_is_unreadable_and_names_it() {
    let (sb, cfg, path) = installed_box(600, None);
    file(&spira_config::writers::record_path(&path), "{broken");
    let r = install_shipping_900(&sb, &cfg, NEW_TARBALL);
    assert_eq!(tuned(&path), 600);
    assert_eq!(about_tune(&r.notices).len(), 1, "{:?}", r.notices);
}

#[test_id(trz64dn)]
#[test]
fn activating_the_release_already_current_again_leaves_its_rollback_able_to_restore() {
    let (w, sc, path) = converging_world(42, Some(Writer::Program));
    activate_sha(&w, &sc, B).unwrap();
    record_writers(&path, &[("spira.tune_secs", Writer::Program)]);
    tune_layer(&path, 7, None);
    activate_sha(&w, &sc, B).unwrap();
    assert_eq!(
        tuned(&path),
        7,
        "no release changed, so no default is applied"
    );
    rollback_with(&w, &sc).unwrap();
    assert_eq!(tuned(&path), 42);
}

#[test_id(tqvx7fy)]
#[test]
fn a_tree_staged_before_it_is_released_shows_the_values_its_activation_would_write() {
    let w = World::with_git(FakeGit::default());
    let releases = w.cfg.releases.display().to_string();
    file(
        &w.cfg.releases.join("old/spira/conf.d").join(TUNE),
        TUNE_600,
    );
    std::os::unix::fs::symlink("old", w.cfg.releases.join("current")).unwrap();
    let tree = w.cfg.releases.join("tree");
    file(&tree.join("spira/conf.d").join(TUNE), TUNE_900);
    let spec = w.cfg.toml_spec().unwrap();
    file(
        Path::new(&spec),
        &format!("[spira]\nreleases = \"{releases}\"\ntune_secs = 600\n"),
    );
    let (dir, staged) = config_delta::staged_for_tree(&spec, &tree)
        .unwrap()
        .expect("a staged config");
    let value = tuned(Path::new(&staged));
    let _ = fs::remove_dir_all(dir);
    assert_eq!(value, 900);
}

fn tune_holding_a_word(path: &Path) -> &'static str {
    let layer = "[spira]\nid_prefix = \"sp\"\ntune_secs = \"soon\"\n";
    file(path, layer);
    layer
}

#[test_id(tr1e165)]
#[test]
fn activation_keeps_a_value_it_cannot_compare_with_the_default_and_says_why() {
    let (w, sc, path) = converging_world(600, None);
    let layer = tune_holding_a_word(&path);
    let out = activate_sha(&w, &sc, B).unwrap();
    assert_eq!(fs::read_to_string(&path).unwrap(), layer);
    let lines = about_tune(&out.notices);
    assert_eq!(lines.len(), 1, "{:?}", out.notices);
    assert!(lines[0].contains("cannot be compared"), "{lines:?}");
}

#[test_id(toa7p1z)]
#[test]
fn install_over_a_release_keeps_a_value_it_cannot_compare_with_the_default_and_says_why() {
    let (sb, cfg, path) = installed_box(600, None);
    let layer = tune_holding_a_word(&path);
    let r = install_shipping_900(&sb, &cfg, NEW_TARBALL);
    assert_eq!(fs::read_to_string(&path).unwrap(), layer);
    let lines = about_tune(&r.notices);
    assert_eq!(lines.len(), 1, "{:?}", r.notices);
    assert!(lines[0].contains("cannot be compared"), "{lines:?}");
}

#[test_id(t9bw62o)]
#[test]
fn activation_replaces_a_programs_value_of_another_type_with_the_new_default() {
    let (w, sc, path) = converging_world(600, None);
    tune_holding_a_word(&path);
    record_writers(&path, &[("spira.tune_secs", Writer::Program)]);
    activate_sha(&w, &sc, B).unwrap();
    assert_eq!(tuned(&path), 900);
}

// ---------------------------------------------------------------- import

const TARBALL_TOP: &str = "spira-20260101T000000Z";
const COMPAT: &str = "[[compat]]\nname = \"tool\"\nalias = \"tool.sh\"\n";

fn compat_git() -> FakeGit {
    let extra = [
        ("spira/deps.toml", COMPAT),
        (
            "Cargo.toml",
            "[workspace]\nmembers = [\"tool\", \"spira-lc\"]\n",
        ),
        (
            "spira-lc/Cargo.toml",
            "[package]\nname = \"spira-lc\"\nversion = \"0.0.0\"\n",
        ),
        ("spira-lc/src/main.rs", "fn main() {}\n"),
    ];
    FakeGit {
        extra: extra
            .map(|(p, body)| (p.to_string(), body.to_string(), false))
            .into(),
        ..FakeGit::default()
    }
}

const PUBLISHED: &[u8] = b"#!/bin/sh\n# published\n";

fn lc_image() -> Vec<u8> {
    use crate::symbols::fixture::{elf_image, MAIN};
    elf_image(&[MAIN, "sqlite3_step"], false)
}

/// An executable holding `bytes`; `write_exe` sets the mode, and nothing here runs the file.
fn binary(path: &Path, bytes: &[u8]) {
    exe(path, "");
    fs::write(path, bytes).unwrap();
}

struct Program {
    name: &'static str,
    listed: Vec<u8>,
    /// `None` ships nothing under this name.
    shipped: Option<Vec<u8>>,
}

/// A tarball shaped like `spira/build-tarball.sh` output: the files [`compat_git`] archives at
/// `commit`, `bin/` with its compat links, and a MANIFEST hashing `bin/` only.
struct FakeTarball {
    commit: String,
    bins: Vec<Program>,
    source: fn() -> FakeGit,
}

impl FakeTarball {
    fn of(commit: &str) -> FakeTarball {
        let program = |name, body: Vec<u8>| Program {
            name,
            listed: body.clone(),
            shipped: Some(body),
        };
        FakeTarball {
            commit: commit.into(),
            bins: vec![
                program("tool", PUBLISHED.to_vec()),
                program("spira-lc", lc_image()),
            ],
            source: compat_git,
        }
    }

    fn manifest(&self) -> String {
        let mut m = format!(
            "commit {}\ntimestamp 20260101T000000Z\nrepo tarball-repo\nrelease-repo owner/published\n",
            self.commit
        );
        for p in &self.bins {
            let hash = fsutil::sha256_bytes(&p.listed);
            m.push_str(&format!("bin/{} {hash}\n", p.name));
            if p.name == "tool" {
                m.push_str(&format!("bin/tool.sh {hash}\n"));
            }
        }
        m
    }
}

impl Unpack for FakeTarball {
    fn extract(&self, _tarball: &Path, into: &Path) -> Result<(), String> {
        let root = into.join(TARBALL_TOP);
        fs::create_dir(&root).unwrap();
        (self.source)().archive(Path::new("repo"), A, &root)?;
        fs::create_dir(root.join("bin")).unwrap();
        for p in &self.bins {
            if let Some(body) = &p.shipped {
                binary(&root.join("bin").join(p.name), body);
            }
        }
        std::os::unix::fs::symlink("tool", root.join("bin/tool.sh")).unwrap();
        std::os::unix::fs::symlink("../bin/tool", root.join("spira/tool.sh")).unwrap();
        file(&root.join("MANIFEST"), &self.manifest());
        Ok(())
    }

    fn peek_manifest(&self, _tarball: &Path) -> Option<String> {
        Some(self.manifest())
    }
}

fn import_into(cfg: &Config, un: &dyn Unpack) -> Result<crate::build::Built, String> {
    crate::import::import(cfg, un, Path::new("spira-1.tar.gz"), &[])
}

fn names_in(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

#[test_id(t5l4wsq)]
#[test]
fn an_imported_tarball_is_a_read_only_cut_release_of_its_commit_and_nothing_else_moves() {
    let w = World::with_git_and_reg(
        FakeGit::default(),
        Registered {
            home_repo: "host-repo".into(),
            ..Registered::default()
        },
    );
    let state = w.cfg.state_dir().unwrap();
    file(&state.join("history"), "as it was\n");
    fs::create_dir_all(&w.cfg.releases).unwrap();
    std::os::unix::fs::symlink(B, w.cfg.releases.join("current")).unwrap();

    let got = import_into(&w.cfg, &FakeTarball::of(A)).unwrap();

    assert_eq!(got.sha, A);
    let dir = w.cfg.releases.join(A);
    assert!(fsutil::writable_paths(&dir).unwrap().is_empty());
    for name in ["tool", "tool.sh"] {
        assert_eq!(
            fs::read_to_string(dir.join("bin").join(name)).unwrap(),
            "#!/bin/sh\n# published\n"
        );
    }
    assert_eq!(fs::read(dir.join("bin/spira-lc")).unwrap(), lc_image());
    let m = Manifest::load(&dir).unwrap();
    assert_eq!(m.check(&dir).unwrap(), Vec::<String>::new());
    assert_eq!(m.commit, A);
    assert_eq!(m.repo.as_deref(), Some("tarball-repo"));
    assert_eq!(
        spira_config::resolve::read_manifest_field(&dir, "release-repo").as_deref(),
        Some("owner/published")
    );
    assert_eq!(
        machine::load(&state, A).unwrap().unwrap().state(),
        Some(machine::ReleaseState::Cut)
    );
    assert_eq!(names_in(&w.cfg.releases), [A, "current"]);
    assert_eq!(
        fs::read_link(w.cfg.releases.join("current")).unwrap(),
        Path::new(B)
    );
    assert_eq!(
        fs::read_to_string(state.join("history")).unwrap(),
        "as it was\n"
    );
    assert!(names_in(&w.cfg.unit_dir).is_empty());
}

#[test_id(tioonxq)]
#[test]
fn an_imported_release_has_the_manifest_entries_a_build_of_that_commit_with_those_binaries_has() {
    let built = World::with_git(compat_git());
    let tested = built._sb.p().join("tested");
    binary(&tested.join("tool"), PUBLISHED);
    binary(&tested.join("spira-lc"), &lc_image());
    let cargo = FakeCargo {
        targets: RefCell::default(),
        fails: true,
    };
    let b = build_a(&built, &cargo, Some(tested)).unwrap();
    let imported = World::with_git(FakeGit::default());
    let i = import_into(&imported.cfg, &FakeTarball::of(A)).unwrap();

    let entries = Manifest::load(&b.dir).unwrap().entries;
    assert!(entries.contains_key("spira/tool.sh"), "{entries:?}");
    assert_eq!(Manifest::load(&i.dir).unwrap().entries, entries);
}

#[test_id(tq2rwia)]
#[test]
fn an_imported_release_verifies_activates_under_an_adapter_and_rolls_back() {
    const C: &str = "cccccccccccccccccccccccccccccccccccccccc";
    let p = Planned::new();
    let sc = p.sc();
    file(&p.unit("web.service"), &svc("old"));
    up(&sc, "web.service", "simple");
    for (sha, tag) in [(A, "a"), (C, "c")] {
        p.adapter.plan(
            sha,
            vec![unit_entry(&p.unit("web.service"), &svc(tag), true)],
        );
    }
    p.activate(&sc, A).unwrap();

    import_into(&p.w.cfg, &FakeTarball::of(C)).unwrap();
    let problems = crate::verify::verify(
        &p.w.cfg,
        C,
        &crate::verify::VerifyOpts {
            pre_activate: false,
            system_dirs: Vec::new(),
            clean_worker: None,
            nix: &FakeNix::default(),
        },
    )
    .unwrap();
    assert_eq!(problems, Vec::<String>::new());
    let state = p.w.cfg.state_dir().unwrap();
    machine::enter(&state, C, machine::ReleaseState::Accepted, "verified").unwrap();
    p.run(&sc, &FakeNix::default(), |ctx| {
        crate::prune::activate_and_prune(ctx, C, None).map(drop)
    })
    .unwrap();

    assert_eq!(current_of(&p.w), C);
    assert_eq!(fs::read_to_string(p.unit("web.service")).unwrap(), svc("c"));
    assert_eq!(p.adapter.readied.borrow().last().unwrap()["sha"], C);
    assert_eq!(p.rollback(&sc).unwrap(), A);
    assert_eq!(current_of(&p.w), A);
    assert_eq!(fs::read_to_string(p.unit("web.service")).unwrap(), svc("a"));
}

/// Imports `tarball` into an empty releases directory and returns the refusal, having checked
/// that nothing was left there.
fn refused(tarball: &dyn Unpack) -> String {
    let w = World::with_git(FakeGit::default());
    let why = import_into(&w.cfg, tarball).unwrap_err();
    assert_eq!(names_in(&w.cfg.releases), Vec::<String>::new(), "{why}");
    why
}

#[test_id(ty48y0u)]
#[test]
fn an_import_refuses_every_program_that_differs_from_its_manifest_line() {
    let mut t = FakeTarball::of(A);
    t.bins[0].shipped = Some(b"#!/bin/sh\n# tampered\n".to_vec());
    let why = refused(&t);
    assert!(
        why.contains("bin/tool: sha256") && why.contains("bin/tool.sh: sha256"),
        "{why}"
    );
    assert!(why.contains("fetch the published tarball again"), "{why}");
}

/// The `release` crate reads no `home_repo_ships_release` setting, so an upgrade under
/// `false` must behave as it does with none: it takes only an imported, verified, exact
/// artifact, and each failure leaves `releases/current` on the prior release.
#[test_id(tvfy8nc)]
#[test]
fn an_upgrade_without_a_shipped_release_takes_a_verified_exact_artifact_and_a_failure_leaves_the_prior_release_active(
) {
    const R1: &str = "cccccccccccccccccccccccccccccccccccccccc";
    let p = Planned::new();
    file(
        Path::new(&p.w.cfg.toml_spec().unwrap()),
        "[spira]\nid_prefix = \"sp\"\nhome_repo_ships_release = false\n",
    );
    let mut sc = p.sc();
    sc.poison = Some("poisoned".into());
    file(&p.unit("web.service"), &svc("old"));
    up(&sc, "web.service", "simple");
    p.adapter
        .plan(A, vec![unit_entry(&p.unit("web.service"), &svc("a"), true)]);
    p.activate(&sc, A).unwrap();
    assert_eq!(current_of(&p.w), A);
    let web_restarts = || {
        sc.restarts
            .borrow()
            .iter()
            .filter(|u| *u == "web.service")
            .count()
    };
    let nix = FakeNix::default();
    let opts = || crate::verify::VerifyOpts {
        pre_activate: false,
        system_dirs: Vec::new(),
        clean_worker: None,
        nix: &nix,
    };
    let activate_r1 = || {
        p.run(&sc, &FakeNix::default(), |ctx| {
            crate::prune::activate_and_prune(ctx, R1, None).map(drop)
        })
    };

    let mut tampered = FakeTarball::of(R1);
    tampered.bins[0].shipped = Some(b"#!/bin/sh\n# tampered\n".to_vec());
    let why = import_into(&p.w.cfg, &tampered).unwrap_err();
    assert!(why.contains("bin/tool: sha256"), "{why}");
    assert!(!p.w.cfg.releases.join(R1).exists());
    assert_eq!(current_of(&p.w), A);

    import_into(&p.w.cfg, &FakeTarball::of(R1)).unwrap();
    let restarts = web_restarts();
    let refused = activate_r1().unwrap_err();
    assert!(
        refused.message.contains(&format!("release verify {R1}")),
        "{}",
        refused.message
    );
    assert_eq!(current_of(&p.w), A);
    assert_eq!(web_restarts(), restarts);

    let dir = p.w.cfg.releases.join(R1);
    fsutil::make_writable(&dir);
    fs::write(dir.join("bin/tool"), "#!/bin/sh\n# changed after import\n").unwrap();
    fsutil::set_readonly(&dir).unwrap();
    let (status, said) = crate::verify::verdict(&p.w.cfg, R1, &opts()).unwrap_err();
    assert_ne!(status, 0);
    assert!(
        said.contains("FAILS verify") && said.contains("bin/tool"),
        "{said}"
    );
    let refused = activate_r1().unwrap_err();
    assert!(refused.message.contains("verify"), "{}", refused.message);
    assert_eq!(current_of(&p.w), A);
    fsutil::make_writable(&dir);
    fs::write(dir.join("bin/tool"), PUBLISHED).unwrap();
    fsutil::set_readonly(&dir).unwrap();

    crate::verify::verdict(&p.w.cfg, R1, &opts()).unwrap();
    p.adapter.plan(
        R1,
        vec![unit_entry(&p.unit("web.service"), &svc("poisoned"), true)],
    );
    let restarts = web_restarts();
    let failed = activate_r1().unwrap_err();
    assert!(
        failed.message.contains("web.service")
            && failed.message.contains(&format!("rolled back to {A}")),
        "{}",
        failed.message
    );
    assert_eq!(current_of(&p.w), A);
    assert_eq!(fs::read_to_string(p.unit("web.service")).unwrap(), svc("a"));
    assert_eq!(web_restarts(), restarts + 2, "R1's restart, then R0's back");
    assert_eq!(sc.state("web.service").unwrap().active, "active");

    p.adapter.plan(
        R1,
        vec![unit_entry(&p.unit("web.service"), &svc("c"), true)],
    );
    activate_r1().unwrap();
    assert_eq!(current_of(&p.w), R1);
    assert_eq!(fs::read_to_string(p.unit("web.service")).unwrap(), svc("c"));
}

#[test_id(ts79gwb)]
#[test]
fn an_import_refuses_a_listed_program_the_tarball_does_not_hold() {
    let mut t = FakeTarball::of(A);
    t.bins[0].shipped = None;
    let why = refused(&t);
    assert!(
        why.contains("bin/tool: listed in MANIFEST but absent"),
        "{why}"
    );
}

#[test_id(tr2djth)]
#[test]
fn an_import_refuses_a_program_the_manifest_does_not_list() {
    struct Extra(FakeTarball);
    impl Unpack for Extra {
        fn extract(&self, tarball: &Path, into: &Path) -> Result<(), String> {
            self.0.extract(tarball, into)?;
            exe(&into.join(TARBALL_TOP).join("bin/stowaway"), "#!/bin/sh\n");
            Ok(())
        }
        fn peek_manifest(&self, tarball: &Path) -> Option<String> {
            self.0.peek_manifest(tarball)
        }
    }
    let why = refused(&Extra(FakeTarball::of(A)));
    assert!(
        why.contains("bin/stowaway: not listed in MANIFEST"),
        "{why}"
    );
}

#[test_id(t9sdw57)]
#[test]
fn an_import_refuses_a_manifest_with_no_full_sha_commit_and_still_reports_the_rest() {
    let mut t = FakeTarball::of("abc123");
    t.bins[0].shipped = None;
    let why = refused(&t);
    assert!(why.contains("no commit line naming a full sha"), "{why}");
    assert!(why.contains("listed in MANIFEST but absent"), "{why}");
}

#[test_id(thpoyw9)]
#[test]
fn an_import_refuses_an_archive_without_one_top_directory_holding_a_manifest() {
    let why = refused(&FakeUnpack {
        name: TARBALL_TOP,
        files: vec![("bin/tool", "#!/bin/sh\n", true)],
        fails: false,
    });
    assert!(why.contains("one top-level directory"), "{why}");
}

#[test_id(t5cv4sp)]
#[test]
fn importing_a_sha_already_present_unpacks_nothing_and_changes_nothing() {
    struct NeverExtract(FakeTarball);
    impl Unpack for NeverExtract {
        fn extract(&self, _tarball: &Path, _into: &Path) -> Result<(), String> {
            Err("extracted".into())
        }
        fn peek_manifest(&self, tarball: &Path) -> Option<String> {
            self.0.peek_manifest(tarball)
        }
    }
    let w = World::with_git(FakeGit::default());
    file(&w.cfg.releases.join(A).join("marker"), "kept");

    let got = import_into(&w.cfg, &NeverExtract(FakeTarball::of(A))).unwrap();

    assert_eq!((got.sha.as_str(), got.fresh), (A, false));
    assert_eq!(names_in(&w.cfg.releases), [A]);
    assert_eq!(names_in(&got.dir), ["marker"]);
    assert!(machine::load(&w.cfg.state_dir().unwrap(), A)
        .unwrap()
        .is_none());
}

#[test_id(tvm0s0y)]
#[test]
fn a_verify_only_late_programs_failed_exits_as_a_host_fault_and_any_other_failure_does_not() {
    let found = |problems: &[&str], late| crate::verify::Findings {
        problems: problems.iter().map(ToString::to_string).collect(),
        late,
        ..Default::default()
    };
    assert_eq!(found(&["slow"], 1).exit(), crate::HOST_FAULT_EXIT);
    let host = |problems: usize| crate::verify::Findings {
        problems: vec!["p".into(); problems],
        host_conflicts: 1,
        ..Default::default()
    };
    assert_eq!(host(1).exit(), crate::HOST_CONFLICT_EXIT);
    assert_eq!(host(2).exit(), 1, "another problem beside the host's clash");
    assert_eq!(found(&["slow", "symbols"], 1).exit(), 1);
    assert_eq!(found(&["symbols"], 0).exit(), 1);
}

// ------------------------------------------------ the config is back before the previous release runs

/// Wraps the adapter, keeps the config as it stood at every probe, and lets a test act when a
/// release is asked about.
struct ReadingConfig<'a> {
    inner: &'a PlanAdapter,
    config: PathBuf,
    seen: RefCell<Vec<(String, String)>>,
    on_ask: Box<dyn Fn(&str) + 'a>,
}

impl deploy::Adapter for ReadingConfig<'_> {
    fn render(&self, program: &Path, request: &str) -> Result<String, String> {
        self.inner.render(program, request)
    }

    fn ready(&self, program: &Path, request: &str, deadline: Duration) -> Result<(), String> {
        let ask: Value = serde_json::from_str(request).unwrap();
        let sha = ask["sha"].as_str().unwrap().to_string();
        let text = fs::read_to_string(&self.config).unwrap_or_default();
        self.seen.borrow_mut().push((sha.clone(), text));
        (self.on_ask)(&sha);
        self.inner.ready(program, request, deadline)
    }
}

fn config_text(p: &Planned) -> String {
    fs::read_to_string(p.w.cfg.toml_spec().unwrap()).unwrap()
}

fn recording_config_at_restart(sc: &mut FakeSystemctl, p: &Planned) {
    let path = PathBuf::from(p.w.cfg.toml_spec().unwrap());
    sc.on_restart = Some(Box::new(move || {
        fs::read_to_string(&path).unwrap_or_default()
    }));
}

fn reading<'a>(p: &'a Planned, on_ask: impl Fn(&str) + 'a) -> ReadingConfig<'a> {
    ReadingConfig {
        inner: &p.adapter,
        config: PathBuf::from(p.w.cfg.toml_spec().unwrap()),
        seen: RefCell::new(vec![]),
        on_ask: Box::new(on_ask),
    }
}

/// A rewrite of the config no layer can be put back over.
fn break_config(p: &Planned) -> impl Fn(&str) + '_ {
    let path = p.w.cfg.toml_spec().unwrap();
    move |_| fs::write(&path, "= not toml").unwrap()
}

/// `A` active, then `B`, which adds `b_only_key`, rejected by its probe.
fn planned_a_then_a_b_that_adds_a_key() -> (Planned, FakeSystemctl) {
    let (p, mut sc) = planned_a_then_a_sound_b();
    p.release(
        B,
        &[("spira/config-delta.toml", "[spira]\nb_only_key = \"b\"\n")],
    );
    p.activate(&sc, A).unwrap();
    recording_config_at_restart(&mut sc, &p);
    p.adapter.not_ready(B, "the database is not reachable");
    p.adapter.readied.borrow_mut().clear();
    (p, sc)
}

#[test_id(tcfgb01)]
#[test]
fn a_failed_activation_puts_the_config_back_before_the_previous_release_restarts_and_is_probed() {
    let (p, sc) = planned_a_then_a_b_that_adds_a_key();
    let original = config_text(&p);
    let watch = reading(&p, |_| {});

    let e = p
        .run_with(&watch, &sc, &FakeNix::default(), |ctx| {
            activate::activate(ctx, B, None)
        })
        .unwrap_err();

    assert!(e.contains(&format!("previous release {A} restored")), "{e}");
    let seen = watch.seen.borrow();
    assert_eq!(seen.len(), 2, "{seen:?}");
    assert!(
        seen[0].1.contains("b_only_key"),
        "B is judged under its key"
    );
    assert_eq!(seen[1], (A.to_string(), original.clone()));
    let restarts = sc.at_restart.borrow();
    assert_eq!(restarts.len(), 2, "{restarts:?}");
    assert!(restarts[0].contains("b_only_key"));
    assert_eq!(restarts[1], original);
}

#[test_id(tcfgb02)]
#[test]
fn a_failed_required_rollback_puts_the_config_back_before_the_starting_release_restarts_and_is_probed(
) {
    let (p, mut sc) = planned_a_then_a_sound_b();
    file(
        Path::new(&p.w.cfg.toml_spec().unwrap()),
        "[spira]\nid_prefix = \"sp\"\nold_key = \"a\"\n",
    );
    p.release(
        B,
        &[(
            "spira/config-delta.toml",
            "[replaced.spira]\nold_key = \"b\"\n",
        )],
    );
    p.activate(&sc, A).unwrap();
    p.run(&sc, &FakeNix::default(), |ctx| {
        activate::activate(ctx, B, Some("hold the line"))
    })
    .unwrap();
    let standing = config_text(&p);
    assert!(standing.contains("old_key = \"b\""), "{standing}");
    recording_config_at_restart(&mut sc, &p);
    p.adapter.not_ready(A, "the worker pool is empty");
    p.adapter.readied.borrow_mut().clear();
    let watch = reading(&p, |_| {});

    let e = p
        .run_with(&watch, &sc, &FakeNix::default(), |ctx| {
            activate::rollback_requiring_ready(ctx)
        })
        .unwrap_err();

    assert!(e.contains(&format!("previous release {B} restored")), "{e}");
    let seen = watch.seen.borrow();
    assert_eq!(seen.len(), 2, "{seen:?}");
    assert!(
        seen[0].1.contains("old_key"),
        "the target is judged under its key"
    );
    assert_eq!(seen[1], (B.to_string(), standing.clone()));
    let restarts = sc.at_restart.borrow();
    assert_eq!(restarts.len(), 2, "{restarts:?}");
    assert!(restarts[0].contains("old_key = \"a\""));
    assert_eq!(restarts[1], standing);
}

#[test_id(tcfgb03)]
#[test]
fn a_unit_the_target_omits_is_brought_back_only_after_the_config_is_put_back() {
    let (p, mut sc) = planned_a_then_one_fewer_unit();
    p.release(
        B,
        &[("spira/config-delta.toml", "[spira]\nb_only_key = \"b\"\n")],
    );
    let original = config_text(&p);
    recording_config_at_restart(&mut sc, &p);
    sc.reload_fails_once.set(true);

    let e = p.activate(&sc, B).unwrap_err();

    assert!(e.contains("daemon-reload failed"), "{e}");
    let changes = sc.changes.borrow();
    let stopped = changes
        .iter()
        .rposition(|c| c == "disable --now dropped.service");
    let back = changes
        .iter()
        .rposition(|c| c == "enable --now dropped.service");
    assert!(stopped < back && back.is_some(), "{changes:?}");
    let restarts = sc.at_restart.borrow();
    assert_eq!(
        restarts.len(),
        1,
        "only dropped.service starts: {restarts:?}"
    );
    for seen in restarts.iter() {
        assert_eq!(*seen, original);
    }
}

#[test_id(tcfgb04)]
#[test]
fn a_config_that_cannot_be_put_back_is_named_before_the_previous_release_is_called_restored() {
    let (p, sc) = planned_a_then_a_b_that_adds_a_key();
    let watch = reading(&p, |sha| {
        if sha == B {
            break_config(&p)(sha)
        }
    });

    let e = p
        .run_with(&watch, &sc, &FakeNix::default(), |ctx| {
            activate::activate(ctx, B, None)
        })
        .unwrap_err();

    let failure = e.find("CONFIG RESTORE INCOMPLETE").expect(&e);
    let verdict = e.find(&format!("previous release {A} restored")).expect(&e);
    assert!(failure < verdict, "{e}");
    assert!(e.matches("CONFIG RESTORE INCOMPLETE").count() == 1, "{e}");
    let reason = last_event(&p, B).reason;
    assert!(reason.contains("CONFIG RESTORE INCOMPLETE"), "{reason}");
}

#[test_id(tcfgb05)]
#[test]
fn a_config_that_cannot_be_put_back_after_a_failed_required_rollback_is_named_before_the_verdict() {
    let (p, sc) = planned_a_then_b_that_changed_a_key();
    p.adapter.not_ready(A, "the worker pool is empty");
    let watch = reading(&p, |sha| {
        if sha == A {
            break_config(&p)(sha)
        }
    });

    let e = p
        .run_with(&watch, &sc, &FakeNix::default(), |ctx| {
            activate::rollback_requiring_ready(ctx)
        })
        .unwrap_err();

    let failure = e.find("CONFIG RESTORE INCOMPLETE").expect(&e);
    let verdict = e.find(&format!("previous release {B} restored")).expect(&e);
    assert!(failure < verdict, "{e}");
}

// -------------------------------------------- a name clash sorted by who put the system entry there

/// A stand-in root for a worker: its three system directories, the OS's package lists and
/// alternatives records, and the entries its executor's image adds.
struct Worker {
    sb: Sandbox,
}

impl Worker {
    /// `image_entries`: the one name the image recipe links into `/usr/local/bin`.
    fn new(image_entries: Option<&str>) -> Worker {
        let w = Worker { sb: Sandbox::new() };
        for d in ["usr/local/bin", "usr/bin", "bin"] {
            fs::create_dir_all(w.root().join(d)).unwrap();
        }
        file(
            &w.root().join("var/lib/dpkg/info/coreutils.list"),
            &format!("{0}/install\n{0}/ls\n", system_paths::USR_BIN),
        );
        file(
            &w.root().join("var/lib/dpkg/alternatives/awk"),
            "auto\n/usr/bin/awk\nnawk\n/usr/bin/nawk\n\n/usr/bin/gawk\n10\n",
        );
        if let Some(text) = image_entries {
            let line = if text.is_empty() {
                String::new()
            } else {
                format!("{}/{text}\n", system_paths::USR_LOCAL_BIN)
            };
            file(&w.root().join("image-entries"), &line);
        }
        w
    }
    fn root(&self) -> &Path {
        self.sb.p()
    }
    fn plant(&self, dir: &str, name: &str) {
        exe(&self.root().join(dir).join(name), "#!/bin/sh\n");
    }
    fn clean(&self) -> crate::host::CleanWorker {
        crate::host::CleanWorker {
            root: self.root().to_path_buf(),
            package_lists: self.root().join("var/lib/dpkg/info"),
            alternatives: self.root().join("var/lib/dpkg/alternatives"),
            image_entries: self.root().join("image-entries"),
        }
    }
    fn system_dirs(&self) -> Vec<PathBuf> {
        ["usr/local/bin", "usr/bin", "bin"]
            .iter()
            .map(|d| self.root().join(d))
            .collect()
    }
    /// `A` built from a bin dir holding `tool` and one `spira/<name>` for each of `adds`.
    fn build(&self, adds: &[&str]) -> Result<crate::build::Built, crate::host::Refusal> {
        let git = FakeGit {
            extra: adds
                .iter()
                .map(|n| (format!("spira/{n}"), "#!/bin/sh\n".to_string(), true))
                .collect(),
            ..FakeGit::default()
        };
        let w = World::with_git(git);
        let tested = w._sb.p().join("tested");
        exe(&tested.join("tool"), "#!/bin/sh\n");
        let o = crate::build::BuildOpts {
            repo: Path::new("repo"),
            commit: A,
            target_dir: None,
            system_dirs: self.system_dirs(),
            bin_dir: Some(tested),
            clean_worker: Some(self.clean()),
        };
        let cargo = FakeCargo {
            targets: RefCell::default(),
            fails: true,
        };
        let got = crate::build::build(&w.cfg, &w._git, &cargo, &o);
        if let Err(r) = &got {
            assert!(!w.cfg.releases.join(A).exists(), "refused: {r}");
        }
        got
    }
    /// What `release verify` says of a release holding `tool` and the `spira/` names `adds`.
    fn verify_exit(&self, adds: &[&str]) -> (u8, String) {
        let w = World::with_git(FakeGit::default());
        let rel = w.cfg.releases.join(A);
        exe(&rel.join("bin/tool"), "#!/bin/sh\n");
        for n in adds {
            exe(&rel.join("spira").join(n), "#!/bin/sh\n");
        }
        let o = verify::VerifyOpts {
            pre_activate: false,
            system_dirs: self.system_dirs(),
            clean_worker: Some(self.clean()),
            nix: &spira_env::RealNix,
        };
        let f = verify::findings(&w.cfg, A, &o).unwrap();
        let clash: Vec<_> = f
            .problems
            .iter()
            .filter(|p| p.starts_with("name clash"))
            .cloned()
            .collect();
        assert_eq!(clash.len() as u8, u8::from(!clash.is_empty()), "{clash:?}");
        let mut only = f;
        only.problems.retain(|p| p.starts_with("name clash"));
        (only.exit(), clash.join("|"))
    }
}

#[test_id(tj1x4qa)]
#[test]
fn a_clash_with_an_executable_a_clean_worker_lacks_is_the_hosts_for_a_name_the_base_ships() {
    let w = Worker::new(Some("node"));
    w.plant("usr/local/bin", "tool");
    let r = w.build(&[]).unwrap_err();
    assert!(r.host_conflict, "{r}");
    assert_eq!(r.exit(), crate::HOST_CONFLICT_EXIT);
    assert!(r.why.contains("usr/local/bin/tool"), "{r}");
    assert!(r.why.contains("bin/tool"), "{r}");
    assert!(r.why.contains("host"), "{r}");
    assert_eq!(w.verify_exit(&[]).0, crate::HOST_CONFLICT_EXIT);
}

#[test_id(t8mzv2c)]
#[test]
fn a_clash_with_an_executable_a_clean_worker_lacks_is_the_hosts_for_a_name_the_candidate_adds() {
    let w = Worker::new(Some("node"));
    w.plant("usr/local/bin", "round-vm");
    let r = w.build(&["round-vm"]).unwrap_err();
    assert!(r.host_conflict, "{r}");
    assert!(r.why.contains("spira/round-vm"), "{r}");
    assert_eq!(w.verify_exit(&["round-vm"]).0, crate::HOST_CONFLICT_EXIT);
}

#[test_id(tq5d7ne)]
#[test]
fn a_build_with_the_host_conflict_gone_builds_the_same_commit() {
    let w = Worker::new(Some("node"));
    w.plant("usr/local/bin", "tool");
    assert!(w.build(&[]).unwrap_err().host_conflict);
    fs::remove_file(w.root().join("usr/local/bin/tool")).unwrap();
    assert_eq!(w.build(&[]).unwrap().sha, A);
}

#[test_id(tz3bw9k)]
#[test]
fn a_candidate_binary_named_like_a_clean_workers_entry_is_the_candidates_refusal() {
    let w = Worker::new(Some("node"));
    for (dir, name, kind) in [
        ("usr/bin", "install", "package"),
        ("usr/bin", "awk", "alternatives"),
        ("usr/local/bin", "node", "image"),
    ] {
        w.plant(dir, name);
        let r = w.build(&[name]).unwrap_err();
        assert!(!r.host_conflict, "{kind}: {r}");
        assert!(
            r.why.contains(&format!("spira/{name} shadows")),
            "{kind}: {r}"
        );
        assert_eq!(w.verify_exit(&[name]).0, 1, "{kind}");
        fs::remove_file(w.root().join(dir).join(name)).unwrap();
    }
}

#[test_id(tr8c2fh)]
#[test]
fn both_kinds_of_clash_in_one_refusal_are_the_candidates() {
    let w = Worker::new(Some("node"));
    w.plant("usr/bin", "install");
    w.plant("usr/local/bin", "tool");
    let r = w.build(&["install"]).unwrap_err();
    assert!(!r.host_conflict, "{r}");
    assert!(
        r.why.contains("usr/bin/install") && r.why.contains("usr/local/bin/tool"),
        "{r}"
    );
    assert_eq!(w.verify_exit(&["install"]).0, 1);
}

#[test_id(tk6y1pd)]
#[test]
fn an_unreadable_baseline_leaves_every_clash_the_candidates_and_says_so() {
    let no_image = Worker::new(None);
    no_image.plant("usr/local/bin", "tool");
    let r = no_image.build(&[]).unwrap_err();
    assert!(!r.host_conflict, "{r}");
    assert!(
        r.why.contains("could not be read") && r.why.contains("image-entries"),
        "{r}"
    );
    assert_eq!(no_image.verify_exit(&[]).0, 1);

    let no_packages = Worker::new(Some(""));
    fs::remove_dir_all(no_packages.root().join("var/lib/dpkg/info")).unwrap();
    no_packages.plant("usr/local/bin", "tool");
    let r = no_packages.build(&[]).unwrap_err();
    assert!(
        !r.host_conflict && r.why.contains("could not be read"),
        "{r}"
    );
}

#[test_id(tb2n7ws)]
#[test]
fn what_a_clean_worker_carries_is_per_executor() {
    let b = Worker::new(Some("foo"));
    b.plant("usr/local/bin", "foo");
    let r = b.build(&["foo"]).unwrap_err();
    assert!(!r.host_conflict, "{r}");
    b.plant("usr/local/bin", "node");
    fs::remove_file(b.root().join("usr/local/bin/foo")).unwrap();
    let r = b.build(&["node"]).unwrap_err();
    assert!(r.host_conflict, "{r}");
}

#[test_id(tw4h9ue)]
#[test]
fn a_build_without_a_baseline_refuses_every_clash_as_the_candidates() {
    let w = Worker::new(Some(""));
    w.plant("usr/local/bin", "tool");
    let git = FakeGit::default();
    let world = World::with_git(git);
    let tested = world._sb.p().join("tested");
    exe(&tested.join("tool"), "#!/bin/sh\n");
    let o = crate::build::BuildOpts {
        repo: Path::new("repo"),
        commit: A,
        target_dir: None,
        system_dirs: w.system_dirs(),
        bin_dir: Some(tested),
        clean_worker: None,
    };
    let cargo = FakeCargo {
        targets: RefCell::default(),
        fails: true,
    };
    let r = crate::build::build(&world.cfg, &world._git, &cargo, &o).unwrap_err();
    assert!(
        !r.host_conflict && r.why.contains("would shadow system commands"),
        "{r}"
    );
}

// ---------------------------------------------------------------- bind

const GENERATED: &str = "spira/conf.d.keys.generated.sh";

/// The commit `bound_tarball` was packed from: `compat_git` with a registry and its generator.
fn bound_git() -> FakeGit {
    let mut git = compat_git();
    for (path, body) in [
        ("spira/conf-gen.sh", "# generates\n"),
        ("spira/conf.d/KEY", "k\n"),
    ] {
        git.extra.push((path.into(), body.into(), false));
    }
    git
}

fn generated_for(tree: &Path) -> String {
    format!("keys: {:?}\n", names_in(&tree.join("spira/conf.d")))
}

struct FakePacker;

impl crate::bind::Packer for FakePacker {
    fn generate_config(&self, tree: &Path) -> Result<(), String> {
        file(&tree.join(GENERATED), &generated_for(tree));
        Ok(())
    }
}

/// What `spira/build-tarball.sh` makes of `bound_git` at `A`, then `edit` applied to its tree.
struct Packed {
    tarball: FakeTarball,
    edit: Box<dyn Fn(&Path)>,
}

fn packed(edit: impl Fn(&Path) + 'static) -> Packed {
    let mut tarball = FakeTarball::of(A);
    tarball.source = bound_git;
    Packed {
        tarball,
        edit: Box::new(edit),
    }
}

impl Unpack for Packed {
    fn extract(&self, tarball: &Path, into: &Path) -> Result<(), String> {
        self.tarball.extract(tarball, into)?;
        let root = into.join(TARBALL_TOP);
        file(&root.join(GENERATED), &generated_for(&root));
        (self.edit)(&root);
        Ok(())
    }
    fn peek_manifest(&self, tarball: &Path) -> Option<String> {
        self.tarball.peek_manifest(tarball)
    }
}

fn imported() -> World {
    let w = World::with_git(FakeGit::default());
    import_into(&w.cfg, &FakeTarball::of(A)).unwrap();
    w
}

fn bind_with(
    w: &World,
    verb: fn(
        &Config,
        &crate::bind::Ports,
        &str,
        &str,
        &Path,
    ) -> Result<crate::bind::Binding, String>,
    git: &FakeGit,
    tarball: &dyn Unpack,
    release: &str,
    commit: &str,
) -> Result<crate::bind::Binding, String> {
    let ports = crate::bind::Ports {
        git,
        packer: &FakePacker,
        unpack: tarball,
        repo: Path::new("repo"),
    };
    verb(&w.cfg, &ports, release, commit, Path::new("spira-1.tar.gz"))
}

fn bound(w: &World) -> Option<crate::bind::Binding> {
    crate::bind::read(&w.cfg.state_dir().unwrap(), A).unwrap()
}

#[test_id(tt0ijbg)]
#[test]
fn binding_a_release_to_the_commit_it_was_made_from_records_release_commit_and_tree() {
    let w = imported();
    let git = bound_git();

    let made = bind_with(&w, crate::bind::create, &git, &packed(|_| {}), A, A).unwrap();

    assert_eq!(
        made,
        crate::bind::Binding {
            release: A.into(),
            commit: A.into(),
            tree: git.tree_id(Path::new("repo"), A).unwrap(),
        }
    );
    let state = w.cfg.state_dir().unwrap();
    assert_eq!(bound(&w), Some(made.clone()));
    assert_eq!(crate::bind::list(&state).unwrap(), [made]);
    assert_eq!(names_in(&w.cfg.releases), [A]);
    assert_eq!(Manifest::load(&w.cfg.releases.join(A)).unwrap().commit, A);
}

#[test_id(thvcnm0)]
#[test]
fn a_binding_is_updated_by_checking_it_again_and_deleted_by_name() {
    let w = imported();
    let git = bound_git();
    let state = w.cfg.state_dir().unwrap();

    let why = bind_with(&w, crate::bind::update, &git, &packed(|_| {}), A, A).unwrap_err();
    assert!(why.contains("has no binding"), "{why}");
    bind_with(&w, crate::bind::create, &git, &packed(|_| {}), A, A).unwrap();
    let why = bind_with(&w, crate::bind::create, &git, &packed(|_| {}), A, A).unwrap_err();
    assert!(why.contains("already bound"), "{why}");

    let stray = packed(|root| file(&root.join("stray.txt"), "x"));
    let why = bind_with(&w, crate::bind::update, &git, &stray, A, A).unwrap_err();
    assert!(why.contains("stray.txt"), "{why}");
    assert_eq!(bound(&w).unwrap().commit, A);

    let other = "cccccccccccccccccccccccccccccccccccccccc";
    let why = bind_with(&w, crate::bind::update, &git, &packed(|_| {}), A, other).unwrap_err();
    assert!(why.contains("spira/job.sh: content differs"), "{why}");
    assert_eq!(bound(&w).unwrap().commit, A);

    crate::bind::delete(&state, A).unwrap();
    assert_eq!(bound(&w), None);
    assert!(crate::bind::list(&state).unwrap().is_empty());
    assert!(crate::bind::delete(&state, A)
        .unwrap_err()
        .contains("has no binding"));
}

fn refused_bind(git: &FakeGit, tarball: &dyn Unpack) -> String {
    let w = imported();
    let why = bind_with(&w, crate::bind::create, git, tarball, A, A).unwrap_err();
    assert_eq!(bound(&w), None, "{why}");
    assert!(
        !crate::bind::dir(&w.cfg.state_dir().unwrap()).exists(),
        "{why}"
    );
    assert!(why.contains("release bind"), "names its exit: {why}");
    why
}

#[test_id(t2c23g2)]
#[test]
fn a_binding_is_refused_naming_the_path_when_the_commit_differs_from_the_tarball_source() {
    let cases: Vec<(&str, FakeGit, Packed, &str)> = vec![
        (
            "one file's content",
            bound_git(),
            packed(|r| file(&r.join("tool/src/main.rs"), "fn main() { 1 }\n")),
            "tool/src/main.rs: content differs",
        ),
        (
            "one added file",
            bound_git(),
            packed(|r| file(&r.join("stray.txt"), "x")),
            "stray.txt: added",
        ),
        (
            "one missing file",
            bound_git(),
            packed(|r| fs::remove_file(r.join("CLAUDE.md")).unwrap()),
            "CLAUDE.md: missing",
        ),
        (
            "one file's executable bit only",
            bound_git(),
            packed(|r| {
                use std::os::unix::fs::PermissionsExt;
                fs::set_permissions(r.join("spira/sub.sh"), fs::Permissions::from_mode(0o644))
                    .unwrap()
            }),
            "spira/sub.sh: mode differs (tarball 100644, commit 100755)",
        ),
        (
            "one symlink's target",
            bound_git(),
            packed(|r| {
                fs::remove_file(r.join("AGENTS.md")).unwrap();
                std::os::unix::fs::symlink("elsewhere", r.join("AGENTS.md")).unwrap();
            }),
            "AGENTS.md: symlink target differs",
        ),
        (
            "a compat link with another target",
            bound_git(),
            packed(|r| {
                fs::remove_file(r.join("spira/tool.sh")).unwrap();
                std::os::unix::fs::symlink("../bin/other", r.join("spira/tool.sh")).unwrap();
            }),
            "spira/tool.sh: not what build-tarball.sh adds",
        ),
        (
            "a generated config file with other content",
            bound_git(),
            packed(|r| file(&r.join(GENERATED), "edited\n")),
            "spira/conf.d.keys.generated.sh: not what build-tarball.sh adds",
        ),
        (
            "a commit that tracks the compat path with other content",
            {
                let mut g = bound_git();
                g.extra
                    .push(("spira/tool.sh".into(), "tracked\n".into(), false));
                g
            },
            packed(|_| {}),
            "spira/tool.sh: kind differs (tarball symlink, commit file)",
        ),
    ];
    for (what, git, tarball, said) in cases {
        let why = refused_bind(&git, &tarball);
        assert!(why.contains(said), "{what}: {why}");
    }
}

#[test_id(tssr849)]
#[test]
fn a_path_the_commit_tracks_is_compared_as_source_and_not_taken_for_an_addition() {
    let w = imported();
    let mut git = bound_git();
    git.extra
        .push(("spira/tool.sh".into(), "tracked\n".into(), false));
    let tarball = packed(|r| {
        fs::remove_file(r.join("spira/tool.sh")).unwrap();
        file(&r.join("spira/tool.sh"), "tracked\n");
    });

    bind_with(&w, crate::bind::create, &git, &tarball, A, A).unwrap();
}

#[test_id(tu9sw8p)]
#[test]
fn a_binding_is_refused_for_a_missing_release_an_unresolvable_commit_and_another_tarball() {
    let w = imported();
    let git = bound_git();
    let ok = packed(|_| {});
    let nowhere = "dddddddddddddddddddddddddddddddddddddddd";

    let why = bind_with(&w, crate::bind::create, &git, &ok, nowhere, A).unwrap_err();
    assert!(why.contains("is not a release"), "{why}");
    let why = bind_with(&w, crate::bind::create, &git, &ok, A, "no-such-commit").unwrap_err();
    assert!(why.contains("does not resolve"), "{why}");
    let mut other = packed(|_| {});
    other.tarball.commit = nowhere.into();
    let why = bind_with(&w, crate::bind::create, &git, &other, A, A).unwrap_err();
    assert!(why.contains("not of"), "{why}");
    assert_eq!(bound(&w), None);
}

#[test_id(t44fqe4)]
#[test]
fn a_binding_is_never_read_or_written_outside_its_directory() {
    let w = imported();
    let state = w.cfg.state_dir().unwrap();
    for name in ["../x", "a/b", "..", ""] {
        assert!(crate::bind::read(&state, name).is_err(), "{name:?}");
        assert!(crate::bind::delete(&state, name).is_err(), "{name:?}");
        let b = crate::bind::Binding {
            release: name.into(),
            commit: A.into(),
            tree: A.into(),
        };
        assert!(crate::bind::save(&state, &b).is_err(), "{name:?}");
    }
}

fn world_over_an_installed_test_daemon(backend: &str) -> World {
    let w = World::with_git_and_reg(
        FakeGit::default(),
        Registered {
            container_backend: backend.into(),
            ..Default::default()
        },
    );
    let rel = w.cfg.releases.join(A);
    file(&rel.join("systemd/spira-test-docker.service"), NEW_UNIT);
    let m = Manifest {
        commit: A.into(),
        built: None,
        repo: None,
        entries: Manifest::scan(&rel).unwrap(),
    };
    fs::write(rel.join("MANIFEST"), m.render()).unwrap();
    file(&w.cfg.unit_dir.join(TEST_DAEMON), OLD_UNIT);
    w
}

const TEST_DAEMON: &str = "spira-test-docker-prod.service";

fn activate_asking(
    w: &World,
    sc: &FakeSystemctl,
    ensure: &dyn Fn(&Config, &str) -> Result<(), String>,
) -> Result<activate::Switched, String> {
    let (reads, nix) = (FakeReads::serving(), FakeNix::default());
    let ctx = activate::Ctx {
        unit_ensure: ensure,
        ..ctx_with_nix(w, sc, &nix, &reads)
    };
    activate::activate(&ctx, A, None)
}

#[test_id(t92d741)]
#[test]
fn under_the_docker_backend_an_activation_neither_rerenders_nor_restarts_nor_retires_the_test_daemon_itself(
) {
    let w = world_over_an_installed_test_daemon("docker");
    let sc = FakeSystemctl::new(w.cfg.unit_dir.clone());
    let out = activate_asking(&w, &sc, &|_, _| Ok(())).unwrap();
    assert_eq!(
        fs::read_to_string(w.cfg.unit_dir.join(TEST_DAEMON)).unwrap(),
        OLD_UNIT
    );
    assert!(
        out.rewritten.is_empty() && out.retired.is_empty(),
        "{out:?}"
    );
    assert!(sc.restarts.borrow().is_empty(), "{:?}", sc.restarts);
}

#[test_id(tn8e55k)]
#[test]
fn a_refused_test_daemon_check_rolls_the_activation_back_with_the_unit_still_installed() {
    let w = world_over_an_installed_test_daemon("docker");
    let sc = FakeSystemctl::new(w.cfg.unit_dir.clone());
    let e = activate_asking(&w, &sc, &|_, _| {
        Err("SPIRA_TEST_DOCKER_SOCKET is empty".into())
    })
    .unwrap_err();
    assert!(
        e.contains("SPIRA_TEST_DOCKER_SOCKET") && e.contains("rolled back"),
        "{e}"
    );
    assert_eq!(
        fs::read_to_string(w.cfg.unit_dir.join(TEST_DAEMON)).unwrap(),
        OLD_UNIT
    );
    assert!(activate::current(&w.cfg).is_none_or(|c| c != A));
}

#[test_id(t1jdv1i)]
#[test]
fn under_podman_an_activation_still_rerenders_the_test_daemon() {
    let w = world_over_an_installed_test_daemon("podman");
    let sc = FakeSystemctl::new(w.cfg.unit_dir.clone());
    let out = activate_asking(&w, &sc, &|_, _| Ok(())).unwrap();
    assert_eq!(
        fs::read_to_string(w.cfg.unit_dir.join(TEST_DAEMON)).unwrap(),
        NEW_UNIT
    );
    assert!(out.rewritten.iter().any(|u| u == TEST_DAEMON), "{out:?}");
}

#[test_id(tcmwa6u)]
#[test]
fn only_the_podman_test_daemon_under_the_docker_backend_is_left_to_unit_ensure() {
    let host = |b: &str| BTreeMap::from([("SPIRA_CONTAINER_BACKEND".to_string(), b.to_string())]);
    assert!(units::left_to_unit_ensure(
        "spira-test-docker.service",
        &host("docker")
    ));
    assert!(!units::left_to_unit_ensure(
        "spira-test-docker.service",
        &host("podman")
    ));
    assert!(!units::left_to_unit_ensure(
        "spira-tool.service",
        &host("docker")
    ));
}

fn head_of(w: &World) -> crate::machine::ReleaseEvent {
    let release = crate::machine::load(&w.cfg.state_dir().unwrap(), A)
        .unwrap()
        .unwrap();
    release.events.last().unwrap().clone()
}

#[test_id(tmr1a2b)]
#[test]
fn a_reload_that_times_out_once_and_then_answers_activates_with_two_reloads() {
    let w = world_activating_a_changed_unit();
    let sc = FakeSystemctl::new(w.cfg.unit_dir.clone());
    sc.reload_timeouts.set(1);
    activate_reading(&w, &sc, &FakeReads::serving()).unwrap();
    assert_eq!(*sc.reloads.borrow(), 2);
    assert_eq!(
        fs::read_link(w.cfg.releases.join("current")).unwrap(),
        PathBuf::from(A)
    );
    assert!(!sc.restarts.borrow().is_empty());
}

#[test_id(tmr3c4d)]
#[test]
fn a_timed_out_reload_the_manager_finished_is_not_sent_again() {
    let w = world_activating_a_changed_unit();
    let sc = FakeSystemctl::new(w.cfg.unit_dir.clone());
    sc.reload_timeouts.set(1);
    *sc.manager_loaded.borrow_mut() = Some(crate::systemctl::Loaded::OnDisk);
    activate_reading(&w, &sc, &FakeReads::serving()).unwrap();
    assert_eq!(*sc.reloads.borrow(), 1);
}

#[test_id(tmr5e6f)]
#[test]
fn a_reload_that_times_out_twice_is_undone_with_the_manager_timed_out_cause() {
    let w = world_activating_a_changed_unit();
    let sc = FakeSystemctl::new(w.cfg.unit_dir.clone());
    sc.reload_timeouts.set(2);
    let e = activate_reading(&w, &sc, &FakeReads::serving()).unwrap_err();
    assert!(
        e.contains("rolled back") && !e.contains("UNDO INCOMPLETE"),
        "{e}"
    );
    assert_eq!(*sc.reloads.borrow(), 3);
    let head = head_of(&w);
    assert_eq!(head.to, ReleaseState::RolledBack);
    assert_eq!(head.cause, Some(crate::machine::Cause::ManagerTimedOut));
}

#[test_id(tmr7a8b)]
#[test]
fn an_undo_whose_reload_still_times_out_names_disk_current_and_what_the_manager_loaded() {
    let w = world_activating_a_changed_unit();
    let sc = FakeSystemctl::new(w.cfg.unit_dir.clone());
    sc.reload_timeouts.set(4);
    *sc.manager_loaded.borrow_mut() = Some(crate::systemctl::Loaded::Older);
    let e = activate_reading(&w, &sc, &FakeReads::serving()).unwrap_err();
    assert!(e.contains("UNDO INCOMPLETE"), "{e}");
    assert!(e.contains("unit files on disk: none"), "{e}");
    assert!(e.contains("current: none"), "{e}");
    assert!(e.contains("older files than those on disk"), "{e}");
    assert_eq!(*sc.reloads.borrow(), 4);
    let release = crate::machine::load(&w.cfg.state_dir().unwrap(), A)
        .unwrap()
        .unwrap();
    assert_eq!(release.status_json(8)["cause"], "manager_timed_out");
}

#[test_id(tmr9c0d)]
#[test]
fn a_call_ended_by_its_limit_is_a_timeout_and_a_programs_own_exit_is_not() {
    use std::os::unix::process::ExitStatusExt;
    let by =
        |code: i32| crate::systemctl::ended_by_limit(std::process::ExitStatus::from_raw(code << 8));
    assert!(by(124));
    assert!(!by(1));
}

#[test_id(tmrae1f)]
#[test]
fn the_managers_need_daemon_reload_answers_are_read_as_loaded_state() {
    use crate::systemctl::{parse_loaded, Loaded};
    assert_eq!(
        parse_loaded("NeedDaemonReload=no\n\nNeedDaemonReload=no\n", 2),
        Loaded::OnDisk
    );
    assert_eq!(
        parse_loaded("NeedDaemonReload=no\nNeedDaemonReload=yes\n", 2),
        Loaded::Older
    );
    assert!(matches!(parse_loaded("", 2), Loaded::CannotTell(_)));
}

#[test_id(tmrbf2a)]
#[test]
fn the_release_on_disk_is_named_from_the_unit_files_the_undo_left() {
    let t = TempDir::new("on-disk");
    let change = |name: &str, on_disk: &str| {
        let path = t.path().join(name);
        fs::write(&path, on_disk).unwrap();
        activate::Change {
            unit: name.into(),
            path,
            old: "old".into(),
            new: "new".into(),
        }
    };
    assert_eq!(
        activate::on_disk(
            &[change("a", "old"), change("b", "old")],
            Some("prev"),
            "next"
        ),
        "prev"
    );
    assert_eq!(
        activate::on_disk(&[change("a", "new")], Some("prev"), "next"),
        "next"
    );
    assert_eq!(
        activate::on_disk(
            &[change("a", "old"), change("b", "new")],
            Some("prev"),
            "next"
        ),
        "a mix of next and prev"
    );
}
