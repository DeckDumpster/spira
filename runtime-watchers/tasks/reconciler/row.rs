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
                wakes: &[
                    "lifecycle/",
                    "readiness/",
                    "batches/",
                    "planning/",
                    "gates/",
                    "deliveries/",
                ],
                looks: &["locks/lifecycle/", "history/", "facts/"],
            },
            plane: runtime::Plane::Work,
            signal: &[],
            boot: Reconciler::boot,
            cadence_ms: |_| 0,
            files: |s| {
                reconciler_files(s)
                    .into_iter()
                    .chain(s.reconciler_row_files())
                    .collect()
            },
            units: |_| vec!["*".to_string()],
            forge: &[runtime::ForgeKind::JobQueued, runtime::ForgeKind::JobLeftQueue],
            topics: &[LAND_REF_TOPICS, SPIRA_BRANCH_TOPICS],
            period: Some(Period::new(
                Duty::Backstop,
                "finds what a lost or unpublished event hid, including free disk and untagged images, which no event reports",
                |s| s.reconciler_backstop_secs() * 1000,
            )),
            wake: |s, w| s.reconciler_wake(w),
            effects: &[reconciler_rows::PASS],
            runners: &[(reconciler_rows::PASS, |e, _, s| {
                e.reconciler_rows_pass(&s.input)
            })],
            keys: &[
                &[
                    "SPIRA_RUNTIME_RECONCILER_BACKSTOP_SECS",
                    "SPIRA_RUNES",
                    "SPIRA_STRANDED_RUNNER_MIN_AGE",
                    "SPIRA_LC_PASSWORD_FILE",
                ],
                ::reconciler::Config::KEYS,
                ::reconciler_engine::table::EngineConfig::KEYS,
            ],
            build: |s| {
                reconciler_rows::hosting(
                    s.watchers().reconciler.clone(),
                    !s.observing(NAME),
                    &s.reconciler_reads(),
                )
            },
        };
}

pub const CLASSES: &[(&str, runtime::pools::EffectClass)] = {
    use runtime::pools::EffectClass::*;
    &[
        ("reconciler.pass", Store),
    ]
};

/// The repository map, the suspension declarations, and the directory a diagnosing agent's verdict lands in.
fn reconciler_files<S: Config>(s: &S) -> Vec<PathBuf> {
    let verdicts = spira_config::hold_diagnosis::dir(s.run_dir());
    repo_map_files(s)
        .into_iter()
        .chain(s.watchers().reconciler.values.get("SPIRA_CTRL").map(PathBuf::from))
        .chain([verdicts])
        .collect()
}
