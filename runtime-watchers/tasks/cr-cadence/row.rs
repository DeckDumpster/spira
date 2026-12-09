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
            boot: CrCadence::boot,
            cadence_ms: |s| s.watchers().tasks.cr_cadence.interval_ms,
            files: |s| dirs_to_depth(&s.run_dir().join("cr"), 1),
            units: |_| vec![],
            forge: &[],
            topics: &[],
            period: None,
            wake: task_kernel::wake::keep,
            effects: &[OBSERVE, OPEN, WATCH_PUBLISH],
            runners: &[
                (OBSERVE, |e, _, s| {
                    e.watch_track(&s.input);
                    e.cr_cadence_snapshot(&s.input)
                }),
                (OPEN, |e, _, _| e.cr_open()),
            ],
            keys: &[&[
                "SPIRA_RUNTIME_CR_CADENCE_SECS",
                "SPIRA_CR_TZ",
                "SPIRA_CR_OPEN_HOUR",
                "SPIRA_CR_STALE_DAYS",
            ]],
            build: |s| s.watchers().tasks.cr_cadence.clone().registration(),
        };
}

pub const CLASSES: &[(&str, runtime::pools::EffectClass)] = {
    use runtime::pools::EffectClass::*;
    &[
        ("cr-cadence.observe", Host),
        ("cr-cadence.open", Host),
    ]
};
