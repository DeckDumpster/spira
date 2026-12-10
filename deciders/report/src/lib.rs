//! REPORT: the ops prompt and the `watchtower.log` line, from one reading of the whole sweep.

use decider::{Ask, Decider, Decision, Effect, Event, Input, Outcome, Root, Values, Watch};
use serde::{Deserialize, Serialize};
use tower_readings::alarm::{self, CADENCE_MS};
use tower_readings::escalate::{self, Who};
use tower_readings::{fact, request, Count, Prompt, SweepData};

pub const NAME: &str = "report";
const STALE_KEY: &str = "SPIRA_SNAP_STALE_S";
const NOVERDICT_KEY: &str = "SPIRA_NOVERDICT_MAX";

/// How the line of a sweep with nothing to sweep begins.
const NOMINAL: &str = "SWEEP:NOMINAL";

#[derive(Clone, Copy, Debug, Default)]
pub struct Decide;

/// How old the cockpit snapshot may be, and how long a no-verdict streak may grow.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Config {
    pub snap_stale_s: u64,
    pub noverdict_max: u64,
}

/// The last nominal line said, so an unchanged nominal sweep says nothing again.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Carry {
    pub prompt: Option<String>,
}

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

fn say(text: String, d: &SweepData, now_ms: u64) -> Effect {
    alarm::request(
        request::PROMPT,
        format!("{NAME}:prompt:{now_ms}"),
        serde_json::to_string(&Prompt {
            text,
            lapsed_now: Some(d.lapsed_now.clone()).filter(|m| !m.is_empty()),
        })
        .unwrap_or_default(),
    )
}

impl Decide {
    fn pass(&self, config: &Config, carried: &Carry, d: &SweepData, now_ms: u64) -> Decision<Carry> {
        let wake = Some(alarm::next_wake_ms(&alarm::Carry::default(), d, now_ms, &[]));
        if d.halted() {
            return Decision {
                effects: vec![],
                carry: carried.clone(),
                next_wake_ms: wake,
            };
        }
        if is_nominal(d, config) {
            let line = format!(
                "{NOMINAL} lapsed={} nv_worst={}\n",
                lapsed_count(d).unwrap_or(0),
                d.nv_worst
            );
            let said = carried.prompt.as_deref() == Some(line.as_str());
            return Decision {
                effects: if said { vec![] } else { vec![say(line.clone(), d, now_ms)] },
                carry: Carry { prompt: Some(line) },
                next_wake_ms: wake,
            };
        }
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
        let effects = vec![
            say(tower_readings::render::render(d), d, now_ms),
            alarm::request(
                request::LOG,
                format!("{NAME}:log:{now_ms}"),
                format!(
                    "watchtower: swept — {} lapsed, {escalations} escalation(s){slow}",
                    lapsed_count(d).unwrap_or(0)
                ),
            ),
        ];
        Decision {
            effects,
            carry: Carry { prompt: None },
            next_wake_ms: wake,
        }
    }
}

impl Decider for Decide {
    type State = Carry;
    type Config = Config;

    const WATCHES: &'static [Watch] = &[
        Watch::File(Root::Run, "gate.log"),
        Watch::File(Root::Run, "dwarf-ledger.log"),
        Watch::File(Root::Run, "lapsed.swept"),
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
        let next = input.now_ms + CADENCE_MS;
        let quiet = |carry: Carry, wake| Decision {
            effects: vec![],
            carry,
            next_wake_ms: wake,
        };
        match input.event {
            Event::Woke => match alarm::read_fact(&input.facts, fact::REPORT) {
                Some(d) => self.pass(input.config, input.carried, &d, input.now_ms),
                None => quiet(input.carried.clone(), Some(next)),
            },
            Event::Answered { asked, outcome } if asked.name == request::PROMPT => {
                let lost = matches!(outcome, Outcome::Failed(_) | Outcome::TimedOut { .. });
                quiet(
                    if lost {
                        Carry { prompt: None }
                    } else {
                        input.carried.clone()
                    },
                    None,
                )
            }
            Event::Answered { asked, .. } if alarm::is_read(asked) => {
                quiet(input.carried.clone(), Some(next))
            }
            Event::Answered { .. } | Event::Heard { .. } => quiet(input.carried.clone(), None),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use decider::Asked;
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

    fn wake_at(d: &SweepData, carried: &Carry, now_ms: u64) -> Decision<Carry> {
        wake(&Decide, Ok(&facts_of(fact::REPORT, d)), carried, now_ms, &config())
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
    fn a_nominal_sweep_says_its_line_once_and_carries_it() {
        let first = wake_at(&nominal(), &Carry::default(), NOW_MS);
        let said = named(&first, request::PROMPT);
        assert_eq!(said.len(), 1, "{:?}", first.effects);
        let p: Prompt = serde_json::from_str(&said[0].input).unwrap();
        assert_eq!(p.text, "SWEEP:NOMINAL lapsed=0 nv_worst=0\n");
        assert_eq!(p.lapsed_now.as_deref(), Some("marker"));
        assert_eq!(first.carry.prompt.as_deref(), Some(p.text.as_str()));
        let again = wake_at(&nominal(), &first.carry, NOW_MS + 60_000);
        assert!(again.effects.is_empty(), "{:?}", again.effects);
    }

    #[test_id(tn1b2xw)]
    #[test]
    fn a_nominal_line_the_intake_did_not_take_is_forgotten_and_said_again() {
        let first = wake_at(&nominal(), &Carry::default(), NOW_MS);
        let failed = Event::Answered {
            asked: Asked {
                name: request::PROMPT.into(),
                input: String::new(),
            },
            outcome: Outcome::Failed("no broker".into()),
        };
        let forgot = Decide.decide(&Input {
            event: &failed,
            now_ms: NOW_MS + 1_000,
            facts: Ok(&decider::Facts::default()),
            delivered: &[],
            carried: &first.carry,
            config: &config(),
        });
        assert_eq!(forgot.carry, Carry { prompt: None });
        let again = wake_at(&nominal(), &forgot.carry, NOW_MS + 60_000);
        assert_eq!(named(&again, request::PROMPT).len(), 1);
    }

    #[test_id(thap3wq)]
    #[test]
    fn a_sweep_that_is_not_nominal_says_its_report_and_logs_one_line_every_time() {
        let mut d = nominal();
        d.failed_units = Some(vec!["u.service".into()]);
        d.slow_probes = vec!["branch guard (>30s)".into()];
        let got = wake_at(&d, &Carry::default(), NOW_MS);
        let said = named(&got, request::PROMPT);
        let p: Prompt = serde_json::from_str(&said[0].input).unwrap();
        assert_eq!(p.text, tower_readings::render::render(&d));
        let logged = named(&got, request::LOG);
        assert_eq!(
            logged[0].input,
            "watchtower: swept — 0 lapsed, 0 escalation(s) (timed out: branch guard (>30s))"
        );
        assert_eq!(got.carry, Carry { prompt: None });
        assert_eq!(named(&wake_at(&d, &got.carry, NOW_MS + 60_000), request::LOG).len(), 1);
    }

    #[test_id(t44fb5w)]
    #[test]
    fn the_log_line_counts_the_escalations_the_readings_raise() {
        let mut d = nominal();
        d.disk.disk_breach = true;
        d.env.set("SP_UNADOPTED", "2");
        d.env.set("SP_DUP_REFS", "1");
        let got = wake_at(&d, &Carry::default(), NOW_MS);
        assert!(named(&got, request::LOG)[0].input.contains("2 escalation(s)"));
    }

    #[test_id(t8gy3v2)]
    #[test]
    fn a_halted_world_says_nothing_and_carries_nothing_new() {
        let mut d = nominal();
        d.halt = Some(Halt::default());
        d.disk.disk_breach = true;
        let carried = Carry {
            prompt: Some("old".into()),
        };
        let got = wake_at(&d, &carried, NOW_MS);
        assert!(got.effects.is_empty());
        assert_eq!(got.carry, carried);
    }

    #[test_id(ta7gkrs)]
    #[test]
    fn a_source_reported_down_says_nothing_and_leaves_what_is_carried() {
        let carried = Carry {
            prompt: Some("old".into()),
        };
        let got = wake(&Decide, Err("source-tower exited"), &carried, NOW_MS, &config());
        assert!(got.effects.is_empty());
        assert_eq!((got.carry, got.next_wake_ms), (carried, Some(NOW_MS + CADENCE_MS)));
    }

    #[test_id(ti4ei7u)]
    #[test]
    fn it_wakes_when_a_reading_crosses_its_threshold_with_no_write() {
        let mut d = nominal();
        d.due_at = vec![Due {
            at: (NOW_MS / 1000) as i64 + 120,
            reading: "snapshot age".into(),
        }];
        assert_eq!(wake_at(&d, &Carry::default(), NOW_MS).next_wake_ms, Some(NOW_MS + 120_000));
    }
}
