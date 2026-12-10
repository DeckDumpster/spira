//! The rows of the service's own tasks: every watcher of this crate. A host
//! lists them through [`RuntimeWatchers::TASKS`], naming its own settings and effects.

use std::marker::PhantomData;
use std::path::Path;

use task_kernel::Settings;

/// What a row reads of the settings beyond [`Settings`]: each watcher's own pinned config.
pub trait Config: Settings + 'static {
    fn sweep_secs(&self) -> u64;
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
