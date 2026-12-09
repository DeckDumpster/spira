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
                looks: &["deliveries/", "readiness/", "locks/lifecycle/"],
            },
            plane: runtime::Plane::Work,
            signal: &[],
            boot: SuspensionReminders::boot,
            cadence_ms: |_| 0,
            files: |s| {
                s.watchers().reconciler
                    .values
                    .get("SPIRA_CTRL")
                    .map(PathBuf::from)
                    .into_iter()
                    .collect()
            },
            units: |_| vec![],
            forge: &[],
            topics: &[],
            period: None,
            wake: task_kernel::wake::keep,
            effects: &[
                OBSERVE,
                MAIL,
            ],
            runners: &[
                (OBSERVE, |e, _, s| {
                    e.suspension_reminders_observe(&s.input)
                }),
                (MAIL, |e, k, s| {
                    e.suspension_reminder_mail(k, &s.input)
                }),
            ],
            keys: &[
                &[
                    "SPIRA_RUNES",
                    "SPIRA_STRANDED_RUNNER_MIN_AGE",
                    "SPIRA_LC_PASSWORD_FILE",
                ],
                ::reconciler::Config::KEYS,
            ],
            build: |s| {
                SuspensionReminders {
                    values: s.watchers().reconciler.values.clone(),
                }
                .registration()
            },
        };
}

pub const CLASSES: &[(&str, runtime::pools::EffectClass)] = {
    use runtime::pools::EffectClass::*;
    &[
        ("suspension-reminders.mail", Store),
        ("suspension-reminders.observe", Host),
    ]
};
