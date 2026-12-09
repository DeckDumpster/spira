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
            boot: MarginComments::boot,
            cadence_ms: |s| s.sweep_secs() * 1000,
            files: |_| vec![],
            units: |_| vec![],
            forge: &[],
            topics: &[],
            period: None,
            wake: task_kernel::wake::keep,
            effects: &[
                DELIVER,
                PUBLISH,
                WATCH_PUBLISH,
            ],
            runners: &[
                (DELIVER, |e, _, s| e.margin_deliver(&s.input)),
                (PUBLISH, |e, _, s| e.margin_publish(&s.input)),
            ],
            keys: &[&["SPIRA_RUNTIME_SWEEP_SECS"]],
            build: |s| {
                MarginComments {
                    sweep_ms: s.sweep_secs() * 1000,
                }
                .registration()
            },
        };
}

pub const CLASSES: &[(&str, runtime::pools::EffectClass)] = {
    use runtime::pools::EffectClass::*;
    &[
        ("margin.deliver", Host),
        ("margin.publish", Host),
    ]
};
