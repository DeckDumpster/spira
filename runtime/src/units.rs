//! The `Units` port (S6): start, stop, restart and read a unit, and learn when one ends.
//!
//! Four backends keep one contract: [`SystemdUnits`] over the user manager's D-Bus (Linux only),
//! `LaunchdUnits` over launchd (macOS only),
//! [`ProcessUnits`] over a plain child process (every platform), and [`ScriptedUnits`] on the
//! virtual clock for the simulator. Nothing here needs systemd to compile or to run.
//!
//! Every unit a task starts is named by [`unit_name`], so the task that started it recognises its
//! own `unit.ran` by parsing the name back with [`parse_unit_name`].
//!
//! Past the four verbs the port reads a unit's [`UnitDetail`] (load, unit-file, active and sub
//! state, result, main pid, restarts, invocation id, start time), lists units and timers by glob,
//! starts, enables, disables and resets installed units, and runs a [`ScopeSpec`] under CPU and
//! memory limits whose output tails come back on its `unit.ran` ([`RanOutput`]). Every one of
//! them is a D-Bus method or property, never a child of the manager's command-line clients.
//! [`from_env`] picks the backend by [`UNITS_KEY`], so another crate's tests run on the
//! scripted one.

use spira_config::bounded::Counted as _;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};
use tokio::sync::watch;

use crate::ports::{AlarmClock, Clock, Reached};
use crate::{Result, RuntimeError};
pub use unit_model::{
    digest, escape, parse_unit_name, repo_stem_prefix, round_stem, tail, unescape, unit_name, Exit,
    NameRefused, RanOutput, UnitDetail, UnitFacts, UnitHandle, UnitRan, UnitState, NAME_MAX,
    PREFIX, SUFFIX, TAIL_MAX, UNIT_FACTS, UNIT_LIVE_DWARVES, UNIT_LIVE_ROUNDS, UNIT_RAN, UNIT_STOP,
};
pub use unit_model::{LiveDwarves, RoundAsk, RoundLive, RoundsAsk, RoundsLive};

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnitSpec {
    pub task: String,
    /// The idempotency key: the same (task, key) names the same unit.
    pub key: String,
    pub argv: Vec<String>,
    pub env: Vec<(String, String)>,
    pub cwd: Option<PathBuf>,
}

/// The properties a unit starts under besides its command: what `systemd-run --property=` gave
/// a dwarf call and the landing leg. A struct beside [`UnitSpec`] rather than new fields on it,
/// so every crate that builds a `UnitSpec` literal keeps compiling; [`StartSpec`] carries both as
/// the `unit.start` input, and an input with no `props` is a plain `UnitSpec`.
///
/// [`SystemdUnits`] sets each as a transient-unit property; [`ProcessUnits`] applies what a plain
/// child can honour (the two timeouts, `ExecStopPost`, the output file) and refuses the rest;
/// [`ScriptedUnits`] records them ([`ScriptedUnits::props`]).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct UnitProps {
    /// `TimeoutStartSec=`: how long the start may take.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub start_timeout_ms: Option<u64>,
    /// `RuntimeMaxSec=`: the run is stopped once it has run this long.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub runtime_max_ms: Option<u64>,
    /// `IOSchedulingClass=`: `realtime`, `best-effort` or `idle`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub io_class: Option<String>,
    /// `IOWeight=`, 1 to 10000.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub io_weight: Option<u64>,
    /// `Nice=`, -20 to 19.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub nice: Option<i32>,
    /// `CPUQuota=` as a percentage of one CPU: 200 is two CPUs.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cpu_quota_pct: Option<u32>,
    /// `CPUWeight=`, 1 to 10000: the share against siblings (systemd's default is 100).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cpu_weight: Option<u64>,
    /// `MemoryMax=` in bytes.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub memory_max_bytes: Option<u64>,
    /// `ExecStopPost=`: each argv runs once the main process has ended, however it ended.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub exec_stop_post: Vec<Vec<String>>,
    /// `StandardOutput=append:` and `StandardError=append:` this file.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output_append: Option<PathBuf>,
}

/// IOSchedulingClass's words and the numbers the property carries.
pub const IO_CLASSES: [(&str, i32); 3] = [("realtime", 1), ("best-effort", 2), ("idle", 3)];

impl UnitProps {
    pub fn is_empty(&self) -> bool {
        *self == UnitProps::default()
    }

    /// The properties set, by their systemd names.
    pub fn names(&self) -> Vec<&'static str> {
        [
            (self.start_timeout_ms.is_some(), "TimeoutStartSec"),
            (self.runtime_max_ms.is_some(), "RuntimeMaxSec"),
            (self.io_class.is_some(), "IOSchedulingClass"),
            (self.io_weight.is_some(), "IOWeight"),
            (self.nice.is_some(), "Nice"),
            (self.cpu_quota_pct.is_some(), "CPUQuota"),
            (self.cpu_weight.is_some(), "CPUWeight"),
            (self.memory_max_bytes.is_some(), "MemoryMax"),
            (!self.exec_stop_post.is_empty(), "ExecStopPost"),
            (self.output_append.is_some(), "StandardOutput"),
        ]
        .into_iter()
        .filter(|(on, _)| *on)
        .map(|(_, n)| n)
        .collect()
    }

    /// Each set field as a `systemd-run --property=<Name>=<value>` flag, in [`UnitProps::names`]'
    /// order; `output_append` sets `StandardOutput` and `StandardError` both.
    pub fn run_flags(&self) -> Result<Vec<String>> {
        let mut flags = Vec::new();
        let mut set = |name: &str, value: String| flags.push(format!("--property={name}={value}"));
        let secs = |ms: u64| {
            if ms.is_multiple_of(1000) {
                (ms / 1000).to_string()
            } else {
                format!("{ms}ms")
            }
        };
        if let Some(ms) = self.start_timeout_ms {
            set("TimeoutStartSec", secs(ms));
        }
        if let Some(ms) = self.runtime_max_ms {
            set("RuntimeMaxSec", secs(ms));
        }
        if let Some(class) = &self.io_class {
            self.io_class_number()?;
            set("IOSchedulingClass", class.clone());
        }
        if let Some(w) = self.io_weight {
            set("IOWeight", w.to_string());
        }
        if let Some(n) = self.nice {
            set("Nice", n.to_string());
        }
        if let Some(q) = self.cpu_quota_pct {
            set("CPUQuota", format!("{q}%"));
        }
        if let Some(w) = self.cpu_weight {
            set("CPUWeight", w.to_string());
        }
        if let Some(b) = self.memory_max_bytes {
            set("MemoryMax", b.to_string());
        }
        for argv in &self.exec_stop_post {
            if argv.iter().any(|a| {
                a.is_empty()
                    || a.contains(|c: char| c.is_whitespace() || c == '"' || c == '\'' || c == '\\')
            }) {
                return Err(RuntimeError::refused(format!("ExecStopPost {argv:?}: an argument with whitespace or a quote cannot be carried as one flag")));
            }
            set("ExecStopPost", argv.join(" "));
        }
        if let Some(path) = &self.output_append {
            set("StandardOutput", format!("append:{}", path.display()));
            set("StandardError", format!("append:{}", path.display()));
        }
        Ok(flags)
    }

    /// The `IOSchedulingClass` number, or a refusal naming a word systemd does not know.
    pub fn io_class_number(&self) -> Result<Option<i32>> {
        self.io_class
            .as_deref()
            .map(|c| {
                IO_CLASSES
                    .iter()
                    .find(|(w, _)| *w == c)
                    .map(|(_, n)| *n)
                    .ok_or_else(|| {
                        RuntimeError::refused(format!(
                            "IOSchedulingClass {c:?} is not one of realtime, best-effort, idle"
                        ))
                    })
            })
            .transpose()
    }
}

/// The properties every dwarf call starts under: no time bound (the session's cap is the
/// dwarf's own clock, which stands still while a compile runs; a unit's would not, so
/// `RUNE_TIMEOUT_SECONDS` is only refused here when it is not seconds), `cpu_weight` (`SPIRA_BUILD_CPU_WEIGHT`) as `CPUWeight`, no IO class or weight
/// (a builder competes for the disk as its gate does), no `ExecStopPost`.
pub fn dwarf_props(timeout_secs: &str, cpu_weight: u64) -> std::result::Result<UnitProps, String> {
    timeout_secs
        .trim()
        .parse::<u64>()
        .map_err(|_| format!("RUNE_TIMEOUT_SECONDS must be whole seconds, got {timeout_secs:?}"))?;
    Ok(UnitProps {
        cpu_weight: Some(cpu_weight),
        ..UnitProps::default()
    })
}

/// The `unit.start` input: the unit and the properties it starts under.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StartSpec {
    #[serde(flatten)]
    pub unit: UnitSpec,
    #[serde(default, skip_serializing_if = "UnitProps::is_empty")]
    pub props: UnitProps,
}

/// One loaded timer and when it next fires.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TimerFacts {
    pub name: String,
    /// The unit it activates.
    pub unit: Option<String>,
    pub active_state: Option<String>,
    /// `NextElapseUSecRealtime`, wall-clock milliseconds; `None` when no calendar elapse is due.
    pub next_elapse_ms: Option<u64>,
    /// `NextElapseUSecMonotonic`, milliseconds since boot, for `OnBootSec=`-style timers.
    pub next_elapse_monotonic_ms: Option<u64>,
    /// `LastTriggerUSec`, wall-clock milliseconds.
    pub last_trigger_ms: Option<u64>,
}

/// A unit run whose stdout and stderr come back to the caller when it ends (`--wait --pipe`),
/// under resource limits.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScopeSpec {
    pub unit: UnitSpec,
    /// `CPUQuota=` as a percentage of one CPU: 200 is two CPUs.
    #[serde(default)]
    pub cpu_quota_pct: Option<u32>,
    /// `CPUWeight=`, 1 to 10000.
    #[serde(default)]
    pub cpu_weight: Option<u64>,
    /// `MemoryMax=` in bytes.
    #[serde(default)]
    pub memory_max_bytes: Option<u64>,
}

impl ScopeSpec {
    pub fn new(unit: UnitSpec) -> Self {
        ScopeSpec {
            unit,
            cpu_quota_pct: None,
            cpu_weight: None,
            memory_max_bytes: None,
        }
    }

    /// The limits this spec sets, by their systemd names.
    pub fn limits(&self) -> Vec<&'static str> {
        [
            (self.cpu_quota_pct.is_some(), "CPUQuota"),
            (self.cpu_weight.is_some(), "CPUWeight"),
            (self.memory_max_bytes.is_some(), "MemoryMax"),
        ]
        .into_iter()
        .filter(|(on, _)| *on)
        .map(|(_, n)| n)
        .collect()
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScopeHandle {
    pub unit: UnitHandle,
}

fn unsupported(backend: &str, what: &str) -> RuntimeError {
    RuntimeError::refused(format!("{backend} cannot {what}"))
}

/// The unit manager port. The methods past `facts` have refusing defaults so a backend written
/// before them still compiles; each backend here answers what it honestly can.
pub trait Units: Send + Sync {
    fn start(&self, spec: &UnitSpec) -> Result<UnitHandle>;

    /// `start` under `props`. A backend that cannot honour a property refuses the start naming
    /// it, never starts the unit without it; with no properties this is `start`.
    fn start_with(&self, spec: &UnitSpec, props: &UnitProps) -> Result<UnitHandle> {
        if props.is_empty() {
            return self.start(spec);
        }
        Err(unsupported(
            "this backend",
            &format!(
                "start task {} under {}",
                spec.task,
                props.names().join(", ")
            ),
        ))
    }
    fn stop(&self, h: &UnitHandle) -> Result<()>;
    fn restart(&self, h: &UnitHandle) -> Result<()>;
    fn facts(&self, h: &UnitHandle) -> Result<UnitFacts>;

    /// `facts` with the manager's own states and counters.
    fn detail(&self, h: &UnitHandle) -> Result<UnitDetail> {
        Ok(UnitDetail::from_facts(&h.name, &self.facts(h)?))
    }

    /// Every unit, loaded or only installed, whose name matches the fnmatch `glob`, by name.
    fn list(&self, glob: &str) -> Result<Vec<UnitDetail>> {
        Err(unsupported(
            "this backend",
            &format!("list units matching {glob}"),
        ))
    }

    /// The names and states of the units matching `glob`, by name, for a caller that reads
    /// nothing else. A backend may leave out units that are installed but not loaded.
    fn live_states(&self, glob: &str) -> Result<Vec<(String, UnitState)>> {
        Ok(self
            .list(glob)?
            .into_iter()
            .map(|d| (d.name, d.state))
            .collect())
    }

    /// Every loaded timer matching `glob`, by name, with its next elapse.
    fn timers(&self, glob: &str) -> Result<Vec<TimerFacts>> {
        Err(unsupported(
            "this backend",
            &format!("list timers matching {glob}"),
        ))
    }

    /// Start an installed unit by its own name (`StartUnit`).
    fn start_installed(&self, h: &UnitHandle) -> Result<()> {
        Err(unsupported(
            "this backend",
            &format!("start installed unit {}", h.name),
        ))
    }

    /// Enable an installed unit's file, then reload the manager.
    fn enable(&self, h: &UnitHandle) -> Result<()> {
        Err(unsupported("this backend", &format!("enable {}", h.name)))
    }

    /// Disable an installed unit's file, then reload the manager.
    fn disable(&self, h: &UnitHandle) -> Result<()> {
        Err(unsupported("this backend", &format!("disable {}", h.name)))
    }

    /// Forget a unit's failed state (`ResetFailedUnit`); a unit that is not failed is left as is.
    fn reset_failed(&self, h: &UnitHandle) -> Result<()> {
        Err(unsupported("this backend", &format!("reset {}", h.name)))
    }

    /// Start a unit under `spec`'s limits whose stdout and stderr come back on its `unit.ran`
    /// ([`UnitCompletions::ended`]), bounded to [`TAIL_MAX`] each.
    fn run_scope(&self, spec: &ScopeSpec) -> Result<ScopeHandle> {
        Err(unsupported(
            "this backend",
            &format!("run a scope for task {}", spec.unit.task),
        ))
    }

    /// The processes now in the unit's cgroup.
    fn processes(&self, h: &UnitHandle) -> Result<Vec<UnitProcess>> {
        Err(unsupported(
            "this backend",
            &format!("list the processes of {}", h.name),
        ))
    }
}

/// One process in a unit's cgroup: its pid and `comm`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnitProcess {
    pub pid: u32,
    pub comm: String,
}

/// How a reader waits for a backend's next end.
pub enum Wake {
    Bus(BusWake),
    /// A backend with no descriptor.
    Owed(NextEnd),
}

/// Each call is ready once the backend owes its reader an end, at once while it still does.
pub type NextEnd = Box<dyn Fn() -> Reached + Send + Sync>;

/// A bus connection's descriptor, readable when the bus has bytes the backend has not read, and
/// `pending`, notified when a call already pulled a signal the backend has not handed out. The
/// descriptor is a duplicate, to wait on and never to read.
pub struct BusWake {
    pub fd: std::os::fd::OwnedFd,
    pub pending: Arc<tokio::sync::Notify>,
}

/// A drain that failed part way. `ends` were already taken, so no later drain reports them.
#[derive(Debug)]
pub struct DrainFailed {
    pub ends: Vec<(UnitRan, RanOutput)>,
    pub error: RuntimeError,
}

impl std::fmt::Display for DrainFailed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.error.fmt(f)
    }
}

impl From<RuntimeError> for DrainFailed {
    fn from(error: RuntimeError) -> Self {
        DrainFailed {
            ends: Vec::new(),
            error,
        }
    }
}

impl From<DrainFailed> for RuntimeError {
    fn from(failed: DrainFailed) -> Self {
        failed.error
    }
}

pub type Drained = std::result::Result<Vec<(UnitRan, RanOutput)>, DrainFailed>;

/// The completion source: every run that ended since the last call, once each.
pub trait UnitCompletions: Send + Sync {
    /// The backend's name in [`UNITS_KEY`].
    fn kind(&self) -> &'static str;

    /// How to wait for the next end; `None` for a backend with nothing to wait on.
    fn wake(&self) -> Result<Option<Wake>> {
        Ok(None)
    }

    fn ran(&self) -> Result<Vec<UnitRan>>;

    /// Takes up the runs a previous reader was following, so each one's end is reported once,
    /// by this reader. A backend that outlives its reader, or has no runs of its own, has none to take.
    fn follow(&self, _names: &[String]) -> Result<()> {
        Ok(())
    }

    /// The runs this reader is waiting on.
    fn following(&self) -> Result<Vec<String>> {
        Ok(Vec::new())
    }

    /// Takes in, without blocking, what the wake announced that ends no run and needs no call:
    /// true when that leaves [`ended`](Self::ended) nothing to do. The source asks it on the loop.
    fn settled(&self) -> bool {
        false
    }

    /// `ran` with each run's captured output; a backend that captures nothing reports none.
    fn ended(&self) -> Drained {
        Ok(self
            .ran()?
            .into_iter()
            .map(|r| (r, RanOutput::default()))
            .collect())
    }

    /// The last drain of a backend whose [`ended`](Self::ended) failed: what it still holds,
    /// asking nothing more of its manager than reading those ends.
    fn held(&self) -> Drained {
        self.ended()
    }
}

/// Whether the manager has said that a unit changed. Draining consumes the connection's signals,
/// so a backend drained through this face has no ends left for [`UnitCompletions`].
pub trait UnitChanges: Send + Sync {
    /// Also subscribes to unit-file changes and manager reloads; how to wait for the next signal.
    fn follow_changes(&self) -> Result<BusWake>;

    /// Drains the signals held now, reading no unit: true when one reports a change. A service or
    /// timer saying what it last said is none: loading any unit makes the manager say it again.
    fn drain_changes(&self) -> Result<bool>;

    /// [`drain_changes`](Self::drain_changes), counting a unit's own signals only when `wanted`
    /// takes its name. A backend whose signals name no unit counts every one.
    fn drain_matching(&self, _wanted: &dyn Fn(&str) -> bool) -> Result<bool> {
        self.drain_changes()
    }
}

/// The `topic.changed` a unit's end arrives as, for a test or the simulator.
pub fn scripted_end(unit: &str, result: &str) -> crate::EventKind {
    let ran = spira_pub::units::Ran {
        unit: unit.into(),
        result: result.into(),
        exit_code: None,
        exit_status: None,
        ended_at: String::new(),
        invocation_id: String::new(),
    };
    crate::TopicChanged {
        topic: spira_pub::units::topic(unit),
        payload: serde_json::to_string(&ran).unwrap_or_default(),
    }
    .kind()
}

pub use spira_config::reach::glob_match;

/// The longest one unit is waited on, and so the longest a caller that must have systemd's answer
/// waits for it.
pub const MAX_UNIT_WAIT: std::time::Duration = std::time::Duration::from_secs(900);

/// Whether a call failed for want of a reply, which says nothing of the unit.
pub fn unanswered(e: &str) -> bool {
    e.contains("no reply within")
}

/// How often [`asked_again`] asks before the silence is returned.
pub const ASKS: u32 = 24;

/// `ask`, asked again while it gets no reply. For a question, never for a command.
pub fn asked_again<T>(
    mut ask: impl FnMut() -> std::result::Result<T, String>,
) -> std::result::Result<T, String> {
    for _ in 1..ASKS {
        match ask() {
            Err(e) if unanswered(&e) => eprintln!("{e}; asking again"),
            got => return got,
        }
    }
    ask()
}

pub const UNIT_START: &str = "unit.start";
pub const UNIT_RESTART: &str = "unit.restart";
pub const UNIT_DETAIL: &str = "unit.detail";
pub const UNIT_LIST: &str = "unit.list";
pub const UNIT_TIMERS: &str = "unit.timers";
pub const UNIT_START_INSTALLED: &str = "unit.start_installed";
pub const UNIT_ENABLE: &str = "unit.enable";
pub const UNIT_DISABLE: &str = "unit.disable";
pub const UNIT_RESET_FAILED: &str = "unit.reset_failed";
pub const UNIT_RUN_SCOPE: &str = "unit.run_scope";
/// The effect names a `Units` backend answers, each through [`effect`], that the simulator's
/// shared doubles register.
pub const EFFECTS: [&str; 5] = [
    UNIT_START,
    UNIT_STOP,
    UNIT_RESTART,
    UNIT_FACTS,
    UNIT_START_INSTALLED,
];
/// The rest [`effect`] answers. Not in [`EFFECTS`] until a task needs one: the simulator's
/// registry names a double for every effect it lists.
pub const EXTENDED_EFFECTS: [&str; 9] = [
    UNIT_LIVE_DWARVES,
    UNIT_LIVE_ROUNDS,
    UNIT_DETAIL,
    UNIT_LIST,
    UNIT_TIMERS,
    UNIT_ENABLE,
    UNIT_DISABLE,
    UNIT_RESET_FAILED,
    UNIT_RUN_SCOPE,
];

/// One unit effect on `units`: `unit.start` takes a [`UnitSpec`] and answers its [`UnitHandle`];
/// `unit.stop` and `unit.restart` take a handle and answer nothing; `unit.facts` takes a handle
/// and answers its [`UnitFacts`]. All as JSON, so a host runner and a simulator double share it.
/// Of the extended set, `unit.list` and `unit.timers` take the glob as a JSON string,
/// `unit.run_scope` a [`ScopeSpec`], and the rest a handle.
pub fn effect(units: &dyn Units, name: &str, input: &str) -> std::result::Result<String, String> {
    fn arg<T: serde::de::DeserializeOwned>(
        name: &str,
        input: &str,
    ) -> std::result::Result<T, String> {
        serde_json::from_str(input).map_err(|e| format!("{name}: bad input: {e}"))
    }
    fn out<T: Serialize>(v: &T) -> std::result::Result<String, String> {
        serde_json::to_string(v).map_err(|e| e.to_string())
    }
    match name {
        UNIT_START => {
            let mut s = arg::<StartSpec>(name, input)?;
            handed(&mut s.unit.env);
            out(&units.start_with(&s.unit, &s.props).map_err(|e| e.0)?)
        }
        UNIT_STOP => units
            .stop(&arg(name, input)?)
            .map(|_| String::new())
            .map_err(|e| e.0),
        UNIT_RESTART => units
            .restart(&arg(name, input)?)
            .map(|_| String::new())
            .map_err(|e| e.0),
        UNIT_FACTS => out(&units.facts(&arg(name, input)?).map_err(|e| e.0)?),
        UNIT_DETAIL => out(&units.detail(&arg(name, input)?).map_err(|e| e.0)?),
        UNIT_LIST => out(&units.list(&arg::<String>(name, input)?).map_err(|e| e.0)?),
        UNIT_TIMERS => out(&units
            .timers(&arg::<String>(name, input)?)
            .map_err(|e| e.0)?),
        UNIT_START_INSTALLED => units
            .start_installed(&arg(name, input)?)
            .map(|_| String::new())
            .map_err(|e| e.0),
        UNIT_ENABLE => units
            .enable(&arg(name, input)?)
            .map(|_| String::new())
            .map_err(|e| e.0),
        UNIT_DISABLE => units
            .disable(&arg(name, input)?)
            .map(|_| String::new())
            .map_err(|e| e.0),
        UNIT_RESET_FAILED => units
            .reset_failed(&arg(name, input)?)
            .map(|_| String::new())
            .map_err(|e| e.0),
        UNIT_RUN_SCOPE => {
            let mut s = arg::<ScopeSpec>(name, input)?;
            handed(&mut s.unit.env);
            out(&units.run_scope(&s).map_err(|e| e.0)?)
        }
        UNIT_LIVE_DWARVES => out(&LiveDwarves {
            live: live_dwarf_count(units)?,
        }),
        UNIT_LIVE_ROUNDS => out(&live_rounds(units, &arg::<RoundsAsk>(name, input)?)),
        _ => Err(format!("{name} is not a unit effect")),
    }
}

/// Names to a program what asked for it to be started, unless the caller already did. Nothing
/// decides by it, and a unit starts the same without it.
fn handed(env: &mut Vec<(String, String)>) {
    let Some(ask) = ports::asker::current().filter(|_| spira_config::process::starts_named())
    else {
        return;
    };
    if !env.iter().any(|(k, _)| k == ports::asker::STARTED_BY) {
        env.push((ports::asker::STARTED_BY.into(), ask.because().into()));
    }
}

/// Every unit `task` starts under the naming rule, as a [`Units::list`] glob, the task escaped
/// as [`unit_name`] escapes it: `sentinel-call` lists as `spira-run-sentinel_2dcall-*`.
pub fn task_glob(task: &str) -> String {
    format!("{PREFIX}{}-*", escape(task))
}

/// Every unit started under the naming rule for the legs of `round` in `repo`, as a [`Units::list`] glob.
pub fn round_leg_glob(repo: &str, round: &str) -> String {
    format!("{PREFIX}*-{}.*{SUFFIX}", escape(&round_stem(repo, round)))
}

const ROUND_SCOPE_PREFIX: &str = "spira-round-";

/// The transient scope a round's `round-vm run` is fenced in (`systemd-run --scope --unit=`), without
/// the `.scope` suffix; `tag` tells the round's successive runs apart.
pub fn round_scope_unit(repo: &str, round: &str, tag: &str) -> String {
    format!(
        "{ROUND_SCOPE_PREFIX}{}-{tag}",
        escape(&round_stem(repo, round))
    )
}

const GATE_QUOTA_SCOPE_PREFIX: &str = "spira-gate-quota-";

/// The scope a gate under `SPIRA_GATE_CPU_QUOTA` re-execs into, without the `.scope` suffix.
pub fn gate_quota_scope_unit(pid: u32) -> String {
    format!("{GATE_QUOTA_SCOPE_PREFIX}{pid}")
}

const TESTENV_RUN_SCOPE_PREFIX: &str = "spira-testenv-";

/// The scope a `testenv` run re-execs into, without the `.scope` suffix.
pub fn testenv_run_scope_unit(pid: u32) -> String {
    format!("{TESTENV_RUN_SCOPE_PREFIX}{pid}")
}

/// Whether `name` is a scope [`round_scope_unit`] or [`gate_quota_scope_unit`] named.
pub fn is_round_or_gate_scope(name: &str) -> bool {
    name.ends_with(".scope")
        && [ROUND_SCOPE_PREFIX, GATE_QUOTA_SCOPE_PREFIX]
            .iter()
            .any(|p| name.starts_with(p))
}

/// Every scope [`round_scope_unit`] names for `round` in `repo`, as a [`Units::list`] glob.
pub fn round_scope_glob(repo: &str, round: &str) -> String {
    format!(
        "{ROUND_SCOPE_PREFIX}{}-*.scope",
        escape(&round_stem(repo, round))
    )
}

/// The commands a pass runs as: `round-vm run` under its `timeout`. A pass has ended when
/// neither is left in its scope, whatever else still is.
const PASS_MAIN_COMMS: [&str; 2] = ["timeout", "round-vm"];

/// What a pass scope holds.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PassScope {
    /// The pass's main process is still running.
    Running(String),
    /// The pass's main process has exited and the scope is still held open by `left`.
    Ended {
        unit: String,
        left: Vec<UnitProcess>,
    },
}

/// The live pass scopes of `round` in `repo`, each as running or as ended with what was left in it.
pub fn round_pass_scopes(
    units: &dyn Units,
    repo: &str,
    round: &str,
) -> std::result::Result<Vec<PassScope>, String> {
    let mut out = vec![];
    for unit in live_pass_scopes(units, repo, round)? {
        let procs = units
            .processes(&UnitHandle::named(&unit))
            .map_err(|e| format!("cannot list the processes of {unit}: {}", e.0))?;
        out.push(
            if procs
                .iter()
                .any(|p| PASS_MAIN_COMMS.contains(&p.comm.as_str()))
            {
                PassScope::Running(unit)
            } else {
                PassScope::Ended { unit, left: procs }
            },
        );
    }
    Ok(out)
}

/// Whether a pass of `round` in `repo` is running: a scope alive whose main process has not exited.
pub fn round_scope_live(
    units: &dyn Units,
    repo: &str,
    round: &str,
) -> std::result::Result<bool, String> {
    Ok(round_pass_scopes(units, repo, round)?
        .iter()
        .any(|s| matches!(s, PassScope::Running(_))))
}

/// Stops each scope of `round`'s ended passes and waits for it; one line per scope naming what was left in it.
pub fn stop_ended_pass_scopes(
    units: &dyn Units,
    repo: &str,
    round: &str,
) -> std::result::Result<Vec<String>, String> {
    let mut lines = vec![];
    for scope in round_pass_scopes(units, repo, round)? {
        if let PassScope::Ended { unit, left } = scope {
            let names: Vec<String> = left
                .iter()
                .map(|p| format!("{}[{}]", p.comm, p.pid))
                .collect();
            stop_and_wait(units, vec![unit.clone()])?;
            lines.push(format!(
                "stopped {unit}: its pass had exited; left in it: {}",
                if names.is_empty() {
                    "nothing".into()
                } else {
                    names.join(" ")
                }
            ));
        }
    }
    Ok(lines)
}

const STOP_POLL_MS: u64 = 100;
const STOP_POLLS: u32 = 300;

pub fn is_live(state: UnitState) -> bool {
    matches!(
        state,
        UnitState::Active | UnitState::Activating | UnitState::Deactivating
    )
}

fn live_matching(
    units: &dyn Units,
    globs: &[String],
    spare: &dyn Fn(&str) -> bool,
) -> std::result::Result<Vec<String>, String> {
    let mut live: Vec<String> = vec![];
    for glob in globs {
        let listed = units
            .list(glob)
            .map_err(|e| format!("cannot list {glob}: {}", e.0))?;
        live.extend(
            listed
                .into_iter()
                .filter(|d| is_live(d.state) && !spare(&d.name))
                .map(|d| d.name),
        );
    }
    Ok(live)
}

fn stop_and_wait(units: &dyn Units, live: Vec<String>) -> std::result::Result<Vec<String>, String> {
    for name in &live {
        units
            .stop(&UnitHandle::named(name))
            .map_err(|e| format!("cannot stop {name}: {}", e.0))?;
    }
    let mut left = live.clone();
    for _ in 0..STOP_POLLS {
        left.retain(|n| {
            units
                .facts(&UnitHandle::named(n))
                .map_or(true, |f| is_live(f.state))
        });
        if left.is_empty() {
            return Ok(live);
        }
        std::thread::sleep(std::time::Duration::from_millis(STOP_POLL_MS));
    }
    Err(format!(
        "{} still running after its stop: {}",
        left.len(),
        left.join(" ")
    ))
}

/// The live units and scopes of `round`'s legs in `repo`, less those `spare` accepts.
pub fn live_round_units(
    units: &dyn Units,
    repo: &str,
    round: &str,
    spare: &dyn Fn(&str) -> bool,
) -> std::result::Result<Vec<String>, String> {
    live_matching(
        units,
        &[round_leg_glob(repo, round), round_scope_glob(repo, round)],
        spare,
    )
}

/// The live legs and pass scopes of any round of `repo`.
pub fn live_repo_round_units(
    units: &dyn Units,
    repo: &str,
) -> std::result::Result<Vec<String>, String> {
    let stem = escape(&repo_stem_prefix(repo));
    live_matching(
        units,
        &[
            format!("{PREFIX}*-{stem}*{SUFFIX}"),
            format!("{ROUND_SCOPE_PREFIX}{stem}*.scope"),
        ],
        &|_| false,
    )
}

/// How many dwarf units are live, by the one rule [`is_live_dwarf`] states.
pub fn live_dwarf_count(units: &dyn Units) -> std::result::Result<usize, String> {
    let mut live = BTreeSet::new();
    for glob in dwarf_globs() {
        let listed = units
            .list(&glob)
            .map_err(|e| format!("cannot list {glob}: {}", e.0))?;
        live.extend(
            listed
                .into_iter()
                .filter(|d| is_live_dwarf(&d.name, d.state))
                .map(|d| d.name),
        );
    }
    Ok(live.len())
}

/// Whether each round asked about has a live leg or pass scope. A round whose units cannot be
/// listed is answered live, with the reason: a round that may be running is never called idle.
pub fn live_rounds(units: &dyn Units, ask: &RoundsAsk) -> RoundsLive {
    RoundsLive {
        rounds: ask
            .rounds
            .iter()
            .map(
                |r| match live_round_units(units, &r.repo, &r.batch, &|_| false) {
                    Ok(live) => RoundLive {
                        batch: r.batch.clone(),
                        live: !live.is_empty(),
                        unread: None,
                    },
                    Err(why) => RoundLive {
                        batch: r.batch.clone(),
                        live: true,
                        unread: Some(why),
                    },
                },
            )
            .collect(),
    }
}

/// The live scopes `round`'s passes run `round-vm` in: a pass, apart from the legs that drive it.
pub fn live_pass_scopes(
    units: &dyn Units,
    repo: &str,
    round: &str,
) -> std::result::Result<Vec<String>, String> {
    live_matching(units, &[round_scope_glob(repo, round)], &|_| false)
}

/// Stops the live pass scopes of `round` and waits until each has exited; the names it stopped.
/// The legs that drive the round are left running.
pub fn stop_pass_scopes(
    units: &dyn Units,
    repo: &str,
    round: &str,
) -> std::result::Result<Vec<String>, String> {
    stop_and_wait(units, live_pass_scopes(units, repo, round)?)
}

/// Stops every live unit and scope of `round`'s legs in `repo` and waits until each has exited;
/// returns the names it stopped. `Err` names the units that outlived the wait, or the
/// listing or stop that failed: an abandon must not go on to free a tree a leg still writes. A unit whose name
/// `spare` accepts (the caller's own) is left running.
pub fn stop_round_legs(
    units: &dyn Units,
    repo: &str,
    round: &str,
    spare: &dyn Fn(&str) -> bool,
) -> std::result::Result<Vec<String>, String> {
    stop_and_wait(units, live_round_units(units, repo, round, spare)?)
}

/// The task whose units under the naming rule are dwarves: spira-runtime's `sentinel-call`.
pub const DWARF_TASK: &str = "sentinel-call";
/// The prefix of a dwarf unit started by its own name, outside the naming rule
/// (`systemd-run --unit=spira-dwarf-<rune>-…`, `dwarf --escape`).
pub const DWARF_PREFIX: &str = "spira-dwarf-";

/// Joins a directed dwarf's rune name to its start epoch in its unit name.
pub const DIRECTED_MARK: &str = "-directed-";

/// The unit stem a directed dwarf of `rune_name` starts under (`systemd-run --unit=…`).
pub fn directed_unit_stem(rune_name: &str, epoch: i64) -> String {
    format!("{DWARF_PREFIX}{rune_name}{DIRECTED_MARK}{epoch}")
}

/// Whether `name` is a dwarf directed onto a named bead (`dwarf direct`): a dwarf unit that
/// counts in every cap while live, though starting it checks none.
pub fn is_directed(name: &str) -> bool {
    let Some(rest) = name
        .strip_prefix(DWARF_PREFIX)
        .and_then(|r| r.strip_suffix(SUFFIX))
    else {
        return false;
    };
    rest.rsplit_once(DIRECTED_MARK)
        .is_some_and(|(rune, epoch)| {
            !rune.is_empty() && !epoch.is_empty() && epoch.bytes().all(|b| b.is_ascii_digit())
        })
}

/// The globs that together list every dwarf unit, by either name.
pub fn dwarf_globs() -> [String; 2] {
    [format!("{DWARF_PREFIX}*{SUFFIX}"), task_glob(DWARF_TASK)]
}

/// Whether `name` is a dwarf unit: started by name under [`DWARF_PREFIX`], or by
/// [`DWARF_TASK`] under the naming rule.
pub fn is_dwarf_unit(name: &str) -> bool {
    (name.starts_with(DWARF_PREFIX) && name.ends_with(SUFFIX))
        || parse_unit_name(name).is_some_and(|(t, _)| t == DWARF_TASK)
}

/// Whether a unit in `state` is a live dwarf: the one rule the fleet ceiling
/// (`SPIRA_MAX_LIVE_DWARVES`), dwarves.sh and world.sh's drain count by. A dwarf still
/// deactivating holds its slot until it is gone.
pub fn is_live_dwarf(name: &str, state: UnitState) -> bool {
    is_dwarf_unit(name)
        && matches!(
            state,
            UnitState::Active | UnitState::Activating | UnitState::Deactivating
        )
}

/// The rune a dwarf [`DWARF_TASK`] started was called for: its key is `<rune>-<at>-<n>`.
/// `None` for a `spira-dwarf-*` unit (its rune is a `RUNE_NAME` prefix, see [`is_dwarf_of`])
/// and for anything that is not a dwarf.
pub fn dwarf_rune(name: &str) -> Option<String> {
    let (task, key) = parse_unit_name(name)?;
    if task != DWARF_TASK {
        return None;
    }
    key.rsplitn(3, '-')
        .nth(2)
        .filter(|r| !r.is_empty())
        .map(str::to_string)
}

/// Whether `name` is a dwarf of `rune`: a unit [`DWARF_TASK`] started for `rune`, or a unit
/// started by name as `spira-dwarf-<rune_name>-….service` (`rune_name` is the rune's
/// `RUNE_NAME`, the name such units carry; most runes leave it as the rune id).
pub fn is_dwarf_of(name: &str, rune: &str, rune_name: &str) -> bool {
    match dwarf_rune(name) {
        Some(r) => r == rune,
        None => name.strip_prefix(DWARF_PREFIX).is_some_and(|rest| {
            rest.ends_with(SUFFIX) && rest.starts_with(&format!("{rune_name}-"))
        }),
    }
}

/// The live dwarf one `systemctl list-units --no-legend [--plain]` line names, if it names
/// one: the first field is the unit (a leading `●` dropped), the third its `ActiveState`, and
/// liveness is [`is_live_dwarf`].
pub fn live_dwarf_in_list_line(line: &str) -> Option<&str> {
    let mut f = line
        .split_whitespace()
        .map(|t| t.trim_start_matches('●'))
        .filter(|t| !t.is_empty());
    let unit = f.next()?;
    let active = f.nth(1)?;
    is_live_dwarf(unit, state_of_word(active)).then_some(unit)
}

/// The dwarf units a `/proc/<pid>/cgroup` text runs under, in path order.
pub fn dwarf_units_in_cgroup(cgroup: &str) -> Vec<&str> {
    cgroup
        .split(|c: char| c == '/' || c.is_whitespace())
        .filter(|seg| is_dwarf_unit(seg))
        .collect()
}

/// The state systemd's `ActiveState` word names, as the systemd backend reads it.
pub fn state_of_word(word: &str) -> UnitState {
    match word {
        "active" | "reloading" | "refreshing" => UnitState::Active,
        "activating" => UnitState::Activating,
        "deactivating" => UnitState::Deactivating,
        "failed" => UnitState::Failed,
        _ => UnitState::Inactive,
    }
}

pub fn description(task: &str, key: &str) -> String {
    format!("spira task {task} key {key}")
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

// ---------------------------------------------------------------------------------------------
// The words systemd uses for a run's state, shared by the two backends that are not systemd.

fn result_word(exit: Option<Exit>) -> Option<String> {
    match exit {
        None | Some(Exit::Code(0)) => Some("success".into()),
        Some(Exit::Code(_)) => Some("exit-code".into()),
        Some(Exit::Signal(_)) => Some("signal".into()),
        Some(Exit::Unknown) => None,
    }
}

fn state_words(state: UnitState) -> (Option<String>, Option<String>) {
    let (a, s) = match state {
        UnitState::Active => ("active", "running"),
        UnitState::Activating => ("activating", "start"),
        UnitState::Deactivating => ("deactivating", "stop"),
        UnitState::Inactive => ("inactive", "dead"),
        UnitState::Failed => ("failed", "failed"),
        UnitState::Absent => return (None, None),
    };
    (Some(a.into()), Some(s.into()))
}

fn ended_state(exit: Exit) -> UnitState {
    if exit == Exit::Code(0) {
        UnitState::Inactive
    } else {
        UnitState::Failed
    }
}

/// A run this backend started: running since `started_ms`, or ended with `exit`.
fn run_detail(
    name: &str,
    started_ms: u64,
    pid: Option<u32>,
    ended: Option<(Exit, u64)>,
) -> UnitDetail {
    let state = ended.map_or(UnitState::Active, |(e, _)| ended_state(e));
    let (active_state, sub_state) = state_words(state);
    UnitDetail {
        name: name.into(),
        state,
        exit: ended.map(|(e, _)| e),
        since_ms: Some(ended.map_or(started_ms, |(_, at)| at)),
        load_state: Some("loaded".into()),
        unit_file_state: None,
        active_state,
        sub_state,
        result: result_word(ended.map(|(e, _)| e)),
        main_pid: if ended.is_none() { pid } else { None },
        n_restarts: Some(0),
        invocation_id: None,
        exec_main_start_ms: Some(started_ms),
        control_group: None,
        environment: Vec::new(),
    }
}

// ---------------------------------------------------------------------------------------------
// The wake of the two backends that have no descriptor.

/// When a backend next owes its reader an end.
enum Due {
    Now,
    At(u64),
    OnChange,
}

/// Looks again at each `changed`, so a waiter also hears of runs that began after it did.
fn owed_wake(
    clock: Arc<dyn AlarmClock>,
    changed: watch::Sender<()>,
    due: impl Fn() -> Due + Send + Sync + 'static,
) -> NextEnd {
    let due = Arc::new(due);
    Box::new(move || {
        let (clock, changed, due) = (clock.clone(), changed.clone(), due.clone());
        Box::pin(async move {
            let mut seen = changed.subscribe();
            loop {
                let reached = match due() {
                    Due::Now => return,
                    Due::At(at) => clock.reached(at),
                    Due::OnChange => Box::pin(std::future::pending()),
                };
                tokio::select! {
                    _ = reached => return,
                    // `changed` is held here, so the channel cannot close.
                    _ = seen.changed() => {}
                }
            }
        })
    })
}

// ---------------------------------------------------------------------------------------------
// ProcessUnits: a child process per unit. It answers for its own children only: it has no unit
// files, no installed units, no timers and no cgroup, so it refuses what needs any of those.

const PROCESS: &str = "ProcessUnits";
/// How long a scope's output readers may outlive its process before the tails are taken:
/// a grandchild holding the pipe must not hold the run's end.
const DRAIN_GRACE: std::time::Duration = std::time::Duration::from_millis(200);

type Captured = (::ports::Drain, ::ports::Drain);

/// The tails, once both readers have closed or the grace has passed.
fn drain((out, err): &Captured) -> RanOutput {
    let deadline = std::time::Instant::now() + DRAIN_GRACE;
    out.wait_closed(deadline);
    err.wait_closed(deadline);
    RanOutput::captured(&out.take(), &err.take())
}

struct Running {
    spec: UnitSpec,
    child: Option<Child>,
    started_ms: u64,
    exit: Option<Exit>,
    ended_ms: Option<u64>,
    pid: Option<u32>,
    /// A scope run: its output is captured, and captured again on restart.
    scope: bool,
    captured: Option<Captured>,
    /// The properties it was started under, as far as a plain child honours them.
    props: UnitProps,
}

/// What a plain child cannot honour: its scheduling and its cgroup.
fn process_refuses(p: &UnitProps) -> Vec<&'static str> {
    [
        (p.io_class.is_some(), "IOSchedulingClass"),
        (p.io_weight.is_some(), "IOWeight"),
        (p.nice.is_some(), "Nice"),
        (p.cpu_quota_pct.is_some(), "CPUQuota"),
        (p.cpu_weight.is_some(), "CPUWeight"),
        (p.memory_max_bytes.is_some(), "MemoryMax"),
    ]
    .into_iter()
    .filter(|(on, _)| *on)
    .map(|(_, n)| n)
    .collect()
}

/// A child not yet reported ended, as its backend's wake sees it.
struct Watched {
    bound_at: Option<u64>,
    exited: Arc<AtomicBool>,
}

/// What the wake reads, apart from the units lock: a drain under that lock can take
/// [`DRAIN_GRACE`], and the wake is polled on the loop.
struct Exits {
    running: Mutex<BTreeMap<String, Watched>>,
    ended: Mutex<VecDeque<(UnitRan, RanOutput)>>,
    changed: watch::Sender<()>,
}

impl Exits {
    fn due(&self) -> Due {
        if !lock(&self.ended).is_empty() {
            return Due::Now;
        }
        let running = lock(&self.running);
        if running.values().any(|w| w.exited.load(Ordering::SeqCst)) {
            return Due::Now;
        }
        running
            .values()
            .filter_map(|w| w.bound_at)
            .min()
            .map_or(Due::OnChange, Due::At)
    }
}

/// Blocks until the child `pid` has ended, leaving it for `try_wait` to reap.
fn await_exit(pid: u32) {
    loop {
        // SAFETY: all-zero is a valid `siginfo_t`, which `waitid` writes into and nothing reads.
        let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
        // SAFETY: `info` is one `siginfo_t` for the length of the call.
        let rc = unsafe {
            libc::waitid(
                libc::P_PID,
                pid as libc::id_t,
                &mut info,
                libc::WEXITED | libc::WNOWAIT,
            )
        };
        if rc == 0 || std::io::Error::last_os_error().kind() != std::io::ErrorKind::Interrupted {
            return;
        }
    }
}

pub struct ProcessUnits {
    clock: Arc<dyn AlarmClock>,
    units: Mutex<BTreeMap<String, Running>>,
    exits: Arc<Exits>,
}

#[cfg(unix)]
fn exit_of(s: std::process::ExitStatus) -> Exit {
    use std::os::unix::process::ExitStatusExt;
    match (s.code(), s.signal()) {
        (Some(c), _) => Exit::Code(c),
        (None, Some(sig)) => Exit::Signal(sig),
        _ => Exit::Unknown,
    }
}

#[cfg(not(unix))]
fn exit_of(s: std::process::ExitStatus) -> Exit {
    s.code().map_or(Exit::Unknown, Exit::Code)
}

impl ProcessUnits {
    pub fn new(clock: Arc<dyn AlarmClock>) -> Self {
        ProcessUnits {
            clock,
            units: Mutex::new(BTreeMap::new()),
            exits: Arc::new(Exits {
                running: Mutex::default(),
                ended: Mutex::default(),
                changed: watch::Sender::new(()),
            }),
        }
    }

    /// Tells the wake of a child just started, and waits for its exit on a thread of its own. A
    /// child whose exit nothing would report is killed rather than left to run.
    fn watch(
        &self,
        name: &str,
        child: &mut Child,
        started_ms: u64,
        props: &UnitProps,
    ) -> Result<()> {
        let exited = Arc::new(AtomicBool::new(false));
        lock(&self.exits.running).insert(
            name.into(),
            Watched {
                bound_at: props
                    .runtime_max_ms
                    .map(|max| started_ms.saturating_add(max)),
                exited: exited.clone(),
            },
        );
        let (pid, changed) = (child.id(), self.exits.changed.clone());
        let waiter = std::thread::Builder::new()
            .name(format!("unit-wait-{name}"))
            .spawn(move || {
                await_exit(pid);
                exited.store(true, Ordering::SeqCst);
                changed.send_replace(());
            });
        if let Err(e) = waiter {
            let _ = child.kill();
            let _ = child.wait();
            lock(&self.exits.running).remove(name);
            return Err(RuntimeError::new(format!("exit waiter for {name}: {e}")));
        }
        self.exits.changed.send_replace(());
        Ok(())
    }

    // batch-job: a unit's process runs for its task's life; UnitProps' own timeout bounds it, not a call cap
    fn spawn(
        name: &str,
        spec: &UnitSpec,
        capture: bool,
        props: &UnitProps,
    ) -> Result<(Child, Option<Captured>)> {
        let (prog, args) = spec.argv.split_first().ok_or_else(|| {
            RuntimeError::refused(format!("unit for task {} has an empty argv", spec.task))
        })?;
        let mut c = Command::new(prog);
        c.args(args)
            .envs(spec.env.iter().map(|(k, v)| (k, v)))
            .stdin(Stdio::null());
        if capture {
            c.stdout(Stdio::piped()).stderr(Stdio::piped());
        } else if let Some(path) = &props.output_append {
            let open = || {
                std::fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(path)
                    .map_err(|e| {
                        RuntimeError::new(format!("{name}: output {}: {e}", path.display()))
                    })
            };
            c.stdout(open()?).stderr(open()?);
        }
        if let Some(d) = &spec.cwd {
            c.current_dir(d);
        }
        let mut child = c
            .counted()
            .spawn()
            .map_err(|e| RuntimeError::new(format!("spawn {prog}: {e}")))?;
        if !capture {
            return Ok((child, None));
        }
        let reader = |pipe: Box<dyn std::io::Read + Send>| {
            ::ports::drain(
                &format!("unit-out-{name}"),
                pipe,
                ::ports::Keep::Tail(TAIL_MAX),
            )
            .map_err(|e| RuntimeError::new(format!("output reader for {name}: {e}")))
        };
        let pipes = match (child.stdout.take(), child.stderr.take()) {
            (Some(o), Some(e)) => reader(Box::new(o)).and_then(|o| Ok((o, reader(Box::new(e))?))),
            _ => Err(RuntimeError::new(format!("{name}: no output pipes"))),
        };
        match pipes {
            Ok(p) => Ok((child, Some(p))),
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                Err(e)
            }
        }
    }

    fn end(&self, name: &str, r: &mut Running, exit: Exit) {
        let now = self.clock.now_ms();
        r.child = None;
        r.exit = Some(exit);
        r.ended_ms = Some(now);
        let out = r.captured.take().map(|c| drain(&c)).unwrap_or_default();
        Self::stop_post(name, r);
        lock(&self.exits.ended).push_back((
            UnitRan {
                handle: UnitHandle::named(name),
                exit,
                duration_ms: now.saturating_sub(r.started_ms),
            },
            out,
        ));
        lock(&self.exits.running).remove(name);
        self.exits.changed.send_replace(());
    }

    /// `ExecStopPost`: each command runs once the main process has ended, with the unit's own
    /// environment, and is reaped on a thread of its own so the end is not held by it.
    // batch-job: ExecStopPost cleanup runs to its own exit on a reaper thread, never on the caller's path
    fn stop_post(name: &str, r: &Running) {
        for argv in &r.props.exec_stop_post {
            let Some((prog, args)) = argv.split_first() else {
                continue;
            };
            let mut c = Command::new(prog);
            c.args(args)
                .envs(r.spec.env.iter().map(|(k, v)| (k, v)))
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null());
            if let Some(d) = &r.spec.cwd {
                c.current_dir(d);
            }
            if let Ok(mut child) = c.counted().spawn() {
                let _ = std::thread::Builder::new()
                    .name(format!("unit-post-{name}"))
                    .spawn(move || child.wait());
            }
        }
    }

    fn reap(&self) {
        let now = self.clock.now_ms();
        let mut units = lock(&self.units);
        for (name, r) in units.iter_mut() {
            let done = match r.child.as_mut().map(Child::try_wait) {
                Some(Ok(Some(s))) => Some(exit_of(s)),
                Some(Err(_)) => Some(Exit::Unknown),
                _ => None,
            };
            if let Some(exit) = done {
                self.end(name, r, exit);
            } else if r.child.is_some()
                && r.props
                    .runtime_max_ms
                    .is_some_and(|max| now.saturating_sub(r.started_ms) >= max)
            {
                // `RuntimeMaxSec`: a run past its bound is killed, as systemd stops it.
                self.kill(name, r);
            }
        }
    }

    fn kill(&self, name: &str, r: &mut Running) {
        if let Some(mut c) = r.child.take() {
            let _ = c.kill();
            let exit = c.wait().map_or(Exit::Unknown, exit_of);
            self.end(name, r, exit);
        }
    }

    fn launch(&self, spec: &UnitSpec, scope: bool, props: &UnitProps) -> Result<UnitHandle> {
        let refused = process_refuses(props);
        if !refused.is_empty() {
            return Err(unsupported(PROCESS, &format!("honour {} for task {}: a plain process has no scheduler class or cgroup of its own", refused.join(", "), spec.task)));
        }
        let h = UnitHandle::of(&spec.task, &spec.key)?;
        self.reap();
        let mut units = lock(&self.units);
        if units.get(&h.name).is_some_and(|r| r.child.is_some()) {
            return Err(RuntimeError::refused(format!(
                "{} is already running",
                h.name
            )));
        }
        let (mut child, captured) = Self::spawn(&h.name, spec, scope, props)?;
        let started_ms = self.clock.now_ms();
        self.watch(&h.name, &mut child, started_ms, props)?;
        units.insert(
            h.name.clone(),
            Running {
                spec: spec.clone(),
                pid: Some(child.id()),
                child: Some(child),
                started_ms,
                exit: None,
                ended_ms: None,
                scope,
                captured,
                props: props.clone(),
            },
        );
        Ok(h)
    }

    fn detail_of(name: &str, r: &Running) -> UnitDetail {
        let ended = if r.child.is_some() {
            None
        } else {
            r.exit.map(|e| (e, r.ended_ms.unwrap_or(r.started_ms)))
        };
        run_detail(name, r.started_ms, r.pid, ended)
    }
}

impl Units for ProcessUnits {
    fn start(&self, spec: &UnitSpec) -> Result<UnitHandle> {
        self.launch(spec, false, &UnitProps::default())
    }

    /// The two timeouts, `ExecStopPost` and the output file are honoured (a start of a child is
    /// immediate, so `TimeoutStartSec` always holds); scheduling and cgroup properties refuse.
    fn start_with(&self, spec: &UnitSpec, props: &UnitProps) -> Result<UnitHandle> {
        self.launch(spec, false, props)
    }

    fn stop(&self, h: &UnitHandle) -> Result<()> {
        let mut units = lock(&self.units);
        let r = units.get_mut(&h.name).ok_or_else(|| {
            RuntimeError::refused(format!("{} was not started by this backend", h.name))
        })?;
        self.kill(&h.name, r);
        Ok(())
    }

    fn restart(&self, h: &UnitHandle) -> Result<()> {
        let mut units = lock(&self.units);
        let r = units.get_mut(&h.name).ok_or_else(|| {
            RuntimeError::refused(format!("{} was not started by this backend", h.name))
        })?;
        self.kill(&h.name, r);
        let (mut child, captured) = Self::spawn(&h.name, &r.spec, r.scope, &r.props)?;
        let started_ms = self.clock.now_ms();
        self.watch(&h.name, &mut child, started_ms, &r.props)?;
        r.pid = Some(child.id());
        r.child = Some(child);
        r.captured = captured;
        r.started_ms = started_ms;
        r.ended_ms = None;
        Ok(())
    }

    fn facts(&self, h: &UnitHandle) -> Result<UnitFacts> {
        self.detail(h).map(|d| d.facts())
    }

    /// No unit file and no invocation id: those two are always `None`. `n_restarts` is 0, since
    /// a plain process is never restarted automatically.
    fn detail(&self, h: &UnitHandle) -> Result<UnitDetail> {
        self.reap();
        Ok(lock(&self.units).get(&h.name).map_or_else(
            || UnitDetail::absent(&h.name),
            |r| Self::detail_of(&h.name, r),
        ))
    }

    /// Its own children only: a plain process sees no other unit.
    fn list(&self, glob: &str) -> Result<Vec<UnitDetail>> {
        self.reap();
        Ok(lock(&self.units)
            .iter()
            .filter(|(n, _)| glob_match(glob, n))
            .map(|(n, r)| Self::detail_of(n, r))
            .collect())
    }

    fn timers(&self, glob: &str) -> Result<Vec<TimerFacts>> {
        Err(unsupported(
            PROCESS,
            &format!("list timers matching {glob}: a plain process has no timers"),
        ))
    }

    fn start_installed(&self, h: &UnitHandle) -> Result<()> {
        Err(unsupported(
            PROCESS,
            &format!("start {}: a plain process has no installed units", h.name),
        ))
    }

    fn enable(&self, h: &UnitHandle) -> Result<()> {
        Err(unsupported(
            PROCESS,
            &format!("enable {}: a plain process has no unit files", h.name),
        ))
    }

    fn disable(&self, h: &UnitHandle) -> Result<()> {
        Err(unsupported(
            PROCESS,
            &format!("disable {}: a plain process has no unit files", h.name),
        ))
    }

    /// A failed run of its own is forgotten, as systemd collects a reset transient unit.
    fn reset_failed(&self, h: &UnitHandle) -> Result<()> {
        self.reap();
        let mut units = lock(&self.units);
        let r = units.get(&h.name).ok_or_else(|| {
            RuntimeError::refused(format!("{} was not started by this backend", h.name))
        })?;
        if r.child.is_none() && r.exit.is_some_and(|e| ended_state(e) == UnitState::Failed) {
            units.remove(&h.name);
        }
        Ok(())
    }

    /// Captures stdout and stderr through pipes; refuses `CPUQuota` and `MemoryMax`, which a plain
    /// process cannot enforce.
    fn run_scope(&self, spec: &ScopeSpec) -> Result<ScopeHandle> {
        let limits = spec.limits();
        if !limits.is_empty() {
            return Err(unsupported(
                PROCESS,
                &format!(
                    "enforce {} for task {}: a plain process has no cgroup",
                    limits.join(", "),
                    spec.unit.task
                ),
            ));
        }
        Ok(ScopeHandle {
            unit: self.launch(&spec.unit, true, &UnitProps::default())?,
        })
    }
}

impl UnitCompletions for ProcessUnits {
    fn kind(&self) -> &'static str {
        "process"
    }

    fn wake(&self) -> Result<Option<Wake>> {
        let exits = self.exits.clone();
        Ok(Some(Wake::Owed(owed_wake(
            self.clock.clone(),
            self.exits.changed.clone(),
            move || exits.due(),
        ))))
    }

    fn ran(&self) -> Result<Vec<UnitRan>> {
        Ok(self.ended()?.into_iter().map(|(r, _)| r).collect())
    }

    fn ended(&self) -> Drained {
        self.reap();
        Ok(lock(&self.exits.ended).drain(..).collect())
    }
}

// ---------------------------------------------------------------------------------------------
// ScriptedUnits: the simulator's backend. A task's unit runs for its scripted duration on the
// virtual clock and ends with its scripted exit.

struct Live {
    start: u64,
    duration: u64,
    exit: Exit,
    out: RanOutput,
}

#[derive(Default)]
struct Script {
    runs: BTreeMap<String, (u64, Exit)>,
    outputs: BTreeMap<String, RanOutput>,
    live: BTreeMap<String, Live>,
    installed: BTreeMap<String, UnitDetail>,
    timers: BTreeMap<String, TimerFacts>,
    scopes: Vec<ScopeSpec>,
    /// The processes each unit holds, by unit name.
    processes: BTreeMap<String, Vec<UnitProcess>>,
    /// The properties each unit was last started under, by unit name.
    props: BTreeMap<String, UnitProps>,
    /// A run's exit, its start and its end.
    last: BTreeMap<String, (Exit, u64, u64)>,
    calls: Vec<String>,
    /// The argv each unit was last started with, by unit name.
    argvs: BTreeMap<String, Vec<String>>,
    /// The environment each unit was last started with, by unit name.
    envs: BTreeMap<String, Vec<(String, String)>>,
    ended: VecDeque<(UnitRan, RanOutput)>,
    /// Live runs no reader is following: a restarted reader knows nothing of them until it follows them.
    unwatched: BTreeSet<String>,
}

impl Script {
    fn next_end_at(&self) -> Option<u64> {
        self.live.values().map(|l| l.start + l.duration).min()
    }

    fn due(&self) -> Due {
        if !self.ended.is_empty() {
            return Due::Now;
        }
        self.next_end_at().map_or(Due::OnChange, Due::At)
    }
}

pub struct ScriptedUnits {
    clock: Arc<dyn AlarmClock>,
    s: Arc<Mutex<Script>>,
    /// Sent when a run starts or an end is queued.
    changed: watch::Sender<()>,
}

impl ScriptedUnits {
    pub fn new(clock: Arc<dyn AlarmClock>) -> Self {
        ScriptedUnits {
            clock,
            s: Arc::default(),
            changed: watch::Sender::new(()),
        }
    }

    /// How every unit `task` starts behaves: it runs `duration_ms`, then exits with `exit`.
    pub fn script(&self, task: &str, duration_ms: u64, exit: Exit) {
        lock(&self.s).runs.insert(task.into(), (duration_ms, exit));
    }

    /// An installed unit (the scheduler's own, say) and the facts it reports until changed.
    pub fn install(&self, name: &str, facts: UnitFacts) {
        let mut d = UnitDetail::from_facts(name, &facts);
        d.load_state = Some(
            if facts.state == UnitState::Absent {
                "not-found"
            } else {
                "loaded"
            }
            .into(),
        );
        (d.active_state, d.sub_state) = state_words(facts.state);
        self.install_detail(d);
    }

    /// An installed unit with every fact the manager would state.
    pub fn install_detail(&self, d: UnitDetail) {
        lock(&self.s).installed.insert(d.name.clone(), d);
    }

    /// The reader is replaced by a fresh one: the ends it had not yet reported are lost, and the
    /// runs now live are unknown to it until [`UnitCompletions::follow`] takes them up.
    pub fn restart_reader(&self) {
        let mut s = lock(&self.s);
        s.ended.clear();
        s.unwatched = s.live.keys().cloned().collect();
    }

    /// The processes `name`'s cgroup holds until it is stopped.
    pub fn hold_processes(&self, name: &str, procs: Vec<UnitProcess>) {
        lock(&self.s).processes.insert(name.into(), procs);
    }

    /// A loaded timer.
    pub fn install_timer(&self, t: TimerFacts) {
        lock(&self.s).timers.insert(t.name.clone(), t);
    }

    /// What every scope `task` runs writes, delivered with its `unit.ran`.
    pub fn script_output(&self, task: &str, stdout: &[u8], stderr: &[u8]) {
        lock(&self.s)
            .outputs
            .insert(task.into(), RanOutput::captured(stdout, stderr));
    }

    /// Every scope started, with the limits it asked for.
    pub fn scopes(&self) -> Vec<ScopeSpec> {
        lock(&self.s).scopes.clone()
    }

    /// The properties unit `name` was last started under; empty for one started without any.
    pub fn props(&self, name: &str) -> UnitProps {
        lock(&self.s).props.get(name).cloned().unwrap_or_default()
    }

    /// The argv unit `name` was last started with; empty for one never started.
    pub fn argv(&self, name: &str) -> Vec<String> {
        lock(&self.s).argvs.get(name).cloned().unwrap_or_default()
    }

    /// The environment unit `name` was last started with; empty for one never started.
    pub fn env(&self, name: &str) -> Vec<(String, String)> {
        lock(&self.s).envs.get(name).cloned().unwrap_or_default()
    }

    /// Every call that changes a unit, in order, as `<verb> <unit>`.
    pub fn calls(&self) -> Vec<String> {
        lock(&self.s).calls.clone()
    }

    /// When the earliest running unit ends on the virtual clock: the time a completion
    /// source next has something to deliver.
    pub fn next_end_at(&self) -> Option<u64> {
        lock(&self.s).next_end_at()
    }

    /// Waits for the next end this backend owes; see [`Wake::Owed`].
    pub fn next_end(&self) -> NextEnd {
        let s = self.s.clone();
        owed_wake(self.clock.clone(), self.changed.clone(), move || {
            lock(&s).due()
        })
    }

    fn settle(&self, s: &mut Script) {
        let now = self.clock.now_ms();
        let done: Vec<String> = s
            .live
            .iter()
            .filter(|(_, l)| l.start + l.duration <= now)
            .map(|(n, _)| n.clone())
            .collect();
        for n in done {
            if let Some(l) = s.live.remove(&n) {
                s.last
                    .insert(n.clone(), (l.exit, l.start, l.start + l.duration));
                if s.unwatched.remove(&n) {
                    continue;
                }
                s.ended.push_back((
                    UnitRan {
                        handle: UnitHandle::named(&n),
                        exit: l.exit,
                        duration_ms: l.duration,
                    },
                    l.out,
                ));
                self.changed.send_replace(());
            }
        }
    }

    fn launch(
        &self,
        spec: &UnitSpec,
        verb: &str,
        out: impl FnOnce(&Script) -> RanOutput,
    ) -> Result<UnitHandle> {
        let h = UnitHandle::of(&spec.task, &spec.key)?;
        let mut s = lock(&self.s);
        self.settle(&mut s);
        let (duration, exit) = *s
            .runs
            .get(&spec.task)
            .ok_or_else(|| RuntimeError::refused(format!("no script for task {}", spec.task)))?;
        if s.live.contains_key(&h.name) {
            return Err(RuntimeError::refused(format!(
                "{} is already running",
                h.name
            )));
        }
        let out = out(&s);
        s.calls.push(format!("{verb} {}", h.name));
        s.argvs.insert(h.name.clone(), spec.argv.clone());
        s.envs.insert(h.name.clone(), spec.env.clone());
        s.unwatched.remove(&h.name);
        s.live.insert(
            h.name.clone(),
            Live {
                start: self.clock.now_ms(),
                duration,
                exit,
                out,
            },
        );
        self.changed.send_replace(());
        Ok(h)
    }

    fn detail_in(s: &Script, name: &str) -> UnitDetail {
        if let Some(d) = s.installed.get(name) {
            return d.clone();
        }
        if let Some(l) = s.live.get(name) {
            return UnitDetail {
                unit_file_state: Some("transient".into()),
                ..run_detail(name, l.start, None, None)
            };
        }
        match s.last.get(name) {
            Some((exit, start, end)) => UnitDetail {
                unit_file_state: Some("transient".into()),
                ..run_detail(name, *start, None, Some((*exit, *end)))
            },
            None => UnitDetail::absent(name),
        }
    }

    /// An installed unit that is there (not scripted as absent), for `verb`.
    fn installed_mut<'a>(
        s: &'a mut Script,
        h: &UnitHandle,
        verb: &str,
    ) -> Result<&'a mut UnitDetail> {
        s.installed
            .get_mut(&h.name)
            .filter(|d| d.state != UnitState::Absent)
            .ok_or_else(|| {
                RuntimeError::refused(format!(
                    "cannot {verb} {}: it is not installed in this script",
                    h.name
                ))
            })
    }
}

fn set_state(d: &mut UnitDetail, state: UnitState, now: u64) {
    d.state = state;
    d.since_ms = Some(now);
    (d.active_state, d.sub_state) = state_words(state);
}

impl Units for ScriptedUnits {
    fn processes(&self, h: &UnitHandle) -> Result<Vec<UnitProcess>> {
        Ok(lock(&self.s)
            .processes
            .get(&h.name)
            .cloned()
            .unwrap_or_default())
    }

    fn start(&self, spec: &UnitSpec) -> Result<UnitHandle> {
        self.start_with(spec, &UnitProps::default())
    }

    /// Every property is accepted and recorded ([`ScriptedUnits::props`]); a bad
    /// `IOSchedulingClass` word refuses, as the manager would.
    fn start_with(&self, spec: &UnitSpec, props: &UnitProps) -> Result<UnitHandle> {
        props.io_class_number()?;
        let h = self.launch(spec, "start", |_| RanOutput::default())?;
        lock(&self.s).props.insert(h.name.clone(), props.clone());
        Ok(h)
    }

    fn stop(&self, h: &UnitHandle) -> Result<()> {
        let now = self.clock.now_ms();
        let mut s = lock(&self.s);
        self.settle(&mut s);
        s.calls.push(format!("stop {}", h.name));
        s.processes.remove(&h.name);
        if let Some(d) = s.installed.get_mut(&h.name) {
            set_state(d, UnitState::Inactive, now);
            d.main_pid = None;
            d.exit = Some(Exit::Signal(15));
        } else if let Some(l) = s.live.remove(&h.name) {
            s.last
                .insert(h.name.clone(), (Exit::Signal(15), l.start, now));
            s.ended.push_back((
                UnitRan {
                    handle: h.clone(),
                    exit: Exit::Signal(15),
                    duration_ms: now.saturating_sub(l.start),
                },
                l.out,
            ));
            self.changed.send_replace(());
        }
        Ok(())
    }

    fn restart(&self, h: &UnitHandle) -> Result<()> {
        let now = self.clock.now_ms();
        let mut s = lock(&self.s);
        s.calls.push(format!("restart {}", h.name));
        match s.installed.get_mut(&h.name) {
            Some(d) => {
                set_state(d, UnitState::Active, now);
                Ok(())
            }
            None => Err(RuntimeError::refused(format!(
                "{} is not installed in this script",
                h.name
            ))),
        }
    }

    fn facts(&self, h: &UnitHandle) -> Result<UnitFacts> {
        self.detail(h).map(|d| d.facts())
    }

    fn detail(&self, h: &UnitHandle) -> Result<UnitDetail> {
        let mut s = lock(&self.s);
        self.settle(&mut s);
        Ok(Self::detail_in(&s, &h.name))
    }

    fn list(&self, glob: &str) -> Result<Vec<UnitDetail>> {
        let mut s = lock(&self.s);
        self.settle(&mut s);
        let names: BTreeSet<&String> = s
            .installed
            .keys()
            .chain(s.live.keys())
            .chain(s.last.keys())
            .filter(|n| glob_match(glob, n))
            .collect();
        Ok(names
            .into_iter()
            .map(|n| Self::detail_in(&s, n))
            .filter(|d| d.state != UnitState::Absent)
            .collect())
    }

    fn timers(&self, glob: &str) -> Result<Vec<TimerFacts>> {
        Ok(lock(&self.s)
            .timers
            .values()
            .filter(|t| glob_match(glob, &t.name))
            .cloned()
            .collect())
    }

    fn start_installed(&self, h: &UnitHandle) -> Result<()> {
        let now = self.clock.now_ms();
        let mut s = lock(&self.s);
        let d = Self::installed_mut(&mut s, h, "start")?;
        if d.state != UnitState::Active {
            set_state(d, UnitState::Active, now);
        }
        s.calls.push(format!("start {}", h.name));
        Ok(())
    }

    fn enable(&self, h: &UnitHandle) -> Result<()> {
        let mut s = lock(&self.s);
        Self::installed_mut(&mut s, h, "enable")?.unit_file_state = Some("enabled".into());
        s.calls.push(format!("enable {}", h.name));
        Ok(())
    }

    fn disable(&self, h: &UnitHandle) -> Result<()> {
        let mut s = lock(&self.s);
        Self::installed_mut(&mut s, h, "disable")?.unit_file_state = Some("disabled".into());
        s.calls.push(format!("disable {}", h.name));
        Ok(())
    }

    /// An installed failed unit goes inactive with its result and restart count reset; a
    /// failed transient run is collected.
    fn reset_failed(&self, h: &UnitHandle) -> Result<()> {
        let now = self.clock.now_ms();
        let mut s = lock(&self.s);
        self.settle(&mut s);
        if let Some(d) = s
            .installed
            .get_mut(&h.name)
            .filter(|d| d.state != UnitState::Absent)
        {
            if d.state == UnitState::Failed {
                set_state(d, UnitState::Inactive, now);
                d.result = Some("success".into());
                d.n_restarts = Some(0);
            }
        } else if let Some((exit, _, _)) = s.last.get(&h.name) {
            if ended_state(*exit) == UnitState::Failed {
                s.last.remove(&h.name);
            }
        } else if !s.live.contains_key(&h.name) {
            return Err(RuntimeError::refused(format!(
                "cannot reset {}: this script knows no such unit",
                h.name
            )));
        }
        s.calls.push(format!("reset-failed {}", h.name));
        Ok(())
    }

    /// Any limits are accepted and recorded ([`ScriptedUnits::scopes`]); the run ends with the
    /// output [`ScriptedUnits::script_output`] gave its task.
    fn run_scope(&self, spec: &ScopeSpec) -> Result<ScopeHandle> {
        let unit = self.launch(&spec.unit, "run-scope", |s| {
            s.outputs
                .get(&spec.unit.task)
                .cloned()
                .unwrap_or_else(|| RanOutput::captured(b"", b""))
        })?;
        lock(&self.s).scopes.push(spec.clone());
        Ok(ScopeHandle { unit })
    }
}

impl UnitCompletions for ScriptedUnits {
    fn kind(&self) -> &'static str {
        "scripted"
    }

    fn wake(&self) -> Result<Option<Wake>> {
        Ok(Some(Wake::Owed(self.next_end())))
    }

    fn follow(&self, names: &[String]) -> Result<()> {
        let mut s = lock(&self.s);
        for n in names {
            s.unwatched.remove(n);
        }
        Ok(())
    }

    fn following(&self) -> Result<Vec<String>> {
        let mut s = lock(&self.s);
        self.settle(&mut s);
        Ok(s.live
            .keys()
            .filter(|n| !s.unwatched.contains(*n))
            .cloned()
            .collect())
    }

    fn ran(&self) -> Result<Vec<UnitRan>> {
        Ok(self.ended()?.into_iter().map(|(r, _)| r).collect())
    }

    fn ended(&self) -> Drained {
        let mut s = lock(&self.s);
        self.settle(&mut s);
        Ok(s.ended.drain(..).collect())
    }
}

/// What the manager states of one unit: its invocation id (hex; empty when it has none, `None`
/// when it says nothing of it) and `ActiveState`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct UnitChange {
    pub unit: String,
    pub invocation: Option<String>,
    pub active: Option<String>,
}

/// A unit's `ActiveState`, `Result` and `Type` as the manager states them; `result` and
/// `kind` are empty for a unit type that has no such property.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ShownState {
    pub active: String,
    pub result: String,
    pub kind: String,
}

#[cfg(target_os = "macos")]
pub use crate::launchd::UnitWatch;

/// Where there is no systemd there is nothing to watch: [`UnitWatch::open`] says so.
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub enum UnitWatch {}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
impl UnitWatch {
    pub fn open() -> std::result::Result<Self, String> {
        Err("systemd is Linux only".into())
    }
    pub fn read(&mut self, _: &str) -> std::result::Result<UnitChange, String> {
        match *self {}
    }
    pub fn state(&mut self, _: &str) -> std::result::Result<Option<ShownState>, String> {
        match *self {}
    }
    pub fn stop_bound(
        &mut self,
        _: &str,
    ) -> std::result::Result<Option<std::time::Duration>, String> {
        match *self {}
    }
    pub fn next(
        &mut self,
        _: std::time::Duration,
    ) -> std::result::Result<Option<UnitChange>, String> {
        match *self {}
    }
}

// ---------------------------------------------------------------------------------------------
// SystemdUnits: the user manager over D-Bus, with unit-run's connection and signal tracker.

#[cfg(target_os = "linux")]
pub use systemd::{
    encode_args, encode_call_body, scope_args, start_transient_args, start_transient_args_with,
    Arg, Bus, SystemdUnits, UnitWatch, START_BUS_BUDGET,
};

#[cfg(target_os = "linux")]
mod systemd {
    use super::*;
    use std::time::Duration;
    use unit_run::dbus::{Conn, Msg, Val, SIGNAL};
    use unit_run::watch::{Next, Tracker, MANAGER, MATCH_RULES};

    const ROOT: &str = "/org/freedesktop/systemd1";
    const MANAGER_IFACE: &str = "org.freedesktop.systemd1.Manager";
    const UNIT_IFACE: &str = "org.freedesktop.systemd1.Unit";
    const SERVICE_IFACE: &str = "org.freedesktop.systemd1.Service";
    const PROPS: &str = "org.freedesktop.DBus.Properties";
    const TIMER_IFACE: &str = "org.freedesktop.systemd1.Timer";
    /// The manager's job ends, which the user manager sends once subscribed.
    pub const JOB_REMOVED_RULE: &str = "type='signal',sender='org.freedesktop.systemd1',interface='org.freedesktop.systemd1.Manager',member='JobRemoved',path='/org/freedesktop/systemd1'";
    pub const START_BUS_BUDGET: Duration = Duration::from_secs(110);

    /// A D-Bus argument, enough of the type system for StartTransientUnit.
    #[derive(Clone, Debug, PartialEq)]
    pub enum Arg {
        S(String),
        B(bool),
        U32(u32),
        I32(i32),
        T(u64),
        Arr(&'static str, Vec<Arg>),
        Struct(Vec<Arg>),
        Var(Box<Arg>),
    }

    impl Arg {
        fn sig(&self) -> String {
            match self {
                Arg::S(_) => "s".into(),
                Arg::B(_) => "b".into(),
                Arg::U32(_) => "u".into(),
                Arg::I32(_) => "i".into(),
                Arg::T(_) => "t".into(),
                Arg::Arr(elem, _) => format!("a{elem}"),
                Arg::Struct(f) => format!("({})", f.iter().map(Arg::sig).collect::<String>()),
                Arg::Var(_) => "v".into(),
            }
        }
    }

    fn align(buf: &mut Vec<u8>, n: usize) {
        while !buf.len().is_multiple_of(n) {
            buf.push(0);
        }
    }

    fn put_u32(buf: &mut Vec<u8>, v: u32) {
        align(buf, 4);
        buf.extend_from_slice(&v.to_le_bytes());
    }

    fn put_sig(buf: &mut Vec<u8>, s: &str) {
        buf.push(s.len() as u8);
        buf.extend_from_slice(s.as_bytes());
        buf.push(0);
    }

    fn elem_align(sig: &str) -> usize {
        match sig.as_bytes().first() {
            Some(b'(' | b'{' | b'x' | b't' | b'd') => 8,
            Some(b'y' | b'g' | b'v') => 1,
            Some(b'n' | b'q') => 2,
            _ => 4,
        }
    }

    fn put(buf: &mut Vec<u8>, a: &Arg) {
        match a {
            Arg::S(s) => {
                put_u32(buf, s.len() as u32);
                buf.extend_from_slice(s.as_bytes());
                buf.push(0);
            }
            Arg::B(b) => put_u32(buf, u32::from(*b)),
            Arg::U32(v) => put_u32(buf, *v),
            Arg::I32(v) => put_u32(buf, *v as u32),
            Arg::T(v) => {
                align(buf, 8);
                buf.extend_from_slice(&v.to_le_bytes());
            }
            Arg::Arr(elem, items) => {
                put_u32(buf, 0);
                let at = buf.len() - 4;
                align(buf, elem_align(elem));
                let start = buf.len();
                for i in items {
                    put(buf, i);
                }
                let n = (buf.len() - start) as u32;
                buf[at..at + 4].copy_from_slice(&n.to_le_bytes());
            }
            Arg::Struct(f) => {
                align(buf, 8);
                for x in f {
                    put(buf, x);
                }
            }
            Arg::Var(v) => {
                put_sig(buf, &v.sig());
                put(buf, v);
            }
        }
    }

    /// `args` marshalled: their signature and their body bytes.
    pub fn encode_args(args: &[Arg]) -> (String, Vec<u8>) {
        let mut body = Vec::new();
        for a in args {
            put(&mut body, a);
        }
        (args.iter().map(Arg::sig).collect(), body)
    }

    /// A METHOD_CALL carrying `args`: the general form of unit-run's one-string `encode_call`.
    pub fn encode_call_body(
        serial: u32,
        dest: &str,
        path: &str,
        iface: &str,
        member: &str,
        args: &[Arg],
    ) -> Vec<u8> {
        let (sig, body) = encode_args(args);
        unit_run::dbus::encode_call_with(serial, dest, path, iface, member, &sig, &body)
    }

    fn prop(name: &str, v: Arg) -> Arg {
        Arg::Struct(vec![Arg::S(name.into()), Arg::Var(Box::new(v))])
    }

    fn strings(v: &[String]) -> Arg {
        Arg::Arr("s", v.iter().cloned().map(Arg::S).collect())
    }

    /// `StartTransientUnit(name, "fail", properties, [])` for `spec` under `props`: each
    /// [`UnitProps`] field as the transient-unit property `systemd-run --property=` set.
    pub fn start_transient_args_with(spec: &UnitSpec, props: &UnitProps) -> Result<Vec<Arg>> {
        let mut args = start_transient_args(spec)?;
        let io_class = props.io_class_number()?;
        if let Some(Arg::Arr(_, p)) = args.get_mut(2) {
            let usec = |ms: u64| Arg::T(ms.saturating_mul(1000));
            if let Some(ms) = props.start_timeout_ms {
                p.push(prop("TimeoutStartUSec", usec(ms)));
            }
            if let Some(ms) = props.runtime_max_ms {
                p.push(prop("RuntimeMaxUSec", usec(ms)));
            }
            if let Some(c) = io_class {
                p.push(prop("IOSchedulingClass", Arg::I32(c)));
            }
            if let Some(w) = props.io_weight {
                p.push(prop("IOWeight", Arg::T(w)));
            }
            if let Some(n) = props.nice {
                p.push(prop("Nice", Arg::I32(n)));
            }
            if let Some(pct) = props.cpu_quota_pct {
                p.push(prop("CPUQuotaPerSecUSec", Arg::T(u64::from(pct) * 10_000)));
            }
            if let Some(w) = props.cpu_weight {
                p.push(prop("CPUWeight", Arg::T(w)));
            }
            if let Some(max) = props.memory_max_bytes {
                p.push(prop("MemoryMax", Arg::T(max)));
            }
            let post: Vec<Arg> = props
                .exec_stop_post
                .iter()
                .filter_map(|argv| {
                    argv.first().map(|prog| {
                        Arg::Struct(vec![Arg::S(prog.clone()), strings(argv), Arg::B(false)])
                    })
                })
                .collect();
            if !post.is_empty() {
                p.push(prop("ExecStopPost", Arg::Arr("(sasb)", post)));
            }
            if let Some(path) = &props.output_append {
                p.push(prop(
                    "StandardOutputFileToAppend",
                    Arg::S(path.display().to_string()),
                ));
                p.push(prop(
                    "StandardErrorFileToAppend",
                    Arg::S(path.display().to_string()),
                ));
            }
        }
        Ok(args)
    }

    /// `StartTransientUnit(name, "fail", properties, [])` for `spec`.
    pub fn start_transient_args(spec: &UnitSpec) -> Result<Vec<Arg>> {
        let name = unit_name(&spec.task, &spec.key)?;
        let prog = spec.argv.first().ok_or_else(|| {
            RuntimeError::refused(format!("unit for task {} has an empty argv", spec.task))
        })?;
        let mut props = vec![
            prop("Description", Arg::S(description(&spec.task, &spec.key))),
            prop("Type", Arg::S("exec".into())),
            prop("CollectMode", Arg::S("inactive-or-failed".into())),
            prop(
                "ExecStart",
                Arg::Arr(
                    "(sasb)",
                    vec![Arg::Struct(vec![
                        Arg::S(prog.clone()),
                        strings(&spec.argv),
                        Arg::B(false),
                    ])],
                ),
            ),
            // What a unit used is read from its cgroup (`usage::sample`), so every unit
            // counts it whatever the manager's defaults say.
            prop("CPUAccounting", Arg::B(true)),
            prop("IOAccounting", Arg::B(true)),
            prop("MemoryAccounting", Arg::B(true)),
        ];
        if !spec.env.is_empty() {
            props.push(prop(
                "Environment",
                strings(
                    &spec
                        .env
                        .iter()
                        .map(|(k, v)| format!("{k}={v}"))
                        .collect::<Vec<_>>(),
                ),
            ));
        }
        if let Some(d) = &spec.cwd {
            props.push(prop("WorkingDirectory", Arg::S(d.display().to_string())));
        }
        Ok(vec![
            Arg::S(name),
            Arg::S("fail".into()),
            Arg::Arr("(sv)", props),
            Arg::Arr("(sa(sv))", vec![]),
        ])
    }

    /// `StartTransientUnit` for a scope run: [`start_transient_args`] plus its limits and the two
    /// files its stdout and stderr are written to, read back when it ends.
    pub fn scope_args(
        spec: &ScopeSpec,
        stdout: &std::path::Path,
        stderr: &std::path::Path,
    ) -> Result<Vec<Arg>> {
        let mut args = start_transient_args(&spec.unit)?;
        if let Some(Arg::Arr(_, props)) = args.get_mut(2) {
            props.push(prop(
                "StandardOutputFile",
                Arg::S(stdout.display().to_string()),
            ));
            props.push(prop(
                "StandardErrorFile",
                Arg::S(stderr.display().to_string()),
            ));
            if let Some(pct) = spec.cpu_quota_pct {
                props.push(prop("CPUQuotaPerSecUSec", Arg::T(u64::from(pct) * 10_000)));
            }
            if let Some(w) = spec.cpu_weight {
                props.push(prop("CPUWeight", Arg::T(w)));
            }
            if let Some(max) = spec.memory_max_bytes {
                props.push(prop("MemoryMax", Arg::T(max)));
            }
        }
        Ok(args)
    }

    pub trait Bus: Send {
        fn call(
            &mut self,
            dest: &str,
            path: &str,
            iface: &str,
            member: &str,
            args: &[Arg],
        ) -> std::result::Result<Vec<Val>, String>;
        fn next_signal(&mut self, timeout: Duration) -> std::result::Result<Option<Msg>, String>;
        fn unread(&mut self, m: Msg);
        fn try_clone_fd(&self) -> std::result::Result<std::os::fd::OwnedFd, String>;
        fn on_pending(&mut self, f: Arc<dyn Fn() + Send + Sync>);
        fn end_start(&mut self) {}
        /// Every call until the next `bound` ends `within` this one.
        fn bound(&mut self, within: Option<Duration>);
    }

    impl Bus for Conn {
        fn call(
            &mut self,
            dest: &str,
            path: &str,
            iface: &str,
            member: &str,
            args: &[Arg],
        ) -> std::result::Result<Vec<Val>, String> {
            let (sig, body) = encode_args(args);
            Conn::call_body(self, dest, path, iface, member, &sig, &body)
        }

        fn next_signal(&mut self, timeout: Duration) -> std::result::Result<Option<Msg>, String> {
            Conn::next_signal(self, timeout)
        }

        fn unread(&mut self, m: Msg) {
            Conn::unread(self, m)
        }

        fn end_start(&mut self) {
            Conn::end_start(self)
        }

        fn bound(&mut self, within: Option<Duration>) {
            Conn::bound(self, within)
        }

        fn try_clone_fd(&self) -> std::result::Result<std::os::fd::OwnedFd, String> {
            Conn::try_clone_fd(self)
        }

        fn on_pending(&mut self, f: Arc<dyn Fn() + Send + Sync>) {
            Conn::on_pending(self, f)
        }
    }

    /// Units whose start job ends without a run: the job's end is the only end they will have.
    const NEVER_RAN: [&str; 4] = ["dependency", "assert", "unsupported", "invalid"];
    /// Job results that may or may not follow a run; a unit seen live or just closed has its end
    /// from its properties already.
    const MAYBE_RAN: [&str; 2] = ["failed", "timeout"];
    /// How many just-closed units are remembered against a late `JobRemoved`.
    const CLOSED_CAP: usize = 256;

    /// The manager's signals that unit files changed or were reread.
    const FILE_RULES: [&str; 2] = [
        "type='signal',sender='org.freedesktop.systemd1',interface='org.freedesktop.systemd1.Manager',member='UnitFilesChanged',path='/org/freedesktop/systemd1'",
        "type='signal',sender='org.freedesktop.systemd1',interface='org.freedesktop.systemd1.Manager',member='Reloading',path='/org/freedesktop/systemd1'",
    ];
    /// The most signals one [`UnitCompletions::settled`] takes in before it hands the rest to the pool.
    const SETTLE_MAX: usize = 256;
    /// How many (unit, interface) reports are remembered; forgetting one costs one repeat read as a change.
    const SAID_CAP: usize = 4096;

    /// What each (unit object path, interface) last reported.
    type Said = BTreeMap<(String, String), Vec<Val>>;

    fn service_or_timer(name: &str) -> bool {
        name.ends_with(".service") || name.ends_with(".timer")
    }

    /// A PropertiesChanged signal's (object path, interface), as [`Said`] keys it.
    fn said_key(m: &Msg) -> Option<(String, String)> {
        Some((m.path.clone()?, m.body.first()?.as_str()?.to_string()))
    }

    /// Whether the signal says what its unit last said: loading any unit makes the manager say it again.
    fn repeats(said: &Said, m: &Msg) -> bool {
        said_key(m).is_some_and(|k| said.get(&k).is_some_and(|last| last[..] == m.body[1..]))
    }

    /// Records what the signal says; false when its unit had already said it.
    fn heard(said: &mut Said, m: &Msg) -> bool {
        let Some(key) = said_key(m) else { return false };
        if repeats(said, m) {
            return false;
        }
        if said.len() >= SAID_CAP {
            said.clear();
        }
        said.insert(key, m.body[1..].to_vec());
        true
    }

    /// Whether a PropertiesChanged signal says something new of a service or timer.
    fn news(said: &mut Said, m: &Msg) -> bool {
        m.path
            .as_deref()
            .and_then(unit_run::watch::unit_name)
            .is_some_and(|n| service_or_timer(&n))
            && heard(said, m)
    }

    pub struct SystemdUnits<B: Bus> {
        bus: Mutex<B>,
        clock: Arc<dyn Clock>,
        tracker: Mutex<Tracker>,
        capture_dir: Option<PathBuf>,
        /// Unit object paths seen live and not yet closed, and those closed most recently.
        seen: Mutex<(BTreeSet<String>, VecDeque<String>)>,
        /// A scope run's capture files, by unit name.
        scopes: Mutex<BTreeMap<String, (PathBuf, PathBuf)>>,
        pending: Arc<tokio::sync::Notify>,
        said: Mutex<Said>,
    }

    fn fault(e: String) -> RuntimeError {
        RuntimeError::new(format!("systemd: {e}"))
    }

    fn s(v: &str) -> Arg {
        Arg::S(v.into())
    }

    fn names(v: &[&str]) -> Arg {
        Arg::Arr("s", v.iter().map(|x| s(x)).collect())
    }

    /// The interface a unit's type-specific properties live on: `x.service` -> `...Service`.
    fn type_iface(name: &str) -> String {
        let ty = name.rsplit_once('.').map_or("", |(_, t)| t);
        let mut c = ty.chars();
        let cap: String = c
            .next()
            .map(|f| f.to_ascii_uppercase().to_string() + c.as_str())
            .unwrap_or_default();
        format!("org.freedesktop.systemd1.{cap}")
    }

    /// The last [`TAIL_MAX`] bytes of a file as a tail; empty for a file that is not there.
    fn read_tail(p: &std::path::Path) -> String {
        use std::io::{Read, Seek, SeekFrom};
        let Ok(mut f) = std::fs::File::open(p) else {
            return String::new();
        };
        let len = f.metadata().map_or(0, |m| m.len());
        let _ = f.seek(SeekFrom::Start(len.saturating_sub(TAIL_MAX as u64)));
        let mut b = Vec::new();
        let _ = f.take(TAIL_MAX as u64).read_to_end(&mut b);
        tail(&b)
    }

    impl SystemdUnits<Conn> {
        /// The user manager on the session bus.
        pub fn connect(clock: Arc<dyn Clock>) -> Result<Self> {
            let path = unit_run::dbus::bus_path().map_err(fault)?;
            SystemdUnits::new(Conn::connect(&path).map_err(fault)?, clock)
        }

        /// The user manager on the session bus at a start: every answer the connection and its
        /// subscriptions wait for is waited for up to [`START_BUS_BUDGET`], not the call deadline.
        pub fn connect_for_start(clock: Arc<dyn Clock>) -> Result<Self> {
            let path = unit_run::dbus::bus_path().map_err(fault)?;
            Self::connect_for_start_at(
                &path,
                clock,
                START_BUS_BUDGET,
                unit_run::dbus::CALL_DEADLINE,
            )
        }

        /// [`connect_for_start`](Self::connect_for_start) over `path` with its deadlines given;
        /// every call after the build waits `call_deadline`.
        pub fn connect_for_start_at(
            path: &str,
            clock: Arc<dyn Clock>,
            budget: Duration,
            call_deadline: Duration,
        ) -> Result<Self> {
            let began = std::time::Instant::now();
            let conn = Conn::connect_for_start(path, call_deadline, budget).map_err(fault)?;
            let units = SystemdUnits::new(conn, clock)?;
            lock(&units.bus).end_start();
            let waited = began.elapsed();
            if waited > call_deadline {
                eprintln!(
                    "spira-runtime: the user manager's bus answered after {:.1} s",
                    waited.as_secs_f64()
                );
            }
            Ok(units)
        }
    }

    impl<B: Bus> SystemdUnits<B> {
        /// Subscribes to unit signals and job ends, so a run ending after this is a `unit.ran`.
        pub fn new(mut bus: B, clock: Arc<dyn Clock>) -> Result<Self> {
            for rule in MATCH_RULES.iter().chain([JOB_REMOVED_RULE].iter()) {
                bus.call(
                    "org.freedesktop.DBus",
                    "/org/freedesktop/DBus",
                    "org.freedesktop.DBus",
                    "AddMatch",
                    &[s(rule)],
                )
                .map_err(fault)?;
            }
            bus.call(MANAGER, ROOT, MANAGER_IFACE, "Subscribe", &[])
                .map_err(fault)?;
            let since_us = clock.now_ms().saturating_mul(1000);
            let capture_dir = std::env::var_os("XDG_RUNTIME_DIR")
                .filter(|d| !d.is_empty())
                .map(|d| PathBuf::from(d).join("spira-units"));
            Ok(SystemdUnits {
                bus: Mutex::new(bus),
                clock,
                tracker: Mutex::new(Tracker::new(since_us)),
                capture_dir,
                seen: Mutex::default(),
                scopes: Mutex::default(),
                pending: Arc::default(),
                said: Mutex::default(),
            })
        }

        /// Where a scope run's stdout and stderr files go; `$XDG_RUNTIME_DIR/spira-units` unless
        /// set here. With none, `run_scope` is refused.
        pub fn with_capture_dir(mut self, dir: Option<PathBuf>) -> Self {
            self.capture_dir = dir;
            self
        }

        fn unit_path(bus: &mut B, name: &str) -> Result<String> {
            let r = bus
                .call(MANAGER, ROOT, MANAGER_IFACE, "LoadUnit", &[s(name)])
                .map_err(fault)?;
            r.first()
                .and_then(Val::as_str)
                .map(String::from)
                .ok_or_else(|| fault(format!("LoadUnit {name}: no object path")))
        }

        fn unit_call(&self, h: &UnitHandle, member: &str) -> Result<()> {
            let mut bus = lock(&self.bus);
            let path = Self::unit_path(&mut bus, &h.name)?;
            bus.call(MANAGER, &path, UNIT_IFACE, member, &[s("replace")])
                .map_err(fault)
                .map(|_| ())
        }

        fn manager(&self, member: &str, args: &[Arg]) -> Result<Vec<Val>> {
            lock(&self.bus)
                .call(MANAGER, ROOT, MANAGER_IFACE, member, args)
                .map_err(fault)
        }

        /// `ListUnitsByPatterns` rows matching `glob`: (name, active state, object path).
        fn loaded(bus: &mut B, glob: &str) -> Result<Vec<(String, String, String)>> {
            let r = bus
                .call(
                    MANAGER,
                    ROOT,
                    MANAGER_IFACE,
                    "ListUnitsByPatterns",
                    &[names(&[]), names(&[glob])],
                )
                .map_err(fault)?;
            let Some(Val::Arr(rows)) = r.first() else {
                return Err(fault("ListUnitsByPatterns: unexpected reply".into()));
            };
            Ok(rows
                .iter()
                .filter_map(|row| {
                    let f = row.fields()?;
                    Some((
                        f.first()?.as_str()?.to_string(),
                        f.get(3)?.as_str()?.to_string(),
                        f.get(6)?.as_str()?.to_string(),
                    ))
                })
                .collect())
        }

        /// Where a scope run of unit `name` writes its stdout and stderr.
        fn capture_files(&self, name: &str) -> Option<(PathBuf, PathBuf)> {
            let dir = self.capture_dir.as_ref()?;
            Some((
                dir.join(format!("{name}.stdout")),
                dir.join(format!("{name}.stderr")),
            ))
        }

        /// The tails of a scope run's capture files, which go once read. A scope another process
        /// started into the same capture directory is read from there.
        fn output_of(&self, name: &str) -> RanOutput {
            let started_elsewhere = || {
                let (o, e) = self.capture_files(name)?;
                (o.is_file() && e.is_file()).then_some((o, e))
            };
            let Some((o, e)) = lock(&self.scopes).remove(name).or_else(started_elsewhere) else {
                return RanOutput::default();
            };
            let out = RanOutput {
                stdout_tail: Some(read_tail(&o)),
                stderr_tail: Some(read_tail(&e)),
            };
            let _ = std::fs::remove_file(&o);
            let _ = std::fs::remove_file(&e);
            out
        }

        fn output_if(&self, take: bool, name: &str) -> RanOutput {
            if take {
                self.output_of(name)
            } else {
                RanOutput::default()
            }
        }

        /// A `JobRemoved` that is a run's only end: a start that never ran, or a failure of a unit
        /// not seen live and not just closed.
        fn job_end(&self, m: &Msg) -> Option<UnitRan> {
            let (unit, result) = (m.body.get(2)?.as_str()?, m.body.get(3)?.as_str()?);
            if !NEVER_RAN.contains(&result) {
                if !MAYBE_RAN.contains(&result) {
                    return None;
                }
                let path = unit_run::dbus::unit_object_path(unit);
                let mut seen = lock(&self.seen);
                if seen.0.contains(&path) {
                    return None;
                }
                if let Some(i) = seen.1.iter().position(|p| *p == path) {
                    seen.1.remove(i);
                    return None;
                }
            }
            Some(UnitRan {
                handle: UnitHandle::named(unit),
                exit: Exit::Unknown,
                duration_ms: 0,
            })
        }

        fn mark(&self, path: &str, live: bool) {
            let mut seen = lock(&self.seen);
            if live {
                seen.0.insert(path.into());
                seen.1.retain(|p| p != path);
            } else {
                seen.0.remove(path);
                seen.1.push_back(path.into());
                while seen.1.len() > CLOSED_CAP {
                    seen.1.pop_front();
                }
            }
        }
    }

    fn get_all(bus: &mut impl Bus, path: &str, iface: &str) -> Vec<(String, Val)> {
        try_get_all(bus, path, iface).unwrap_or_default()
    }

    fn try_get_all(
        bus: &mut impl Bus,
        path: &str,
        iface: &str,
    ) -> std::result::Result<Vec<(String, Val)>, String> {
        bus.call(MANAGER, path, PROPS, "GetAll", &[Arg::S(iface.into())])
            .map(|b| b.first().map(Val::dict).unwrap_or_default())
    }

    fn find<'a>(d: &'a [(String, Val)], k: &str) -> Option<&'a Val> {
        d.iter().find(|(n, _)| n == k).map(|(_, v)| v)
    }

    /// [`get_all`], keeping a missing reply apart from a unit that states nothing.
    fn answered_all(bus: &mut impl Bus, path: &str, iface: &str) -> Result<Vec<(String, Val)>> {
        match try_get_all(bus, path, iface) {
            Err(e) if super::unanswered(&e) => Err(fault(e)),
            got => Ok(got.unwrap_or_default()),
        }
    }

    /// A start that was sent and not yet answered is still in the manager's queue and will be
    /// carried out: the unit's own facts say how it went.
    fn sent(name: &str, got: Result<Vec<Val>>) -> Result<()> {
        match got {
            Err(e) if super::unanswered(&e.0) => {
                eprintln!("{name}: start sent, no reply yet: {}", e.0);
                Ok(())
            }
            got => got.map(drop),
        }
    }

    /// The facts a unit's `Unit` and `Service` property sets state.
    pub(super) fn facts_from(unit: &[(String, Val)], service: &[(String, Val)]) -> UnitFacts {
        if find(unit, "LoadState")
            .and_then(Val::as_str)
            .is_none_or(|l| l == "not-found")
        {
            return UnitFacts::absent();
        }
        let state = find(unit, "ActiveState")
            .and_then(Val::as_str)
            .map_or(UnitState::Inactive, super::state_of_word);
        let code = find(service, "ExecMainCode").and_then(Val::as_i64);
        let status = find(service, "ExecMainStatus")
            .and_then(Val::as_i64)
            .and_then(|v| i32::try_from(v).ok());
        let exit = match (code, status) {
            (Some(1), Some(st)) => Some(Exit::Code(st)),
            (Some(2 | 3), Some(st)) => Some(Exit::Signal(st)),
            (Some(c), _) if c > 0 => Some(Exit::Unknown),
            _ => None,
        };
        let main_pid = find(service, "MainPID")
            .and_then(Val::as_u64)
            .and_then(|p| u32::try_from(p).ok())
            .filter(|p| *p != 0);
        let since_ms = find(unit, "StateChangeTimestamp")
            .and_then(Val::as_u64)
            .filter(|u| *u != 0)
            .map(|u| u / 1000);
        UnitFacts {
            state,
            main_pid,
            exit,
            since_ms,
        }
    }

    fn usec_ms(v: Option<&Val>) -> Option<u64> {
        v.and_then(Val::as_u64)
            .filter(|u| *u != 0 && *u != u64::MAX)
            .map(|u| u / 1000)
    }

    /// The detail a unit's `Unit` and type-specific property sets state.
    pub(super) fn detail_from(
        name: &str,
        unit: &[(String, Val)],
        ty: &[(String, Val)],
    ) -> UnitDetail {
        let f = facts_from(unit, ty);
        let text = |d: &[(String, Val)], k: &str| {
            find(d, k)
                .and_then(Val::as_str)
                .filter(|s| !s.is_empty())
                .map(String::from)
        };
        UnitDetail {
            name: name.into(),
            state: f.state,
            exit: f.exit,
            since_ms: f.since_ms,
            load_state: text(unit, "LoadState"),
            unit_file_state: text(unit, "UnitFileState"),
            active_state: text(unit, "ActiveState"),
            sub_state: text(unit, "SubState"),
            result: text(ty, "Result"),
            main_pid: f.main_pid,
            n_restarts: find(ty, "NRestarts")
                .and_then(Val::as_u64)
                .and_then(|n| u32::try_from(n).ok()),
            invocation_id: find(unit, "InvocationID")
                .and_then(Val::as_bytes)
                .filter(|b| b.iter().any(|x| *x != 0))
                .map(|b| b.iter().map(|x| format!("{x:02x}")).collect()),
            exec_main_start_ms: usec_ms(find(ty, "ExecMainStartTimestamp")),
            control_group: text(ty, "ControlGroup"),
            environment: strings_of(find(ty, "Environment")),
        }
    }

    fn strings_of(v: Option<&Val>) -> Vec<String> {
        match v {
            Some(Val::Var(inner)) => strings_of(Some(inner)),
            Some(Val::Arr(items)) => items
                .iter()
                .filter_map(|i| i.as_str().map(String::from))
                .collect(),
            _ => Vec::new(),
        }
    }

    fn change_of(unit: &str, d: &[(String, Val)]) -> UnitChange {
        UnitChange {
            unit: unit.into(),
            invocation: find(d, "InvocationID").and_then(Val::as_bytes).map(|b| {
                match b.iter().any(|x| *x != 0) {
                    true => b.iter().map(|x| format!("{x:02x}")).collect(),
                    false => String::new(),
                }
            }),
            active: find(d, "ActiveState")
                .and_then(Val::as_str)
                .map(String::from),
        }
    }

    /// The user manager's property changes, for a caller that waits on one unit's invocation:
    /// opened once, so every change after it is read in order.
    pub struct UnitWatch<B: Bus = Conn> {
        bus: B,
    }

    impl UnitWatch<Conn> {
        pub fn open() -> std::result::Result<Self, String> {
            let path = unit_run::dbus::bus_path()?;
            Self::over(Conn::connect_waiting(&path, super::MAX_UNIT_WAIT)?)
        }
    }

    /// `TimeoutStopUSec` from a `Service` property set; `None` for infinity.
    fn stop_bound_of(d: &[(String, Val)]) -> std::result::Result<Option<Duration>, String> {
        find(d, "TimeoutStopUSec")
            .and_then(Val::as_u64)
            .map(|us| (us != u64::MAX).then(|| Duration::from_micros(us)))
            .ok_or_else(|| "the manager states no TimeoutStopUSec".to_string())
    }

    impl<B: Bus> UnitWatch<B> {
        pub fn over(mut bus: B) -> std::result::Result<Self, String> {
            bus.call(
                "org.freedesktop.DBus",
                "/org/freedesktop/DBus",
                "org.freedesktop.DBus",
                "AddMatch",
                &[s(MATCH_RULES[0])],
            )?;
            bus.call(MANAGER, ROOT, MANAGER_IFACE, "Subscribe", &[])?;
            Ok(UnitWatch { bus })
        }

        /// Runs one read of a unit under a single call deadline, however many calls it makes.
        fn bounded<T>(
            &mut self,
            read: impl FnOnce(&mut B) -> std::result::Result<T, String>,
        ) -> std::result::Result<T, String> {
            self.bus.bound(Some(super::MAX_UNIT_WAIT));
            let got = read(&mut self.bus);
            self.bus.bound(None);
            got
        }

        fn path_of(bus: &mut B, unit: &str) -> std::result::Result<String, String> {
            SystemdUnits::<B>::unit_path(bus, unit).map_err(|e| e.to_string())
        }

        /// The unit's invocation and `ActiveState` now.
        pub fn read(&mut self, unit: &str) -> std::result::Result<UnitChange, String> {
            self.bounded(|bus| {
                let path = Self::path_of(bus, unit)?;
                let seen = change_of(unit, &try_get_all(bus, &path, UNIT_IFACE)?);
                match seen.active {
                    Some(_) => Ok(seen),
                    None => Err(format!("{unit}: the manager states no ActiveState")),
                }
            })
        }

        /// The unit's `ActiveState`, `Result` and `Type` now; `None` when the manager states no
        /// such unit.
        pub fn state(&mut self, unit: &str) -> std::result::Result<Option<ShownState>, String> {
            self.bounded(|bus| {
                let path = match Self::path_of(bus, unit) {
                    Err(e) if e.ends_with("org.freedesktop.systemd1.NoSuchUnit") => {
                        return Ok(None)
                    }
                    path => path?,
                };
                let of_unit = try_get_all(bus, &path, UNIT_IFACE)?;
                let text = |d: &[(String, Val)], k: &str| {
                    find(d, k)
                        .and_then(Val::as_str)
                        .map(String::from)
                        .ok_or_else(|| format!("{unit}: the manager states no {k}"))
                };
                if find(&of_unit, "LoadState").and_then(Val::as_str) == Some("not-found") {
                    return Ok(None);
                }
                let active = text(&of_unit, "ActiveState")?;
                let of_type = try_get_all(bus, &path, &type_iface(unit))?;
                let (result, kind) = if unit.ends_with(".service") {
                    (text(&of_type, "Result")?, text(&of_type, "Type")?)
                } else {
                    let stated = |k: &str| text(&of_type, k).unwrap_or_default();
                    (stated("Result"), stated("Type"))
                };
                Ok(Some(ShownState {
                    active,
                    result,
                    kind,
                }))
            })
        }

        /// `TimeoutStopUSec`; `None` for infinity.
        pub fn stop_bound(&mut self, unit: &str) -> std::result::Result<Option<Duration>, String> {
            self.bounded(|bus| {
                let path = Self::path_of(bus, unit)?;
                stop_bound_of(&try_get_all(bus, &path, SERVICE_IFACE)?)
                    .map_err(|e| format!("{unit}: {e}"))
            })
        }

        /// The next change to a unit's state or invocation, waiting up to `wait`.
        pub fn next(&mut self, wait: Duration) -> std::result::Result<Option<UnitChange>, String> {
            let deadline = std::time::Instant::now() + wait;
            loop {
                let left = deadline.saturating_duration_since(std::time::Instant::now());
                let Some(m) = self.bus.next_signal(left)? else {
                    return Ok(None);
                };
                let Some((path, _, props)) = changed(&m) else {
                    continue;
                };
                let Some(unit) = unit_run::watch::unit_name(&path) else {
                    continue;
                };
                let change = change_of(&unit, &props);
                if change.invocation.is_some() || change.active.is_some() {
                    return Ok(Some(change));
                }
            }
        }
    }

    fn live_invocation(d: &[(String, Val)]) -> bool {
        find(d, "InvocationID")
            .and_then(Val::as_bytes)
            .is_some_and(|b| b.iter().any(|x| *x != 0))
    }

    impl<B: Bus> Units for SystemdUnits<B> {
        fn start(&self, spec: &UnitSpec) -> Result<UnitHandle> {
            self.start_with(spec, &UnitProps::default())
        }

        fn start_with(&self, spec: &UnitSpec, props: &UnitProps) -> Result<UnitHandle> {
            let args = start_transient_args_with(spec, props)?;
            let h = UnitHandle::of(&spec.task, &spec.key)?;
            sent(&h.name, self.manager("StartTransientUnit", &args))?;
            Ok(h)
        }

        fn stop(&self, h: &UnitHandle) -> Result<()> {
            self.unit_call(h, "Stop")
        }

        fn restart(&self, h: &UnitHandle) -> Result<()> {
            self.unit_call(h, "Restart")
        }

        fn facts(&self, h: &UnitHandle) -> Result<UnitFacts> {
            self.detail(h).map(|d| d.facts())
        }

        fn detail(&self, h: &UnitHandle) -> Result<UnitDetail> {
            let mut bus = lock(&self.bus);
            let path = Self::unit_path(&mut bus, &h.name)?;
            let unit = answered_all(&mut *bus, &path, UNIT_IFACE)?;
            let ty = answered_all(&mut *bus, &path, &type_iface(&h.name))?;
            Ok(detail_from(&h.name, &unit, &ty))
        }

        /// Loaded units read back one by one, then unit files the manager has not loaded, which
        /// are inactive by definition.
        fn list(&self, glob: &str) -> Result<Vec<UnitDetail>> {
            let mut bus = lock(&self.bus);
            let mut out = BTreeMap::new();
            for (name, _, path) in Self::loaded(&mut bus, glob)? {
                let unit = answered_all(&mut *bus, &path, UNIT_IFACE)?;
                let ty = answered_all(&mut *bus, &path, &type_iface(&name))?;
                out.insert(name.clone(), detail_from(&name, &unit, &ty));
            }
            let files = bus
                .call(
                    MANAGER,
                    ROOT,
                    MANAGER_IFACE,
                    "ListUnitFilesByPatterns",
                    &[names(&[]), names(&[glob])],
                )
                .map_err(fault)?;
            let Some(Val::Arr(rows)) = files.first() else {
                return Err(fault("ListUnitFilesByPatterns: unexpected reply".into()));
            };
            for row in rows {
                let Some([path, state]) = row.fields() else {
                    continue;
                };
                let (Some(path), Some(state)) = (path.as_str(), state.as_str()) else {
                    continue;
                };
                let name = path.rsplit('/').next().unwrap_or(path).to_string();
                out.entry(name.clone()).or_insert_with(|| UnitDetail {
                    name,
                    state: UnitState::Inactive,
                    unit_file_state: Some(state.into()),
                    active_state: Some("inactive".into()),
                    sub_state: Some("dead".into()),
                    ..UnitDetail::default()
                });
            }
            Ok(out.into_values().collect())
        }

        fn live_states(&self, glob: &str) -> Result<Vec<(String, UnitState)>> {
            let rows = Self::loaded(&mut lock(&self.bus), glob)?;
            let mut out: Vec<_> = rows
                .into_iter()
                .map(|(name, active, _)| (name, super::state_of_word(&active)))
                .collect();
            out.sort_by(|a, b| a.0.cmp(&b.0));
            Ok(out)
        }

        /// Loaded timers only, as `list-timers --all` shows them.
        fn timers(&self, glob: &str) -> Result<Vec<TimerFacts>> {
            let mut bus = lock(&self.bus);
            let mut out = Vec::new();
            for (name, active, path) in Self::loaded(&mut bus, glob)? {
                if !name.ends_with(".timer") {
                    continue;
                }
                let t = get_all(&mut *bus, &path, TIMER_IFACE);
                out.push(TimerFacts {
                    unit: find(&t, "Unit")
                        .and_then(Val::as_str)
                        .filter(|u| !u.is_empty())
                        .map(String::from),
                    active_state: Some(active),
                    next_elapse_ms: usec_ms(find(&t, "NextElapseUSecRealtime")),
                    next_elapse_monotonic_ms: usec_ms(find(&t, "NextElapseUSecMonotonic")),
                    last_trigger_ms: usec_ms(find(&t, "LastTriggerUSec")),
                    name,
                });
            }
            out.sort_by(|a, b| a.name.cmp(&b.name));
            Ok(out)
        }

        fn start_installed(&self, h: &UnitHandle) -> Result<()> {
            self.manager("StartUnit", &[s(&h.name), s("replace")])
                .map(|_| ())
        }

        fn enable(&self, h: &UnitHandle) -> Result<()> {
            self.manager(
                "EnableUnitFiles",
                &[names(&[&h.name]), Arg::B(false), Arg::B(false)],
            )?;
            self.manager("Reload", &[]).map(|_| ())
        }

        fn disable(&self, h: &UnitHandle) -> Result<()> {
            self.manager("DisableUnitFiles", &[names(&[&h.name]), Arg::B(false)])?;
            self.manager("Reload", &[]).map(|_| ())
        }

        fn reset_failed(&self, h: &UnitHandle) -> Result<()> {
            self.manager("ResetFailedUnit", &[s(&h.name)]).map(|_| ())
        }

        fn processes(&self, h: &UnitHandle) -> Result<Vec<UnitProcess>> {
            let group = {
                let mut bus = lock(&self.bus);
                let path = Self::unit_path(&mut bus, &h.name)?;
                let props = answered_all(&mut *bus, &path, &type_iface(&h.name))?;
                find(&props, "ControlGroup")
                    .and_then(Val::as_str)
                    .filter(|g| !g.is_empty())
                    .map(String::from)
            };
            let Some(group) = group else {
                return Ok(vec![]);
            };
            let dir = std::path::Path::new(system_paths::SYS_FS_CGROUP)
                .join(group.trim_start_matches('/'));
            let text = match std::fs::read_to_string(dir.join("cgroup.procs")) {
                Ok(t) => t,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(vec![]),
                Err(e) => return Err(RuntimeError::new(format!("{}: {e}", dir.display()))),
            };
            Ok(text
                .lines()
                .filter_map(|l| l.trim().parse::<u32>().ok())
                .filter_map(|pid| {
                    let comm =
                        std::fs::read_to_string(format!("{}/{pid}/comm", system_paths::PROC))
                            .ok()?;
                    Some(UnitProcess {
                        pid,
                        comm: comm.trim().to_string(),
                    })
                })
                .collect())
        }

        /// A transient service whose stdout and stderr go to two fresh files in the capture
        /// directory; its `unit.ran` carries their tails and removes them.
        fn run_scope(&self, spec: &ScopeSpec) -> Result<ScopeHandle> {
            let h = UnitHandle::of(&spec.unit.task, &spec.unit.key)?;
            let dir = self.capture_dir.as_ref().ok_or_else(|| {
                RuntimeError::refused(format!(
                    "cannot capture {}: neither XDG_RUNTIME_DIR nor a capture directory is set",
                    h.name
                ))
            })?;
            std::fs::create_dir_all(dir)
                .map_err(|e| RuntimeError::new(format!("{}: {e}", dir.display())))?;
            let (o, e) = self.capture_files(&h.name).unwrap_or_default();
            for p in [&o, &e] {
                std::fs::File::create(p)
                    .map_err(|err| RuntimeError::new(format!("{}: {err}", p.display())))?;
            }
            // Registered before the start, so an end read on another thread finds its files.
            lock(&self.scopes).insert(h.name.clone(), (o.clone(), e.clone()));
            let started = scope_args(spec, &o, &e)
                .and_then(|args| sent(&h.name, self.manager("StartTransientUnit", &args)));
            if let Err(err) = started {
                lock(&self.scopes).remove(&h.name);
                let _ = std::fs::remove_file(&o);
                let _ = std::fs::remove_file(&e);
                return Err(err);
            }
            Ok(ScopeHandle { unit: h })
        }
    }

    /// A PropertiesChanged signal's object path, interface and changed properties.
    type Changed = (String, String, Vec<(String, Val)>);

    fn changed(m: &Msg) -> Option<Changed> {
        if m.kind != SIGNAL || m.member.as_deref() != Some("PropertiesChanged") {
            return None;
        }
        Some((
            m.path.clone()?,
            m.body.first()?.as_str()?.to_string(),
            m.body.get(1)?.dict(),
        ))
    }

    /// Whether a `NameOwnerChanged` names a manager to subscribe to, not one that went away.
    fn has_new_owner(m: &Msg) -> bool {
        m.body
            .get(2)
            .and_then(Val::as_str)
            .is_some_and(|new| !new.is_empty())
    }

    impl<B: Bus> UnitChanges for SystemdUnits<B> {
        fn follow_changes(&self) -> Result<BusWake> {
            for rule in FILE_RULES {
                lock(&self.bus)
                    .call(
                        "org.freedesktop.DBus",
                        "/org/freedesktop/DBus",
                        "org.freedesktop.DBus",
                        "AddMatch",
                        &[s(rule)],
                    )
                    .map_err(fault)?;
            }
            match self.wake()? {
                Some(Wake::Bus(wake)) => Ok(wake),
                _ => Err(fault("no wake for the bus connection".into())),
            }
        }

        fn drain_changes(&self) -> Result<bool> {
            self.drain_matching(&|_| true)
        }

        fn drain_matching(&self, wanted: &dyn Fn(&str) -> bool) -> Result<bool> {
            let mut bus = lock(&self.bus);
            let mut said = lock(&self.said);
            let mut changed = false;
            while let Some(m) = bus.next_signal(Duration::ZERO).map_err(fault)? {
                changed |= match m.member.as_deref() {
                    Some("NameOwnerChanged") => {
                        if has_new_owner(&m) {
                            bus.call(MANAGER, ROOT, MANAGER_IFACE, "Subscribe", &[])
                                .map_err(fault)?;
                        }
                        said.clear();
                        true
                    }
                    Some("UnitFilesChanged" | "Reloading") => true,
                    Some("JobRemoved") => m
                        .body
                        .get(2)
                        .and_then(Val::as_str)
                        .is_some_and(|n| service_or_timer(n) && wanted(n)),
                    Some("PropertiesChanged") => {
                        let ours = m
                            .path
                            .as_deref()
                            .and_then(unit_run::watch::unit_name)
                            .is_some_and(|n| wanted(&n));
                        // Heard either way, so a later repeat is still a repeat.
                        news(&mut said, &m) && ours
                    }
                    _ => false,
                };
            }
            Ok(changed)
        }
    }

    impl<B: Bus> UnitCompletions for SystemdUnits<B> {
        fn kind(&self) -> &'static str {
            "systemd"
        }

        fn wake(&self) -> Result<Option<Wake>> {
            let mut bus = lock(&self.bus);
            let fd = bus.try_clone_fd().map_err(fault)?;
            let pending = self.pending.clone();
            let notify = pending.clone();
            bus.on_pending(Arc::new(move || notify.notify_one()));
            Ok(Some(Wake::Bus(BusWake { fd, pending })))
        }

        fn follow(&self, names: &[String]) -> Result<()> {
            let mut bus = lock(&self.bus);
            let mut t = lock(&self.tracker);
            for name in names {
                let path = Self::unit_path(&mut bus, name)?;
                let ty = type_iface(name);
                let (unit, props) = (
                    get_all(&mut *bus, &path, UNIT_IFACE),
                    get_all(&mut *bus, &path, &ty),
                );
                t.apply(&path, UNIT_IFACE, &unit, false);
                t.apply(&path, &ty, &props, false);
                t.adopt(&path);
                self.mark(&path, true);
            }
            Ok(())
        }

        fn following(&self) -> Result<Vec<String>> {
            Ok(lock(&self.seen)
                .0
                .iter()
                .filter_map(|p| unit_run::watch::unit_name(p))
                .collect())
        }

        fn ran(&self) -> Result<Vec<UnitRan>> {
            let ends = self.drain(false, true)?;
            Ok(ends.into_iter().map(|(r, _)| r).collect())
        }

        /// A held lock, a failed read, or a signal that ends a run, starts one not yet read, or
        /// needs a call: each is left for `ended`.
        fn settled(&self) -> bool {
            let (Ok(mut bus), Ok(mut t), Ok(said)) = (
                self.bus.try_lock(),
                self.tracker.try_lock(),
                self.said.try_lock(),
            ) else {
                return false;
            };
            for _ in 0..SETTLE_MAX {
                let m = match bus.next_signal(Duration::ZERO) {
                    Ok(Some(m)) => m,
                    Ok(None) => return true,
                    Err(_) => return false,
                };
                let needs_ended = match m.member.as_deref() {
                    Some("NameOwnerChanged") => true,
                    Some("JobRemoved") => self.job_end(&m).is_some(),
                    _ => changed(&m).is_some_and(|(path, iface, props)| {
                        match t.apply(&path, &iface, &props, true) {
                            Next::Nothing => false,
                            Next::Snapshot(_) => !repeats(&said, &m),
                            Next::Close(_) => true,
                        }
                    }),
                };
                if needs_ended {
                    bus.unread(m);
                    return false;
                }
            }
            false
        }

        /// Every unit's end, a task's or an installed one's: a run closed by its properties, or a
        /// start job that ended without one.
        fn ended(&self) -> Drained {
            self.drain(true, true)
        }

        fn held(&self) -> Drained {
            self.drain(true, false)
        }
    }

    impl<B: Bus> SystemdUnits<B> {
        /// The ends the bus has said. Only a drain that `take`s their output reads and removes the
        /// capture files, so a reader that discards output leaves them to the one that routes it.
        fn drain(&self, take: bool, subscribe: bool) -> Drained {
            let mut out = Vec::new();
            match self.drain_into(&mut out, take, subscribe) {
                Ok(()) => Ok(out),
                Err(error) => Err(DrainFailed { ends: out, error }),
            }
        }

        fn drain_into(
            &self,
            out: &mut Vec<(UnitRan, RanOutput)>,
            take: bool,
            subscribe: bool,
        ) -> Result<()> {
            let mut bus = lock(&self.bus);
            let mut t = lock(&self.tracker);
            let mut said = lock(&self.said);
            while let Some(m) = bus
                .next_signal(Duration::ZERO)
                .map_err(|e| fault(format!("reading a signal: {e}")))?
            {
                match m.member.as_deref() {
                    Some("NameOwnerChanged") => {
                        if subscribe && has_new_owner(&m) {
                            bus.call(MANAGER, ROOT, MANAGER_IFACE, "Subscribe", &[])
                                .map_err(|e| {
                                    let why = e.strip_prefix("Subscribe: ").unwrap_or(&e);
                                    fault(format!("Subscribe: {why}"))
                                })?;
                        }
                        continue;
                    }
                    Some("JobRemoved") => {
                        if let Some(r) = self.job_end(&m) {
                            let o = self.output_if(take, &r.handle.name);
                            out.push((r, o));
                        }
                        continue;
                    }
                    _ => {}
                }
                let Some((path, iface, props)) = changed(&m) else {
                    continue;
                };
                let close = match t.apply(&path, &iface, &props, true) {
                    Next::Nothing => continue,
                    // Its properties were read when it first said this.
                    Next::Snapshot(_) if !heard(&mut said, &m) => continue,
                    Next::Snapshot(_) => false,
                    Next::Close(_) => {
                        said.retain(|(p, _), _| *p != path);
                        true
                    }
                };
                self.mark(&path, !close);
                let unit = get_all(&mut *bus, &path, UNIT_IFACE);
                if live_invocation(&unit) {
                    let ty = unit_run::watch::unit_name(&path)
                        .map_or_else(|| SERVICE_IFACE.to_string(), |n| type_iface(&n));
                    t.apply(&path, UNIT_IFACE, &unit, false);
                    t.apply(&path, &ty, &get_all(&mut *bus, &path, &ty), false);
                }
                if !close {
                    continue;
                }
                let Some(r) = t.finish(&path, self.clock.now_ms().saturating_mul(1000)) else {
                    continue;
                };
                let exit = match (
                    r.exit_code.as_deref(),
                    r.exit_status.and_then(|s| i32::try_from(s).ok()),
                ) {
                    (Some("exited"), Some(st)) => Exit::Code(st),
                    (Some("killed" | "dumped"), Some(st)) => Exit::Signal(st),
                    _ if r.result == "success" => Exit::Code(0),
                    _ => Exit::Unknown,
                };
                let duration_ms = r
                    .started_us
                    .map_or(0, |s| r.ended_us.saturating_sub(s) / 1000);
                let o = self.output_if(take, &r.unit);
                out.push((
                    UnitRan {
                        handle: UnitHandle::named(&r.unit),
                        exit,
                        duration_ms,
                    },
                    o,
                ));
            }
            Ok(())
        }
    }
}

/// The user manager over the session bus.
#[cfg(target_os = "linux")]
pub type SessionUnits = SystemdUnits<unit_run::dbus::Conn>;

/// The user's launchd.
#[cfg(target_os = "macos")]
pub type SessionUnits = crate::launchd::LaunchdUnits;

// ---------------------------------------------------------------------------------------------
// Selection by config: the double other crates' tests run against.

/// The config key that picks the backend, registered in `spira/conf.d/SPIRA_UNITS` as required
/// (the shipped default is `systemd`). `spira-runtime` reads it through the config door, in its
/// `Settings`, and hands it to [`from_value`]; [`from_env`] reads the process environment. Values: `scripted`,
/// `process`, `cli`, and the platform's own manager, [`SESSION`]; any other is refused. A test that
/// hands [`from_value`] no value gets systemd on Linux and child processes elsewhere.
pub const UNITS_KEY: &str = "SPIRA_UNITS";

/// The value of [`UNITS_KEY`] that names this platform's own manager.
#[cfg(target_os = "linux")]
pub const SESSION: &str = "systemd";
#[cfg(target_os = "macos")]
pub const SESSION: &str = "launchd";

/// The backend a process runs against, with both faces of it.
pub enum Backend {
    Scripted(Arc<ScriptedUnits>),
    Process(Arc<ProcessUnits>),
    Systemctl(Arc<crate::systemctl::SystemctlUnits>),
    Session(Arc<SessionUnits>),
}

impl Backend {
    pub fn units(&self) -> Arc<dyn Units> {
        match self {
            Backend::Scripted(u) => u.clone(),
            Backend::Process(u) => u.clone(),
            Backend::Systemctl(u) => u.clone(),
            Backend::Session(u) => u.clone(),
        }
    }

    /// The manager's signals of unit changes; `None` for a backend that sends none.
    pub fn changes(&self) -> Option<Arc<dyn UnitChanges>> {
        match self {
            Backend::Session(u) => Some(u.clone()),
            _ => None,
        }
    }

    pub fn completions(&self) -> Arc<dyn UnitCompletions> {
        match self {
            Backend::Scripted(u) => u.clone(),
            Backend::Process(u) => u.clone(),
            Backend::Systemctl(u) => u.clone(),
            Backend::Session(u) => u.clone(),
        }
    }

    /// The scripted backend, for a test to script.
    pub fn scripted(&self) -> Option<Arc<ScriptedUnits>> {
        match self {
            Backend::Scripted(u) => Some(u.clone()),
            _ => None,
        }
    }

    pub fn kind(&self) -> &'static str {
        match self {
            Backend::Scripted(_) => "scripted",
            Backend::Process(_) => "process",
            Backend::Systemctl(_) => "cli",
            Backend::Session(_) => SESSION,
        }
    }
}

/// The backend [`UNITS_KEY`] names in this process's environment.
pub fn from_env(clock: Arc<dyn AlarmClock>) -> Result<Backend> {
    from_value(clock, std::env::var(UNITS_KEY).ok().as_deref())
}

/// The backend a host tool reads units through. A `SPIRA_SYSTEMCTL` override (a wrapper or a
/// test stub) outranks the default `systemd`, which would otherwise bypass it onto the live
/// user manager; `scripted` and `process` are chosen deliberately and stand.
pub fn for_host(
    clock: Arc<dyn AlarmClock>,
    units: Option<&str>,
    systemctl: Option<&str>,
) -> Result<Backend> {
    let overridden = systemctl.is_some_and(|p| !p.trim().is_empty());
    let value = match units.map(str::trim).filter(|v| !v.is_empty()) {
        None | Some(SESSION | "systemd") if overridden => Some("cli"),
        None => Some(SESSION),
        other => other,
    };
    match (value, systemctl.map(str::trim).filter(|p| !p.is_empty())) {
        (Some("cli"), Some(program)) => Ok(Backend::Systemctl(Arc::new(
            crate::systemctl::SystemctlUnits::new(program),
        ))),
        _ => from_value(clock, value),
    }
}

/// The manager of the units every one of Spira's programs shares. [`ProcessUnits`] is not one:
/// each process holds its own, so a program asking it about another's unit would be told that
/// nothing runs.
pub fn session(clock: Arc<dyn AlarmClock>) -> Result<Arc<dyn Units>> {
    Ok(Arc::new(connect(clock)?))
}

/// [`session`] with every face of it.
pub fn connect(clock: Arc<dyn Clock>) -> Result<SessionUnits> {
    SessionUnits::connect(clock)
}

#[cfg(target_os = "linux")]
fn connect_for_start(clock: Arc<dyn Clock>) -> Result<SessionUnits> {
    SessionUnits::connect_for_start(clock)
}

#[cfg(target_os = "macos")]
fn connect_for_start(clock: Arc<dyn Clock>) -> Result<SessionUnits> {
    connect(clock)
}

/// What names the unit `pid` runs in, for [`dwarf_units_in_cgroup`] or a search for a unit's name:
/// its cgroup path.
#[cfg(target_os = "linux")]
pub fn cgroup_of(pid: u32) -> String {
    let f = std::path::Path::new(system_paths::PROC).join(format!("{pid}/cgroup"));
    std::fs::read_to_string(f).unwrap_or_default()
}

/// What names the unit `pid` runs in, for [`dwarf_units_in_cgroup`] or a search for a unit's name.
#[cfg(target_os = "macos")]
pub fn cgroup_of(pid: u32) -> String {
    crate::launchd::unit_of(pid).unwrap_or_default()
}

/// A backend that could not be opened: every read says why, so a probe reports "unknown"
/// rather than an all-clear.
struct Unreachable(String);

impl Unreachable {
    fn err<T>(&self) -> Result<T> {
        Err(RuntimeError::new(self.0.clone()))
    }
}

impl Units for Unreachable {
    fn start(&self, _: &UnitSpec) -> Result<UnitHandle> {
        self.err()
    }
    fn stop(&self, _: &UnitHandle) -> Result<()> {
        self.err()
    }
    fn restart(&self, _: &UnitHandle) -> Result<()> {
        self.err()
    }
    fn facts(&self, _: &UnitHandle) -> Result<UnitFacts> {
        self.err()
    }
    fn list(&self, _: &str) -> Result<Vec<UnitDetail>> {
        self.err()
    }
}

/// A manager that answers every read with `why`.
pub fn unreachable(why: &str) -> Arc<dyn Units> {
    Arc::new(Unreachable(why.into()))
}

/// The unit manager a host tool reads: [`for_host`] over this process's `SPIRA_UNITS` and the
/// caller's `SPIRA_SYSTEMCTL` override, or [`unreachable`] naming why it could not be opened.
pub fn host(systemctl: Option<&str>) -> Arc<dyn Units> {
    match for_host(
        Arc::new(crate::ports::WallClock),
        std::env::var(UNITS_KEY).ok().as_deref(),
        systemctl,
    ) {
        Ok(backend) => backend.units(),
        Err(e) => unreachable(&format!("unit manager unreachable: {e}")),
    }
}

/// The backend `value` names; see [`UNITS_KEY`]. An unknown value is refused, naming it.
pub fn from_value(clock: Arc<dyn AlarmClock>, value: Option<&str>) -> Result<Backend> {
    backend(clock, value, false)
}

/// [`from_value`] for the runtime's own start: a `systemd` backend waits for the bus up to
/// [`START_BUS_BUDGET`].
pub fn from_value_for_start(clock: Arc<dyn AlarmClock>, value: Option<&str>) -> Result<Backend> {
    backend(clock, value, true)
}

fn backend(clock: Arc<dyn AlarmClock>, value: Option<&str>, start: bool) -> Result<Backend> {
    match value.map(str::trim).filter(|v| !v.is_empty()) {
        Some("scripted") => Ok(Backend::Scripted(Arc::new(ScriptedUnits::new(clock)))),
        Some("process") => Ok(Backend::Process(Arc::new(ProcessUnits::new(clock)))),
        Some("cli") => Ok(Backend::Systemctl(Arc::new(
            crate::systemctl::SystemctlUnits::system(),
        ))),
        Some(SESSION) => Ok(Backend::Session(Arc::new(if start {
            connect_for_start(clock)?
        } else {
            connect(clock)?
        }))),
        #[cfg(target_os = "linux")]
        None => backend(clock, Some(SESSION), start),
        #[cfg(not(target_os = "linux"))]
        None => Ok(Backend::Process(Arc::new(ProcessUnits::new(clock)))),
        Some(other) => Err(RuntimeError::refused(format!(
            "{UNITS_KEY}={other}: not one of scripted, process, cli, {SESSION}"
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ports::VirtualClock;

    #[test_id(t0tl7ar)]
    #[test]
    fn run_flags_render_every_field_under_the_names_names_gives() {
        let p = UnitProps {
            start_timeout_ms: Some(3_600_000),
            runtime_max_ms: Some(1500),
            io_class: Some("idle".into()),
            io_weight: Some(10),
            nice: Some(-5),
            cpu_quota_pct: Some(200),
            cpu_weight: Some(20),
            memory_max_bytes: Some(1024),
            exec_stop_post: vec![vec!["true".into(), "x".into()]],
            output_append: Some(PathBuf::from("o/log")),
        };
        let flags = p.run_flags().unwrap();
        assert_eq!(
            flags,
            [
                "--property=TimeoutStartSec=3600",
                "--property=RuntimeMaxSec=1500ms",
                "--property=IOSchedulingClass=idle",
                "--property=IOWeight=10",
                "--property=Nice=-5",
                "--property=CPUQuota=200%",
                "--property=CPUWeight=20",
                "--property=MemoryMax=1024",
                "--property=ExecStopPost=true x",
                "--property=StandardOutput=append:o/log",
                "--property=StandardError=append:o/log",
            ]
        );
        let named: BTreeSet<&str> = flags
            .iter()
            .map(|f| f["--property=".len()..].split('=').next().unwrap())
            .collect();
        let mut want: BTreeSet<&str> = p.names().into_iter().collect();
        want.insert("StandardError");
        assert_eq!(named, want);
        assert!(UnitProps::default().run_flags().unwrap().is_empty());
        assert!(UnitProps {
            io_class: Some("fast".into()),
            ..UnitProps::default()
        }
        .run_flags()
        .is_err());
    }

    #[test_id(tt9dl3f)]
    #[test]
    fn dwarf_props_carry_the_calls_properties_and_refuse_a_timeout_that_is_not_seconds() {
        let p = dwarf_props("3600", 20).unwrap();
        assert_eq!(
            p,
            UnitProps {
                cpu_weight: Some(20),
                ..UnitProps::default()
            }
        );
        assert!(dwarf_props("soon", 20).is_err());
    }

    #[test_id(tlavcge)]
    #[test]
    fn a_dwarf_unit_starts_under_the_build_cpu_weight() {
        let p = dwarf_props("3600", 37).unwrap();
        assert_eq!(p.cpu_weight, Some(37));
        assert!(p
            .run_flags()
            .unwrap()
            .contains(&"--property=CPUWeight=37".to_string()));
        let u = ScriptedUnits::new(Arc::new(VirtualClock::new(0)));
        let unit = UnitSpec {
            task: "t".into(),
            key: "k".into(),
            argv: vec!["x".into()],
            env: vec![],
            cwd: None,
        };
        u.script("t", 1000, Exit::Code(0));
        let h = u.start_with(&unit, &p).unwrap();
        assert_eq!(u.props(&h.name).cpu_weight, Some(37));
    }

    fn spec(task: &str, key: &str, argv: &[&str]) -> UnitSpec {
        UnitSpec {
            task: task.into(),
            key: key.into(),
            argv: argv.iter().map(|s| s.to_string()).collect(),
            env: vec![],
            cwd: None,
        }
    }

    #[test_id(ttkzk8s)]
    #[test]
    fn an_unreachable_manager_fails_every_read() {
        let u = unreachable("no bus");
        assert!(u.detail(&UnitHandle::named("a.service")).is_err());
        assert!(u.list("spira-*").is_err());
    }

    #[test_id(tbud16j)]
    #[test]
    fn a_systemctl_override_outranks_the_default_backend_but_not_a_deliberate_one() {
        let clock = || -> Arc<dyn AlarmClock> { Arc::new(VirtualClock::new(0)) };
        let kind = |units, sysctl| for_host(clock(), units, sysctl).map(|b| b.kind());
        assert_eq!(kind(Some("systemd"), Some("stub/units-cli")), Ok("cli"));
        assert_eq!(kind(None, Some("stub/units-cli")), Ok("cli"));
        assert_eq!(
            kind(Some("scripted"), Some("stub/units-cli")),
            Ok("scripted")
        );
        assert_eq!(kind(Some("process"), Some("")), Ok("process"));
        assert_eq!(kind(Some("cli"), None), Ok("cli"));
    }

    #[test_id(tsva8j4)]
    #[test]
    fn a_unit_name_carries_its_task_and_key_and_parses_back() {
        let cases = [
            ("land-pass", "round/7"),
            ("a_b", "k"),
            ("x", "ünï code"),
            ("land.round", "2026-11-03T04:20:00Z"),
        ];
        for (task, key) in cases {
            let name = unit_name(task, key).unwrap();
            assert!(
                name.starts_with(PREFIX) && name.ends_with(".service"),
                "{name}"
            );
            assert!(
                name.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-_.:".contains(&b)),
                "{name} holds a byte systemd refuses"
            );
            assert_eq!(
                parse_unit_name(&name),
                Some((task.to_string(), key.to_string())),
                "{name}"
            );
        }
        assert_eq!(
            unit_name("land-pass", "r7").unwrap(),
            "spira-run-land_2dpass-r7.service"
        );
    }

    #[test_id(twjio4l)]
    #[test]
    fn a_task_glob_lists_exactly_the_units_the_task_starts() {
        let g = task_glob("sentinel-call");
        assert_eq!(g, "spira-run-sentinel_2dcall-*");
        assert!(glob_match(
            &g,
            &unit_name("sentinel-call", "builder-1-0").unwrap()
        ));
        assert!(!glob_match(&g, &unit_name("landing-start", "k").unwrap()));
    }

    #[test_id(t2cpre0)]
    #[test]
    fn sp_li4zys_a_dwarf_names_its_rune_its_line_and_its_cgroup() {
        let own = "spira-run-sentinel_2dcall-mender_2descape_2d1794009721297_2d1.service";
        assert_eq!(dwarf_rune(own).as_deref(), Some("mender-escape"));
        assert_eq!(dwarf_rune("spira-dwarf-builder-17.service"), None);
        assert_eq!(
            dwarf_rune("spira-run-sentinel_2dpass-builder_2d1_2d2.service"),
            None,
            "not sentinel-call's"
        );
        assert!(
            is_dwarf_of(own, "mender-escape", "mender-escape")
                && !is_dwarf_of(own, "mender", "mender")
        );
        assert!(
            is_dwarf_of("spira-dwarf-brokk-17.service", "builder", "brokk")
                && !is_dwarf_of("spira-dwarf-brokk-17.service", "builder", "builder")
        );
        assert_eq!(
            live_dwarf_in_list_line(&format!("● {own} loaded active running dwarf")),
            Some(own)
        );
        assert_eq!(
            live_dwarf_in_list_line(&format!("{own} loaded failed failed dwarf")),
            None
        );
        assert_eq!(
            live_dwarf_in_list_line(
                "spira-run-landing_2dstart-landing.service loaded active running x"
            ),
            None
        );
        let cg = format!("0::/user.slice/user-1000.slice/user@1000.service/app.slice/{own}\n");
        assert_eq!(dwarf_units_in_cgroup(&cg), vec![own]);
        assert!(
            dwarf_units_in_cgroup("0::/app.slice/spira-run-landing_2dstart-landing.service\n")
                .is_empty()
        );
    }

    #[test_id(tfwp8ed)]
    #[test]
    fn a_directed_dwarf_is_a_dwarf_unit_every_cap_counts() {
        let n = format!("{}.service", directed_unit_stem("builder", 1794009721));
        assert_eq!(n, "spira-dwarf-builder-directed-1794009721.service");
        assert!(is_dwarf_unit(&n) && is_directed(&n));
        assert_eq!(
            dwarf_rune(&n),
            None,
            "a prefix-named unit's rune is read by is_dwarf_of"
        );
        assert!(
            is_dwarf_of(&n, "builder", "builder") && !is_dwarf_of(&n, "ops", "ops"),
            "a directed dwarf counts in its rune"
        );
        assert!(
            is_live_dwarf(&n, UnitState::Active),
            "a live directed dwarf holds a slot, and drain, slay and the cockpit see it"
        );
        assert!(dwarf_globs().iter().any(|g| glob_match(g, &n)));
        for other in [
            "spira-dwarf-builder-17.service",
            "spira-dwarf-builder-directed-x.service",
            "spira-dwarf--directed-1.service",
            "spira-dwarf-builder-directed-1.scope",
        ] {
            assert!(!is_directed(other), "{other}");
        }
    }

    #[test_id(tcb7nm6)]
    #[test]
    fn a_dwarf_is_a_unit_of_either_name_and_live_while_it_holds_a_slot() {
        let own = unit_name(DWARF_TASK, "builder-1-0").unwrap();
        for n in [
            own.as_str(),
            "spira-dwarf-builder-17.service",
            "spira-dwarf-mender-escape-1-prod.service",
        ] {
            assert!(
                is_dwarf_unit(n) && dwarf_globs().iter().any(|g| glob_match(g, n)),
                "{n}"
            );
        }
        for n in [
            "spira-dwarf-x.scope",
            "spira-run-land_2dpass-r7.service",
            "spira-runtime.service",
        ] {
            assert!(!is_dwarf_unit(n), "{n}");
        }
        let live: Vec<_> = [
            "active",
            "reloading",
            "activating",
            "deactivating",
            "failed",
            "inactive",
        ]
        .iter()
        .map(|w| is_live_dwarf(&own, state_of_word(w)))
        .collect();
        assert_eq!(live, [true, true, true, true, false, false]);
    }

    #[test_id(tuql7d9)]
    #[test]
    fn distinct_task_and_key_pairs_never_share_a_name() {
        assert_ne!(
            unit_name("a-b", "c").unwrap(),
            unit_name("a", "b-c").unwrap()
        );
        assert_ne!(
            unit_name("a_2d", "c").unwrap(),
            unit_name("a-", "c").unwrap()
        );
    }

    #[test_id(thv3ixo)]
    #[test]
    fn installed_and_malformed_names_belong_to_no_task() {
        for n in [
            "spira-runtime.service",
            "spira-runtime-watch.service",
            "spira-run-x.service",
            "spira-run-a-b-c.service",
            "spira-run-a_zz-b.service",
            "spira-run-a_2Db-c.service",
            "spira-run-a_61-b.service",
            "spira-run-a-b.timer",
            "run-r1234.service",
        ] {
            assert_eq!(parse_unit_name(n), None, "{n}");
        }
    }

    #[test_id(taofoah)]
    #[test]
    fn an_empty_or_overlong_name_is_refused() {
        assert!(unit_name("", "k").unwrap_err().is_refused());
        assert!(unit_name("t", "").unwrap_err().is_refused());
        assert!(unit_name("t", &"/".repeat(100)).unwrap_err().is_refused());
    }

    #[test_id(ts4ft2j)]
    #[test]
    fn a_task_recognises_its_own_unit_ran_and_no_other() {
        let ran = UnitRan {
            handle: UnitHandle::of("land-pass", "r7").unwrap(),
            exit: Exit::Code(0),
            duration_ms: 5,
        };
        let back = UnitRan::from_event_kind(&ran.event_kind()).unwrap();
        assert_eq!(back, ran);
        assert_eq!(back.key_for("land-pass").as_deref(), Some("r7"));
        assert_eq!(back.key_for("mender"), None);
        assert_eq!(
            UnitRan::from_event_kind(&crate::event::EventKind::new(
                "unit.other",
                &ran.event_kind().body
            )),
            None
        );
    }

    #[test_id(tiolfuv)]
    #[test]
    fn abandoning_a_round_stops_its_legs_and_scope_and_no_other_rounds() {
        let clock = VirtualClock::new(0);
        let u = ScriptedUnits::new(Arc::new(clock));
        u.script("batcher.local", 3_600_000, Exit::Code(0));
        let leg = |repo: &str, round: &str, what: &str| {
            spec(
                "batcher.local",
                &format!("{}.{what}2", round_stem(repo, round)),
                &["x"],
            )
        };
        let attribute = u.start(&leg("spira", "spira-A", "attribute")).unwrap();
        let corpus = u.start(&leg("spira", "spira-A", "corpus")).unwrap();
        let other = u.start(&leg("spira", "spira-B", "attribute")).unwrap();
        let elsewhere = u.start(&leg("other", "spira-A", "attribute")).unwrap();
        let live = UnitFacts {
            state: UnitState::Active,
            main_pid: Some(7),
            exit: None,
            since_ms: Some(0),
        };
        let scope = format!("{}.scope", round_scope_unit("spira", "spira-A", "7-1"));
        let other_scope = format!("{}.scope", round_scope_unit("spira", "spira-B", "7-1"));
        u.install(&scope, live.clone());
        u.install(&other_scope, live);

        let stopped = stop_round_legs(&u, "spira", "spira-A", &|_| false).unwrap();

        let mut want = vec![attribute.name.clone(), corpus.name.clone(), scope.clone()];
        want.sort();
        let mut got = stopped.clone();
        got.sort();
        assert_eq!(got, want);
        for h in [&attribute, &corpus, &UnitHandle::named(&scope)] {
            assert!(!is_live(u.facts(h).unwrap().state), "{} still live", h.name);
        }
        for h in [&other, &elsewhere, &UnitHandle::named(&other_scope)] {
            assert!(
                is_live(u.facts(h).unwrap().state),
                "{} must keep running",
                h.name
            );
        }
        assert!(
            stop_round_legs(&u, "spira", "spira-A", &|_| false)
                .unwrap()
                .is_empty(),
            "nothing left to stop"
        );
    }

    #[test_id(tlkadm6)]
    #[test]
    fn a_live_round_scope_or_leg_unit_is_listed_and_a_neighbours_is_not() {
        let u = ScriptedUnits::new(Arc::new(VirtualClock::new(0)));
        let live = UnitFacts {
            state: UnitState::Active,
            main_pid: Some(7),
            exit: None,
            since_ms: Some(0),
        };
        let scope = format!("{}.scope", round_scope_unit("spira", "spira-A", "7-1"));
        u.install(&scope, live.clone());
        u.install(
            &format!("{}.scope", round_scope_unit("spira", "spira-B", "7-1")),
            live,
        );
        assert_eq!(
            live_round_units(&u, "spira", "spira-A", &|_| false).unwrap(),
            vec![scope]
        );
        assert!(live_round_units(&u, "spira", "spira-C", &|_| false)
            .unwrap()
            .is_empty());
        u.script("batcher.local", 3_600_000, Exit::Code(0));
        let leg = u
            .start(&spec(
                "batcher.local",
                &format!("{}.attribute2", round_stem("spira", "spira-C")),
                &["x"],
            ))
            .unwrap();
        assert_eq!(
            live_round_units(&u, "spira", "spira-C", &|_| false).unwrap(),
            vec![leg.name]
        );
    }

    #[test_id(trx9yf4)]
    #[test]
    fn the_live_dwarves_are_counted_by_the_one_rule_whichever_way_a_dwarf_is_named() {
        let u = ScriptedUnits::new(Arc::new(VirtualClock::new(0)));
        let up = |state| UnitFacts {
            state,
            main_pid: Some(7),
            exit: None,
            since_ms: Some(0),
        };
        u.install("spira-dwarf-a.service", up(UnitState::Active));
        u.install("spira-dwarf-b.service", up(UnitState::Deactivating));
        u.install("spira-dwarf-c.service", up(UnitState::Inactive));
        u.install("spira-worker-k.service", up(UnitState::Active));
        u.script(DWARF_TASK, 3_600_000, Exit::Code(0));
        u.start(&spec(DWARF_TASK, "builder-1-1", &["x"])).unwrap();
        assert_eq!(live_dwarf_count(&u), Ok(3));
        let answered = effect(&u, UNIT_LIVE_DWARVES, "").unwrap();
        assert_eq!(
            serde_json::from_str::<LiveDwarves>(&answered).unwrap().live,
            3
        );
        assert!(live_dwarf_count(&*unreachable("no bus")).is_err());
    }

    #[test_id(t73e0is)]
    #[test]
    fn a_round_is_answered_live_when_a_leg_or_scope_runs_and_when_its_units_cannot_be_listed() {
        let u = ScriptedUnits::new(Arc::new(VirtualClock::new(0)));
        u.install(
            &format!("{}.scope", round_scope_unit("r", "b1", "7-1")),
            UnitFacts {
                state: UnitState::Active,
                main_pid: Some(7),
                exit: None,
                since_ms: Some(0),
            },
        );
        let ask = RoundsAsk {
            rounds: ["b1", "b2"]
                .map(|b| RoundAsk {
                    repo: "r".into(),
                    batch: b.into(),
                })
                .to_vec(),
        };
        let answered: RoundsLive = serde_json::from_str(
            &effect(&u, UNIT_LIVE_ROUNDS, &serde_json::to_string(&ask).unwrap()).unwrap(),
        )
        .unwrap();
        let seen: Vec<(&str, bool, bool)> = answered
            .rounds
            .iter()
            .map(|r| (r.batch.as_str(), r.live, r.unread.is_some()))
            .collect();
        assert_eq!(seen, [("b1", true, false), ("b2", false, false)]);
        let blind = live_rounds(&*unreachable("no bus"), &ask);
        assert!(
            blind.rounds.iter().all(|r| r.live && r.unread.is_some()),
            "{blind:?}"
        );
    }

    #[test_id(tlkadm7)]
    #[test]
    fn the_live_round_units_of_a_repo_are_listed_whatever_the_round() {
        let u = ScriptedUnits::new(Arc::new(VirtualClock::new(0)));
        let live = UnitFacts {
            state: UnitState::Active,
            main_pid: Some(7),
            exit: None,
            since_ms: Some(0),
        };
        let scope = format!("{}.scope", round_scope_unit("r", "round-A", "7-1"));
        u.install(&scope, live.clone());
        u.install(
            &format!("{}.scope", round_scope_unit("r2", "round-A", "7-1")),
            live.clone(),
        );
        let ended = format!("{}.scope", round_scope_unit("r", "round-C", "7-1"));
        u.install(
            &ended,
            UnitFacts {
                state: UnitState::Inactive,
                ..live
            },
        );
        u.script("batcher.local", 3_600_000, Exit::Code(0));
        let leg = u
            .start(&spec(
                "batcher.local",
                &format!("{}.attribute2", round_stem("r", "round-B")),
                &["x"],
            ))
            .unwrap();
        u.start(&spec(
            "batcher.local",
            &format!("{}.attribute2", round_stem("r2", "round-B")),
            &["x"],
        ))
        .unwrap();
        let mut got = live_repo_round_units(&u, "r").unwrap();
        got.sort();
        let mut want = vec![scope, leg.name];
        want.sort();
        assert_eq!(got, want);
    }

    #[test_id(ti6daj0)]
    #[test]
    fn stopping_a_rounds_pass_scopes_leaves_the_legs_that_drive_it() {
        let u = ScriptedUnits::new(Arc::new(VirtualClock::new(0)));
        u.script("batcher.local", 3_600_000, Exit::Code(0));
        let leg = u
            .start(&spec(
                "batcher.local",
                &format!("{}.attribute2", round_stem("spira", "spira-A")),
                &["x"],
            ))
            .unwrap();
        let live = UnitFacts {
            state: UnitState::Active,
            main_pid: Some(7),
            exit: None,
            since_ms: Some(0),
        };
        let scope = format!("{}.scope", round_scope_unit("spira", "spira-A", "7-1"));
        u.install(&scope, live);
        assert_eq!(
            live_pass_scopes(&u, "spira", "spira-A").unwrap(),
            vec![scope.clone()]
        );
        assert_eq!(
            stop_pass_scopes(&u, "spira", "spira-A").unwrap(),
            vec![scope]
        );
        assert!(is_live(u.facts(&leg).unwrap().state));
        assert!(live_pass_scopes(&u, "spira", "spira-A").unwrap().is_empty());
    }

    #[test_id(t26iqfv)]
    #[test]
    fn a_round_scope_is_live_for_its_own_round_only() {
        let u = ScriptedUnits::new(Arc::new(VirtualClock::new(0)));
        let live = UnitFacts {
            state: UnitState::Active,
            main_pid: Some(7),
            exit: None,
            since_ms: Some(0),
        };
        let scope = format!("{}.scope", round_scope_unit("spira", "spira-A", "7-1"));
        u.install(&scope, live);
        u.hold_processes(&scope, vec![proc(7, "timeout")]);
        assert!(round_scope_live(&u, "spira", "spira-A").unwrap());
        assert!(!round_scope_live(&u, "spira", "spira-B").unwrap());
    }

    fn proc(pid: u32, comm: &str) -> UnitProcess {
        UnitProcess {
            pid,
            comm: comm.into(),
        }
    }

    #[test_id(tg5wir2)]
    #[test]
    fn a_scope_whose_pass_exited_is_ended_and_lists_what_it_still_holds() {
        let u = ScriptedUnits::new(Arc::new(VirtualClock::new(0)));
        let live = UnitFacts {
            state: UnitState::Active,
            main_pid: None,
            exit: None,
            since_ms: Some(0),
        };
        let running = format!("{}.scope", round_scope_unit("spira", "spira-A", "7-1"));
        let ended = format!("{}.scope", round_scope_unit("spira", "spira-B", "7-1"));
        u.install(&running, live.clone());
        u.install(&ended, live);
        u.hold_processes(
            &running,
            vec![
                proc(10, "timeout"),
                proc(11, "round-vm"),
                proc(12, "sccache"),
            ],
        );
        u.hold_processes(&ended, vec![proc(20, "sccache"), proc(21, "rustc")]);
        assert!(round_scope_live(&u, "spira", "spira-A").unwrap());
        assert_eq!(
            round_pass_scopes(&u, "spira", "spira-A").unwrap(),
            vec![PassScope::Running(running)]
        );
        assert!(
            !round_scope_live(&u, "spira", "spira-B").unwrap(),
            "an exited pass is not running because a daemon is left in its scope"
        );
        assert_eq!(
            round_pass_scopes(&u, "spira", "spira-B").unwrap(),
            vec![PassScope::Ended {
                unit: ended.clone(),
                left: vec![proc(20, "sccache"), proc(21, "rustc")]
            }]
        );
        let lines = stop_ended_pass_scopes(&u, "spira", "spira-B").unwrap();
        assert_eq!(lines.len(), 1);
        assert!(
            lines[0].contains("sccache[20]")
                && lines[0].contains("rustc[21]")
                && lines[0].contains(&ended),
            "{lines:?}"
        );
        assert!(round_pass_scopes(&u, "spira", "spira-B")
            .unwrap()
            .is_empty());
        assert!(
            stop_ended_pass_scopes(&u, "spira", "spira-A")
                .unwrap()
                .is_empty(),
            "a running pass is left alone"
        );
    }

    #[test_id(tg29c62)]
    #[test]
    fn a_round_stop_spares_the_caller_own_unit() {
        let u = ScriptedUnits::new(Arc::new(VirtualClock::new(0)));
        u.script("batcher.local", 3_600_000, Exit::Code(0));
        let own = u
            .start(&spec(
                "batcher.local",
                &format!("{}.abandon1", round_stem("spira", "r")),
                &["x"],
            ))
            .unwrap();
        let stopped = stop_round_legs(&u, "spira", "r", &|n| n == own.name).unwrap();
        assert!(stopped.is_empty() && is_live(u.facts(&own).unwrap().state));
    }

    #[test_id(tcax3no)]
    #[test]
    fn a_scripted_unit_ends_after_its_duration_on_the_virtual_clock() {
        let clock = VirtualClock::new(1_000);
        let u = ScriptedUnits::new(Arc::new(clock.clone()));
        u.script("sweep", 30_000, Exit::Code(2));
        let h = u.start(&spec("sweep", "k1", &["x"])).unwrap();
        assert!(
            u.start(&spec("sweep", "k1", &["x"]))
                .unwrap_err()
                .is_refused(),
            "the same key twice while live"
        );
        assert_eq!(u.facts(&h).unwrap().state, UnitState::Active);
        clock.advance(29_999);
        assert!(u.ran().unwrap().is_empty());
        clock.advance(1);
        assert_eq!(
            u.ran().unwrap(),
            vec![UnitRan {
                handle: h.clone(),
                exit: Exit::Code(2),
                duration_ms: 30_000
            }]
        );
        assert!(u.ran().unwrap().is_empty(), "once each");
        assert_eq!(
            u.facts(&h).unwrap(),
            UnitFacts {
                state: UnitState::Failed,
                main_pid: None,
                exit: Some(Exit::Code(2)),
                since_ms: Some(31_000)
            }
        );
        assert!(u
            .start(&spec("unscripted", "k", &["x"]))
            .unwrap_err()
            .is_refused());
    }

    #[test_id(t5ayt65)]
    #[test]
    fn unit_effects_round_trip_as_json() {
        let clock = VirtualClock::new(0);
        let u = ScriptedUnits::new(Arc::new(clock.clone()));
        u.script("sweep", 10, Exit::Code(0));
        let h: UnitHandle = serde_json::from_str(
            &effect(
                &u,
                UNIT_START,
                &serde_json::to_string(&spec("sweep", "k", &["x"])).unwrap(),
            )
            .unwrap(),
        )
        .unwrap();
        assert_eq!(h, UnitHandle::of("sweep", "k").unwrap());
        let hj = serde_json::to_string(&h).unwrap();
        let f: UnitFacts = serde_json::from_str(&effect(&u, UNIT_FACTS, &hj).unwrap()).unwrap();
        assert_eq!(f.state, UnitState::Active);
        assert_eq!(effect(&u, UNIT_STOP, &hj), Ok(String::new()));
        assert!(effect(&u, UNIT_RESTART, &hj)
            .unwrap_err()
            .contains("not installed"));
        assert!(effect(&u, UNIT_FACTS, "nope")
            .unwrap_err()
            .contains("bad input"));
        assert!(effect(&u, "unit.other", &hj).is_err());
        assert_eq!(
            u.calls(),
            vec![
                "start spira-run-sweep-k.service",
                "stop spira-run-sweep-k.service",
                "restart spira-run-sweep-k.service"
            ]
        );
    }

    #[test_id(ttwe7en)]
    #[test]
    fn a_scripted_installed_unit_restarts_into_active() {
        let clock = VirtualClock::new(5);
        let u = ScriptedUnits::new(Arc::new(clock.clone()));
        let h = UnitHandle::named("spira-runtime.service");
        assert_eq!(u.facts(&h).unwrap().state, UnitState::Absent);
        u.install(
            &h.name,
            UnitFacts {
                state: UnitState::Failed,
                main_pid: None,
                exit: Some(Exit::Code(1)),
                since_ms: Some(1),
            },
        );
        clock.advance(10);
        u.restart(&h).unwrap();
        assert_eq!(u.facts(&h).unwrap().state, UnitState::Active);
        assert_eq!(u.facts(&h).unwrap().since_ms, Some(15));
        assert_eq!(u.calls(), vec!["restart spira-runtime.service"]);
    }

    #[test_id(t2il389)]
    #[test]
    fn a_process_unit_reports_its_exit_once_and_its_facts() {
        let clock = VirtualClock::new(0);
        let u = ProcessUnits::new(Arc::new(clock.clone()));
        let h = u.start(&spec("t", "k", &["sh", "-c", "exit 3"])).unwrap();
        let mut got = vec![];
        for _ in 0..6000 {
            got = u.ran().unwrap();
            if !got.is_empty() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5)); // clock-safe: a 30 s hang cap on a real child's exit
        }
        assert_eq!(got.len(), 1);
        assert_eq!(
            (got[0].handle.clone(), got[0].exit),
            (h.clone(), Exit::Code(3))
        );
        assert!(u.ran().unwrap().is_empty());
        let f = u.facts(&h).unwrap();
        assert_eq!(
            (f.state, f.exit, f.main_pid),
            (UnitState::Failed, Some(Exit::Code(3)), None)
        );
        assert_eq!(
            u.facts(&UnitHandle::named("other.service")).unwrap().state,
            UnitState::Absent
        );
    }

    /// A plain child honours `RuntimeMaxSec` (killed once past it on the backend's clock),
    /// `ExecStopPost` (run after the end) and the output file; scheduling and cgroup
    /// properties refuse the start rather than run without them.
    #[test_id(ttq5ogu)]
    #[test]
    fn a_process_unit_applies_what_a_child_can_and_refuses_the_rest() {
        let dir = testkit::TempDir::new("units-props");
        let (log, post) = (dir.path().join("out.log"), dir.path().join("post"));
        let clock = VirtualClock::new(0);
        let u = ProcessUnits::new(Arc::new(clock.clone()));
        let props = UnitProps {
            runtime_max_ms: Some(1_000),
            start_timeout_ms: Some(5_000),
            exec_stop_post: vec![vec!["touch".into(), post.display().to_string()]],
            output_append: Some(log.clone()),
            ..UnitProps::default()
        };
        let h = u
            .start_with(
                &spec("t", "k", &["sh", "-c", "echo hello; sleep 30"]),
                &props,
            )
            .unwrap();
        let mut said = false;
        for _ in 0..6000 {
            said = std::fs::read_to_string(&log)
                .unwrap_or_default()
                .contains("hello");
            if said {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5)); // clock-safe: a 30 s hang cap on the real child's first line
        }
        assert!(said, "the child never wrote its first line");
        assert!(
            u.ran().unwrap().is_empty(),
            "within RuntimeMaxSec the run goes on"
        );
        clock.advance(1_000);
        let mut got = vec![];
        for _ in 0..6000 {
            got.extend(u.ran().unwrap());
            if !got.is_empty()
                && post.exists()
                && std::fs::read_to_string(&log)
                    .unwrap_or_default()
                    .contains("hello")
            {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5)); // clock-safe: a 30 s hang cap on a real child's end and its stop-post
        }
        assert_eq!(
            got.iter()
                .map(|r| (r.handle.clone(), r.exit))
                .collect::<Vec<_>>(),
            [(h, Exit::Signal(9))],
            "past RuntimeMaxSec the run is killed"
        );
        assert!(post.exists(), "ExecStopPost ran after the end");
        assert!(
            std::fs::read_to_string(&log).unwrap().contains("hello"),
            "stdout appended to the output file"
        );
        for refused in [
            UnitProps {
                nice: Some(5),
                ..UnitProps::default()
            },
            UnitProps {
                io_class: Some("idle".into()),
                ..UnitProps::default()
            },
            UnitProps {
                cpu_quota_pct: Some(100),
                ..UnitProps::default()
            },
            UnitProps {
                cpu_weight: Some(20),
                ..UnitProps::default()
            },
            UnitProps {
                memory_max_bytes: Some(1),
                ..UnitProps::default()
            },
        ] {
            let names = refused.names();
            let err = u
                .start_with(&spec("t", "r", &["true"]), &refused)
                .unwrap_err();
            assert!(err.is_refused() && err.0.contains(names[0]), "{err:?}");
        }
        assert_eq!(
            u.facts(&UnitHandle::of("t", "r").unwrap()).unwrap().state,
            UnitState::Absent,
            "a refused start starts nothing"
        );
    }

    /// `unit.start` reads a plain `UnitSpec` or one with `props`; the scripted backend records
    /// what it was started under.
    #[test_id(tidf6yl)]
    #[test]
    fn the_start_effect_carries_props_and_a_bare_spec_still_starts() {
        let u = ScriptedUnits::new(Arc::new(VirtualClock::new(0)));
        u.script("t", 10, Exit::Code(0));
        let bare = serde_json::to_string(&spec("t", "a", &["x"])).unwrap();
        effect(&u, UNIT_START, &bare).unwrap();
        assert!(u.props(&unit_name("t", "a").unwrap()).is_empty());
        let props = UnitProps {
            io_class: Some("idle".into()),
            io_weight: Some(10),
            ..UnitProps::default()
        };
        let with = serde_json::to_string(&StartSpec {
            unit: spec("t", "b", &["x"]),
            props: props.clone(),
        })
        .unwrap();
        effect(&u, UNIT_START, &with).unwrap();
        assert_eq!(u.props(&unit_name("t", "b").unwrap()), props);
        assert_eq!(
            serde_json::to_string(&StartSpec {
                unit: spec("t", "a", &["x"]),
                props: UnitProps::default()
            })
            .unwrap(),
            bare,
            "a start with no props is the bare spec"
        );
    }

    #[test_id(tj6w2ds)]
    #[test]
    fn a_unit_started_under_an_asker_is_handed_its_id_and_one_already_handed_keeps_its_own() {
        let mut env = vec![("A".to_string(), "1".to_string())];
        handed(&mut env);
        assert_eq!(env.len(), 1, "no asker, nothing handed");
        ports::asker::within(Some(ports::asker::Ask::new("ev-1")), || {
            handed(&mut env);
            handed(&mut env);
        });
        assert_eq!(
            env,
            [
                ("A".to_string(), "1".to_string()),
                (ports::asker::STARTED_BY.to_string(), "ev-1".to_string())
            ]
        );
    }

    #[test_id(tmpykdb)]
    #[test]
    fn a_stopped_process_unit_ends_on_a_signal() {
        let u = ProcessUnits::new(Arc::new(VirtualClock::new(0)));
        let h = u.start(&spec("t", "k", &["sleep", "30"])).unwrap();
        assert_eq!(u.facts(&h).unwrap().state, UnitState::Active);
        assert!(u
            .start(&spec("t", "k", &["sleep", "30"]))
            .unwrap_err()
            .is_refused());
        u.stop(&h).unwrap();
        let ran = u.ran().unwrap();
        assert_eq!(ran.len(), 1);
        assert_eq!(ran[0].exit, Exit::Signal(9));
        u.restart(&h).unwrap();
        assert_eq!(u.facts(&h).unwrap().state, UnitState::Active);
        u.stop(&h).unwrap();
        assert!(u
            .stop(&UnitHandle::named("never.service"))
            .unwrap_err()
            .is_refused());
    }

    /// A backend's wake, polled by hand: whether it was woken, and whether it is ready.
    struct Waiting {
        next: NextEnd,
        reached: Reached,
        woken: Arc<Woken>,
    }

    #[derive(Default)]
    struct Woken(AtomicBool);

    impl std::task::Wake for Woken {
        fn wake(self: Arc<Self>) {
            self.0.store(true, Ordering::SeqCst);
        }
    }

    impl Waiting {
        fn on(u: &dyn UnitCompletions) -> Self {
            let next = next_end(u);
            let reached = next();
            Waiting {
                next,
                reached,
                woken: Arc::default(),
            }
        }

        fn ready(&mut self) -> bool {
            let waker = std::task::Waker::from(self.woken.clone());
            let mut cx = std::task::Context::from_waker(&waker);
            let ready = self.reached.as_mut().poll(&mut cx).is_ready();
            if ready {
                self.reached = (self.next)();
            } else {
                // Only a wake after this poll counts.
                self.woken.0.store(false, Ordering::SeqCst);
            }
            ready
        }

        /// Woken since last asked, and then ready.
        fn fired(&mut self) -> bool {
            self.woken.0.swap(false, Ordering::SeqCst) && self.ready()
        }

        /// `fired`, for a wake sent from another thread: it may land after the call that caused it.
        fn fired_by_a_thread(&mut self) -> bool {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
            while !self.woken.0.load(Ordering::SeqCst) && std::time::Instant::now() < deadline {
                std::thread::yield_now();
            }
            self.fired()
        }
    }

    fn next_end(u: &dyn UnitCompletions) -> NextEnd {
        match u.wake().unwrap() {
            Some(Wake::Owed(next)) => next,
            _ => panic!("the backend has no wake of its own"),
        }
    }

    /// A child that exits 3 once it has read a line from the fifo.
    #[cfg(unix)]
    fn held_child(dir: &testkit::TempDir) -> (PathBuf, UnitSpec) {
        let fifo = dir.path().join("go");
        let c = std::ffi::CString::new(fifo.as_os_str().as_encoded_bytes()).unwrap();
        // SAFETY: a NUL-terminated path this test owns.
        assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
        let script = "read _ <\"$1\"; exit 3";
        let held = spec(
            "t",
            "k",
            &["sh", "-c", script, "sh", fifo.to_str().unwrap()],
        );
        (fifo, held)
    }

    /// Lets a held child go. The writer is to be kept until the child has ended: a reader on a Mac
    /// that is still opening the fifo waits on for good when the writer has already gone.
    #[cfg(unix)]
    fn let_go(fifo: &std::path::Path) -> std::fs::File {
        let mut go = std::fs::OpenOptions::new().write(true).open(fifo).unwrap();
        std::io::Write::write_all(&mut go, b"\n").unwrap();
        go
    }

    /// A real child, so `law-a-unit-test-calls-no-binary` does not hold here: the wake is the
    /// operating system's report of its exit.
    #[cfg(unix)]
    #[test_id(tixih66)]
    #[tokio::test]
    async fn a_childs_exit_fires_the_process_units_wake() {
        let dir = testkit::TempDir::new("units-wake");
        let (fifo, held) = held_child(&dir);
        let u = ProcessUnits::new(Arc::new(VirtualClock::new(0)));
        let h = u.start(&held).unwrap();
        let mut wake = Waiting::on(&u);
        assert!(!wake.ready(), "the child still runs");
        // Opens once the child is reading; closing it ends the read.
        let _go = let_go(&fifo);
        wake.reached.await;
        let ran = u.ran().unwrap();
        assert_eq!(ran.len(), 1);
        assert_eq!((&ran[0].handle, ran[0].exit), (&h, Exit::Code(3)));
        assert!(u.ran().unwrap().is_empty(), "once");
        assert!(!Waiting::on(&u).ready(), "nothing is owed after the drain");
    }

    /// A real child, so `law-a-unit-test-calls-no-binary` does not hold here: `RuntimeMaxSec`
    /// kills a process.
    #[cfg(unix)]
    #[test_id(tz6pa1w)]
    #[test]
    fn the_runtime_bound_fires_the_process_units_wake() {
        let clock = VirtualClock::new(0);
        let u = ProcessUnits::new(Arc::new(clock.clone()));
        let mut wake = Waiting::on(&u);
        assert!(!wake.ready(), "nothing runs");
        let props = UnitProps {
            runtime_max_ms: Some(1_000),
            ..UnitProps::default()
        };
        let h = u
            .start_with(&spec("t", "k", &["sleep", "30"]), &props)
            .unwrap();
        assert!(!wake.ready());
        clock.advance_to(999);
        assert!(!wake.ready(), "within the bound");
        clock.advance_to(1_000);
        assert!(wake.fired(), "the bound is due");
        let ran = u.ran().unwrap();
        assert_eq!(ran.len(), 1);
        assert_eq!((&ran[0].handle, ran[0].exit), (&h, Exit::Signal(9)));
        assert!(!Waiting::on(&u).ready(), "nothing is owed after the drain");
    }

    #[test_id(t0gr4yr)]
    #[test]
    fn a_scripted_run_started_after_the_wait_began_fires_the_wake_at_its_end() {
        let clock = VirtualClock::new(0);
        let u = ScriptedUnits::new(Arc::new(clock.clone()));
        let mut wake = Waiting::on(&u);
        assert!(!wake.ready(), "no run is live");
        u.script("sweep", 500, Exit::Code(0));
        let h = u.start(&spec("sweep", "k", &["x"])).unwrap();
        assert!(!wake.ready());
        clock.advance_to(499);
        assert!(!wake.ready());
        clock.advance_to(500);
        assert!(wake.fired());
        assert_eq!(u.ran().unwrap()[0].handle, h);
        assert!(!Waiting::on(&u).ready(), "nothing is owed after the drain");
    }

    #[test_id(tlmmed9)]
    #[test]
    fn a_stopped_scripted_run_fires_the_wake() {
        let clock = VirtualClock::new(0);
        let u = ScriptedUnits::new(Arc::new(clock.clone()));
        u.script("sweep", 10_000, Exit::Code(0));
        let h = u.start(&spec("sweep", "k", &["x"])).unwrap();
        clock.advance_to(100);
        let mut wake = Waiting::on(&u);
        assert!(!wake.ready());
        u.stop(&h).unwrap();
        assert!(wake.fired());
        assert_eq!(
            u.ran().unwrap(),
            vec![UnitRan {
                handle: h,
                exit: Exit::Signal(15),
                duration_ms: 100
            }]
        );
        assert!(!Waiting::on(&u).ready(), "nothing is owed after the drain");
    }

    #[test_id(tjazyi3)]
    #[test]
    fn an_end_moved_by_a_read_still_fires_the_wake() {
        let clock = VirtualClock::new(0);
        let u = ScriptedUnits::new(Arc::new(clock.clone()));
        u.script("sweep", 500, Exit::Code(0));
        let h = u.start(&spec("sweep", "k", &["x"])).unwrap();
        let mut wake = Waiting::on(&u);
        assert!(!wake.ready());
        clock.advance_to(600);
        assert!(wake.fired(), "the run's end is reached");
        u.detail(&h).unwrap();
        assert_eq!(u.next_end_at(), None);
        assert!(Waiting::on(&u).ready(), "the end is still owed");
        assert_eq!(u.ran().unwrap().len(), 1);
        assert!(u.ran().unwrap().is_empty());
        assert!(!Waiting::on(&u).ready(), "nothing is owed after the drain");
    }

    /// A real child, so `law-a-unit-test-calls-no-binary` does not hold here: `stop` kills one.
    #[cfg(unix)]
    #[test_id(t2gw0mv)]
    #[test]
    fn a_stopped_process_unit_fires_the_wake_and_stays_owed_until_drained() {
        let u = ProcessUnits::new(Arc::new(VirtualClock::new(0)));
        let h = u.start(&spec("t", "k", &["sleep", "30"])).unwrap();
        let mut wake = Waiting::on(&u);
        assert!(!wake.ready());
        u.stop(&h).unwrap();
        assert!(wake.fired_by_a_thread());
        u.detail(&h).unwrap();
        assert!(Waiting::on(&u).ready(), "a read does not take the end");
        assert_eq!(u.ran().unwrap().len(), 1);
        assert!(!Waiting::on(&u).ready(), "nothing is owed after the drain");
    }

    /// A real child, so `law-a-unit-test-calls-no-binary` does not hold here: the wake is the
    /// operating system's report of the second child's exit.
    #[cfg(unix)]
    #[test_id(trh1c09)]
    #[tokio::test]
    async fn a_restarted_process_units_new_child_fires_the_wake() {
        let dir = testkit::TempDir::new("units-wake-restart");
        let (fifo, held) = held_child(&dir);
        let u = ProcessUnits::new(Arc::new(VirtualClock::new(0)));
        let h = u.start(&held).unwrap();
        u.restart(&h).unwrap();
        assert_eq!(u.ran().unwrap().len(), 1, "the first child's end");
        let mut wake = Waiting::on(&u);
        assert!(!wake.ready(), "the second child still runs");
        let _go = let_go(&fifo);
        wake.reached.await;
        assert_eq!(u.ran().unwrap()[0].exit, Exit::Code(3));
    }

    #[test_id(t5j4rf2)]
    #[test]
    fn a_tail_is_the_last_four_kib_on_a_character_boundary() {
        assert_eq!(tail(b"short"), "short");
        let long: Vec<u8> = (0..10_000u32).map(|i| b'a' + (i % 26) as u8).collect();
        let t = tail(&long);
        assert_eq!(t.len(), TAIL_MAX);
        assert!(long.ends_with(t.as_bytes()));
        let mut multi = "é".repeat(3000).into_bytes();
        multi.insert(0, b'x');
        let t = tail(&multi);
        assert!(
            t.len() <= TAIL_MAX && t.chars().all(|c| c == 'é'),
            "cut mid-character: {}",
            t.len()
        );
        let t = tail(&[0xff; 5000]);
        assert!(
            t.len() <= TAIL_MAX,
            "replacement characters stay inside the bound: {}",
            t.len()
        );
    }

    #[test_id(tp5ejx5)]
    #[test]
    fn a_unit_ran_with_tails_reads_back_both_ways_and_without_is_unchanged() {
        let ran = UnitRan {
            handle: UnitHandle::of("t", "k").unwrap(),
            exit: Exit::Code(4),
            duration_ms: 9,
        };
        assert_eq!(ran.event_kind_with(&RanOutput::default()), ran.event_kind());
        let out = RanOutput::captured(b"out", b"err");
        let k = ran.event_kind_with(&out);
        assert_eq!(UnitRan::from_event_kind(&k), Some(ran.clone()));
        assert_eq!(RanOutput::from_event_kind(&k), Some(out));
        assert_eq!(
            RanOutput::from_event_kind(&ran.event_kind()),
            Some(RanOutput::default())
        );
    }

    #[test_id(txzxuho)]
    #[test]
    fn a_scripted_installed_unit_answers_every_verb_and_its_detail() {
        let clock = VirtualClock::new(100);
        let u = ScriptedUnits::new(Arc::new(clock.clone()));
        let h = UnitHandle::named("spira-loom.service");
        u.install_detail(UnitDetail {
            name: h.name.clone(),
            state: UnitState::Failed,
            exit: Some(Exit::Code(1)),
            load_state: Some("loaded".into()),
            unit_file_state: Some("disabled".into()),
            active_state: Some("failed".into()),
            sub_state: Some("failed".into()),
            result: Some("exit-code".into()),
            n_restarts: Some(3),
            invocation_id: Some("ab".repeat(16)),
            ..UnitDetail::default()
        });
        let d = u.detail(&h).unwrap();
        assert_eq!(
            (
                d.load_state.as_deref(),
                d.unit_file_state.as_deref(),
                d.result.as_deref(),
                d.n_restarts
            ),
            (Some("loaded"), Some("disabled"), Some("exit-code"), Some(3))
        );
        assert_eq!(
            u.facts(&h).unwrap().state,
            UnitState::Failed,
            "facts is the detail's summary"
        );
        u.reset_failed(&h).unwrap();
        let d = u.detail(&h).unwrap();
        assert_eq!(
            (
                d.state,
                d.active_state.as_deref(),
                d.result.as_deref(),
                d.n_restarts
            ),
            (
                UnitState::Inactive,
                Some("inactive"),
                Some("success"),
                Some(0)
            )
        );
        u.enable(&h).unwrap();
        assert_eq!(
            u.detail(&h).unwrap().unit_file_state.as_deref(),
            Some("enabled")
        );
        clock.advance(5);
        u.start_installed(&h).unwrap();
        let d = u.detail(&h).unwrap();
        assert_eq!(
            (
                d.state,
                d.active_state.as_deref(),
                d.sub_state.as_deref(),
                d.since_ms
            ),
            (
                UnitState::Active,
                Some("active"),
                Some("running"),
                Some(105)
            )
        );
        u.disable(&h).unwrap();
        assert_eq!(
            u.detail(&h).unwrap().unit_file_state.as_deref(),
            Some("disabled")
        );
        let other = UnitHandle::named("nope.service");
        for r in [
            u.start_installed(&other),
            u.enable(&other),
            u.disable(&other),
            u.reset_failed(&other),
        ] {
            assert!(r.unwrap_err().is_refused());
        }
        assert_eq!(
            u.calls(),
            [
                "reset-failed spira-loom.service",
                "enable spira-loom.service",
                "start spira-loom.service",
                "disable spira-loom.service"
            ]
        );
    }

    #[test_id(tiyj0fn)]
    #[test]
    fn a_scripted_list_and_timers_match_their_glob() {
        let clock = VirtualClock::new(0);
        let u = ScriptedUnits::new(Arc::new(clock.clone()));
        u.install(
            "spira-a.service",
            UnitFacts {
                state: UnitState::Active,
                main_pid: Some(7),
                exit: None,
                since_ms: Some(1),
            },
        );
        u.install_detail(UnitDetail {
            name: "spira-b.timer".into(),
            state: UnitState::Active,
            ..UnitDetail::default()
        });
        u.install("other.service", UnitFacts::absent());
        u.script("t", 10, Exit::Code(0));
        u.start(&spec("t", "k", &["x"])).unwrap();
        u.install_timer(TimerFacts {
            name: "spira-b.timer".into(),
            unit: Some("spira-b.service".into()),
            next_elapse_ms: Some(60_000),
            ..TimerFacts::default()
        });
        u.install_timer(TimerFacts {
            name: "other.timer".into(),
            ..TimerFacts::default()
        });
        let names: Vec<String> = u
            .list("spira-*")
            .unwrap()
            .into_iter()
            .map(|d| d.name)
            .collect();
        assert_eq!(
            names,
            ["spira-a.service", "spira-b.timer", "spira-run-t-k.service"]
        );
        assert_eq!(u.list("spira-a*").unwrap()[0].main_pid, Some(7));
        assert!(
            u.list("other*").unwrap().is_empty(),
            "an absent unit is not listed"
        );
        let t = u.timers("spira-*").unwrap();
        assert_eq!(
            (t.len(), t[0].unit.as_deref(), t[0].next_elapse_ms),
            (1, Some("spira-b.service"), Some(60_000))
        );
    }

    #[test_id(teo4qmz)]
    #[test]
    fn a_scripted_scope_ends_with_its_tails_and_records_its_limits() {
        let clock = VirtualClock::new(0);
        let u = ScriptedUnits::new(Arc::new(clock.clone()));
        u.script("build", 50, Exit::Code(4));
        u.script_output("build", b"compiled", b"warning: x");
        let mut sp = ScopeSpec::new(spec("build", "k", &["cargo"]));
        sp.cpu_quota_pct = Some(400);
        sp.memory_max_bytes = Some(1 << 30);
        let s = u.run_scope(&sp).unwrap();
        assert_eq!(s.unit, UnitHandle::of("build", "k").unwrap());
        assert_eq!(u.scopes(), [sp]);
        assert_eq!(u.detail(&s.unit).unwrap().exec_main_start_ms, Some(0));
        clock.advance(50);
        let ended = u.ended().unwrap();
        assert_eq!(ended.len(), 1);
        assert_eq!(
            (
                ended[0].0.exit,
                ended[0].1.stdout_tail.as_deref(),
                ended[0].1.stderr_tail.as_deref()
            ),
            (Exit::Code(4), Some("compiled"), Some("warning: x"))
        );
        assert!(u.ended().unwrap().is_empty(), "once each");
        let d = u.detail(&s.unit).unwrap();
        assert_eq!(
            (d.state, d.result.as_deref(), d.sub_state.as_deref()),
            (UnitState::Failed, Some("exit-code"), Some("failed"))
        );
        u.reset_failed(&s.unit).unwrap();
        assert_eq!(
            u.detail(&s.unit).unwrap().state,
            UnitState::Absent,
            "a reset transient unit is collected"
        );
        assert_eq!(
            u.calls(),
            [
                "run-scope spira-run-build-k.service",
                "reset-failed spira-run-build-k.service"
            ]
        );
    }

    #[test_id(t19yki3)]
    #[test]
    fn extended_effects_round_trip_as_json() {
        let u = ScriptedUnits::new(Arc::new(VirtualClock::new(0)));
        u.install(
            "spira-a.service",
            UnitFacts {
                state: UnitState::Failed,
                main_pid: None,
                exit: None,
                since_ms: None,
            },
        );
        let hj = serde_json::to_string(&UnitHandle::named("spira-a.service")).unwrap();
        let d: UnitDetail = serde_json::from_str(&effect(&u, UNIT_DETAIL, &hj).unwrap()).unwrap();
        assert_eq!(d.state, UnitState::Failed);
        let l: Vec<UnitDetail> =
            serde_json::from_str(&effect(&u, UNIT_LIST, "\"spira-*\"").unwrap()).unwrap();
        assert_eq!(l.len(), 1);
        let t: Vec<TimerFacts> =
            serde_json::from_str(&effect(&u, UNIT_TIMERS, "\"*\"").unwrap()).unwrap();
        assert!(t.is_empty());
        for e in [
            UNIT_RESET_FAILED,
            UNIT_ENABLE,
            UNIT_DISABLE,
            UNIT_START_INSTALLED,
        ] {
            assert_eq!(effect(&u, e, &hj), Ok(String::new()), "{e}");
        }
        u.script("t", 1, Exit::Code(0));
        let sj = serde_json::to_string(&ScopeSpec::new(spec("t", "k", &["x"]))).unwrap();
        let s: ScopeHandle =
            serde_json::from_str(&effect(&u, UNIT_RUN_SCOPE, &sj).unwrap()).unwrap();
        assert_eq!(s.unit.name, "spira-run-t-k.service");
        assert!(EXTENDED_EFFECTS.iter().all(|e| !EFFECTS.contains(e)));
    }

    #[test_id(tpftfp7)]
    #[test]
    fn a_process_unit_answers_the_honest_subset_and_refuses_the_rest() {
        let u = ProcessUnits::new(Arc::new(VirtualClock::new(7)));
        let h = u.start(&spec("t", "k", &["sleep", "30"])).unwrap();
        let d = u.detail(&h).unwrap();
        assert_eq!(
            (
                d.state,
                d.load_state.as_deref(),
                d.active_state.as_deref(),
                d.sub_state.as_deref(),
                d.exec_main_start_ms,
                d.n_restarts
            ),
            (
                UnitState::Active,
                Some("loaded"),
                Some("active"),
                Some("running"),
                Some(7),
                Some(0)
            )
        );
        assert!(d.main_pid.is_some());
        assert_eq!(
            (d.unit_file_state, d.invocation_id),
            (None, None),
            "a plain process has no unit file and no invocation id"
        );
        assert_eq!(u.list("spira-run-t-*").unwrap().len(), 1);
        assert!(u.list("other*").unwrap().is_empty());
        let installed = UnitHandle::named("spira-loom.service");
        for r in [
            u.start_installed(&installed),
            u.enable(&installed),
            u.disable(&installed),
        ] {
            assert!(r.unwrap_err().is_refused());
        }
        assert!(u.timers("*").unwrap_err().is_refused());
        let mut limited = ScopeSpec::new(spec("t", "k2", &["true"]));
        limited.cpu_quota_pct = Some(100);
        let e = u.run_scope(&limited).unwrap_err();
        assert!(e.is_refused() && e.0.contains("CPUQuota"), "{e}");
        limited.cpu_quota_pct = None;
        limited.memory_max_bytes = Some(1);
        assert!(u.run_scope(&limited).unwrap_err().0.contains("MemoryMax"));
        assert!(u.reset_failed(&installed).unwrap_err().is_refused());
        u.stop(&h).unwrap();
        assert_eq!(u.detail(&h).unwrap().result.as_deref(), Some("signal"));
        u.reset_failed(&h).unwrap();
        assert_eq!(u.detail(&h).unwrap().state, UnitState::Absent);
    }

    #[cfg(unix)]
    fn ended_within(u: &ProcessUnits) -> Vec<(UnitRan, RanOutput)> {
        for _ in 0..6000 {
            let got = u.ended().unwrap();
            if !got.is_empty() {
                return got;
            }
            std::thread::sleep(std::time::Duration::from_millis(5)); // clock-safe: polls a real child's exit, a 30 s hang cap
        }
        vec![]
    }

    #[cfg(unix)]
    #[test_id(te5gtc9)]
    #[test]
    fn a_process_scope_returns_its_output_tails_when_it_ends() {
        let u = ProcessUnits::new(Arc::new(VirtualClock::new(0)));
        let mut sp = spec(
            "t",
            "k",
            &[
                "sh",
                "-c",
                "printf out; printf err >&2; printf %s \"$V\"; exit 4",
            ],
        );
        sp.env = vec![("V".into(), "-v".into())];
        let s = u.run_scope(&ScopeSpec::new(sp)).unwrap();
        let got = ended_within(&u);
        assert_eq!(got.len(), 1);
        assert_eq!((&got[0].0.handle, got[0].0.exit), (&s.unit, Exit::Code(4)));
        let plain = u.start(&spec("t", "plain", &["true"])).unwrap();
        let got = ended_within(&u);
        assert_eq!(
            (&got[0].0.handle, got[0].1.is_empty()),
            (&plain, true),
            "a plain start captures nothing"
        );
    }

    #[test_id(thtbvio)]
    #[test]
    fn the_backend_is_chosen_by_its_config_value() {
        let c: Arc<dyn AlarmClock> = Arc::new(VirtualClock::new(0));
        let b = from_value(c.clone(), Some("scripted")).unwrap();
        assert_eq!(b.kind(), "scripted");
        let s = b
            .scripted()
            .expect("a scripted backend hands itself to the test");
        s.install(
            "x.service",
            UnitFacts {
                state: UnitState::Active,
                main_pid: None,
                exit: None,
                since_ms: None,
            },
        );
        assert_eq!(
            b.units()
                .facts(&UnitHandle::named("x.service"))
                .unwrap()
                .state,
            UnitState::Active,
            "the units face is the scripted one"
        );
        assert!(b.completions().ran().unwrap().is_empty());
        assert_eq!(
            from_value(c.clone(), Some("process")).unwrap().kind(),
            "process"
        );
        let e = from_value(c.clone(), Some("bogus")).err().expect("refused");
        assert!(
            e.is_refused() && e.0.contains("bogus") && e.0.contains(UNITS_KEY),
            "{e}"
        );
        #[cfg(not(target_os = "linux"))]
        {
            assert!(from_value(c.clone(), Some("systemd"))
                .err()
                .expect("refused")
                .is_refused());
            assert_eq!(from_value(c, None).unwrap().kind(), "process");
        }
    }

    #[cfg(target_os = "linux")]
    mod systemd {
        use super::super::systemd::facts_from;
        use super::super::*;
        use super::spec;
        use std::time::Duration;
        use unit_run::dbus::{decode, Msg, Val, METHOD_CALL};

        #[test_id(tl1c36k)]
        #[test]
        fn start_transient_unit_encodes_name_mode_and_exec_start() {
            let mut sp = spec("land-pass", "r7", &["bin/land-pass", "--pass"]);
            sp.env = vec![("A".into(), "1".into())];
            let raw = encode_call_body(
                9,
                "org.freedesktop.systemd1",
                "/org/freedesktop/systemd1",
                "org.freedesktop.systemd1.Manager",
                "StartTransientUnit",
                &start_transient_args(&sp).unwrap(),
            );
            let m = decode(&raw).unwrap();
            assert_eq!(
                (m.kind, m.serial, m.member.as_deref()),
                (METHOD_CALL, 9, Some("StartTransientUnit"))
            );
            assert_eq!(m.body.len(), 4);
            assert_eq!(m.body[0].as_str(), Some("spira-run-land_2dpass-r7.service"));
            assert_eq!(m.body[1].as_str(), Some("fail"));
            let props = m.body[2].dict();
            let get = |k: &str| {
                props
                    .iter()
                    .find(|(n, _)| n == k)
                    .map(|(_, v)| v.clone())
                    .unwrap()
            };
            assert_eq!(
                get("Description").as_str(),
                Some("spira task land-pass key r7")
            );
            assert_eq!(get("Type").as_str(), Some("exec"));
            let Val::Var(exec) = get("ExecStart") else {
                panic!("ExecStart not a variant")
            };
            let Val::Arr(cmds) = *exec else {
                panic!("ExecStart not an array")
            };
            let Val::Struct(f) = &cmds[0] else {
                panic!("ExecStart entry not a struct")
            };
            assert_eq!(f[0].as_str(), Some("bin/land-pass"));
            assert_eq!(
                f[1],
                Val::Arr(vec![
                    Val::S("bin/land-pass".into()),
                    Val::S("--pass".into())
                ])
            );
            assert_eq!(f[2], Val::B(false));
            assert_eq!(
                get("Environment"),
                Val::Var(Box::new(Val::Arr(vec![Val::S("A=1".into())])))
            );
            for p in ["CPUAccounting", "IOAccounting", "MemoryAccounting"] {
                assert_eq!(
                    get(p),
                    Val::Var(Box::new(Val::B(true))),
                    "{p}: a unit's usage is read from its cgroup"
                );
            }
            assert_eq!(m.body[3], Val::Arr(vec![]));
        }

        /// The properties a dwarf call and the landing leg carried under `systemd-run`, as the
        /// transient unit's own: each set when given, and none when not.
        #[test_id(t90ah5a)]
        #[test]
        fn start_props_encode_as_transient_unit_properties() {
            let sp = spec("sentinel-call", "k", &["bin/dwarf"]);
            let props = UnitProps {
                start_timeout_ms: Some(3_600_000),
                runtime_max_ms: Some(900_000),
                io_class: Some("idle".into()),
                io_weight: Some(10),
                nice: Some(5),
                cpu_quota_pct: Some(200),
                cpu_weight: Some(20),
                memory_max_bytes: Some(1 << 30),
                exec_stop_post: vec![vec!["bin/true".into(), "x".into()]],
                output_append: Some("run/landing.log".into()),
            };
            let raw = encode_call_body(
                3,
                "d",
                "/p",
                "i",
                "StartTransientUnit",
                &start_transient_args_with(&sp, &props).unwrap(),
            ); // not a path: a D-Bus object path
            let m = decode(&raw).unwrap();
            let got = m.body[2].dict();
            let get = |k: &str| {
                got.iter()
                    .find(|(n, _)| n == k)
                    .map(|(_, v)| v.clone())
                    .unwrap_or_else(|| panic!("{k} not set"))
            };
            let var = |v: Val| Val::Var(Box::new(v));
            assert_eq!(get("TimeoutStartUSec"), var(Val::U(3_600_000_000)));
            assert_eq!(get("RuntimeMaxUSec"), var(Val::U(900_000_000)));
            assert_eq!(get("IOSchedulingClass"), var(Val::I(3)));
            assert_eq!(get("IOWeight"), var(Val::U(10)));
            assert_eq!(get("Nice"), var(Val::I(5)));
            assert_eq!(get("CPUQuotaPerSecUSec"), var(Val::U(2_000_000)));
            assert_eq!(get("CPUWeight"), var(Val::U(20)));
            assert_eq!(get("MemoryMax"), var(Val::U(1 << 30)));
            assert_eq!(
                get("StandardOutputFileToAppend"),
                var(Val::S("run/landing.log".into()))
            );
            assert_eq!(
                get("StandardErrorFileToAppend"),
                var(Val::S("run/landing.log".into()))
            );
            let Val::Var(post) = get("ExecStopPost") else {
                panic!("ExecStopPost not a variant")
            };
            let Val::Arr(cmds) = *post else {
                panic!("ExecStopPost not an array")
            };
            assert_eq!(cmds.len(), 1);
            let bare = start_transient_args_with(&sp, &UnitProps::default()).unwrap();
            assert_eq!(
                bare,
                start_transient_args(&sp).unwrap(),
                "no properties is the plain start"
            );
            assert!(
                start_transient_args_with(
                    &sp,
                    &UnitProps {
                        io_class: Some("lazy".into()),
                        ..UnitProps::default()
                    }
                )
                .is_err(),
                "an unknown IO class refuses"
            );
        }

        fn d(pairs: &[(&str, Val)]) -> Vec<(String, Val)> {
            pairs
                .iter()
                .map(|(k, v)| (k.to_string(), Val::Var(Box::new(v.clone()))))
                .collect()
        }

        #[test_id(tcotmrg)]
        #[test]
        fn unit_and_service_properties_fold_into_facts() {
            let unit = d(&[
                ("LoadState", Val::S("loaded".into())),
                ("ActiveState", Val::S("failed".into())),
                ("StateChangeTimestamp", Val::U(7_000_000)),
            ]);
            let svc = d(&[
                ("ExecMainCode", Val::I(2)),
                ("ExecMainStatus", Val::I(9)),
                ("MainPID", Val::U(0)),
            ]);
            assert_eq!(
                facts_from(&unit, &svc),
                UnitFacts {
                    state: UnitState::Failed,
                    main_pid: None,
                    exit: Some(Exit::Signal(9)),
                    since_ms: Some(7_000)
                }
            );
            let unit = d(&[
                ("LoadState", Val::S("loaded".into())),
                ("ActiveState", Val::S("active".into())),
            ]);
            let svc = d(&[("ExecMainCode", Val::I(0)), ("MainPID", Val::U(42))]);
            assert_eq!(
                facts_from(&unit, &svc),
                UnitFacts {
                    state: UnitState::Active,
                    main_pid: Some(42),
                    exit: None,
                    since_ms: None
                }
            );
            assert_eq!(
                facts_from(&d(&[("LoadState", Val::S("not-found".into()))]), &[]).state,
                UnitState::Absent
            );
        }

        type Callback = Arc<dyn Fn() + Send + Sync>;

        /// A call's member and its arguments.
        type Sent = (String, Vec<Arg>);

        /// A bus that records calls, answers from a table keyed `<member> <path> <first arg>`,
        /// and hands out the signals pushed into it, oldest first.
        #[derive(Clone, Default)]
        struct Fake {
            calls: Arc<Mutex<Vec<String>>>,
            sent: Arc<Mutex<Vec<Sent>>>,
            answers: Arc<Mutex<BTreeMap<String, Vec<Val>>>>,
            errors: Arc<Mutex<BTreeMap<String, String>>>,
            bounds: Arc<Mutex<Vec<Duration>>>,
            signals: Arc<Mutex<VecDeque<Msg>>>,
            wire: Arc<
                std::sync::OnceLock<(
                    std::os::unix::net::UnixStream,
                    std::os::unix::net::UnixStream,
                )>,
            >,
            on_pending: Arc<Mutex<Option<Callback>>>,
            /// Told each time the held signals have all been taken.
            emptied: Arc<tokio::sync::Notify>,
        }

        impl Fake {
            fn answer(&self, key: &str, v: Vec<Val>) {
                self.answers.lock().unwrap().insert(key.into(), v);
            }
            fn signal(&self, m: Msg) {
                self.signals.lock().unwrap().push_back(m);
            }
            fn calls(&self) -> Vec<String> {
                self.calls.lock().unwrap().clone()
            }
            fn units(&self) -> SystemdUnits<FakeBus> {
                SystemdUnits::new(
                    FakeBus(self.clone()),
                    Arc::new(crate::ports::VirtualClock::new(0)),
                )
                .unwrap()
            }
        }

        struct FakeBus(Fake);

        impl Bus for FakeBus {
            fn call(
                &mut self,
                _dest: &str,
                path: &str,
                _iface: &str,
                member: &str,
                args: &[Arg],
            ) -> std::result::Result<Vec<Val>, String> {
                let first = match args.first() {
                    Some(Arg::S(s)) => s.clone(),
                    Some(Arg::Arr(_, a)) => a
                        .iter()
                        .filter_map(|x| {
                            if let Arg::S(s) = x {
                                Some(s.clone())
                            } else {
                                None
                            }
                        })
                        .collect::<Vec<_>>()
                        .join(","),
                    _ => String::new(),
                };
                let key = format!("{member} {path} {first}");
                self.0.calls.lock().unwrap().push(key.clone());
                self.0
                    .sent
                    .lock()
                    .unwrap()
                    .push((member.into(), args.to_vec()));
                if let Some(e) = self.0.errors.lock().unwrap().get(&key) {
                    return Err(e.clone());
                }
                if let Some(v) = self.0.answers.lock().unwrap().get(&key) {
                    return Ok(v.clone());
                }
                Ok(match member {
                    "LoadUnit" => vec![Val::S("/org/freedesktop/systemd1/unit/x".into())],
                    _ => vec![],
                })
            }
            fn next_signal(&mut self, _: Duration) -> std::result::Result<Option<Msg>, String> {
                let m = self.0.signals.lock().unwrap().pop_front();
                if m.is_none() {
                    self.0.emptied.notify_one();
                }
                Ok(m)
            }
            fn unread(&mut self, m: Msg) {
                self.0.signals.lock().unwrap().push_front(m);
            }
            fn try_clone_fd(&self) -> std::result::Result<std::os::fd::OwnedFd, String> {
                let (bus_end, _) = self
                    .0
                    .wire
                    .get_or_init(|| std::os::unix::net::UnixStream::pair().unwrap());
                bus_end
                    .try_clone()
                    .map(Into::into)
                    .map_err(|e| e.to_string())
            }
            fn on_pending(&mut self, f: Arc<dyn Fn() + Send + Sync>) {
                *self.0.on_pending.lock().unwrap() = Some(f);
            }
            fn bound(&mut self, within: Option<Duration>) {
                self.0.bounds.lock().unwrap().extend(within);
                let bound = if within.is_some() { "bound" } else { "unbound" };
                self.0.calls.lock().unwrap().push(bound.into());
            }
        }

        #[test_id(tuj0ti4)]
        #[test]
        fn restart_and_stop_go_to_the_unit_object_and_start_to_the_manager() {
            let f = Fake::default();
            let u = f.units();
            let h = UnitHandle::named("spira-runtime.service");
            u.restart(&h).unwrap();
            u.stop(&h).unwrap();
            u.start(&spec("t", "k", &["bin/true"])).unwrap();
            let c = f.calls();
            assert_eq!(
                c.iter().filter(|l| l.starts_with("AddMatch")).count(),
                3,
                "unit properties, the manager's owner, and JobRemoved"
            );
            assert!(c
                .iter()
                .any(|l| l.starts_with("AddMatch") && l.contains("member='JobRemoved'")));
            assert!(c.contains(&"Subscribe /org/freedesktop/systemd1 ".to_string()));
            let tail: Vec<&str> = c.iter().skip(4).map(String::as_str).collect();
            assert_eq!(
                tail,
                vec![
                    "LoadUnit /org/freedesktop/systemd1 spira-runtime.service",
                    "Restart /org/freedesktop/systemd1/unit/x replace",
                    "LoadUnit /org/freedesktop/systemd1 spira-runtime.service",
                    "Stop /org/freedesktop/systemd1/unit/x replace",
                    "StartTransientUnit /org/freedesktop/systemd1 spira-run-t-k.service",
                ]
            );
        }

        fn changed_signal(path: &str, props: Vec<(&str, Val)>) -> Msg {
            Msg {
                kind: unit_run::dbus::SIGNAL,
                serial: 0,
                reply_serial: None,
                path: Some(path.into()),
                interface: None,
                member: Some("PropertiesChanged".into()),
                error: None,
                body: vec![
                    Val::S("org.freedesktop.systemd1.Unit".into()),
                    Val::Arr(
                        props
                            .into_iter()
                            .map(|(k, v)| {
                                Val::Struct(vec![Val::S(k.into()), Val::Var(Box::new(v))])
                            })
                            .collect(),
                    ),
                ],
            }
        }

        #[test_id(t2vg39e)]
        #[test]
        fn a_watch_reads_invocations_and_stop_bounds_as_typed_values_and_skips_other_signals() {
            let f = Fake::default();
            let path = "/org/freedesktop/systemd1/unit/x";
            f.answer(
                &format!("GetAll {path} org.freedesktop.systemd1.Unit"),
                vec![Val::Arr(vec![
                    Val::Struct(vec![
                        Val::S("InvocationID".into()),
                        Val::Var(Box::new(Val::Arr(vec![Val::U(0xab); 16]))),
                    ]),
                    Val::Struct(vec![
                        Val::S("ActiveState".into()),
                        Val::Var(Box::new(Val::S("active".into()))),
                    ]),
                ])],
            );
            f.answer(
                &format!("GetAll {path} org.freedesktop.systemd1.Service"),
                vec![Val::Arr(vec![Val::Struct(vec![
                    Val::S("TimeoutStopUSec".into()),
                    Val::Var(Box::new(Val::U(u64::MAX))),
                ])])],
            );
            let mut w = UnitWatch::over(FakeBus(f.clone())).unwrap();
            assert_eq!(
                w.read("dolt-beads.service").unwrap(),
                UnitChange {
                    unit: "dolt-beads.service".into(),
                    invocation: Some("ab".repeat(16)),
                    active: Some("active".into()),
                }
            );
            assert_eq!(w.stop_bound("dolt-beads.service"), Ok(None));
            f.signal(changed_signal(
                &unit_run::dbus::unit_object_path("dolt-beads.service"),
                vec![("Description", Val::S("x".into()))],
            ));
            f.signal(changed_signal(
                &unit_run::dbus::unit_object_path("dolt-beads.service"),
                vec![
                    ("InvocationID", Val::Arr(vec![Val::U(0); 16])),
                    ("ActiveState", Val::S("deactivating".into())),
                ],
            ));
            let got = w.next(Duration::ZERO).unwrap().unwrap();
            assert_eq!(
                (
                    got.unit.as_str(),
                    got.invocation.as_deref(),
                    got.active.as_deref()
                ),
                ("dolt-beads.service", Some(""), Some("deactivating")),
                "a signal that states neither is skipped; an all-zero id is none"
            );
        }

        fn props(entries: &[(&str, &str)]) -> Vec<Val> {
            vec![Val::Arr(
                entries
                    .iter()
                    .map(|(k, v)| {
                        Val::Struct(vec![
                            Val::S((*k).into()),
                            Val::Var(Box::new(Val::S((*v).into()))),
                        ])
                    })
                    .collect(),
            )]
        }

        const PATH_X: &str = "/org/freedesktop/systemd1/unit/x";

        #[test_id(tfwyt8g)]
        #[test]
        fn a_watch_reads_active_state_result_and_type_as_the_manager_states_them_under_one_bound() {
            let f = Fake::default();
            f.answer(
                &format!("GetAll {PATH_X} org.freedesktop.systemd1.Unit"),
                props(&[("LoadState", "loaded"), ("ActiveState", "failed")]),
            );
            f.answer(
                &format!("GetAll {PATH_X} org.freedesktop.systemd1.Service"),
                props(&[("Result", "exit-code"), ("Type", "oneshot")]),
            );
            let mut w = UnitWatch::over(FakeBus(f.clone())).unwrap();
            let before = f.calls().len();
            assert_eq!(
                w.state("job.service"),
                Ok(Some(ShownState {
                    active: "failed".into(),
                    result: "exit-code".into(),
                    kind: "oneshot".into(),
                }))
            );
            assert_eq!(*f.bounds.lock().unwrap(), [super::super::MAX_UNIT_WAIT]);
            assert_eq!(
                f.calls()[before..],
                [
                    "bound".to_string(),
                    "LoadUnit /org/freedesktop/systemd1 job.service".into(),
                    format!("GetAll {PATH_X} org.freedesktop.systemd1.Unit"),
                    format!("GetAll {PATH_X} org.freedesktop.systemd1.Service"),
                    "unbound".into(),
                ]
            );
        }

        #[test_id(t8p4y68)]
        #[test]
        fn a_watch_read_fails_with_the_bus_error_of_the_call_that_failed() {
            let unit = format!("GetAll {PATH_X} org.freedesktop.systemd1.Unit");
            let service = format!("GetAll {PATH_X} org.freedesktop.systemd1.Service");
            for broken in [&unit, &service] {
                let f = Fake::default();
                f.answer(
                    &unit,
                    props(&[("LoadState", "loaded"), ("ActiveState", "active")]),
                );
                f.errors
                    .lock()
                    .unwrap()
                    .insert(broken.clone(), "GetAll: no reply within 5s".into());
                let mut w = UnitWatch::over(FakeBus(f.clone())).unwrap();
                assert_eq!(
                    w.state("web.service"),
                    Err("GetAll: no reply within 5s".into()),
                    "{broken}"
                );
                if broken == &unit {
                    assert_eq!(
                        w.read("web.service"),
                        Err("GetAll: no reply within 5s".into())
                    );
                } else {
                    assert_eq!(
                        w.stop_bound("web.service"),
                        Err("GetAll: no reply within 5s".into())
                    );
                }
            }
        }

        #[test_id(toeu29n)]
        #[test]
        fn a_watch_reads_a_unit_that_is_no_service_with_no_result_or_type() {
            let f = Fake::default();
            f.answer(
                &format!("GetAll {PATH_X} org.freedesktop.systemd1.Unit"),
                props(&[("LoadState", "loaded"), ("ActiveState", "active")]),
            );
            let mut w = UnitWatch::over(FakeBus(f.clone())).unwrap();
            assert_eq!(
                w.state("sweep.timer"),
                Ok(Some(ShownState {
                    active: "active".into(),
                    ..ShownState::default()
                }))
            );
        }

        #[test_id(tvtqxb7)]
        #[test]
        fn a_watch_states_no_state_for_a_unit_the_manager_does_not_have() {
            let f = Fake::default();
            f.answer(
                &format!("GetAll {PATH_X} org.freedesktop.systemd1.Unit"),
                props(&[("LoadState", "not-found"), ("ActiveState", "inactive")]),
            );
            let mut w = UnitWatch::over(FakeBus(f.clone())).unwrap();
            assert_eq!(w.state("gone.service"), Ok(None));
            f.errors.lock().unwrap().insert(
                "LoadUnit /org/freedesktop/systemd1 gone.service".into(),
                "LoadUnit: org.freedesktop.systemd1.NoSuchUnit".into(),
            );
            assert_eq!(w.state("gone.service"), Ok(None));
        }

        const SILENT: &str = "GetAll: no reply within 5s";

        #[test_id(tn6k2vr)]
        #[test]
        fn a_unit_whose_read_gets_no_reply_is_unknown_and_not_absent() {
            let f = Fake::default();
            let key = format!("GetAll {PATH_X} org.freedesktop.systemd1.Unit");
            f.errors.lock().unwrap().insert(key.clone(), SILENT.into());
            let u = f.units();
            let h = UnitHandle::named("web.service");
            let e = u.facts(&h).unwrap_err();
            assert!(super::super::unanswered(&e.0), "{e:?}");
            f.errors.lock().unwrap().insert(
                key,
                "GetAll: org.freedesktop.DBus.Error.UnknownObject".into(),
            );
            assert_eq!(u.facts(&h).unwrap().state, UnitState::Absent);
        }

        #[test_id(tx4p9cm)]
        #[test]
        fn a_start_with_no_reply_was_sent_and_a_refused_one_fails() {
            let f = Fake::default();
            let u = f.units();
            let spec = UnitSpec {
                task: "t".into(),
                key: "k".into(),
                argv: vec!["true".into()],
                env: vec![],
                cwd: None,
            };
            let h = UnitHandle::of("t", "k").unwrap();
            let key = format!("StartTransientUnit /org/freedesktop/systemd1 {}", h.name);
            f.errors
                .lock()
                .unwrap()
                .insert(key.clone(), "StartTransientUnit: no reply within 5s".into());
            assert_eq!(u.start(&spec).unwrap(), h);
            f.errors.lock().unwrap().insert(
                key,
                "StartTransientUnit: org.freedesktop.DBus.Error.InvalidArgs".into(),
            );
            assert!(u.start(&spec).is_err());
        }

        #[test_id(tj8w3fb)]
        #[test]
        fn a_question_with_no_reply_is_asked_again_and_a_refusal_is_not() {
            let asks = |first: &str, silent: u32| {
                let mut n = 0;
                let got = super::super::asked_again(|| {
                    n += 1;
                    if n <= silent {
                        Err(first.to_string())
                    } else {
                        Ok(())
                    }
                });
                (got.is_ok(), n)
            };
            assert_eq!(asks(SILENT, 2), (true, 3));
            assert_eq!(asks("GetAll: NoSuchUnit", 2), (false, 1));
            assert_eq!(asks(SILENT, u32::MAX), (false, super::super::ASKS));
        }

        #[test_id(tuo6dtt)]
        #[test]
        fn installed_unit_verbs_are_manager_methods_and_file_changes_reload() {
            let f = Fake::default();
            let u = f.units();
            let h = UnitHandle::named("spira-loom.service");
            u.start_installed(&h).unwrap();
            u.enable(&h).unwrap();
            u.disable(&h).unwrap();
            u.reset_failed(&h).unwrap();
            let c = f.calls();
            let tail: Vec<&str> = c.iter().skip(4).map(String::as_str).collect();
            assert_eq!(
                tail,
                vec![
                    "StartUnit /org/freedesktop/systemd1 spira-loom.service",
                    "EnableUnitFiles /org/freedesktop/systemd1 spira-loom.service",
                    "Reload /org/freedesktop/systemd1 ",
                    "DisableUnitFiles /org/freedesktop/systemd1 spira-loom.service",
                    "Reload /org/freedesktop/systemd1 ",
                    "ResetFailedUnit /org/freedesktop/systemd1 spira-loom.service",
                ]
            );
            let sent = f.sent.lock().unwrap().clone();
            let sig = |m: &str| {
                sent.iter()
                    .find(|(n, _)| n == m)
                    .map(|(_, a)| encode_args(a).0)
                    .unwrap()
            };
            assert_eq!(
                (
                    sig("StartUnit"),
                    sig("EnableUnitFiles"),
                    sig("DisableUnitFiles"),
                    sig("ResetFailedUnit")
                ),
                ("ss".into(), "asbb".into(), "asb".into(), "s".into())
            );
        }

        fn changed(path: &str, props: Vec<(String, Val)>) -> Msg {
            let body = vec![
                Val::S("org.freedesktop.systemd1.Unit".into()),
                Val::Arr(
                    props
                        .into_iter()
                        .map(|(k, v)| Val::Struct(vec![Val::S(k), v]))
                        .collect(),
                ),
                Val::Arr(vec![]),
            ];
            Msg {
                kind: unit_run::dbus::SIGNAL,
                serial: 1,
                reply_serial: None,
                path: Some(path.into()),
                interface: Some("org.freedesktop.DBus.Properties".into()),
                member: Some("PropertiesChanged".into()),
                error: None,
                body,
            }
        }

        fn dict(pairs: &[(&str, Val)]) -> Val {
            Val::Arr(
                d(pairs)
                    .into_iter()
                    .map(|(k, v)| Val::Struct(vec![Val::S(k), v]))
                    .collect(),
            )
        }

        const UNIT: &str = "org.freedesktop.systemd1.Unit";

        #[test_id(tlr48v3)]
        #[test]
        fn detail_reads_the_unit_and_its_type_interface() {
            let f = Fake::default();
            let p = "/org/freedesktop/systemd1/unit/x";
            f.answer(
                &format!("GetAll {p} {UNIT}"),
                vec![dict(&[
                    ("LoadState", Val::S("loaded".into())),
                    ("UnitFileState", Val::S("enabled".into())),
                    ("ActiveState", Val::S("active".into())),
                    ("SubState", Val::S("running".into())),
                    ("InvocationID", Val::Arr(vec![Val::U(0xab); 16])),
                ])],
            );
            f.answer(
                &format!("GetAll {p} org.freedesktop.systemd1.Service"),
                vec![dict(&[
                    ("Result", Val::S("success".into())),
                    ("MainPID", Val::U(42)),
                    ("NRestarts", Val::U(2)),
                    ("ExecMainStartTimestamp", Val::U(9_000_000)),
                    (
                        "ControlGroup",
                        Val::S("user.slice/spira-loom.service".into()),
                    ),
                    (
                        "Environment",
                        Val::Arr(vec![
                            Val::S("SPIRA_RELEASE=/r/abc".into()),
                            Val::S("A=1".into()),
                        ]),
                    ),
                ])],
            );
            let d = f
                .units()
                .detail(&UnitHandle::named("spira-loom.service"))
                .unwrap();
            assert_eq!(
                d,
                UnitDetail {
                    name: "spira-loom.service".into(),
                    state: UnitState::Active,
                    exit: None,
                    since_ms: None,
                    load_state: Some("loaded".into()),
                    unit_file_state: Some("enabled".into()),
                    active_state: Some("active".into()),
                    sub_state: Some("running".into()),
                    result: Some("success".into()),
                    main_pid: Some(42),
                    n_restarts: Some(2),
                    invocation_id: Some("ab".repeat(16)),
                    exec_main_start_ms: Some(9_000),
                    control_group: Some("user.slice/spira-loom.service".into()),
                    environment: vec!["SPIRA_RELEASE=/r/abc".into(), "A=1".into()],
                }
            );
            assert_eq!(
                f.units()
                    .facts(&UnitHandle::named("spira-loom.service"))
                    .unwrap(),
                d.facts()
            );
        }

        fn listed(name: &str, active: &str, path: &str) -> Val {
            let s = |v: &str| Val::S(v.into());
            Val::Struct(vec![
                s(name),
                s("d"),
                s("loaded"),
                s(active),
                s("running"),
                s(""),
                s(path),
                Val::U(0),
                s(""),
                s("/"),
            ])
        }

        #[test_id(tb64h0w)]
        #[test]
        fn list_joins_loaded_units_with_unit_files_and_timers_carry_their_next_elapse() {
            let f = Fake::default();
            let (a, t) = (
                "/org/freedesktop/systemd1/unit/a",
                "/org/freedesktop/systemd1/unit/t",
            );
            f.answer(
                "ListUnitsByPatterns /org/freedesktop/systemd1 ",
                vec![Val::Arr(vec![
                    listed("spira-a.service", "active", a),
                    listed("spira-t.timer", "active", t),
                ])],
            );
            f.answer(
                "ListUnitFilesByPatterns /org/freedesktop/systemd1 ",
                vec![Val::Arr(vec![
                    Val::Struct(vec![
                        Val::S("etc/systemd/user/spira-a.service".into()),
                        Val::S("enabled".into()),
                    ]),
                    Val::Struct(vec![
                        Val::S("etc/systemd/user/spira-off.service".into()),
                        Val::S("disabled".into()),
                    ]),
                ])],
            );
            f.answer(
                &format!("GetAll {a} {UNIT}"),
                vec![dict(&[
                    ("LoadState", Val::S("loaded".into())),
                    ("ActiveState", Val::S("active".into())),
                    ("UnitFileState", Val::S("enabled".into())),
                ])],
            );
            f.answer(
                &format!("GetAll {t} {UNIT}"),
                vec![dict(&[
                    ("LoadState", Val::S("loaded".into())),
                    ("ActiveState", Val::S("active".into())),
                ])],
            );
            f.answer(
                &format!("GetAll {t} org.freedesktop.systemd1.Timer"),
                vec![dict(&[
                    ("Unit", Val::S("spira-t.service".into())),
                    ("NextElapseUSecRealtime", Val::U(60_000_000)),
                    ("NextElapseUSecMonotonic", Val::U(0)),
                    ("LastTriggerUSec", Val::U(1_000_000)),
                ])],
            );
            let u = f.units();
            let l = u.list("spira-*").unwrap();
            let rows: Vec<(&str, UnitState, Option<&str>)> = l
                .iter()
                .map(|d| (d.name.as_str(), d.state, d.unit_file_state.as_deref()))
                .collect();
            assert_eq!(
                rows,
                [
                    ("spira-a.service", UnitState::Active, Some("enabled")),
                    ("spira-off.service", UnitState::Inactive, Some("disabled")),
                    ("spira-t.timer", UnitState::Active, None)
                ]
            );
            let sent = f.sent.lock().unwrap().clone();
            let (_, args) = sent
                .iter()
                .find(|(m, _)| m == "ListUnitsByPatterns")
                .unwrap();
            assert_eq!(
                args[1],
                Arg::Arr("s", vec![Arg::S("spira-*".into())]),
                "the glob goes to the manager as its pattern"
            );
            let timers = u.timers("spira-*").unwrap();
            assert_eq!(
                timers,
                [TimerFacts {
                    name: "spira-t.timer".into(),
                    unit: Some("spira-t.service".into()),
                    active_state: Some("active".into()),
                    next_elapse_ms: Some(60_000),
                    next_elapse_monotonic_ms: None,
                    last_trigger_ms: Some(1_000)
                }]
            );
        }

        #[test_id(t4g0bsv)]
        #[test]
        fn live_states_asks_the_manager_once_and_reads_no_unit_back() {
            let f = Fake::default();
            let (a, b) = (
                "/org/freedesktop/systemd1/unit/a",
                "/org/freedesktop/systemd1/unit/b",
            );
            f.answer(
                "ListUnitsByPatterns /org/freedesktop/systemd1 ",
                vec![Val::Arr(vec![
                    listed("spira-b.service", "failed", b),
                    listed("spira-a.service", "reloading", a),
                ])],
            );
            let u = f.units();
            let before = f.sent.lock().unwrap().len();
            let states = u.live_states("spira-*").unwrap();
            assert_eq!(
                states,
                [
                    ("spira-a.service".to_string(), UnitState::Active),
                    ("spira-b.service".to_string(), UnitState::Failed)
                ]
            );
            assert_eq!(
                f.sent.lock().unwrap()[before..],
                [(
                    "ListUnitsByPatterns".to_string(),
                    vec![
                        Arg::Arr("s", vec![]),
                        Arg::Arr("s", vec![Arg::S("spira-*".into())])
                    ]
                )]
            );
        }

        #[test_id(tol24a0)]
        #[test]
        fn scope_args_carry_limits_and_the_capture_files() {
            let mut sp = ScopeSpec::new(spec("build", "k", &["bin/cargo", "build"]));
            sp.unit.cwd = Some("src".into());
            sp.unit.env = vec![("A".into(), "1".into())];
            sp.cpu_quota_pct = Some(250);
            sp.memory_max_bytes = Some(2 << 30);
            let raw = encode_call_body(
                1,
                "d",
                "/p",
                "i",
                "StartTransientUnit",
                &scope_args(
                    &sp,
                    std::path::Path::new("run/o"),
                    std::path::Path::new("run/e"),
                )
                .unwrap(),
            ); // not a path: a D-Bus object path
            let m = decode(&raw).unwrap();
            let props = m.body[2].dict();
            let get = |k: &str| {
                props
                    .iter()
                    .find(|(n, _)| n == k)
                    .map(|(_, v)| v.clone())
                    .unwrap_or_else(|| panic!("no {k}"))
            };
            assert_eq!(get("CPUQuotaPerSecUSec").as_u64(), Some(2_500_000));
            assert_eq!(get("MemoryMax").as_u64(), Some(2 << 30));
            assert_eq!(get("StandardOutputFile").as_str(), Some("run/o"));
            assert_eq!(get("StandardErrorFile").as_str(), Some("run/e"));
            assert_eq!(get("WorkingDirectory").as_str(), Some("src"));
            assert_eq!(
                get("Environment"),
                Val::Var(Box::new(Val::Arr(vec![Val::S("A=1".into())])))
            );
        }

        fn run(f: &Fake, path: &str, inv: u8, start_us: u64, end_us: u64, end: &str) {
            f.signal(changed(
                path,
                d(&[
                    ("ActiveState", Val::S("active".into())),
                    ("InvocationID", Val::Arr(vec![Val::U(inv as u64); 16])),
                    ("InactiveExitTimestamp", Val::U(start_us)),
                ]),
            ));
            f.signal(changed(
                path,
                d(&[
                    ("ActiveState", Val::S(end.into())),
                    ("InactiveEnterTimestamp", Val::U(end_us)),
                ]),
            ));
        }

        #[test_id(t34cg8v)]
        #[test]
        fn a_scope_another_process_started_ends_with_the_tails_of_its_capture_files() {
            let dir = testkit::TempDir::new("units-scope-elsewhere");
            let (starter, reader) = (Fake::default(), Fake::default());
            let started = starter
                .units()
                .with_capture_dir(Some(dir.path().to_path_buf()))
                .run_scope(&ScopeSpec::new(spec("build", "k", &["bin/cargo"])))
                .unwrap();
            let name = &started.unit.name;
            let (out, err) = (
                dir.path().join(format!("{name}.stdout")),
                dir.path().join(format!("{name}.stderr")),
            );
            std::fs::write(&out, "certified").unwrap();
            std::fs::write(&err, "warned").unwrap();
            let u = reader
                .units()
                .with_capture_dir(Some(dir.path().to_path_buf()));
            run(
                &reader,
                &unit_run::dbus::unit_object_path(name),
                3,
                1_000_000,
                2_000_000,
                "inactive",
            );
            let ended = u.ended().unwrap();
            assert_eq!(ended.len(), 1);
            assert_eq!(ended[0].1.stdout_tail.as_deref(), Some("certified"));
            assert_eq!(ended[0].1.stderr_tail.as_deref(), Some("warned"));
            assert!(
                !out.exists() && !err.exists(),
                "the capture files go once read"
            );
        }

        #[test_id(tjdtpnm)]
        #[test]
        fn a_reader_that_drops_output_leaves_the_capture_files_to_the_one_that_routes_them() {
            let dir = testkit::TempDir::new("units-scope-reader");
            let (starter, reader) = (Fake::default(), Fake::default());
            let router = starter
                .units()
                .with_capture_dir(Some(dir.path().to_path_buf()));
            let started = router
                .run_scope(&ScopeSpec::new(spec("build", "k", &["bin/cargo"])))
                .unwrap();
            let name = &started.unit.name;
            let (out, err) = (
                dir.path().join(format!("{name}.stdout")),
                dir.path().join(format!("{name}.stderr")),
            );
            std::fs::write(&out, "certified").unwrap();
            std::fs::write(&err, "warned").unwrap();
            let path = unit_run::dbus::unit_object_path(name);
            for f in [&starter, &reader] {
                run(f, &path, 3, 1_000_000, 2_000_000, "inactive");
            }
            let dropped = reader
                .units()
                .with_capture_dir(Some(dir.path().to_path_buf()))
                .ran()
                .unwrap();
            assert_eq!(dropped.len(), 1, "the reader saw the end");
            let ended = router.ended().unwrap();
            assert_eq!(ended.len(), 1);
            assert_eq!(ended[0].1.stdout_tail.as_deref(), Some("certified"));
            assert_eq!(ended[0].1.stderr_tail.as_deref(), Some("warned"));
        }

        #[test_id(tt4dhak)]
        #[test]
        fn a_scope_run_ends_with_the_tails_of_its_capture_files() {
            let dir = testkit::TempDir::new("units-scope");
            let f = Fake::default();
            let u = f.units().with_capture_dir(Some(dir.path().to_path_buf()));
            let s = u
                .run_scope(&ScopeSpec::new(spec("build", "k", &["bin/cargo"])))
                .unwrap();
            let sent = f.sent.lock().unwrap().clone();
            let (_, args) = sent
                .iter()
                .find(|(m, _)| m == "StartTransientUnit")
                .unwrap();
            let Arg::Arr(_, props) = &args[2] else {
                panic!("no properties")
            };
            let file = |k: &str| {
                props
                    .iter()
                    .find_map(|p| match p {
                        Arg::Struct(kv) if kv[0] == Arg::S(k.into()) => match &kv[1] {
                            Arg::Var(v) => match &**v {
                                Arg::S(s) => Some(std::path::PathBuf::from(s)),
                                _ => None,
                            },
                            _ => None,
                        },
                        _ => None,
                    })
                    .unwrap()
            };
            let (out, err) = (file("StandardOutputFile"), file("StandardErrorFile"));
            assert!(out.starts_with(dir.path()) && err.starts_with(dir.path()));
            assert_eq!(
                std::fs::read(&out).unwrap(),
                b"",
                "created empty, so a stale file is never read back"
            );
            std::fs::write(&out, "x".repeat(10_000) + "end").unwrap();
            std::fs::write(&err, "oops").unwrap();
            run(
                &f,
                &unit_run::dbus::unit_object_path(&s.unit.name),
                3,
                1_000_000,
                2_000_000,
                "failed",
            );
            let ended = u.ended().unwrap();
            assert_eq!(ended.len(), 1);
            assert_eq!(ended[0].0.handle, s.unit);
            let o = ended[0].1.stdout_tail.clone().unwrap();
            assert_eq!((o.len(), o.ends_with("end")), (TAIL_MAX, true));
            assert_eq!(ended[0].1.stderr_tail.as_deref(), Some("oops"));
            assert!(
                !out.exists() && !err.exists(),
                "the capture files go once read"
            );
            let no_dir = Fake::default().units().with_capture_dir(None);
            assert!(no_dir
                .run_scope(&ScopeSpec::new(spec("b", "k", &["bin/x"])))
                .unwrap_err()
                .is_refused());
        }

        #[test_id(t1bvyjg)]
        #[test]
        fn installed_and_task_units_both_end_as_unit_ran() {
            let f = Fake::default();
            let ours = "/org/freedesktop/systemd1/unit/spira_2drun_2dt_2dk_2eservice";
            let installed = "/org/freedesktop/systemd1/unit/spira_2dloom_2eservice";
            run(&f, ours, 7, 1_000_000, 4_500_000, "inactive");
            run(&f, installed, 8, 2_000_000, 3_000_000, "inactive");
            let u = f.units();
            let ran = u.ran().unwrap();
            assert_eq!(
                ran,
                vec![
                    UnitRan {
                        handle: UnitHandle::of("t", "k").unwrap(),
                        exit: Exit::Code(0),
                        duration_ms: 3_500
                    },
                    UnitRan {
                        handle: UnitHandle::named("spira-loom.service"),
                        exit: Exit::Code(0),
                        duration_ms: 1_000
                    },
                ]
            );
            assert_eq!(ran[0].key_for("t").as_deref(), Some("k"));
            assert_eq!(
                ran[1].handle.owner(),
                None,
                "an installed unit belongs to no task"
            );
            assert!(u.ran().unwrap().is_empty());
        }

        #[test_id(tcwapq0)]
        #[test]
        fn a_run_followed_again_after_a_restart_ends_once_and_a_run_never_followed_ends_not_at_all()
        {
            let f = Fake::default();
            let held = unit_run::dbus::unit_object_path("held.service");
            let stranger = unit_run::dbus::unit_object_path("stranger.service");
            f.answer(
                "LoadUnit /org/freedesktop/systemd1 held.service",
                vec![Val::S(held.clone())],
            );
            f.answer(
                &format!("GetAll {held} {UNIT}"),
                vec![dict(&[
                    ("ActiveState", Val::S("active".into())),
                    ("InvocationID", Val::Arr(vec![Val::U(9); 16])),
                    ("InactiveExitTimestamp", Val::U(1_000_000)),
                ])],
            );
            let u = f.units();
            u.follow(&["held.service".to_string()]).unwrap();
            assert_eq!(u.following().unwrap(), ["held.service"]);
            assert!(u.ended().unwrap().is_empty());
            f.signal(changed(
                &stranger,
                d(&[
                    ("ActiveState", Val::S("inactive".into())),
                    ("InactiveEnterTimestamp", Val::U(3_000_000)),
                ]),
            ));
            f.signal(changed(
                &held,
                d(&[
                    ("ActiveState", Val::S("inactive".into())),
                    ("InactiveEnterTimestamp", Val::U(2_000_000)),
                ]),
            ));
            let ended: Vec<UnitRan> = u.ended().unwrap().into_iter().map(|(r, _)| r).collect();
            assert_eq!(
                ended,
                [UnitRan {
                    handle: UnitHandle::named("held.service"),
                    exit: Exit::Code(0),
                    duration_ms: 1_000
                }]
            );
            assert!(u.ended().unwrap().is_empty());
            assert!(u.following().unwrap().is_empty());
        }

        fn job_removed(unit: &str, result: &str) -> Msg {
            let body = vec![
                Val::U(5),
                Val::S("/org/freedesktop/systemd1/job/5".into()),
                Val::S(unit.into()),
                Val::S(result.into()),
            ];
            Msg {
                kind: unit_run::dbus::SIGNAL,
                serial: 2,
                reply_serial: None,
                path: Some("/org/freedesktop/systemd1".into()),
                interface: Some("org.freedesktop.systemd1.Manager".into()),
                member: Some("JobRemoved".into()),
                error: None,
                body,
            }
        }

        fn manager_signal(member: &str) -> Msg {
            Msg {
                kind: unit_run::dbus::SIGNAL,
                serial: 3,
                reply_serial: None,
                path: Some("/org/freedesktop/systemd1".into()),
                interface: Some("org.freedesktop.systemd1.Manager".into()),
                member: Some(member.into()),
                error: None,
                body: vec![],
            }
        }

        fn owner_changed(new: &str) -> Msg {
            Msg {
                body: vec![
                    Val::S("org.freedesktop.systemd1".into()),
                    Val::S(":1.1".into()),
                    Val::S(new.into()),
                ],
                ..manager_signal("NameOwnerChanged")
            }
        }

        #[test_id(tw8nc3q)]
        #[test]
        fn a_matching_drain_counts_the_wanted_units_and_every_change_of_the_manager_itself() {
            let f = Fake::default();
            let u = f.units();
            u.follow_changes().unwrap();
            let said = |name: &str, state: &str| {
                changed(
                    &unit_run::dbus::unit_object_path(name),
                    d(&[("ActiveState", Val::S(state.into()))]),
                )
            };
            let drain = |m: Msg| {
                f.signal(m);
                u.drain_matching(&|n| n.starts_with("spira-dwarf-"))
                    .unwrap()
            };
            assert!(drain(said("spira-dwarf-a.service", "active")));
            assert!(drain(said("spira-dwarf-a.service", "inactive")));
            assert!(drain(job_removed("spira-dwarf-a.service", "done")));
            assert!(!drain(said("cron.service", "active")));
            assert!(!drain(job_removed("cron.service", "done")));
            assert!(drain(manager_signal("Reloading")));
        }

        #[test_id(tmdw3wm)]
        #[test]
        fn a_change_is_a_service_or_timer_saying_something_new_and_no_unit_is_read() {
            let f = Fake::default();
            let u = f.units();
            u.follow_changes().unwrap();
            assert!(f
                .calls()
                .iter()
                .filter(|c| c.starts_with("AddMatch"))
                .any(|c| c.contains("member='UnitFilesChanged'")));
            assert!(f
                .calls()
                .iter()
                .any(|c| c.starts_with("AddMatch") && c.contains("member='Reloading'")));
            let calls = f.calls().len();
            let said = |name: &str, state: &str| {
                changed(
                    &unit_run::dbus::unit_object_path(name),
                    d(&[("ActiveState", Val::S(state.into()))]),
                )
            };
            let drain = |m: Msg| {
                f.signal(m);
                u.drain_changes().unwrap()
            };
            assert!(!u.drain_changes().unwrap(), "no signal, no change");
            assert!(drain(said("a.service", "active")));
            assert!(
                !drain(said("a.service", "active")),
                "the same state said again"
            );
            assert!(drain(said("a.service", "inactive")));
            assert!(drain(said("a.timer", "active")));
            for other in ["basic.target", "app.slice", "-.mount"] {
                assert!(!drain(said(other, "active")), "{other} is on no units page");
            }
            assert!(drain(job_removed("a.service", "done")));
            assert!(!drain(job_removed("home.mount", "done")));
            assert!(drain(manager_signal("UnitFilesChanged")));
            assert!(drain(manager_signal("Reloading")));
            assert_eq!(f.calls().len(), calls, "draining reads no unit");

            assert!(drain(owner_changed("")), "a manager going away is a change");
            assert_eq!(f.calls().len(), calls, "nobody to subscribe to");
            assert!(drain(owner_changed(":1.2")));
            assert!(
                f.calls()[calls..]
                    .iter()
                    .any(|c| c.starts_with("Subscribe ")),
                "a new manager is subscribed to"
            );
            assert!(
                drain(said("a.timer", "active")),
                "what the old manager said is forgotten"
            );
        }

        #[test_id(t1bykwr)]
        #[test]
        fn a_start_job_that_never_ran_ends_once_and_a_run_that_did_is_not_doubled() {
            let f = Fake::default();
            let u = f.units();
            f.signal(job_removed("spira-dep.service", "dependency"));
            f.signal(job_removed("spira-ok.service", "done"));
            f.signal(job_removed("spira-limit.service", "failed"));
            let path = unit_run::dbus::unit_object_path("spira-ran.service");
            run(&f, &path, 9, 1_000_000, 2_000_000, "failed");
            f.signal(job_removed("spira-ran.service", "failed"));
            let ran = u.ran().unwrap();
            let names: Vec<(&str, Exit, u64)> = ran
                .iter()
                .map(|r| (r.handle.name.as_str(), r.exit, r.duration_ms))
                .collect();
            assert_eq!(
                names,
                [
                    ("spira-dep.service", Exit::Unknown, 0),
                    ("spira-limit.service", Exit::Unknown, 0),
                    ("spira-ran.service", Exit::Unknown, 1_000)
                ]
            );
            f.signal(job_removed("spira-pending.service", "timeout"));
            let path = unit_run::dbus::unit_object_path("spira-pending.service");
            f.signal(changed(
                &path,
                d(&[
                    ("ActiveState", Val::S("activating".into())),
                    ("InvocationID", Val::Arr(vec![Val::U(4); 16])),
                    ("InactiveExitTimestamp", Val::U(5_000_000)),
                ]),
            ));
            f.signal(job_removed("spira-pending.service", "timeout"));
            let ran = u.ran().unwrap();
            assert_eq!(ran.len(), 1, "a job ending while its unit is live is the run's own end, not a second one: {ran:?}");
        }

        /// A bus on a socket: answers EXTERNAL auth, then each of `n` calls with an empty
        /// METHOD_RETURN, and hands back every call it decoded.
        fn fake_bus(n: usize) -> (testkit::TempDir, String, std::thread::JoinHandle<Vec<Msg>>) {
            fake_bus_after(Duration::ZERO, n, false)
        }

        /// A [`fake_bus`] that answers the authentication only after `delay`.
        fn fake_bus_after(
            delay: Duration,
            n: usize,
            hold: bool,
        ) -> (testkit::TempDir, String, std::thread::JoinHandle<Vec<Msg>>) {
            use std::io::{Read, Write};
            let dir = testkit::TempDir::new("units-bus");
            let path = dir.join("bus");
            let l = std::os::unix::net::UnixListener::bind(&path).unwrap();
            let peer = std::thread::spawn(move || {
                let (mut s, _) = l.accept().unwrap();
                let mut line = vec![];
                let mut b = [0u8; 1];
                while !line.ends_with(b"\r\n") {
                    s.read_exact(&mut b).unwrap();
                    line.push(b[0]);
                }
                let silent_since = std::time::Instant::now();
                while silent_since.elapsed() < delay {
                    // clock-safe: caps the peer's wait at the scaled delay
                    std::thread::sleep(Duration::from_millis(1)); // clock-safe: the client's silence past its call deadline is the input, scaled to tens of ms
                }
                s.write_all(b"OK 0123456789abcdef\r\n").unwrap();
                let mut begin = [0u8; 7];
                s.read_exact(&mut begin).unwrap();
                assert_eq!(&begin, b"BEGIN\r\n");
                let mut seen = vec![];
                for _ in 0..n {
                    let mut head = [0u8; 16];
                    s.read_exact(&mut head).unwrap();
                    let body = u32::from_le_bytes(head[4..8].try_into().unwrap()) as usize;
                    let fields = u32::from_le_bytes(head[12..16].try_into().unwrap()) as usize;
                    let mut rest = vec![0u8; (16 + fields).div_ceil(8) * 8 + body - 16];
                    s.read_exact(&mut rest).unwrap();
                    let m = decode(&[head.to_vec(), rest].concat()).unwrap();
                    let mut reply = vec![b'l', unit_run::dbus::METHOD_RETURN, 0, 1];
                    reply.extend_from_slice(&0u32.to_le_bytes());
                    reply.extend_from_slice(&1u32.to_le_bytes());
                    reply.extend_from_slice(&8u32.to_le_bytes());
                    reply.extend_from_slice(&[5, 1, b'u', 0]);
                    reply.extend_from_slice(&m.serial.to_le_bytes());
                    s.write_all(&reply).unwrap();
                    seen.push(m);
                }
                if hold {
                    while matches!(s.read(&mut [0u8; 512]), Ok(n) if n > 0) {}
                }
                seen
            });
            let path = path.to_string_lossy().into_owned();
            (dir, path, peer)
        }

        fn subscription_calls() -> usize {
            1 + unit_run::watch::MATCH_RULES.len() + 1 + 1
        }

        #[test_id(tn0kju5)]
        #[test]
        fn a_bus_that_answers_auth_after_the_call_deadline_inside_the_start_budget_builds_the_manager(
        ) {
            let (_dir, path, peer) =
                fake_bus_after(Duration::from_millis(80), subscription_calls(), false);
            let clock = Arc::new(crate::ports::VirtualClock::new(0));
            SystemdUnits::connect_for_start_at(
                &path,
                clock,
                Duration::from_secs(10),
                Duration::from_millis(30),
            )
            .map_err(|e| e.to_string())
            .expect("a slow bus is waited for");
            let seen = peer.join().unwrap();
            assert_eq!(seen[0].member.as_deref(), Some("Hello"));
            assert_eq!(seen.last().unwrap().member.as_deref(), Some("Subscribe"));
        }

        #[test_id(tbiyo22)]
        #[test]
        fn a_bus_silent_past_the_start_budget_fails_the_build_naming_the_step_and_the_wait() {
            let (_dir, path, _peer) =
                fake_bus_after(Duration::from_secs(5), subscription_calls(), false);
            let clock = Arc::new(crate::ports::VirtualClock::new(0));
            let e = SystemdUnits::connect_for_start_at(
                &path,
                clock,
                Duration::from_millis(200),
                Duration::from_millis(50),
            )
            .map(|_| ())
            .unwrap_err()
            .to_string();
            assert!(
                e.contains("waited ") && e.contains(" s for the user manager's bus in auth"),
                "{e}"
            );
        }

        #[test_id(td8pgl6)]
        #[test]
        fn a_bus_that_goes_silent_after_hello_fails_the_build_naming_the_subscription_it_waited_in()
        {
            let (_dir, path, peer) = fake_bus_after(Duration::ZERO, 1, true);
            let clock = Arc::new(crate::ports::VirtualClock::new(0));
            let e = SystemdUnits::connect_for_start_at(
                &path,
                clock,
                Duration::from_millis(200),
                Duration::from_millis(50),
            )
            .map(|_| ())
            .unwrap_err()
            .to_string();
            assert!(
                e.contains("s for the user manager's bus in AddMatch"),
                "{e}"
            );
            peer.join().unwrap();
        }

        #[test_id(t5yryie)]
        #[test]
        fn a_call_after_the_build_fails_at_the_call_deadline_when_the_bus_stops_answering() {
            let (_dir, path, peer) = fake_bus_after(Duration::ZERO, subscription_calls(), true);
            let clock = Arc::new(crate::ports::VirtualClock::new(0));
            let units = SystemdUnits::connect_for_start_at(
                &path,
                clock,
                Duration::from_secs(600),
                Duration::from_millis(50),
            )
            .map_err(|e| e.to_string())
            .expect("the bus answers the start");
            let e = units.list("spira-*").unwrap_err().to_string();
            assert!(e.contains("no reply within"), "{e}");
            drop(units);
            peer.join().unwrap();
        }

        #[test_id(t6kxtiu)]
        #[test]
        fn the_start_budget_is_below_the_unit_files_timeout_start_sec() {
            let unit = include_str!("../../systemd/spira-runtime.service");
            let timeout: u64 = unit
                .lines()
                .find_map(|l| l.strip_prefix("TimeoutStartSec="))
                .expect("the unit states TimeoutStartSec")
                .trim()
                .parse()
                .expect("TimeoutStartSec is whole seconds");
            assert!(
                START_BUS_BUDGET < Duration::from_secs(timeout),
                "{START_BUS_BUDGET:?} vs {timeout} s"
            );
            assert!(START_BUS_BUDGET >= Duration::from_secs(48));
        }

        #[test_id(tksdpae)]
        #[test]
        fn the_connection_carries_start_transient_units_four_arguments_to_the_bus() {
            let (_dir, path, peer) = fake_bus(2);
            let mut c = unit_run::dbus::Conn::connect(&path).unwrap();
            let args = start_transient_args(&spec("land-pass", "r7", &["bin/land-pass", "--pass"]))
                .unwrap();
            Bus::call(
                &mut c,
                "org.freedesktop.systemd1",
                "/org/freedesktop/systemd1",
                "org.freedesktop.systemd1.Manager",
                "StartTransientUnit",
                &args,
            )
            .unwrap();
            let seen = peer.join().unwrap();
            assert_eq!(seen[0].member.as_deref(), Some("Hello"));
            let m = &seen[1];
            assert_eq!(
                (m.kind, m.member.as_deref(), m.path.as_deref()),
                (
                    METHOD_CALL,
                    Some("StartTransientUnit"),
                    Some("/org/freedesktop/systemd1")
                )
            );
            assert_eq!(m.body.len(), 4, "name, mode, properties, aux");
            assert_eq!(m.body[0].as_str(), Some("spira-run-land_2dpass-r7.service"));
            assert_eq!(m.body[1].as_str(), Some("fail"));
            assert!(m.body[2].dict().iter().any(|(k, _)| k == "ExecStart"));
        }

        #[test_id(tqhnkjj)]
        #[tokio::test]
        async fn bus_signals_that_end_no_run_submit_no_pool_job_and_a_runs_end_submits_one_that_is_metered(
        ) {
            use crate::sources::Source;
            let f = Fake::default();
            let dir = testkit::TempDir::new("unit-ran-quiet");
            let u = Arc::new(f.units().with_capture_dir(Some(dir.path().into())));
            let unit = u
                .run_scope(&ScopeSpec::new(spec("t", "k", &["bin/true"])))
                .unwrap()
                .unit
                .name;
            let path = unit_run::dbus::unit_object_path(&unit);
            let (tx, mut rx) = tokio::sync::mpsc::channel(4);
            let source = crate::sources::UnitRanSource::polled(
                "unit.ran",
                u,
                Arc::new(crate::ports::VirtualClock::new(0)),
            )
            .unwrap();
            let running = tokio::spawn(Box::new(source).run(tx));
            f.emptied.notified().await;
            let wake = f
                .on_pending
                .lock()
                .unwrap()
                .clone()
                .expect("the source waits on the connection");
            let deliver = |m: Msg| {
                f.signal(m);
                wake();
            };
            let live = || {
                vec![
                    ("ActiveState".to_string(), Val::S("active".into())),
                    ("InvocationID".to_string(), Val::Arr(vec![Val::U(1); 16])),
                    ("InactiveExitTimestamp".to_string(), Val::U(5)),
                ]
            };
            deliver(changed(&path, live()));
            f.emptied.notified().await;
            deliver(changed(&path, live()));
            f.emptied.notified().await;
            let busy = crate::offload::pool_jobs("unit.ran");
            for _ in 0..20 {
                deliver(changed(&path, live()));
                f.emptied.notified().await;
                deliver(changed(
                    "/org/freedesktop/systemd1/unit/a_2emount",
                    vec![("ActiveState".to_string(), Val::S("active".into()))],
                ));
                f.emptied.notified().await;
                deliver(manager_signal("UnitNew"));
                f.emptied.notified().await;
                deliver(job_removed("a.service", "done"));
                f.emptied.notified().await;
            }
            assert_eq!(
                crate::offload::pool_jobs("unit.ran"),
                busy,
                "jobs submitted for signals that end no run"
            );
            let subscribes = || {
                f.calls()
                    .iter()
                    .filter(|c| c.starts_with("Subscribe "))
                    .count()
            };
            let subscribed = subscribes();
            deliver(owner_changed(":1.2"));
            f.emptied.notified().await;
            deliver(manager_signal("UnitNew"));
            f.emptied.notified().await;
            assert_eq!(
                (crate::offload::pool_jobs("unit.ran"), subscribes()),
                (busy + 1, subscribed + 1),
                "a new manager is subscribed to"
            );
            let spent = crate::offload::pool_spent("unit.ran").0;
            deliver(changed(
                &path,
                vec![("ActiveState".to_string(), Val::S("inactive".into()))],
            ));
            let ran = rx.recv().await.expect("the run's end");
            assert_eq!(
                UnitRan::from_event_kind(&ran.kind).unwrap().handle.name,
                unit
            );
            assert_eq!(crate::offload::pool_jobs("unit.ran"), busy + 2);
            assert!(
                crate::offload::pool_spent("unit.ran").0 > spent,
                "the job's reads of the run's capture files are on its totals"
            );
            drop(rx);
            running.await.unwrap();
        }

        #[test_id(t6tzq1f)]
        #[test]
        fn a_scopes_start_is_read_once_however_often_it_is_announced_and_its_end_is_reported() {
            let f = Fake::default();
            let u = f.units();
            let unit = "spira-run-t-k.scope";
            let path = unit_run::dbus::unit_object_path(unit);
            let live = || {
                changed(
                    &path,
                    vec![
                        ("ActiveState".to_string(), Val::S("active".into())),
                        ("InvocationID".to_string(), Val::Arr(vec![Val::U(1); 16])),
                        ("InactiveExitTimestamp".to_string(), Val::U(5)),
                    ],
                )
            };
            let reads = || {
                f.calls()
                    .iter()
                    .filter(|c| c.starts_with("GetAll "))
                    .count()
            };
            f.signal(live());
            assert!(!u.settled(), "a start not yet read is left for the drain");
            f.signal(live());
            f.signal(live());
            assert!(u.ended().unwrap().is_empty());
            let once = reads();
            assert!(once > 0, "the start is read");
            assert_eq!(u.following().unwrap(), [unit]);
            f.signal(live());
            assert!(u.settled(), "a repeat needs no drain");
            assert_eq!(reads(), once);
            f.signal(changed(
                &path,
                vec![("ActiveState".to_string(), Val::S("inactive".into()))],
            ));
            assert!(!u.settled());
            assert_eq!(u.ended().unwrap()[0].0.handle.name, unit);
        }

        #[test_id(ts6i8ga)]
        #[test]
        fn a_manager_that_went_away_is_owed_no_subscribe_and_the_last_drain_makes_none() {
            let f = Fake::default();
            let u = f.units();
            let calls = f.calls().len();
            f.signal(owner_changed(""));
            f.signal(job_removed("spira-a.service", "dependency"));
            assert_eq!(u.ended().unwrap()[0].0.handle.name, "spira-a.service");
            f.signal(owner_changed(":1.2"));
            f.signal(job_removed("spira-b.service", "dependency"));
            assert_eq!(u.held().unwrap()[0].0.handle.name, "spira-b.service");
            assert_eq!(f.calls().len(), calls, "no call at all");
        }

        /// A bus holding run A's end, a new manager and run B's end, on which `Subscribe` fails.
        fn unsubscribable() -> (Fake, Arc<SystemdUnits<FakeBus>>) {
            let f = Fake::default();
            let u = Arc::new(f.units());
            f.errors.lock().unwrap().insert(
                "Subscribe /org/freedesktop/systemd1 ".into(),
                "the bus said no".into(),
            );
            f.signal(job_removed("spira-a.service", "dependency"));
            f.signal(owner_changed(":1.2"));
            f.signal(job_removed("spira-b.service", "dependency"));
            (f, u)
        }

        fn bus_source(u: Arc<SystemdUnits<FakeBus>>) -> crate::sources::UnitRanSource {
            let clock = Arc::new(crate::ports::VirtualClock::new(0));
            crate::sources::UnitRanSource::polled("unit.ran", u, clock).unwrap()
        }

        fn ran_name(s: &crate::host::Submit) -> String {
            UnitRan::from_event_kind(&s.kind)
                .expect("a unit.ran")
                .handle
                .name
        }

        #[test_id(tauo8b7)]
        #[tokio::test(start_paused = true)]
        async fn a_failed_subscribe_submits_every_end_once_then_faults_and_drains_no_more() {
            use crate::sources::Source;
            let (f, u) = unsubscribable();
            let subscribes = || {
                f.calls()
                    .iter()
                    .filter(|c| c.starts_with("Subscribe "))
                    .count()
            };
            let subscribed = subscribes();
            let (tx, mut rx) = tokio::sync::mpsc::channel(8);
            let running = tokio::spawn(Box::new(bus_source(u)).run(tx));
            let mut names = vec![];
            let line = loop {
                let s = rx.recv().await.expect("a fault before the source ends");
                match &s.fault {
                    Some(line) => break line.clone(),
                    None => names.push(ran_name(&s)),
                }
            };
            assert_eq!(names, ["spira-a.service", "spira-b.service"]);
            assert_eq!(line, "source unit.ran: systemd: Subscribe: the bus said no");
            f.signal(job_removed("spira-c.service", "dependency"));
            (f.on_pending.lock().unwrap().clone().unwrap())();
            tokio::time::sleep(Duration::from_secs(10)).await;
            assert_eq!(f.signals.lock().unwrap().len(), 1, "drained again");
            assert_eq!(subscribes(), subscribed + 1);
            assert!(rx.recv().await.is_none());
            running.await.unwrap();
        }

        struct NoEffects;
        impl crate::host::EffectRunner for NoEffects {
            fn run(&self, _: &str, _: &crate::EffectSpec) -> std::result::Result<String, String> {
                Ok(String::new())
            }
        }

        #[test_id(tnu3hx3)]
        #[tokio::test]
        async fn serve_ends_with_the_sources_fault_only_after_its_ends_are_journaled() {
            use crate::sources::Source;
            let (_f, u) = unsubscribable();
            let journal = crate::MemJournal::new();
            let clock = Arc::new(crate::ports::VirtualClock::new(0));
            let engine = crate::engine::Engine::open(
                journal.clone(),
                clock.clone(),
                Vec::<crate::Registration>::new(),
                1,
            )
            .unwrap();
            let (tx, rx) = tokio::sync::mpsc::channel(1);
            let _source = tokio::spawn(Box::new(bus_source(u)).run(tx.clone()));
            let served = crate::host::serve_with(
                engine,
                clock,
                Arc::new(NoEffects),
                crate::pools::PoolCaps::default(),
                rx,
                Default::default(),
            );
            // Only a host that never ends reaches this.
            let e = tokio::time::timeout(Duration::from_secs(20), served)
                .await
                .expect("serve ends on the source's fault")
                .unwrap_err()
                .to_string();
            assert!(
                e.contains("source unit.ran") && e.contains("Subscribe"),
                "{e}"
            );
            let journaled: Vec<String> = journal
                .log()
                .iter()
                .filter(|ev| ev.kind.tag == UNIT_RAN)
                .map(|ev| UnitRan::from_event_kind(&ev.kind).unwrap().handle.name)
                .collect();
            assert_eq!(journaled, ["spira-a.service", "spira-b.service"]);
        }

        #[test_id(tdza18l)]
        #[tokio::test]
        async fn a_systemd_backends_wake_is_its_bus_descriptor_and_a_pending_notification() {
            use std::io::Write;
            let f = Fake::default();
            let u = f.units();
            let wake = u
                .wake()
                .unwrap()
                .expect("a bus backend has something to wait on");
            let Wake::Bus(wake) = wake else {
                panic!("a bus backend waits on its descriptor");
            };
            // SAFETY: the wake owns its descriptor for the life of the AsyncFd.
            let afd = unsafe {
                tokio::io::unix::AsyncFd::register_with_interest(
                    wake.fd,
                    tokio::io::Interest::READABLE,
                )
            }
            .unwrap();
            f.wire
                .get()
                .unwrap()
                .1
                .try_clone()
                .unwrap()
                .write_all(b"x")
                .unwrap();
            afd.readable().await.unwrap().retain_ready();
            let queued = f
                .on_pending
                .lock()
                .unwrap()
                .clone()
                .expect("the backend asked to hear of queued signals");
            queued();
            wake.pending.notified().await;
        }
    }
}
