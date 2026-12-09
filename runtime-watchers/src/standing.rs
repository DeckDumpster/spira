//! The standing duty the engine's rows do not carry: the sweep of held beads. It runs on what it
//! reads and on the deadline its last look armed.

use std::collections::BTreeMap;

use reconciler::{hold_record, EventRow, Observation};
use runtime::event::*;
use serde::{Deserialize, Serialize};

const OBSERVE_DEADLINE_MS: u64 = 280_000;
const EFFECT_DEADLINE_MS: u64 = 30_000;

/// What each look is asked: the instant, the keys the observers read, and what was already sent.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LookIn {
    pub at: u64,
    #[serde(default)]
    pub values: BTreeMap<String, String>,
}

fn spec<T: Serialize>(name: &str, key: String, input: &T, deadline_ms: u64) -> EffectSpec {
    EffectSpec::keyed(
        name,
        key,
        serde_json::to_string(input).unwrap_or_default(),
        deadline_ms,
    )
}

fn due_in(ev: &Event, obs: &Observation) -> Option<Command> {
    obs.due_secs
        .filter(|due| *due > obs.now_secs)
        .map(|due| Command::Due {
            at: ev.at + (due - obs.now_secs) * 1000,
        })
}

pub mod hold_sweep {
    use super::*;

    pub const NAME: &str = "hold-sweep";
    pub const STREAM: &str = "watch.hold_sweep";
    pub const TICK: EventKindTag = "hold-sweep.tick";
    pub const OBSERVE: &str = "hold-sweep.observe";
    pub const RECORD: &str = "hold-sweep.record";

    /// The hold sweep's remedy events and log lines.
    #[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
    pub struct Record {
        pub at: u64,
        pub events: Vec<EventRow>,
        pub log: Vec<String>,
    }

    #[derive(Clone, Debug, PartialEq, Eq)]
    pub struct HoldSweep {
        pub values: BTreeMap<String, String>,
    }

    impl HoldSweep {
        pub fn registration(self) -> Registration {
            Registration::new(NAME, self)
        }

        pub fn boot() -> (&'static str, &'static str, EventKind) {
            ("hold-sweep/boot", STREAM, EventKind::new(TICK, ""))
        }
    }

    impl Handler for HoldSweep {
        fn interests(&self) -> &[EventKindTag] {
            &[TICK, EFFECT_SUCCEEDED]
        }

        fn handle(&self, _: &Ctx, view: &Projection, ev: &Event) -> Vec<Command> {
            if ev.stream.0 != STREAM {
                return vec![];
            }
            if ev.kind.tag == TICK {
                let input = LookIn {
                    at: ev.at,
                    values: self.values.clone(),
                    ..LookIn::default()
                };
                return vec![Command::Probe(spec(
                    OBSERVE,
                    OBSERVE.into(),
                    &input,
                    OBSERVE_DEADLINE_MS,
                ))];
            }
            if !(ev.kind.tag == EFFECT_SUCCEEDED
                && super::super::answers_observe(view, ev, OBSERVE))
            {
                return vec![];
            }
            let Ok(obs) = serde_json::from_str::<Observation>(&ev.kind.body) else {
                return vec![];
            };
            if obs.halted {
                return vec![];
            }
            let (log, events) = hold_record(&obs.holds);
            let mut cmds: Vec<Command> = due_in(ev, &obs).into_iter().collect();
            if !log.is_empty() || !events.is_empty() {
                let record = Record {
                    at: ev.at,
                    events,
                    log,
                };
                cmds.push(Command::Effect(spec(
                    RECORD,
                    format!("{NAME}:record:{}", ev.at),
                    &record,
                    EFFECT_DEADLINE_MS,
                )));
            }
            cmds
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scene::*;
    use reconciler::HoldsReport;

    fn values() -> BTreeMap<String, String> {
        [("k".to_string(), "v".to_string())].into()
    }

    fn body(o: &Observation) -> String {
        serde_json::to_string(o).unwrap()
    }

    mod holds {
        use super::*;
        use crate::standing::hold_sweep::*;

        fn row() -> HoldSweep {
            HoldSweep { values: values() }
        }

        fn ran_with_log() -> HoldsReport {
            HoldsReport {
                ran: true,
                cannot_tell: Some("store down".into()),
                ..HoldsReport::default()
            }
        }

        fn look() -> EffectSpec {
            EffectSpec::probe(OBSERVE, "", 1)
        }

        #[test_id(tzeufrj)]
        #[test]
        fn a_tick_looks_at_the_instant_with_the_registered_values() {
            let mut s = Scene::on(STREAM);
            let tick = s.hear(TICK, "", 12_000);
            let cmds = s.handle(&row(), &tick);
            let input: LookIn = serde_json::from_str(&probes(&cmds)[0].input).unwrap();
            assert_eq!((input.at, input.values), (12_000, values()));
            assert_eq!(probes(&cmds)[0].name, OBSERVE);
        }

        #[test_id(tufg2ue)]
        #[test]
        fn a_sweep_that_acted_is_recorded_once_under_a_key_of_its_instant() {
            let mut s = Scene::on(STREAM);
            let obs = Observation {
                now_secs: 5,
                holds: ran_with_log(),
                ..Observation::default()
            };
            let done = s.outcome(&look(), EFFECT_SUCCEEDED, &body(&obs), 5_000);
            let cmds = s.handle(&row(), &done);
            let rec = &effects(&cmds)[0];
            assert_eq!(
                (rec.name.as_str(), rec.key.as_str()),
                (RECORD, "hold-sweep:record:5000")
            );
            let record: Record = serde_json::from_str(&rec.input).unwrap();
            assert_eq!(record.at, 5_000);
            assert!(record.log[0].contains("cannot tell"), "{:?}", record.log);
        }

        #[test_id(tyb09yy)]
        #[test]
        fn a_sweep_that_did_not_run_records_nothing() {
            let mut s = Scene::on(STREAM);
            let obs = Observation {
                now_secs: 5,
                ..Observation::default()
            };
            let done = s.outcome(&look(), EFFECT_SUCCEEDED, &body(&obs), 5_000);
            assert!(s.handle(&row(), &done).is_empty());
        }

        #[test_id(tptcz4o)]
        #[test]
        fn a_halted_world_is_neither_recorded_nor_waited_on() {
            let mut s = Scene::on(STREAM);
            let obs = Observation {
                now_secs: 5,
                halted: true,
                due_secs: Some(50),
                holds: ran_with_log(),
                ..Observation::default()
            };
            let done = s.outcome(&look(), EFFECT_SUCCEEDED, &body(&obs), 5_000);
            assert!(s.handle(&row(), &done).is_empty());
        }

        #[test_id(tesn626)]
        #[test]
        fn the_next_time_driven_change_is_a_wake_that_many_seconds_ahead() {
            let mut s = Scene::on(STREAM);
            let obs = Observation {
                now_secs: 100,
                due_secs: Some(160),
                ..Observation::default()
            };
            let done = s.outcome(&look(), EFFECT_SUCCEEDED, &body(&obs), 100_000);
            assert_eq!(dues(&s.handle(&row(), &done)), vec![160_000]);
        }

        #[test_id(t5qtxrj)]
        #[test]
        fn a_deadline_not_ahead_of_now_is_no_wake() {
            let mut s = Scene::on(STREAM);
            let obs = Observation {
                now_secs: 100,
                due_secs: Some(100),
                ..Observation::default()
            };
            let done = s.outcome(&look(), EFFECT_SUCCEEDED, &body(&obs), 100_000);
            assert!(s.handle(&row(), &done).is_empty());
        }

        #[test_id(tkku3kq)]
        #[test]
        fn a_failed_or_junk_look_and_another_streams_events_are_ignored() {
            let mut s = Scene::on(STREAM);
            let done = s.outcome(&look(), EFFECT_FAILED, "boom", 1);
            assert!(s.handle(&row(), &done).is_empty());
            let done = s.outcome(&look(), EFFECT_SUCCEEDED, "junk", 1);
            assert!(s.handle(&row(), &done).is_empty());
            let mut other = Scene::on("watch.other");
            let tick = other.hear(TICK, "", 1);
            assert!(other.handle(&row(), &tick).is_empty());
        }
    }
}
