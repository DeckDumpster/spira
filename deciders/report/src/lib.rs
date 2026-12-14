//! REPORT: the `watchtower.log` line, from one reading of the whole sweep.

use decider::{Ask, Decider, Decision, Effect, Event, Input, Root, Values, Watch};
use serde::{Deserialize, Serialize};
use tower_readings::alarm::{self, CADENCE_MS};
use tower_readings::escalate::{self, Who};
use tower_readings::{fact, request, Count, LogLine, SweepData};

pub const NAME: &str = "report";
const STALE_KEY: &str = "SPIRA_SNAP_STALE_S";
const NOVERDICT_KEY: &str = "SPIRA_NOVERDICT_MAX";

#[derive(Clone, Copy, Debug, Default)]
pub struct Decide;

/// How old the cockpit snapshot may be, and how long a no-verdict streak may grow.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Config {
    pub snap_stale_s: u64,
    pub noverdict_max: u64,
}

/// Nothing is carried from one reading to the next.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Carry {}

fn lapsed_count(d: &SweepData) -> Option<u32> {
    match d.lapsed.count {
        Count::Known(n) => Some(n),
        Count::Unknown => None,
    }
}

/// Whether the readings are nominal: nothing lapsed, a fresh snapshot, no no-verdict streak at
/// the escalation bar, not draining, not throttled, no disk, memory or CPU breach, no slow
/// probe, and the failed units known and empty.
pub fn is_nominal(d: &SweepData, config: &Config) -> bool {
    lapsed_count(d) == Some(0)
        && d.snap_age
            .and_then(|a| u64::try_from(a).ok())
            .is_some_and(|a| a < config.snap_stale_s)
        && (d.nv_worst_key.is_none() || u64::try_from(d.nv_worst).unwrap_or(0) < config.noverdict_max)
        && !d.draining()
        && d.throttle.since.is_none()
        && !d.disk.disk_breach
        && !d.disk.mem_breach
        && !d.cpu_throttle_breach
        && d.slow_probes.is_empty()
        && d.failed_units.as_ref().is_some_and(Vec::is_empty)
}

impl Decide {
    fn pass(&self, config: &Config, d: &SweepData, now_ms: u64) -> Decision<Carry> {
        let effects = if d.halted() || is_nominal(d, config) {
            vec![]
        } else {
            vec![log_line(d, now_ms)]
        };
        Decision {
            effects,
            carry: Carry {},
            next_wake_ms: alarm::next_wake_ms(&alarm::Carry::default(), d, now_ms, &[]),
        }
    }
}

/// The line, and the lapse marker it advances, so each lapse is counted by one line.
fn log_line(d: &SweepData, now_ms: u64) -> Effect {
    let escalations = escalate::thresholds(
        d,
        &Who {
            db: "",
            repo: "",
        },
    )
    .len();
    let slow = if d.slow_probes.is_empty() {
        String::new()
    } else {
        format!(" (timed out: {})", d.slow_probes.join("; "))
    };
    let line = LogLine {
        text: format!(
            "watchtower: swept — {} lapsed, {escalations} escalation(s){slow}",
            lapsed_count(d).unwrap_or(0)
        ),
        lapsed_now: Some(d.lapsed_now.clone()).filter(|m| !m.is_empty()),
    };
    alarm::request(
        request::LOG,
        format!("{NAME}:log:{now_ms}"),
        serde_json::to_string(&line).unwrap_or_default(),
    )
}

impl Decider for Decide {
    type State = Carry;
    type Config = Config;

    const WATCHES: &'static [Watch] = &[
        Watch::File(Root::Run, "gate.log"),
        Watch::File(Root::Run, "dwarf-ledger.log"),
        Watch::File(Root::Run, "lapsed.swept"),
        alarm::WORLD[0],
        alarm::WORLD[1],
    ];

    fn min_gap_ms(_: &Config) -> u64 {
        CADENCE_MS
    }

    fn configure(values: &Values) -> Result<Config, String> {
        Ok(Config {
            snap_stale_s: values.positive(STALE_KEY)?,
            noverdict_max: values.positive(NOVERDICT_KEY)?,
        })
    }

    fn declares(&self) -> &[Ask] {
        &[Ask::Published {
            fact: fact::REPORT,
        }]
    }

    fn decide(&self, input: &Input<'_, Carry, Config>) -> Decision<Carry> {
        let quiet = || Decision {
            effects: vec![],
            carry: Carry {},
            next_wake_ms: None,
        };
        match input.event {
            Event::Woke => match alarm::read_fact(&input.facts, fact::REPORT) {
                Some(d) => self.pass(input.config, &d, input.now_ms),
                None => quiet(),
            },
            Event::Answered { .. } | Event::Heard { .. } => quiet(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tower_readings::testing::*;
    use tower_readings::{Drain, Due, Halt};

    const STALE_S: u64 = 900;
    const NV_MAX: u64 = 5;

    fn config() -> Config {
        Config {
            snap_stale_s: STALE_S,
            noverdict_max: NV_MAX,
        }
    }

    fn nominal() -> SweepData {
        SweepData {
            failed_units: Some(vec![]),
            snap_age: Some(10),
            lapsed: tower_readings::Lapsed {
                count: Count::Known(0),
                section: "  none since last sweep".into(),
            },
            lapsed_now: "marker".into(),
            ..readings(NOW_MS)
        }
    }

    fn wake_at(d: &SweepData, now_ms: u64) -> Decision<Carry> {
        wake(
            &Decide,
            Ok(&facts_of(fact::REPORT, d)),
            &Carry {},
            now_ms,
            &config(),
        )
    }

    fn named<'a>(got: &'a Decision<Carry>, name: &str) -> Vec<&'a decider::Request> {
        got.effects
            .iter()
            .filter_map(|e| match e {
                Effect::Request(r) if r.name == name => Some(r),
                _ => None,
            })
            .collect()
    }

    #[test_id(tdvcu3y)]
    #[test]
    fn readings_that_are_all_healthy_are_nominal_and_each_single_breach_is_not() {
        assert!(is_nominal(&nominal(), &config()));
        type Breach = Box<dyn Fn(&mut SweepData)>;
        let breaches: Vec<(&str, Breach)> = vec![
            ("lapsed", Box::new(|d| d.lapsed.count = Count::Known(1))),
            ("lapsed unknown", Box::new(|d| d.lapsed.count = Count::Unknown)),
            ("snapshot unread", Box::new(|d| d.snap_age = None)),
            ("snapshot stale", Box::new(|d| d.snap_age = Some(STALE_S as i64))),
            (
                "no-verdict streak at the bar",
                Box::new(|d| {
                    d.nv_worst = NV_MAX as i64;
                    d.nv_worst_key = Some("b".into());
                }),
            ),
            (
                "draining",
                Box::new(|d| {
                    d.drain = Drain::Draining {
                        since: "s".into(),
                        mins: Some(1),
                    }
                }),
            ),
            ("throttled", Box::new(|d| d.throttle.since = Some("t".into()))),
            ("disk", Box::new(|d| d.disk.disk_breach = true)),
            ("memory", Box::new(|d| d.disk.mem_breach = true)),
            ("cpu", Box::new(|d| d.cpu_throttle_breach = true)),
            ("slow probe", Box::new(|d| d.slow_probes = vec!["p".into()])),
            ("failed units unread", Box::new(|d| d.failed_units = None)),
            ("a failed unit", Box::new(|d| d.failed_units = Some(vec!["u".into()]))),
        ];
        for (what, breach) in breaches {
            let mut d = nominal();
            breach(&mut d);
            assert!(!is_nominal(&d, &config()), "{what} stayed nominal");
        }
    }

    #[test_id(tu73cq5)]
    #[test]
    fn a_no_verdict_streak_one_under_the_bar_and_a_snapshot_one_second_fresh_stay_nominal() {
        let mut d = nominal();
        d.nv_worst = NV_MAX as i64 - 1;
        d.nv_worst_key = Some("b".into());
        d.snap_age = Some(STALE_S as i64 - 1);
        assert!(is_nominal(&d, &config()));
    }

    #[test_id(tsdzcbd)]
    #[test]
    fn a_nominal_sweep_writes_no_line() {
        let got = wake_at(&nominal(), NOW_MS);
        assert!(got.effects.is_empty(), "{:?}", got.effects);
    }

    #[test_id(thap3wq)]
    #[test]
    fn a_sweep_that_is_not_nominal_says_its_report_and_logs_one_line_every_time() {
        let mut d = nominal();
        d.failed_units = Some(vec!["u.service".into()]);
        d.slow_probes = vec!["branch guard (>30s)".into()];
        for now in [NOW_MS, NOW_MS + 60_000] {
            let got = wake_at(&d, now);
            assert_eq!(got.effects.len(), 1, "{:?}", got.effects);
            let line: LogLine = serde_json::from_str(&named(&got, request::LOG)[0].input).unwrap();
            assert_eq!(
                line.text,
                "watchtower: swept — 0 lapsed, 0 escalation(s) (timed out: branch guard (>30s))"
            );
            assert_eq!(line.lapsed_now.as_deref(), Some("marker"));
        }
    }

    #[test_id(t44fb5w)]
    #[test]
    fn the_log_line_counts_the_escalations_the_readings_raise() {
        let mut d = nominal();
        d.disk.disk_breach = true;
        d.env.set("SP_UNADOPTED", "2");
        d.env.set("SP_DUP_REFS", "1");
        let got = wake_at(&d, NOW_MS);
        assert!(named(&got, request::LOG)[0].input.contains("2 escalation(s)"));
    }

    #[test_id(t8gy3v2)]
    #[test]
    fn a_halted_world_says_nothing_and_carries_nothing_new() {
        let mut d = nominal();
        d.halt = Some(Halt::default());
        d.disk.disk_breach = true;
        assert!(wake_at(&d, NOW_MS).effects.is_empty());
    }

    #[test_id(ta7gkrs)]
    #[test]
    fn a_source_reported_down_says_nothing() {
        let got = wake(
            &Decide,
            Err("source-tower exited"),
            &Carry {},
            NOW_MS,
            &config(),
        );
        assert!(got.effects.is_empty());
        assert_eq!(got.next_wake_ms, None);
    }

    #[test_id(ti4ei7u)]
    #[test]
    fn it_wakes_when_a_reading_crosses_its_threshold_with_no_write() {
        let mut d = nominal();
        d.due_at = vec![Due {
            at: (NOW_MS / 1000) as i64 + 120,
            reading: "snapshot age".into(),
        }];
        assert_eq!(wake_at(&d, NOW_MS).next_wake_ms, Some(NOW_MS + 120_000));
    }
}
