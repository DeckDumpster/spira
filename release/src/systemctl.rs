//! systemd, behind a trait: the real one runs `systemctl --user` (or `$SPIRA_SYSTEMCTL`);
//! unit tests use a fake.

pub use runtime::units::ShownState as UnitState;

/// Hard ceiling on one unit's wait when systemd reports no finite start budget.
pub const MAX_UNIT_WAIT: std::time::Duration = std::time::Duration::from_secs(900);

pub use runtime::units::UnitChange;

type Now<'a> = &'a dyn Fn() -> std::time::Instant;

/// The user manager's property changes, and the typed reads that go with them.
pub trait Events {
    /// The unit's invocation and `ActiveState` now.
    fn read(&mut self, unit: &str) -> Result<UnitChange, String>;
    /// `ActiveState`, `Result` and `Type` now; `None` when the manager states no such unit.
    fn state(&mut self, unit: &str) -> Result<Option<UnitState>, String>;
    /// `TimeoutStopSec`; `None` for infinity.
    fn stop_bound(&mut self, unit: &str) -> Result<Option<std::time::Duration>, String>;
    /// The next change to a unit's invocation or state, waiting up to `wait`.
    fn next(&mut self, wait: std::time::Duration) -> Result<Option<UnitChange>, String>;
}

impl Events for runtime::units::UnitWatch {
    fn read(&mut self, unit: &str) -> Result<UnitChange, String> {
        runtime::units::UnitWatch::read(self, unit)
    }
    fn state(&mut self, unit: &str) -> Result<Option<UnitState>, String> {
        runtime::units::UnitWatch::state(self, unit)
    }
    fn stop_bound(&mut self, unit: &str) -> Result<Option<std::time::Duration>, String> {
        runtime::units::UnitWatch::stop_bound(self, unit)
    }
    fn next(&mut self, wait: std::time::Duration) -> Result<Option<UnitChange>, String> {
        runtime::units::UnitWatch::next(self, wait)
    }
}

/// How one cycle of a unit stands: the invocation running before it, whether that has ended,
/// and how the new one came out.
struct Cycle {
    before: String,
    marked: std::time::Instant,
    stop_bound: std::time::Duration,
    ended: Option<std::time::Instant>,
    out: Option<(bool, std::time::Instant)>,
}

impl Cycle {
    fn feed(&mut self, c: &UnitChange, at: std::time::Instant) {
        if self.out.is_some() {
            return;
        }
        let left_active = c
            .active
            .as_deref()
            .is_some_and(|a| matches!(a, "deactivating" | "inactive" | "failed" | "activating"));
        let new_invocation = c.invocation.as_deref().is_some_and(|i| i != self.before);
        if self.ended.is_none() && (new_invocation || left_active) {
            self.ended = Some(at);
        }
        if self.ended.is_some() {
            match c.active.as_deref() {
                Some("active") => self.out = Some((true, at)),
                Some("failed") => self.out = Some((false, at)),
                _ => {}
            }
        }
    }
}

/// One unit's end of [`Watch::settle`].
pub struct Settled {
    pub unit: String,
    pub state: Result<UnitState, String>,
    /// When it was seen settled, or given up on.
    pub at: std::time::Instant,
    /// Whether the cycle was already over when the wait began: a restart that blocked until the
    /// unit was up.
    pub up_at_first_look: bool,
    /// Set when the invocation running before the cycle had not ended by the unit's stop bound.
    pub stuck: Option<String>,
}

/// The activation's one connection to the user manager: every state read goes over it, and the
/// wait on restarted units is its events, each unit's stop and start bounds as the
/// deadlines. A unit is [`mark`](Watch::mark)ed before it is cycled, so what it was running is
/// known when its end is waited for.
pub struct Watch<'a> {
    events: Box<dyn Events + 'a>,
    now: Now<'a>,
    cycles: std::collections::BTreeMap<String, Cycle>,
}

impl<'a> Watch<'a> {
    /// Subscribes to the manager's events; refused when it cannot.
    pub fn open(sc: &'a dyn Systemctl, now: Now<'a>) -> Result<Watch<'a>, String> {
        Ok(Watch {
            events: sc.open_events()?,
            now,
            cycles: Default::default(),
        })
    }

    /// The unit's state. A unit the manager does not have is not running, so it reads inactive.
    pub fn state(&mut self, unit: &str) -> Result<UnitState, String> {
        Ok(self.events.state(unit)?.unwrap_or_else(|| UnitState {
            active: "inactive".into(),
            ..UnitState::default()
        }))
    }

    /// [`Watch::state`], asked again while the manager gives no answer, for up to `budget`: a
    /// read that got no response says nothing of the unit.
    fn state_answered(
        &mut self,
        unit: &str,
        budget: std::time::Duration,
    ) -> Result<UnitState, String> {
        let deadline = (self.now)() + budget;
        loop {
            match self.state(unit) {
                Err(e) if unanswered(&e) && (self.now)() < deadline => {
                    eprintln!("release: {unit}: {e}; asking again");
                    match self.events.next(std::time::Duration::from_secs(1)) {
                        Ok(Some(c)) => self.take(&c),
                        Ok(None) => {}
                        Err(e) => return Err(e),
                    }
                }
                got => return got,
            }
        }
    }

    /// Takes the unit's current invocation, before it is cycled.
    pub fn mark(&mut self, unit: &str) -> Result<(), String> {
        self.drain()?;
        let seen = self.events.read(unit)?;
        let bound = self.events.stop_bound(unit)?;
        let running = seen.active.as_deref() == Some("active");
        let before = seen.invocation.filter(|_| running).unwrap_or_default();
        let marked = (self.now)();
        self.cycles.insert(
            unit.into(),
            Cycle {
                ended: before.is_empty().then_some(marked),
                before,
                marked,
                stop_bound: bound.unwrap_or(MAX_UNIT_WAIT).min(MAX_UNIT_WAIT),
                out: None,
            },
        );
        Ok(())
    }

    /// Drops the mark of a unit whose cycle never began: there is no invocation to wait out.
    pub fn forget(&mut self, unit: &str) {
        self.cycles.remove(unit);
    }

    fn take(&mut self, c: &UnitChange) {
        let at = (self.now)();
        if let Some(cycle) = self.cycles.get_mut(&c.unit) {
            cycle.feed(c, at);
        }
    }

    fn drain(&mut self) -> Result<(), String> {
        while let Some(c) = self.events.next(std::time::Duration::ZERO)? {
            self.take(&c);
        }
        Ok(())
    }

    /// Waits until each of `units` has had its marked invocation end and a new one come out
    /// `active` or `failed`. A unit is waited for up to its stop bound for the old invocation to
    /// end, then up to its own start budget (`RestartSec` + `TimeoutStartSec`), never less than
    /// `cap` and never more than [`MAX_UNIT_WAIT`]; one still `activating` at that bound is
    /// returned as it stood.
    pub fn settle(
        &mut self,
        sc: &dyn Systemctl,
        units: &[String],
        cap: std::time::Duration,
    ) -> Vec<Settled> {
        let budgets: Vec<std::time::Duration> = units
            .iter()
            .map(|u| {
                sc.start_budget(u)
                    .unwrap_or(cap)
                    .max(cap)
                    .min(MAX_UNIT_WAIT)
            })
            .collect();
        let mut gave_up: Vec<Option<(std::time::Instant, Option<String>)>> =
            units.iter().map(|_| None).collect();
        let mut up_at_first_look: Vec<bool> = units.iter().map(|_| false).collect();
        let mut broken: Option<String> = self.drain().err();
        for (i, u) in units.iter().enumerate() {
            up_at_first_look[i] = self
                .cycles
                .get(u)
                .and_then(|c| c.out)
                .is_some_and(|(up, _)| up);
        }
        while broken.is_none() {
            let now = (self.now)();
            let mut nearest: Option<std::time::Instant> = None;
            for (i, u) in units.iter().enumerate() {
                let Some(c) = self.cycles.get(u) else {
                    continue;
                };
                if c.out.is_some() || gave_up[i].is_some() {
                    continue;
                }
                let deadline = match c.ended {
                    None => c.marked + c.stop_bound,
                    Some(at) => at + budgets[i],
                };
                if now >= deadline {
                    let why = c.ended.is_none().then(|| {
                        format!(
                            "its killed invocation had not ended after {} s (its stop bound, TimeoutStopSec)",
                            c.stop_bound.as_secs()
                        )
                    });
                    gave_up[i] = Some((now, why));
                } else {
                    nearest = Some(nearest.map_or(deadline, |n| n.min(deadline)));
                }
            }
            let Some(nearest) = nearest else { break };
            match self.events.next(nearest.saturating_duration_since(now)) {
                Ok(Some(c)) => self.take(&c),
                Ok(None) => {}
                Err(e) => broken = Some(e),
            }
        }
        units
            .iter()
            .enumerate()
            .map(|(i, u)| {
                let out = self.cycles.get(u).and_then(|c| c.out);
                let (at, stuck) = match (&gave_up[i], out) {
                    (_, Some((_, at))) => (at, None),
                    (Some((at, why)), None) => (*at, why.clone()),
                    (None, None) => ((self.now)(), None),
                };
                let state = match &broken {
                    Some(e) => Err(format!("the manager's events broke: {e}")),
                    None => self.state_answered(u, budgets[i]),
                };
                Settled {
                    unit: u.clone(),
                    state,
                    at,
                    up_at_first_look: up_at_first_look[i],
                    stuck,
                }
            })
            .collect()
    }
}

/// Whether a read failed for want of an answer, which says nothing of the unit.
pub fn unanswered(e: &str) -> bool {
    e.contains("no reply within")
}

/// The program file each of `pids` runs; a pid that is gone or unreadable is left out.
pub fn exes_of(pids: &[u32]) -> Vec<std::path::PathBuf> {
    pids.iter()
        .filter_map(|p| spira_config::proc_table::exe(*p))
        .collect()
}

/// How a daemon-reload failed: by its call limit, or in any other way.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReloadFailure {
    TimedOut(String),
    Failed(String),
}

impl ReloadFailure {
    pub fn said(&self) -> &str {
        match self {
            ReloadFailure::TimedOut(s) | ReloadFailure::Failed(s) => s,
        }
    }
}

/// What the user manager has loaded of the unit files on disk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Loaded {
    /// The files on disk.
    OnDisk,
    /// Older files than those on disk.
    Older,
    CannotTell(String),
}

impl std::fmt::Display for Loaded {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Loaded::OnDisk => f.write_str("the files on disk"),
            Loaded::Older => f.write_str("older files than those on disk"),
            Loaded::CannotTell(why) => write!(f, "could not be read ({why})"),
        }
    }
}

/// Whether a call's exit status is the call limit's, as opposed to the program's own.
pub fn ended_by_limit(status: std::process::ExitStatus) -> bool {
    status.code() == Some(spira_config::bounded::EXIT_DEADLINE)
}

/// Reads `NeedDaemonReload=` lines from `systemctl show`: one per unit asked about.
pub fn parse_loaded(text: &str, units: usize) -> Loaded {
    let flags: Vec<&str> = text
        .lines()
        .filter_map(|l| l.strip_prefix("NeedDaemonReload="))
        .collect();
    if units == 0 || flags.len() != units {
        return Loaded::CannotTell(format!("{} answers for {units} unit(s)", flags.len()));
    }
    if flags.contains(&"yes") {
        Loaded::Older
    } else {
        Loaded::OnDisk
    }
}

pub trait Systemctl {
    fn daemon_reload(&self) -> Result<(), String>;
    /// [`Systemctl::daemon_reload`], telling a call ended by its limit from any other failure.
    fn reload(&self) -> Result<(), ReloadFailure> {
        self.daemon_reload().map_err(ReloadFailure::Failed)
    }
    /// What the manager has loaded of `units`' files, as it reports it.
    fn loaded(&self, _units: &[String]) -> Loaded {
        Loaded::CannotTell("not modelled".into())
    }
    /// A state read by a spawned `systemctl`. Activation never makes one: it reads over
    /// [`Events::state`], and its tests count the calls here to hold that.
    fn state(&self, unit: &str) -> Result<UnitState, String>;
    /// Subscribes to the user manager's property changes: what a restarted unit is waited on by.
    fn open_events(&self) -> Result<Box<dyn Events + '_>, String>;
    /// How long the unit may legitimately take to come up after a restart: its own
    /// `RestartSec` + `TimeoutStartSec` (sp-1fzo3z). None when systemd reports no finite
    /// budget, or the fake does not model one.
    fn start_budget(&self, _unit: &str) -> Option<std::time::Duration> {
        None
    }
    fn restart(&self, unit: &str) -> Result<(), String>;
    /// `systemctl --user start --no-block`: queues the start job and returns without waiting
    /// for the unit to finish.
    fn start_no_block(&self, unit: &str) -> Result<(), String>;
    /// A path whose bytes are the executable the unit's main process runs now
    /// (`/proc/<MainPID>/exe`, readable even when the release it came from was pruned), or
    /// `None` when the unit has no main process or the fake does not model one (sp-m9rruh).
    fn running_exe(&self, _unit: &str) -> Option<std::path::PathBuf> {
        None
    }
    /// Where each process in the unit's cgroup (else its main process) is executing from, as
    /// `/proc/<pid>/exe` resolves: empty when it has none or the fake does not model one.
    fn executables(&self, _unit: &str) -> Vec<std::path::PathBuf> {
        Vec::new()
    }
    /// `systemctl --user kill`: bypasses job control, for a unit that refuses a restart job.
    fn kill(&self, unit: &str) -> Result<(), String>;
    /// Names of the active units matching `glob` (`systemctl --user list-units
    /// --state=active --no-legend <glob>`), excluding a transient one (a `systemd-run`
    /// unit with no file of its own — `install::install`'s restart-all step must never
    /// touch one; DESIGN.md "install-tarball", the same exclusion `spira/activate.sh` made).
    fn list_active(&self, glob: &str) -> Result<Vec<String>, String>;
    /// `systemctl --user cat <unit>`: the merged unit text (base file plus every drop-in),
    /// whatever the instance's own run state — `intake::install`'s verify step reads this to
    /// confirm systemd actually shows the drop-in it just wrote (DESIGN.md "intake").
    fn cat(&self, unit: &str) -> Result<String, String>;
    /// `systemctl --user disable --now <unit>`: stop and disable in one call — sp-xtdqi-2,
    /// `activate::switch` retiring a unit whose template's gate has closed. Idempotent: a
    /// unit that was never enabled, or already stopped, is not an error.
    fn disable_now(&self, unit: &str) -> Result<(), String>;
    /// `systemctl --user is-enabled`: whether the unit is enabled to start on its own.
    fn is_enabled(&self, unit: &str) -> Result<bool, String>;
    /// `systemctl --user enable <unit>`.
    fn enable(&self, unit: &str) -> Result<(), String>;
    /// `systemctl --user enable --now <unit>`.
    fn enable_now(&self, unit: &str) -> Result<(), String>;
    /// Names of the failed units matching `glob`.
    fn list_failed(&self, _glob: &str) -> Result<Vec<String>, String> {
        Ok(Vec::new())
    }
    /// `systemctl --user reset-failed <unit>`: clears a start-limit hit so a restart is not refused.
    fn reset_failed(&self, _unit: &str) -> Result<(), String> {
        Ok(())
    }
}

/// The program file that runs as the main process, from the answer to `show -p MainPID --value`;
/// `None` for no main process. On Linux it is `/proc/<pid>/exe`, which opens a replaced file too.
pub fn main_pid_exe(shown: &str) -> Option<std::path::PathBuf> {
    let pid: u32 = shown.trim().parse().ok()?;
    if cfg!(target_os = "macos") {
        return spira_provider_sdk::process::exe(pid).filter(|_| pid > 0);
    }
    (pid > 0).then(|| std::path::PathBuf::from(format!("{}/{pid}/exe", system_paths::PROC)))
}

pub struct RealSystemctl {
    pub program: String,
    /// The generic per-call deadline, in `timeout` seconds.
    pub call_secs: String,
}

impl RealSystemctl {
    pub fn from_env() -> RealSystemctl {
        RealSystemctl {
            program: std::env::var("SPIRA_SYSTEMCTL")
                .ok()
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "systemctl".into()),
            call_secs: spira_config::bounded::CALL_TIMEOUT_SECS.into(),
        }
    }

    fn run(&self, args: &[&str]) -> Result<String, String> {
        self.run_for(args, &self.call_secs)
    }

    fn run_for(&self, args: &[&str], secs: &str) -> Result<String, String> {
        self.run_classed(args, secs)
            .map_err(|f| f.said().to_string())
    }

    fn run_classed(&self, args: &[&str], secs: &str) -> Result<String, ReloadFailure> {
        let out = spira_config::bounded::bounded_for(&self.program, secs)
            .arg("--user")
            .args(args)
            .output()
            .map_err(|e| ReloadFailure::Failed(format!("cannot run {}: {e}", self.program)))?;
        if !out.status.success() {
            let said = format!(
                "{} --user {} failed ({}): {}",
                self.program,
                args.join(" "),
                out.status,
                String::from_utf8_lossy(&out.stderr).trim()
            );
            return Err(if ended_by_limit(out.status) {
                ReloadFailure::TimedOut(said)
            } else {
                ReloadFailure::Failed(said)
            });
        }
        Ok(String::from_utf8_lossy(&out.stdout).to_string())
    }
}

/// Parse `Key=Value` lines from `systemctl show -p ...`.
/// A systemd timespan as `systemctl show` prints it ("5s", "15min", "1min 30s", "100ms",
/// "infinity"). None for infinity or anything unparseable.
pub fn parse_timespan(v: &str) -> Option<std::time::Duration> {
    let v = v.trim();
    if v.is_empty() || v == "infinity" {
        return None;
    }
    let mut total = std::time::Duration::ZERO;
    for tok in v.split_whitespace() {
        let split = tok.find(|c: char| !c.is_ascii_digit() && c != '.')?;
        let (num, unit) = tok.split_at(split);
        let n: f64 = num.parse().ok()?;
        let secs = match unit {
            "us" | "usec" => n / 1_000_000.0,
            "ms" | "msec" => n / 1000.0,
            "s" | "sec" => n,
            "min" | "m" => n * 60.0,
            "h" | "hr" => n * 3600.0,
            "d" => n * 86400.0,
            _ => return None,
        };
        total += std::time::Duration::from_secs_f64(secs);
    }
    Some(total)
}

/// `RestartUSec` + `TimeoutStartUSec` from `systemctl show` text; None if either is infinite.
pub fn budget_from_show(text: &str) -> Option<std::time::Duration> {
    let (mut restart, mut start) = (None, None);
    for line in text.lines() {
        match line.split_once('=') {
            Some(("RestartUSec", v)) => restart = parse_timespan(v),
            Some(("TimeoutStartUSec", v)) => start = parse_timespan(v),
            _ => {}
        }
    }
    Some(restart? + start?)
}

/// `TimeoutStopUSec` + `TimeoutStartUSec` from `systemctl show` text: what a restart job may
/// take. None if either is infinite.
pub fn restart_budget_from_show(text: &str) -> Option<std::time::Duration> {
    let (mut stop, mut start) = (None, None);
    for line in text.lines() {
        match line.split_once('=') {
            Some(("TimeoutStopUSec", v)) => stop = parse_timespan(v),
            Some(("TimeoutStartUSec", v)) => start = parse_timespan(v),
            _ => {}
        }
    }
    Some(stop? + start?)
}

pub fn parse_show(text: &str) -> UnitState {
    let mut s = UnitState::default();
    for line in text.lines() {
        if let Some((k, v)) = line.split_once('=') {
            match k {
                "ActiveState" => s.active = v.to_string(),
                "Result" => s.result = v.to_string(),
                "Type" => s.kind = v.to_string(),
                _ => {}
            }
        }
    }
    s
}

impl Systemctl for RealSystemctl {
    fn daemon_reload(&self) -> Result<(), String> {
        self.run(&["daemon-reload"]).map(|_| ())
    }
    fn reload(&self) -> Result<(), ReloadFailure> {
        self.run_classed(&["daemon-reload"], &self.call_secs)
            .map(|_| ())
    }
    fn loaded(&self, units: &[String]) -> Loaded {
        let mut args = vec!["show"];
        args.extend(units.iter().map(String::as_str));
        args.extend(["-p", "NeedDaemonReload"]);
        match self.run(&args) {
            Ok(t) => parse_loaded(&t, units.len()),
            Err(e) => Loaded::CannotTell(e),
        }
    }
    fn state(&self, unit: &str) -> Result<UnitState, String> {
        self.run(&[
            "show",
            unit,
            "-p",
            "ActiveState",
            "-p",
            "Result",
            "-p",
            "Type",
        ])
        .map(|t| parse_show(&t))
    }
    fn open_events(&self) -> Result<Box<dyn Events + '_>, String> {
        runtime::units::UnitWatch::open()
            .map(|w| Box::new(w) as Box<dyn Events>)
            .map_err(|e| format!("cannot subscribe to the user manager's events: {e}"))
    }
    fn start_budget(&self, unit: &str) -> Option<std::time::Duration> {
        self.run(&["show", unit, "-p", "RestartUSec", "-p", "TimeoutStartUSec"])
            .ok()
            .and_then(|t| budget_from_show(&t))
    }
    fn running_exe(&self, unit: &str) -> Option<std::path::PathBuf> {
        main_pid_exe(&self.run(&["show", unit, "-p", "MainPID", "--value"]).ok()?)
    }
    fn executables(&self, unit: &str) -> Vec<std::path::PathBuf> {
        let show = |p: &str| {
            self.run(&["show", unit, "-p", p, "--value"])
                .ok()
                .map(|t| t.trim().to_string())
        };
        let mut pids: Vec<u32> = show("ControlGroup")
            .filter(|g| !g.is_empty())
            .and_then(|g| {
                std::fs::read_to_string(format!("{}{g}/cgroup.procs", system_paths::SYS_FS_CGROUP))
                    .ok()
            })
            .map(|t| t.lines().filter_map(|l| l.trim().parse().ok()).collect())
            .unwrap_or_default();
        if pids.is_empty() {
            pids = show("MainPID")
                .and_then(|p| p.parse().ok())
                .into_iter()
                .filter(|p| *p > 0)
                .collect();
        }
        exes_of(&pids)
    }
    fn start_no_block(&self, unit: &str) -> Result<(), String> {
        self.run(&["start", "--no-block", unit]).map(|_| ())
    }
    fn restart(&self, unit: &str) -> Result<(), String> {
        let budget = self
            .run(&[
                "show",
                unit,
                "-p",
                "TimeoutStopUSec",
                "-p",
                "TimeoutStartUSec",
            ])
            .ok()
            .and_then(|t| restart_budget_from_show(&t))
            .map(|b| b.min(MAX_UNIT_WAIT));
        match budget {
            Some(b) if b.as_secs_f64() > self.call_secs.parse::<f64>().unwrap_or(0.0) => self
                .run_for(&["restart", unit], &format!("{:.1}", b.as_secs_f64()))
                .map(|_| ()),
            _ => self.run(&["restart", unit]).map(|_| ()),
        }
    }
    fn kill(&self, unit: &str) -> Result<(), String> {
        self.run(&["kill", unit]).map(|_| ())
    }
    fn cat(&self, unit: &str) -> Result<String, String> {
        self.run(&["cat", unit])
    }
    fn disable_now(&self, unit: &str) -> Result<(), String> {
        self.run(&["disable", "--now", unit]).map(|_| ())
    }
    fn is_enabled(&self, unit: &str) -> Result<bool, String> {
        let out = spira_config::bounded::bounded_for(&self.program, &self.call_secs)
            .args(["--user", "is-enabled", unit])
            .output()
            .map_err(|e| format!("cannot run {}: {e}", self.program))?;
        let said = String::from_utf8_lossy(&out.stdout).trim().to_string();
        match said.as_str() {
            "enabled" | "enabled-runtime" | "static" | "alias" | "linked" | "generated" => Ok(true),
            "disabled" | "masked" | "not-found" | "indirect" | "" => Ok(false),
            other => Err(format!("{unit}: is-enabled said {other:?}")),
        }
    }
    fn enable(&self, unit: &str) -> Result<(), String> {
        self.run(&["enable", unit]).map(|_| ())
    }
    fn enable_now(&self, unit: &str) -> Result<(), String> {
        self.run(&["enable", "--now", unit]).map(|_| ())
    }
    fn reset_failed(&self, unit: &str) -> Result<(), String> {
        self.run(&["reset-failed", unit]).map(|_| ())
    }
    fn list_failed(&self, glob: &str) -> Result<Vec<String>, String> {
        let out = self.run(&[
            "list-units",
            "--state=failed",
            "--no-legend",
            "--plain",
            glob,
        ])?;
        Ok(out
            .lines()
            .filter_map(|l| l.split_whitespace().next())
            .map(String::from)
            .collect())
    }
    fn list_active(&self, glob: &str) -> Result<Vec<String>, String> {
        let out = self.run(&["list-units", "--state=active", "--no-legend", glob])?;
        let mut names = Vec::new();
        for line in out.lines() {
            let Some(unit) = line.split_whitespace().next() else {
                continue;
            };
            // A transient unit (systemd-run, e.g. spira-landing or spira-dwarf-*) has no unit
            // file of its own — restarting it re-execs whatever command line it was launched
            // with, which named files in the release being replaced (sp-hvtdj).
            let ufs = self
                .run(&["show", unit, "-p", "UnitFileState", "--value"])
                .unwrap_or_default();
            if ufs.trim() != "transient" {
                names.push(unit.to_string());
            }
        }
        Ok(names)
    }
}

#[cfg(test)]
mod main_pid_tests {
    use super::*;

    #[test_id(tlkj48g)]
    #[test]
    fn only_a_unit_with_a_main_process_has_a_running_executable() {
        let own = main_pid_exe(&format!("{}\n", std::process::id())).expect("this process runs");
        assert_eq!(
            own.canonicalize().unwrap(),
            std::env::current_exe().unwrap().canonicalize().unwrap()
        );
        for none in ["0\n", "", "not-a-pid"] {
            assert_eq!(main_pid_exe(none), None, "{none:?}");
        }
    }
}
