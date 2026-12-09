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
                wakes: &["lifecycle/", "planning/"],
                looks: &["readiness/", "locks/lifecycle/"],
            },
            plane: runtime::Plane::Work,
            signal: &[],
            boot: ReconcilerFlow::boot,
            cadence_ms: |s| s.watchers().tasks.flow_watch.look_gap_ms,
            files: |s| {
                vec![
                    s.run_dir().join("tsd/.bead-stage-checkpoint-lifecycle.json"),
                    tsd::family_path(s.run_dir(), "slots"),
                ]
            },
            units: |_| vec![],
            forge: &[],
            topics: HEARS_WORLD,
            period: None,
            wake: task_kernel::wake::keep,
            effects: &[
                OBSERVE,
                STATUS,
                MAIL,
            ],
            runners: &[
                (OBSERVE, |e, _, s| e.flow_snapshot(&s.input)),
                (STATUS, |e, _, s| e.flow_status(&s.input)),
                (MAIL, |e, _, s| e.concierge_note(&s.input)),
            ],
            keys: &[&[
                "SPIRA_RUNTIME_RECONCILER_BACKSTOP_SECS",
                "SPIRA_FLOW_WINDOW_HOURS",
                "SPIRA_FLOW_BASELINE_HOURS",
                "SPIRA_FLOW_GRACE_SECS",
                "SPIRA_FLOW_UNOBSERVABLE_GRACE_SECS",
                "SPIRA_FLOW_REWORK_WINDOW_HOURS",
                "SPIRA_FLOW_SENTINEL_PERIOD_SECS",
                "SPIRA_RECONCILER_SHADOW_KINDS",
            ]],
            build: |s| s.watchers().tasks.flow_watch.clone().registration(),
        };
}

pub const CLASSES: &[(&str, runtime::pools::EffectClass)] = {
    use runtime::pools::EffectClass::*;
    &[
        ("flow.watch.mail", Store),
        ("flow.watch.observe", Store),
        ("flow.watch.status", Store),
    ]
};
