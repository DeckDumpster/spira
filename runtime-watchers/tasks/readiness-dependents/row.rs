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
            reads: Reads::Looks {
                wakes: &["lifecycle/"],
                looks: &["planning/", "readiness/"],
            },
            plane: runtime::Plane::Work,
            signal: &[],
            boot: ReadinessDependents::boot,
            cadence_ms: |s| s.watchers().tasks.readiness_dependents.interval_ms,
            files: |_| vec![],
            units: |_| vec![],
            forge: &[],
            topics: &[],
            period: None,
            wake: task_kernel::wake::keep,
            effects: &[LOOK, RUN],
            runners: &[
                (LOOK, |e, _, s| e.readiness_look(&s.input)),
                (RUN, |e, _, s| {
                    e.readiness_dependents(&s.input)
                }),
            ],
            keys: &[&["SPIRA_RUNTIME_READINESS_DEPENDENTS_SECS"]],
            build: |s| s.watchers().tasks.readiness_dependents.clone().registration(),
        };
}

pub const CLASSES: &[(&str, runtime::pools::EffectClass)] = {
    use runtime::pools::EffectClass::*;
    &[
        ("readiness-dependents.look", Store),
        ("readiness-dependents.run", Store),
    ]
};
