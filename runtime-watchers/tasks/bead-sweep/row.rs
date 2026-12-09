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
                wakes: &["lifecycle/", "readiness/", "planning/"],
                looks: &["locks/lifecycle/"],
            },
            plane: runtime::Plane::Work,
            signal: &[],
            boot: BeadSweep::boot,
            cadence_ms: |s| s.watchers().tasks.bead_sweep.interval_ms,
            files: bead_sweep_files::<S>,
            units: |_| vec![],
            forge: &[],
            topics: HEARS_STOPS,
            period: None,
            wake: task_kernel::wake::keep,
            effects: &[OBSERVE, REPAIR, WATCH_PUBLISH],
            runners: &[
                (OBSERVE, |e, _, s| {
                    e.watch_track(&s.input);
                    e.sweep_snapshot()
                }),
                (REPAIR, |e, _, s| e.sweep_repair(&s.input)),
            ],
            keys: &[&[
                "SPIRA_RUNTIME_BEAD_SWEEP_SECS",
                "SPIRA_BEAD_SWEEP_HOLD_MIN",
                "SPIRA_BEAD_SWEEP_REWORK_MIN",
                "SPIRA_BEAD_SWEEP_CERT_MIN",
                "SPIRA_BEAD_SWEEP_WAIT_MIN",
                "SPIRA_BEAD_SWEEP_BATCH_MIN",
                "SPIRA_SCOPED_STOP_REVIEW_SECS",
            ]],
            build: |s| s.watchers().tasks.bead_sweep.clone().registration(),
        };
}

pub const CLASSES: &[(&str, runtime::pools::EffectClass)] = {
    use runtime::pools::EffectClass::*;
    &[
        ("bead-sweep.observe", Store),
        ("bead-sweep.repair", Store),
    ]
};

/// The files the bead sweep decides from besides the store: each repo's integrations record, the repo map.
fn bead_sweep_files<S: Config>(s: &S) -> Vec<PathBuf> {
    let mut files = vec![s.repo_map().to_path_buf()];
    files.extend(
        subdirs(s.queue_dir())
            .into_iter()
            .map(|d| d.join("integrations")),
    );
    files
}
