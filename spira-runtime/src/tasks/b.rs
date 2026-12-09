//! Family B, reconcilers and alarms: the rows and code live in `tasks_reconcile`; this is the service's instance of them.

use super::Task;
use crate::{Effects, Settings};

pub use tasks_reconcile::*;

pub static TASKS: &[Task] = Reconcile::<Settings, Effects>::TASKS;

impl Host for Effects {
    fn run_dir(&self) -> &std::path::Path {
        &self.world.run_dir
    }

    fn lc_socket(&self) -> &std::path::Path {
        &self.world.lc_socket
    }

    fn mail_root(&self) -> &std::path::Path {
        &self.world.mail
    }

    fn ask_label(&self) -> &str {
        &self.world.ask_label
    }

    fn mail(&self) -> Option<&mail::env::Env> {
        self.mail.as_deref()
    }

    fn base_mail(&self) -> Option<&mail::env::Env> {
        self.base_mail.as_deref()
    }

    fn unit_manager(&self) -> Option<std::sync::Arc<dyn runtime::units::Units>> {
        self.units.clone()
    }

    fn broker(&self) -> &heimdall::broker::Bus {
        &self.broker
    }

    fn heimdall_alarms(&self, input: &str) -> Result<String, String> {
        Effects::heimdall_alarms(self, input)
    }

    fn watch_track(&self, input: &str) {
        Effects::watch_track(self, input)
    }

    fn watch_publish(&self, input: &str) -> Result<String, String> {
        Effects::watch_publish(self, input)
    }
}

/// The ask the composition drives through `incident.alarms`' page.
pub(crate) fn composition_ask(subject: &str) -> incident_alarms::Send {
    let default = "Leave it.";
    let body = format!("## Question\nIs this ask delivered?\n\n## Default\n{default}\n\n## What was read\nlaw-escalate-decisions-not-problems: no statute says whether this one ask is delivered.\n\n## Class basis\nWhether it is delivered is policy.\n");
    let message = tsd::alarm::Message {
        mailbox: "operator".into(),
        subject: subject.into(),
        kind: "question".into(),
        class: Some("policy".into()),
        default: default.into(),
        body,
    };
    incident_alarms::Send {
        reference: subject.into(),
        kind: "page".into(),
        message,
        binding: None,
    }
}

pub mod declared {
    use super::*;
    use crate::compose::{Declared, Delivery};

    pub fn incident_alarms() -> Vec<Declared> {
        vec![Declared {
            delivers: Delivery::Alert {
                mailbox: "operator",
                subject: "composition page",
            },
            drive: |hosted, _| {
                crate::compose::run_with(
                    hosted,
                    incident_alarms::PAGE,
                    &composition_ask("composition page"),
                )
            },
        }]
    }

    /// A firing alarm is retained on `alarm/<key>`.
    pub fn reconcile_heimdall() -> Vec<Declared> {
        let drive = |hosted: &crate::compose::Hosted, _: &crate::compose::Drive| {
            let alarms: heimdall::alarm::Alarms = [(
                "probe".to_string(),
                heimdall::alarm::Raised {
                    since: 1,
                    text: "probe".into(),
                    clearing: false,
                },
            )]
            .into();
            hosted
                .run(
                    reconcile_heimdall::ALARMS,
                    &serde_json::to_string(&alarms).map_err(|e| e.to_string())?,
                )
                .map(|_| ())
        };
        vec![Declared {
            delivers: Delivery::Topic {
                family: "alarm/<key>",
                sample: "alarm/probe",
            },
            drive,
        }]
    }
}

/// The shape every task of a group shares, from `task_kernel`; the rows of `tasks::all()` stand in for the ones its checks are told.
pub mod kit {
    pub use task_kernel::kit::*;

    use crate::Settings;

    /// [`task_kernel::kit::built`] over the service's settings.
    pub fn built<T: Stub>(settings: &Settings) -> T {
        task_kernel::kit::built::<T, Settings>(settings)
    }

    pub fn build<T: Stub>(settings: &Settings) -> runtime::event::Registration {
        task_kernel::kit::build::<T, Settings>(settings)
    }

    pub fn cadence_ms<T: Stub>(settings: &Settings) -> u64 {
        task_kernel::kit::cadence_ms::<T, Settings>(settings)
    }

    /// The acceptance helpers of the kernel, with the checks that name `tasks::all()` or the routes bound to it.
    pub mod testing {
        pub use task_kernel::kit::testing::*;

        use super::Stub;
        use crate::tasks::Task;
        use crate::Settings;
        use runtime::taskrig::TaskRig;

        /// T1 against the row `tasks::all()` holds for `T`.
        pub fn t1_registered_and_boots<T: Stub>(set: &[(&str, &str)], first_ms: u64) {
            let row = crate::tasks::all()
                .find(|t| t.name == T::SPEC.name)
                .unwrap_or_else(|| panic!("{} is not a row of tasks::all()", T::SPEC.name));
            task_kernel::kit::testing::t1_registered_and_boots::<T, Settings, crate::Effects>(
                row, set, first_ms,
            );
        }

        /// T4 against the effects `tasks::routes()` runs.
        pub fn t4_runnable<T: Stub>(src: &str, sim: &[&str]) {
            let real: Vec<&str> = crate::tasks::routes().keys().copied().collect();
            task_kernel::kit::testing::t4_runnable::<T>(src, &real, sim);
        }

        fn reads_of<T: Stub>() -> Vec<&'static str> {
            crate::tasks::all()
                .find(|t| t.name == T::SPEC.name)
                .map(|t| t.reads.prefixes().to_vec())
                .unwrap_or_default()
        }

        /// [`task_kernel::kit::testing::by_wake`] over the prefixes `T`'s row reads.
        pub fn by_wake<T: Stub>(seed: u64, set: &[(&str, &str)]) -> TaskRig {
            task_kernel::kit::testing::by_wake::<T>(&reads_of::<T>(), seed, set)
        }

        pub fn rig_by_wake<T: Stub>(
            set: &[(&str, &str)],
            answer: impl Fn(&str) -> Result<String, String> + Send + Sync + 'static,
        ) -> TaskRig {
            task_kernel::kit::testing::rig_by_wake::<T>(&reads_of::<T>(), set, answer)
        }

        pub fn row_rig(row: &Task, s: &Settings) -> TaskRig {
            task_kernel::kit::testing::row_rig(row, s, crate::waking)
        }

        pub fn row_rig_answering(
            row: &Task,
            s: &Settings,
            answer: impl Fn(&str) -> String + Clone + Send + Sync + 'static,
        ) -> TaskRig {
            task_kernel::kit::testing::row_rig_answering(row, s, crate::waking, answer)
        }
    }
}
