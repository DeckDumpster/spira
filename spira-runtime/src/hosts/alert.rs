use crate::compose::{run_with, Declared, Delivery};
use crate::Effects;

impl tasks_alert::Host for Effects {
    fn run_dir(&self) -> &std::path::Path {
        &self.world.run_dir
    }

    fn repo_map(&self) -> &std::path::Path {
        &self.world.repo_map
    }

    fn home_repo(&self) -> &str {
        &self.world.home_repo
    }

    fn metrics_endpoint(&self) -> Option<&str> {
        self.world.metrics_endpoint.as_deref()
    }

    fn units(&self) -> Option<&dyn runtime::units::Units> {
        self.units.as_deref()
    }

    fn concierge_mail(&self) -> Option<&mail::env::Env> {
        self.concierge_mail.as_deref()
    }

    fn base_mail(&self) -> Option<&mail::env::Env> {
        self.base_mail.as_deref()
    }

    fn watch_track(&self, input: &str) {
        Effects::watch_track(self, input)
    }

    fn ship_head(&self) -> Result<tasks_alert::watch_off_box::ShipHead, String> {
        self.world.ship_head()
    }

    fn throughput_snapshot(&self, input: &str) -> Result<String, String> {
        self.world.throughput_snapshot(input)
    }

    fn clear_round_records(&self, input: &str) -> Result<String, String> {
        self.world.clear_round_records(input)
    }

    fn transitions_snapshot(&self, input: &str) -> Result<String, String> {
        self.world.transitions_snapshot(input)
    }
}

pub fn dwarf_usage_declared() -> Vec<Declared> {
    use tasks_alert::watch_dwarf_usage::{export, CPU_SECONDS};
    vec![Declared {
        delivers: Delivery::Metric(CPU_SECONDS),
        drive: |hosted, _| {
            let sample = runtime::usage::Sample {
                unit: "composition".into(),
                ..Default::default()
            };
            export(&*hosted.effects, &[sample]).map(|_| ())
        },
    }]
}

pub fn unit_usage_declared() -> Vec<Declared> {
    use tasks_alert::watch_unit_usage::{export, Tracker, SAMPLE_CPU_SECONDS};
    vec![Declared {
        delivers: Delivery::Metric(SAMPLE_CPU_SECONDS),
        drive: |hosted, _| {
            let row = runtime::usage::UnitCounters {
                class: "composition".into(),
                unit: "composition".into(),
                cgroup: "composition".into(),
                cpu_usec: 0,
                io: vec![],
                pids_current: 1,
                pids_peak: 1,
            };
            export(&*hosted.effects, &mut Tracker::default(), &[row]).map(|_| ())
        },
    }]
}

pub fn transitions_declared() -> Vec<Declared> {
    vec![Declared {
        delivers: Delivery::Metric("spira_observe_phase_seconds_open"),
        drive: |hosted, drive| {
            let releases = drive.settings.world.run_dir.join("release");
            run_with(
                hosted,
                tasks_alert::watch_transitions::OBSERVE,
                &serde_json::json!({ "window_s": 3600, "certify_par": 1, "releases": releases, "release_repo": drive.settings.world.home_repo }),
            )
        },
    }]
}

pub fn incident_probe_declared() -> Vec<Declared> {
    use tasks_alert::incident_probe::{Send, BODY, MAILBOX, SEND, SUBJECT};
    vec![Declared {
        delivers: Delivery::Alert {
            mailbox: MAILBOX,
            subject: SUBJECT,
        },
        drive: |hosted, _| {
            run_with(
                hosted,
                SEND,
                &Send {
                    key: "composition".into(),
                    mailbox: MAILBOX.into(),
                    subject: SUBJECT.into(),
                    body: BODY.into(),
                },
            )
        },
    }]
}
