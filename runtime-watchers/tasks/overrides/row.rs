use std::marker::PhantomData;

use task_kernel::{Duty, Period, Reads, Settings, Task};

use crate::*;
use std::path::PathBuf;
use task_kernel::dirs::{dirs_to_depth, repo_map_files, subdirs};
use task_kernel::topics::{HEARS_STOPS, HEARS_WORLD, LAND_REF_TOPICS, PUBLISH_REF_TOPICS, SPIRA_BRANCH_TOPICS};
use crate::rows::design_dirs;

use super::*;

pub struct TaskRow<S, E>(PhantomData<(S, E)>);

impl<S: Config, E: Host> TaskRow<S, E> {
    pub const TASK: Task<S, E> =         Task {
            name: NAME,
            reads: Reads::None,
            plane: runtime::Plane::Work,
            signal: &[],
            boot: Overrides::boot,
            cadence_ms: |s| s.watchers().tasks.overrides.interval_ms,
            files: overrides_files::<S>,
            units: |_| vec![task_kernel::shape::LANDING_RUN_UNIT.to_string()],
            forge: &[],
            topics: &[],
            period: None,
            wake: |_, w| runtime::Wake {
                units_past_gap: true,
                ..w
            },
            effects: &[APPLY, WATCH_PUBLISH],
            runners: &[(APPLY, |e, _, _| e.overrides_apply())],
            keys: &[&["SPIRA_RUNTIME_OVERRIDES_SECS", "SPIRA_OVERRIDES"]],
            build: |s| s.watchers().tasks.overrides.clone().registration(),
        };
}

pub const CLASSES: &[(&str, runtime::pools::EffectClass)] = {
    use runtime::pools::EffectClass::*;
    &[
        ("overrides.apply", Host),
    ]
};

/// The files an override pass depends on: the declared specs and each config layer.
fn overrides_files<S: Config>(s: &S) -> Vec<PathBuf> {
    std::iter::once(s.overrides_dir().to_path_buf())
        .chain(s.config_layers())
        .collect()
}
