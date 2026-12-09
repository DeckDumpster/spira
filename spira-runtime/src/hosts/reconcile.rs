use crate::Effects;

impl tasks_reconcile::Host for Effects {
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
pub(super) fn composition_ask(subject: &str) -> tasks_reconcile::incident_alarms::Send {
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
    tasks_reconcile::incident_alarms::Send {
        reference: subject.into(),
        kind: "page".into(),
        message,
        binding: None,
    }
}

pub mod declared {
    use super::composition_ask;
    use crate::compose::{Declared, Delivery};
    use tasks_reconcile::{incident_alarms, reconcile_heimdall};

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
