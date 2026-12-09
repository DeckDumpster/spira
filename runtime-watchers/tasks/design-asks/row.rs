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
            reads: Reads::Only(&["planning/", "lifecycle/"]),
            plane: runtime::Plane::Work,
            signal: &[],
            boot: DesignAsks::boot,
            cadence_ms: |s| s.watchers().tasks.design_asks.interval_ms,
            files: |s| design_dirs(s).into_iter().chain(mail_dirs(s)).collect(),
            units: |_| vec![],
            forge: &[],
            topics: &[],
            period: None,
            wake: task_kernel::wake::keep,
            effects: &[OBSERVE, WATCH_PUBLISH],
            runners: &[(OBSERVE, |e, _, s| {
                e.watch_track(&s.input);
                e.design_asks_snapshot()
            })],
            keys: &[&["SPIRA_RUNTIME_DESIGN_ASKS_SECS"]],
            build: |s| s.watchers().tasks.design_asks.clone().registration(),
        };
}

pub const CLASSES: &[(&str, runtime::pools::EffectClass)] = {
    use runtime::pools::EffectClass::*;
    &[
        ("design-asks.observe", Host),
    ]
};

/// Each mailbox's `new` and `cur`, and the mail root, so a mailbox made later is heard.
fn mail_dirs<S: Config>(s: &S) -> Vec<PathBuf> {
    std::iter::once(s.mail_root().to_path_buf())
        .chain(
            subdirs(s.mail_root())
                .into_iter()
                .flat_map(|b| [b.join("new"), b.join("cur")]),
        )
        .collect()
}
