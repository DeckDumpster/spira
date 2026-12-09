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
            reads: Reads::Only(&["task-reads/"]),
            plane: runtime::Plane::Work,
            signal: &[],
            boot: WakeAudit::boot,
            cadence_ms: |s| s.sweep_secs() * 1000,
            files: |_| vec![],
            units: |_| vec![],
            forge: &[],
            topics: &[],
            period: None,
            wake: task_kernel::wake::keep,
            effects: &[READS, WATCH_PUBLISH],
            runners: &[(READS, |e, _, s| {
                e.watch_track(&s.input);
                e.task_reads_undeclared()
            })],
            keys: &[&["SPIRA_RUNTIME_SWEEP_SECS"]],
            build: |s| {
                WakeAudit {
                    interval_ms: s.sweep_secs() * 1000,
                }
                .registration()
            },
        };
}

pub const CLASSES: &[(&str, runtime::pools::EffectClass)] = {
    use runtime::pools::EffectClass::*;
    &[
        ("wake-audit.reads", Store),
    ]
};
