//! SCCACHE WEDGE: a live build unit with processes whose cgroup CPU counter has not moved for the
//! bound is blocked on a wedged cache server; the remedy is a restart of the server's unit.

use std::collections::BTreeMap;

use decider::{Ask, Decider, Decision, Effect, Event, Input, Outcome, Values};
use serde::{Deserialize, Serialize};

use crate::host_checks_wire::{Restart, SccacheNote, UNIT_RESTART};
use crate::sentinel_wire::{heard, read, Alarm, Heard, EVERY_MS};

pub const NAME: &str = "sccache-wedge-check";
/// The message that asks for the live build units' CPU counters.
pub const READ: &str = "source-disk.cgroup.build-cpu";
const REFERENCE: &str = "incident:sccache-wedge";

/// One live build unit, as its cgroup counted it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BuildUnit {
    pub name: String,
    pub cpu_usec: u64,
    pub pids_current: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Seen {
    pub units: Vec<BuildUnit>,
    /// How long a unit's CPU may stand still before it is flat.
    pub stale_secs: i64,
    /// The unit that runs the cache server.
    pub server: String,
    pub noted: Vec<String>,
}

/// Unit name → (`cpu_usec`, epoch second that value was first seen).
pub type Counters = BTreeMap<String, (u64, i64)>;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct State {
    pub seen: Counters,
    /// The flat units a restart was asked for, until its answer files the incident.
    #[serde(default)]
    pub restarting: Option<String>,
}

/// The next `seen`, and (unit, seconds flat) for each unit with processes and no CPU use across
/// the bound.
pub fn flat_units(now: i64, reading: &Seen, was: &Counters) -> (Counters, Vec<(String, i64)>) {
    let mut kept = Counters::new();
    let mut flat = Vec::new();
    for u in &reading.units {
        let since = match was.get(&u.name) {
            Some(&(usec, at)) if usec == u.cpu_usec => at,
            _ => now,
        };
        kept.insert(u.name.clone(), (u.cpu_usec, since));
        if u.pids_current > 0 && now - since >= reading.stale_secs {
            flat.push((u.name.clone(), now - since));
        }
    }
    (kept, flat)
}

fn named(flat: &[(String, i64)]) -> String {
    flat.iter()
        .map(|(u, s)| format!("{u} ({}m flat)", s / 60))
        .collect::<Vec<_>>()
        .join(", ")
}

/// What one reading does: the ledger note always, a restart of the server when wedged, and a
/// clear of the held incident when not.
pub fn pass(reading: &Seen, was: &State, now: i64, now_ms: u64) -> (State, Vec<Effect>) {
    let (seen, flat) = flat_units(now, reading, &was.seen);
    let named = named(&flat);
    let wedged = !flat.is_empty();
    let mut effects = vec![SccacheNote {
        at: u64::try_from(now).unwrap_or(0),
        wedged,
        named: named.clone(),
    }
    .effect(now_ms)];
    let mut next = State {
        seen,
        restarting: was.restarting.clone(),
    };
    if wedged {
        effects.push(
            Restart {
                unit: reading.server.clone(),
            }
            .effect(now_ms),
        );
        next.restarting = Some(named);
    } else if reading.noted.iter().any(|r| r == REFERENCE) {
        effects.push(
            Alarm::Clear {
                references: vec![REFERENCE.into()],
            }
            .effect(now_ms),
        );
    }
    (next, effects)
}

const RESTARTED: &str = "SCCACHE WEDGED: server restarted";

/// The incident a restart's end files, saying whether it took.
pub fn restarted(unit: &str, named: &str, outcome: &Outcome) -> Alarm {
    let (title, took) = match outcome {
        Outcome::Succeeded(_) => (RESTARTED, "was restarted: restarted".to_string()),
        Outcome::Failed(why) => {
            let prefix = format!("{UNIT_RESTART}: {unit}: ");
            let why = why.strip_prefix(&prefix).unwrap_or(why);
            (RESTARTED, format!("was restarted: restart failed: {why}"))
        }
        Outcome::TimedOut { .. } => (
            RESTARTED,
            "was restarted: restart failed: no answer".to_string(),
        ),
        Outcome::Shadowed => (
            "SCCACHE WEDGED: server not restarted",
            format!("was not restarted: {}", task_names::SHADOWED),
        ),
    };
    let body = format!(
        "Build unit(s) with live processes have used no CPU for the bound: {named}. The cache server is wedged and every Rust build stalls behind it. The unit {unit} that runs it {took}.\n"
    );
    Alarm::raise(title, &body, 2, REFERENCE, "sccache-wedge")
}

#[derive(Clone, Debug, Default)]
pub struct Decide;

impl Decider for Decide {
    type State = State;
    type Config = ();

    fn min_gap_ms(_: &()) -> u64 {
        EVERY_MS
    }

    fn period_ms(_: &()) -> u64 {
        EVERY_MS
    }

    fn configure(_: &Values) -> Result<(), String> {
        Ok(())
    }

    fn declares(&self) -> &[Ask] {
        &[]
    }

    fn decide(&self, input: &Input<'_, State, ()>) -> Decision<State> {
        let mut decision = Decision {
            effects: vec![],
            carry: input.carried.clone(),
            next_wake_ms: None,
        };
        if let Event::Answered { asked, outcome } = input.event {
            if asked.name == UNIT_RESTART {
                if let Ok(r) = serde_json::from_str::<Restart>(&asked.input) {
                    let named = decision.carry.restarting.take().unwrap_or_default();
                    decision.effects =
                        vec![restarted(&r.unit, &named, outcome).effect(input.now_ms)];
                }
                return decision;
            }
        }
        match heard(input.event, READ) {
            Heard::Wake => {
                decision.next_wake_ms = Some(input.now_ms + EVERY_MS);
                decision.effects = vec![read(READ, &())];
            }
            Heard::Read { body: Ok(body), .. } => {
                if let Ok(seen) = serde_json::from_str::<Seen>(body) {
                    let (carry, effects) = pass(
                        &seen,
                        input.carried,
                        (input.now_ms / 1000) as i64,
                        input.now_ms,
                    );
                    decision.carry = carry;
                    decision.effects = effects;
                }
            }
            Heard::Read { body: Err(_), .. } | Heard::Other => {}
        }
        decision
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host_checks_wire::SCCACHE_NOTE;
    use crate::sentinel_wire::ALARM;
    use decider::Asked;

    const NOW_S: i64 = 1_000_000;
    const BOUND: i64 = 600;
    const SERVER: &str = "cache-server.service";

    fn reading(usec: u64, pids: u64, noted: &[&str]) -> Seen {
        Seen {
            units: vec![BuildUnit {
                name: "spira-dwarf-x.service".into(),
                cpu_usec: usec,
                pids_current: pids,
            }],
            stale_secs: BOUND,
            server: SERVER.into(),
            noted: noted.iter().map(|s| s.to_string()).collect(),
        }
    }

    fn first_seen(at: i64, usec: u64) -> State {
        State {
            seen: [("spira-dwarf-x.service".to_string(), (usec, at))].into(),
            restarting: None,
        }
    }

    fn answered(name: &str, input: &str, outcome: Outcome) -> Event {
        Event::Answered {
            asked: Asked {
                name: name.into(),
                input: input.into(),
            },
            outcome,
        }
    }

    fn read_as(s: &Seen) -> Event {
        answered(
            READ,
            "",
            Outcome::Succeeded(serde_json::to_string(s).unwrap()),
        )
    }

    fn turn(event: &Event, carried: &State) -> Decision<State> {
        Decide.decide(&Input {
            event,
            now_ms: NOW_S as u64 * 1000,
            facts: Ok(&decider::Facts::default()),
            delivered: &[],
            carried,
            config: &(),
        })
    }

    fn requested<'a>(d: &'a Decision<State>, name: &str) -> Vec<&'a str> {
        d.effects
            .iter()
            .filter_map(|e| match e {
                Effect::Request(r) if r.name == name => Some(r.input.as_str()),
                _ => None,
            })
            .collect()
    }

    #[test_id(tx1yiwq)]
    #[test]
    fn a_wake_asks_the_source_and_wakes_again_a_pass_later() {
        let d = turn(&Event::Woke, &State::default());
        let [Effect::Probe(p)] = &d.effects[..] else {
            panic!("{:?}", d.effects)
        };
        assert_eq!(p.name, READ);
        assert_eq!(d.next_wake_ms, Some(NOW_S as u64 * 1000 + EVERY_MS));
    }

    #[test_id(thmbefu)]
    #[test]
    fn a_unit_flat_exactly_at_the_bound_restarts_the_server_and_one_second_less_does_not() {
        let d = turn(&read_as(&reading(7, 3, &[])), &first_seen(NOW_S - BOUND, 7));
        let restarts: Vec<Restart> = requested(&d, UNIT_RESTART)
            .iter()
            .map(|i| serde_json::from_str(i).unwrap())
            .collect();
        assert_eq!(
            restarts,
            [Restart {
                unit: SERVER.into()
            }]
        );
        let note: SccacheNote = serde_json::from_str(requested(&d, SCCACHE_NOTE)[0]).unwrap();
        assert_eq!(
            note,
            SccacheNote {
                at: NOW_S as u64,
                wedged: true,
                named: "spira-dwarf-x.service (10m flat)".into(),
            }
        );
        assert_eq!(
            d.carry.restarting.as_deref(),
            Some("spira-dwarf-x.service (10m flat)")
        );
        let below = turn(
            &read_as(&reading(7, 3, &[])),
            &first_seen(NOW_S - BOUND + 1, 7),
        );
        assert!(requested(&below, UNIT_RESTART).is_empty());
        let note: SccacheNote = serde_json::from_str(requested(&below, SCCACHE_NOTE)[0]).unwrap();
        assert!(!note.wedged);
    }

    #[test_id(tuhwpdy)]
    #[test]
    fn a_unit_whose_cpu_moved_or_that_has_no_processes_is_not_flat() {
        let moved = turn(&read_as(&reading(8, 3, &[])), &first_seen(NOW_S - 5_000, 7));
        assert!(requested(&moved, UNIT_RESTART).is_empty());
        assert_eq!(
            moved.carry.seen["spira-dwarf-x.service"],
            (8, NOW_S),
            "the new counter starts its own window"
        );
        let idle = turn(&read_as(&reading(7, 0, &[])), &first_seen(NOW_S - 5_000, 7));
        assert!(requested(&idle, UNIT_RESTART).is_empty());
    }

    #[test_id(t8iuc9j)]
    #[test]
    fn the_restart_answer_files_the_incident_saying_whether_it_took() {
        let wedged = turn(&read_as(&reading(7, 3, &[])), &first_seen(NOW_S - BOUND, 7));
        let input = requested(&wedged, UNIT_RESTART)[0].to_string();
        for (outcome, said) in [
            (
                Outcome::Succeeded("restarted".into()),
                "restarted: restarted.",
            ),
            (
                Outcome::Failed(format!("{UNIT_RESTART}: {SERVER}: no such unit")),
                "restarted: restart failed: no such unit.",
            ),
        ] {
            let d = turn(&answered(UNIT_RESTART, &input, outcome), &wedged.carry);
            let alarms: Vec<Alarm> = requested(&d, ALARM)
                .iter()
                .map(|i| serde_json::from_str(i).unwrap())
                .collect();
            let [Alarm::Raise {
                title,
                body,
                priority,
                reference,
                cause,
                ..
            }] = &alarms[..]
            else {
                panic!("{:?}", d.effects)
            };
            assert_eq!(title, "SCCACHE WEDGED: server restarted");
            assert!(
                body.contains("for the bound: spira-dwarf-x.service (10m flat)."),
                "{body}"
            );
            assert!(
                body.contains(&format!("The unit {SERVER} that runs it was {said}")),
                "{body}"
            );
            assert_eq!(
                (*priority, reference.as_str(), cause.as_str()),
                (2, REFERENCE, "sccache-wedge")
            );
            assert_eq!(d.carry.restarting, None);
        }
    }

    #[test_id(tfoyv6x)]
    #[test]
    fn a_restart_shadowed_under_observe_files_the_incident_saying_it_was_not_restarted() {
        let wedged = turn(&read_as(&reading(7, 3, &[])), &first_seen(NOW_S - BOUND, 7));
        let input = requested(&wedged, UNIT_RESTART)[0].to_string();
        let d = turn(
            &answered(UNIT_RESTART, &input, Outcome::Shadowed),
            &wedged.carry,
        );
        let alarms: Vec<Alarm> = requested(&d, ALARM)
            .iter()
            .map(|i| serde_json::from_str(i).unwrap())
            .collect();
        let [Alarm::Raise { title, body, .. }] = &alarms[..] else {
            panic!("{:?}", d.effects)
        };
        assert_eq!(title, "SCCACHE WEDGED: server not restarted");
        assert!(
            body.contains(&format!(
                "The unit {SERVER} that runs it was not restarted: {}.",
                task_names::SHADOWED
            )),
            "{body}"
        );
        assert_eq!(d.carry.restarting, None);
    }

    #[test_id(tcr70wb)]
    #[test]
    fn a_healthy_reading_clears_a_held_incident_and_otherwise_clears_nothing() {
        let d = turn(
            &read_as(&reading(8, 3, &[REFERENCE])),
            &first_seen(NOW_S - 5_000, 7),
        );
        let clears: Vec<Alarm> = requested(&d, ALARM)
            .iter()
            .map(|i| serde_json::from_str(i).unwrap())
            .collect();
        assert_eq!(
            clears,
            [Alarm::Clear {
                references: vec![REFERENCE.into()]
            }]
        );
        let unheld = turn(&read_as(&reading(8, 3, &[])), &first_seen(NOW_S - 5_000, 7));
        assert!(requested(&unheld, ALARM).is_empty());
    }

    #[test_id(ty0wt4l)]
    #[test]
    fn a_source_reported_down_or_unreadable_does_nothing_and_keeps_what_it_saw() {
        let carried = first_seen(NOW_S - BOUND, 7);
        for outcome in [
            Outcome::Failed("source-disk: cannot list units".into()),
            Outcome::TimedOut {
                lost_at_restart: false,
            },
            Outcome::Succeeded("garbled".into()),
        ] {
            let d = turn(&answered(READ, "", outcome), &carried);
            assert!(d.effects.is_empty(), "{:?}", d.effects);
            assert_eq!(d.carry, carried);
        }
    }
}
