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
            boot: PublishBacklog::boot,
            cadence_ms: |s| s.watchers().tasks.publish_backlog.interval_ms,
            files: |s| repo_map_files(s),
            units: |_| vec![],
            forge: &[],
            topics: &[LAND_REF_TOPICS, PUBLISH_REF_TOPICS],
            period: None,
            wake: task_kernel::wake::keep,
            effects: &[OBSERVE, WATCH_PUBLISH],
            runners: &[(OBSERVE, |e, _, s| {
                e.watch_track(&s.input);
                e.publish_backlog_snapshot()
            })],
            keys: &[&[
                "SPIRA_RUNTIME_PUBLISH_BACKLOG_SECS",
                "SPIRA_RUNTIME_PUBLISH_BACKLOG_RECHECK_SECS",
                "SPIRA_LOCAL_BACKLOG_COUNT",
                "SPIRA_LOCAL_BACKLOG_AGE",
            ]],
            build: |s| s.watchers().tasks.publish_backlog.clone().registration(),
        };
}

pub const CLASSES: &[(&str, runtime::pools::EffectClass)] = {
    use runtime::pools::EffectClass::*;
    &[
        ("publish-backlog.observe", Git),
    ]
};
