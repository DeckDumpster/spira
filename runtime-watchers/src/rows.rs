//! The rows of the service's own tasks: the heartbeat and every watcher of this crate. A host
//! lists them through [`RuntimeWatchers::TASKS`], naming its own settings and effects.

use std::marker::PhantomData;
use std::path::{Path, PathBuf};

use runtime::heartbeat::{self, Heartbeat};
use task_kernel::dirs::subdirs;
use task_kernel::{Duty, Period, Reads, Settings, Task};

/// What a row reads of the settings beyond [`Settings`]: each watcher's own pinned config.
pub trait Config: Settings + 'static {
    fn heartbeat_secs(&self) -> u64;
    fn ping_deadline_ms(&self) -> u64;
    fn sweep_secs(&self) -> u64;
    fn reconciler_backstop_secs(&self) -> u64;
    fn watchers(&self) -> &crate::config::WatcherConfigs;
}

/// What the rows ask of the host's effects.
pub trait Host: 'static {
    fn run_dir(&self) -> &Path;
    fn ping(&self, spec: &runtime::EffectSpec) -> Result<String, String>;
    /// Hands the publisher what an observe was asked with.
    fn watch_track(&self, input: &str);
}

/// The service's own rows for a host whose settings are `S` and whose effects are `E`.
pub struct RuntimeWatchers<S, E>(PhantomData<(S, E)>);

/// The design pages' directories: the projects directory and each project's `designs`.
pub(crate) fn design_dirs<S: Config>(s: &S) -> Vec<PathBuf> {
    let projects = s.wiki().join("wiki/projects");
    std::iter::once(projects.clone())
        .chain(subdirs(&projects).into_iter().map(|p| p.join("designs")))
        .collect()
}

/// The heartbeat's row: the service's off-box liveness ping, which every host runs.
pub struct HeartbeatRow<S, E>(PhantomData<(S, E)>);

impl<S: Config, E: Host> HeartbeatRow<S, E> {
    pub const TASK: Task<S, E> = Task {
        name: heartbeat::NAME,
        reads: Reads::None,
        plane: runtime::Plane::Work,
        signal: &[],
        boot: Heartbeat::boot,
        cadence_ms: |s| s.heartbeat_secs() * 1000,
        files: |_| vec![],
        units: |_| vec![],
        forge: &[],
        topics: &[],
        period: Some(Period::new(
            Duty::Heartbeat,
            "an off-box liveness ping that only the clock says is due",
            |s| s.heartbeat_secs() * 1000,
        )),
        wake: task_kernel::wake::keep,
        effects: &[heartbeat::PING],
        runners: &[(heartbeat::PING, |e, _, s| e.ping(s))],
        keys: &[&[
            "SPIRA_RUNTIME_HEARTBEAT_URL",
            "SPIRA_RUNTIME_HEARTBEAT_SECS",
        ]],
        build: |s| {
            Heartbeat {
                interval_ms: s.heartbeat_secs() * 1000,
                ping_deadline_ms: s.ping_deadline_ms(),
            }
            .registration()
        },
    };
}
