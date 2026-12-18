//! The seams between `ensure-cockpit` and what it runs on: programs, the unit manager, tmux, and
//! the kernel's and file system's events. [`super::real`] is the production side of each; the
//! tests stand in a recorded one.

use std::path::{Path, PathBuf};
use std::time::Duration;

pub use runtime::units::{UnitProcess, UnitState};

#[derive(Clone, Debug, Default)]
pub struct Cmd {
    pub program: PathBuf,
    pub args: Vec<String>,
    pub stdin: Option<String>,
    pub env: Vec<(String, String)>,
    pub deadline: Duration,
}

impl Cmd {
    pub fn new(program: impl Into<PathBuf>, args: &[&str], deadline: Duration) -> Cmd {
        Cmd {
            program: program.into(),
            args: args.iter().map(|a| a.to_string()).collect(),
            deadline,
            ..Cmd::default()
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct Out {
    /// `None` when the program did not run to an exit: not found, or cut at its deadline.
    pub code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
}

impl Out {
    pub fn ok(&self) -> bool {
        self.code == Some(0)
    }
    pub fn text(&self) -> String {
        format!("{}{}", self.stdout, self.stderr)
    }
}

pub trait Cmds {
    fn run(&self, cmd: &Cmd) -> Out;
}

/// The main process of a unit, as a waiter needs it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MainProcess {
    Running(u32),
    /// The unit is running and names no process yet.
    Unnamed,
    Gone,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Waited {
    Ready,
    /// The process ended and `ready` still does not hold.
    Exited,
    TimedOut,
}

/// A unit started to outlive the session that asked for it.
#[derive(Clone, Debug)]
pub struct Detached {
    pub argv: Vec<String>,
    pub env: Vec<(String, String)>,
    pub cwd: PathBuf,
    pub log: PathBuf,
}

pub trait Sysd {
    fn state(&self, unit: &str) -> Result<UnitState, String>;
    /// The processes now in the unit's cgroup.
    fn processes(&self, unit: &str) -> Result<Vec<UnitProcess>, String>;
    /// Blocks until the unit is no longer running or `max` has passed; true when it ended.
    fn wait_end(&self, unit: &str, max: Duration) -> Result<bool, String>;
    fn main_process(&self, unit: &str) -> Result<MainProcess, String>;
    fn start_detached(&self, unit: &str, spec: &Detached) -> Result<(), String>;
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ConciergePane {
    NoSession,
    Live,
    Dead { printed: Vec<String> },
}

/// The display pane of a registered profile in the cockpit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProfilePane {
    pub id: String,
    pub dead: bool,
}

pub trait Panes {
    fn profile_pane(&self, _name: &str) -> Result<Option<ProfilePane>, String> {
        Err("this host has no profile panes".into())
    }
    /// Shows `attach` (a shell command) in the profile's own pane, opening the pane when there is
    /// none. A live pane is left alone unless `replace`; a replaced pane keeps its id.
    fn show_profile(&self, _name: &str, _attach: &str, _replace: bool) -> Result<String, String> {
        Err("this host has no profile panes".into())
    }
    fn concierge(&self) -> Result<ConciergePane, String>;
    /// Whether the cockpit's session pane is a client of the Concierge's tmux server.
    fn session_pane_attached(&self) -> Result<bool, String>;
    /// Blocks until a client attaches to the Concierge's server or `max` has passed.
    fn wait_attached(&self, max: Duration) -> Result<bool, String>;
    /// Puts the operator's terminal in the cockpit; returns only when it could not.
    fn attach_operator(&self, caller_tmux: Option<&str>) -> Result<(), String>;
}

pub trait Events {
    /// Blocks until `ready` holds or `max` has passed, looking again whenever something in `dirs`
    /// changes; the watch is set before the first look, so no change is missed. True when ready.
    fn wait_until(&self, dirs: &[PathBuf], max: Duration, ready: &dyn Fn() -> bool) -> bool;
    /// [`Events::wait_until`] that also ends when `process` does; it is asked again at each
    /// change until it names one.
    fn wait_until_or_exit(
        &self,
        dirs: &[PathBuf],
        process: &dyn Fn() -> MainProcess,
        max: Duration,
        ready: &dyn Fn() -> bool,
    ) -> Waited;
    /// Blocks until process `pid` no longer exists or `max` has passed; true when it is gone.
    fn pid_gone(&self, pid: u32, max: Duration) -> bool;
}

pub trait Term {
    fn out(&mut self, line: &str);
    fn err(&mut self, line: &str);
}

pub struct Host {
    pub cmds: Box<dyn Cmds>,
    pub sysd: Box<dyn Sysd>,
    pub panes: Box<dyn Panes>,
    pub events: Box<dyn Events>,
    pub now_unix: Box<dyn Fn() -> u64>,
}

/// Every deadline a mode waits under.
#[derive(Clone, Copy, Debug)]
pub struct Deadlines {
    pub rotation: Duration,
    pub old_session_gone: Duration,
    pub confirmation: Duration,
    pub healer_cooldown: Duration,
    pub program: Duration,
}

impl Default for Deadlines {
    fn default() -> Self {
        Deadlines {
            rotation: Duration::from_secs(240), // batch-job: how long this wait for an event may last; it is no call
            old_session_gone: Duration::from_secs(90), // batch-job: how long this wait for an event may last; it is no call
            confirmation: Duration::from_secs(180), // batch-job: how long this wait for an event may last; it is no call
            healer_cooldown: Duration::from_secs(75), // batch-job: how long this wait for an event may last; it is no call
            program: Duration::from_secs(120), // batch-job: how long this wait for an event may last; it is no call
        }
    }
}

pub struct Ctx<'a> {
    pub conf: &'a super::conf::Conf,
    pub host: &'a Host,
    pub term: &'a mut dyn Term,
    pub deadlines: Deadlines,
}

impl Ctx<'_> {
    pub fn run(&self, program: &Path, args: &[&str]) -> Out {
        self.host
            .cmds
            .run(&Cmd::new(program, args, self.deadlines.program))
    }
    pub fn concierge_sh(&self, args: &[&str]) -> Out {
        self.run(&self.conf.script("concierge.sh"), args)
    }
    pub fn cockpit_sh(&self, args: &[&str]) -> Out {
        self.run(&self.conf.script("cockpit.sh"), args)
    }
}
