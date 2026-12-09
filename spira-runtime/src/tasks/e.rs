//! Family E, alert and condition-watcher tasks: the rows and code live in `tasks_alert`; this is
//! the service's instance of them.

pub use tasks_alert::*;

use super::Task;
use crate::compose::{run_with, Declared, Delivery};
use crate::{Effects, Settings};

pub static TASKS: &[Task] = Alerts::<Settings, Effects>::TASKS;

impl Host for Effects {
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

    fn ship_head(&self) -> Result<watch_off_box::ShipHead, String> {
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
                watch_transitions::OBSERVE,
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

#[cfg(test)]
mod tests {
    use super::peers::*;
    use crate::tasks::a::{batcher_forge, batcher_local, landing, sentinel_pass};
    use crate::watchers::standing::hold_sweep;

    #[test_id(tqobq7f)]
    #[test]
    fn the_names_the_alert_tasks_read_are_the_owners_names() {
        assert_eq!(SENTINEL_PASS, sentinel_pass::NAME);
        assert_eq!(HOLD_SWEEP, hold_sweep::NAME);
        for (peer, name, stream, state) in [
            (
                &BATCHER_LOCAL,
                batcher_local::NAME,
                batcher_local::STREAM,
                batcher_local::STATE,
            ),
            (
                &BATCHER_FORGE,
                batcher_forge::NAME,
                batcher_forge::STREAM,
                batcher_forge::STATE,
            ),
            (&LANDING, landing::NAME, landing::STREAM, landing::STATE),
        ] {
            assert_eq!((peer.name, peer.stream, peer.state), (name, stream, state));
        }
    }

    #[test_id(t2k9pc7)]
    #[test]
    fn what_the_owners_carry_reads_back_through_the_alert_tasks_mirror() {
        let owned = landing::Carry {
            prs: [(
                "sp-a".to_string(),
                landing::PrRead {
                    number: 4,
                    status: landing::PrStatus::Green,
                    since: 9,
                },
            )]
            .into(),
            waits: [(
                "sp-b".to_string(),
                landing::Waits {
                    number: 5,
                    br: "x".into(),
                },
            )]
            .into(),
            ..Default::default()
        };
        let read: LandingCarry =
            serde_json::from_str(&serde_json::to_string(&owned).unwrap()).unwrap();
        assert_eq!(read.prs["sp-a"].status, PrStatus::Green);
        assert_eq!(read.waits["sp-b"].number, 5);
    }

    #[test_id(tl6vk96)]
    #[test]
    fn what_each_batcher_carries_as_blocked_reads_back_through_the_mirror() {
        let local = batcher_local::Carry {
            repos: [(
                "r".to_string(),
                batcher_local::RepoCarry {
                    blocked: [("sp-a".to_string(), "sp-b".to_string())].into(),
                    ..Default::default()
                },
            )]
            .into(),
        };
        let forge = batcher_forge::Carry {
            repos: [(
                "r".to_string(),
                batcher_forge::RepoCarry {
                    blocked: [("sp-c".to_string(), "sp-d".to_string())].into(),
                    ..Default::default()
                },
            )]
            .into(),
        };
        let l: BatcherCarry =
            serde_json::from_str(&serde_json::to_string(&local).unwrap()).unwrap();
        let f: BatcherCarry =
            serde_json::from_str(&serde_json::to_string(&forge).unwrap()).unwrap();
        assert_eq!(l.repos["r"].blocked["sp-a"], "sp-b");
        assert_eq!(f.repos["r"].blocked["sp-c"], "sp-d");
    }

    #[test_id(t244oc7)]
    #[test]
    fn the_shippers_last_drain_file_reads_back_through_the_mirror() {
        assert_eq!(LAST_DRAIN, tasks_sweeps::lc_ship::LAST_DRAIN);
        assert_eq!(PUT_DEADLINE, tasks_sweeps::lc_ship::PUT_DEADLINE);
        let written = tasks_sweeps::lc_ship::LastDrain {
            at_ms: 3,
            kind: "k".into(),
            uploaded: 2,
            error: Some("e".into()),
        };
        let read: LastDrain =
            serde_json::from_str(&serde_json::to_string(&written).unwrap()).unwrap();
        assert_eq!(
            (read.at_ms, read.uploaded, read.error.as_deref()),
            (3, 2, Some("e"))
        );
    }
}
