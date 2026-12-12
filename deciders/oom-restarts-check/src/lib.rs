//! OOM RESTARTS: a unit the OOM killer stopped is a condition that stands until the hold window has
//! passed since its last kill. `Restart=` brings it straight back, so it never shows as failed.

use std::collections::BTreeMap;

use decider::{Ask, Decider, Decision, Input, Values};
use serde::{Deserialize, Serialize};

use crate::host_checks_wire::{turn, Carry, Cond, Probe, Reading};
use crate::sentinel_wire::EVERY_MS;

pub const NAME: &str = "oom-restarts-check";
/// The message that asks for each restarting unit's count and latest result.
pub const READ: &str = "source-disk.oom.read";
const MAX_FILE: &str = "SPIRA_CONDITIONS_MAX_FILE";

/// What the manager reports for one unit: a restart counter that survives the restart and the
/// result of its latest stop, which the restart itself erases.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OomShow {
    pub unit: String,
    pub restarts: i64,
    pub result: String,
}

/// What the source read; no units when the manager could not list them.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Seen {
    pub units: Option<Vec<OomShow>>,
    pub hold_secs: i64,
}

/// One unit's restart count and when it was last seen OOM-killed (epoch seconds, 0 for never).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct OomRow {
    pub restarts: i64,
    pub last_oom: i64,
}

pub type Rows = BTreeMap<String, OomRow>;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Config {
    pub max_file: usize,
}

pub fn oom_decide(now: i64, prev: Option<&OomRow>, s: &OomShow) -> OomRow {
    let last = prev.map_or(0, |p| p.last_oom);
    OomRow {
        restarts: s.restarts,
        last_oom: if s.result == "oom-kill" { now } else { last },
    }
}

/// The conditions the listed units make at `now`, and the rows they leave; a unit no longer
/// listed is forgotten.
pub fn reading(now: i64, shows: &[OomShow], hold_secs: i64, prev: &Rows) -> (Reading, Rows) {
    let mut next = Rows::new();
    let mut standing = Vec::new();
    for s in shows {
        let row = oom_decide(now, prev.get(&s.unit), s);
        if row.last_oom > 0 && now - row.last_oom < hold_secs {
            standing.push(Cond {
                key: s.unit.clone(),
                reference: format!("incident:oom-killed-{}", s.unit),
                title: format!(
                    "OOM KILLED: {} was killed for memory and restarted ({} restarts)",
                    s.unit, s.restarts
                ),
                body: format!(
                    "{} was last OOM-killed {}s ago and has restarted {} times; Restart= hides this from the failed-unit list.\n\nIts MemoryMax is too low for what it does: `systemctl --user show {} -p MemoryMax -p MemoryPeak`.\n",
                    s.unit, now - row.last_oom, s.restarts, s.unit
                ),
                priority: 2,
                sustain_secs: 0,
            });
        }
        next.insert(s.unit.clone(), row);
    }
    (Reading::Standing(standing), next)
}

#[derive(Clone, Debug, Default)]
pub struct Decide;

impl Probe for Decide {
    const FACT: &'static str = READ;
    const CAUSE: &'static str = "oom-restarts";
    type Config = Config;
    type Own = Rows;

    fn ask(_: &Config, _: &Rows, _: i64) -> String {
        String::new()
    }

    fn reading(_: &Config, body: &str, own: &Rows, now_s: i64) -> Result<(Reading, Rows), String> {
        let seen: Seen = serde_json::from_str(body).map_err(|e| format!("{READ}: {e}"))?;
        Ok(match seen.units {
            Some(shows) => reading(now_s, &shows, seen.hold_secs, own),
            None => (Reading::Unknown, own.clone()),
        })
    }

    fn due(body: &str, own: &Rows, now_s: i64) -> Option<i64> {
        let seen: Seen = serde_json::from_str(body).ok()?;
        own.values()
            .filter(|r| r.last_oom > 0)
            .map(|r| r.last_oom + seen.hold_secs)
            .filter(|end| *end > now_s)
            .min()
    }

    fn max_file(cfg: &Config) -> usize {
        cfg.max_file
    }
}

impl Decider for Decide {
    type State = Carry<Rows>;
    type Config = Config;
    const UNITS: &'static [&'static str] = &["*"];

    fn min_gap_ms(_: &Config) -> u64 {
        EVERY_MS
    }

    fn configure(values: &Values) -> Result<Config, String> {
        let raw = values.get(MAX_FILE)?;
        let max_file = raw
            .trim()
            .parse::<i64>()
            .map_err(|e| format!("{MAX_FILE} must be a number, got {raw:?}: {e}"))?;
        Ok(Config {
            max_file: max_file.max(1) as usize,
        })
    }

    fn declares(&self) -> &[Ask] {
        &[]
    }

    fn decide(&self, input: &Input<'_, Carry<Rows>, Config>) -> Decision<Carry<Rows>> {
        turn::<Decide>(input)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host_checks_wire::{CondAct, CONDITION, NOTED};
    use decider::{Asked, Effect, Event, Outcome};

    const UNIT: &str = "spira-loom.service";
    const HOLD: i64 = 7200;
    const T0: i64 = 1_000_000;

    fn answered(name: &str, input: &str, outcome: Outcome) -> Event {
        Event::Answered {
            asked: Asked {
                name: name.into(),
                input: input.into(),
            },
            outcome,
        }
    }

    fn shown(result: &str, restarts: i64) -> Event {
        let seen = Seen {
            units: Some(vec![OomShow {
                unit: UNIT.into(),
                restarts,
                result: result.into(),
            }]),
            hold_secs: HOLD,
        };
        answered(
            READ,
            "",
            Outcome::Succeeded(serde_json::to_string(&seen).unwrap()),
        )
    }

    fn turn_at(now_s: i64, event: &Event, carried: &Carry<Rows>) -> Decision<Carry<Rows>> {
        Decide.decide(&Input {
            event,
            now_ms: now_s as u64 * 1000,
            facts: Ok(&decider::Facts::default()),
            delivered: &[],
            carried,
            config: &Config { max_file: 3 },
        })
    }

    fn acts(d: &Decision<Carry<Rows>>) -> Vec<CondAct> {
        d.effects
            .iter()
            .filter_map(|e| match e {
                Effect::Request(r) if r.name == CONDITION => serde_json::from_str(&r.input).ok(),
                _ => None,
            })
            .collect()
    }

    fn killed_at(at: i64) -> Carry<Rows> {
        Carry {
            own: [(
                UNIT.to_string(),
                OomRow {
                    restarts: 3,
                    last_oom: at,
                },
            )]
            .into(),
            ..Default::default()
        }
    }

    #[test_id(tgh4uld)]
    #[test]
    fn an_oom_kill_raises_at_once_and_is_remembered_past_the_restart() {
        let d = turn_at(T0, &shown("oom-kill", 3), &Carry::default());
        let [CondAct::Raise {
            reference,
            title,
            priority,
            ..
        }] = &acts(&d)[..]
        else {
            panic!("{:?}", d.effects)
        };
        assert_eq!(reference, "incident:oom-killed-spira-loom.service");
        assert_eq!(
            title,
            "OOM KILLED: spira-loom.service was killed for memory and restarted (3 restarts)"
        );
        assert_eq!(*priority, 2);
        assert_eq!(d.carry.own, killed_at(T0).own);
    }

    #[test_id(ts6jhmn)]
    #[test]
    fn the_condition_stands_one_second_before_the_hold_ends_and_not_at_it() {
        let before = turn_at(T0 + HOLD - 1, &shown("success", 3), &killed_at(T0));
        assert_eq!(acts(&before).len(), 1, "{:?}", before.effects);
        let at = turn_at(T0 + HOLD, &shown("success", 3), &killed_at(T0));
        assert!(at.effects.is_empty(), "{:?}", at.effects);
        assert_eq!(at.carry.own[UNIT].last_oom, T0);
    }

    #[test_id(t4qca5s)]
    #[test]
    fn the_condition_clears_once_the_hold_has_passed_since_the_last_kill() {
        let d = turn_at(T0, &shown("oom-kill", 3), &Carry::default());
        let [Effect::Request(raise)] = &d.effects[..] else {
            panic!("{:?}", d.effects)
        };
        let raised = turn_at(
            T0 + 1,
            &answered(CONDITION, &raise.input, Outcome::Succeeded(NOTED.into())),
            &d.carry,
        );
        let past = turn_at(T0 + HOLD, &shown("success", 3), &raised.carry);
        let [CondAct::Clear { reference, .. }] = &acts(&past)[..] else {
            panic!("{:?}", past.effects)
        };
        assert_eq!(reference, "incident:oom-killed-spira-loom.service");
    }

    #[test_id(tcpabq8)]
    #[test]
    fn a_source_reported_down_or_a_manager_it_could_not_list_raises_clears_and_forgets_nothing() {
        let mut raised = killed_at(T0);
        raised
            .standing
            .filed
            .insert(UNIT.into(), "incident:oom-killed-spira-loom.service".into());
        let unlisted = Seen {
            units: None,
            hold_secs: HOLD,
        };
        for event in [
            answered(READ, "", Outcome::Failed("source-disk exited".into())),
            answered(
                READ,
                "",
                Outcome::TimedOut {
                    lost_at_restart: false,
                },
            ),
            answered(
                READ,
                "",
                Outcome::Succeeded(serde_json::to_string(&unlisted).unwrap()),
            ),
        ] {
            let d = turn_at(T0 + HOLD + 1, &event, &raised);
            assert!(d.effects.is_empty(), "{:?}", d.effects);
            assert_eq!(d.carry, raised);
        }
    }

    #[test_id(t6oetqg)]
    #[test]
    fn a_wake_asks_the_source_and_wakes_again_a_pass_later() {
        let d = turn_at(T0, &Event::Woke, &Carry::default());
        let [Effect::Probe(p)] = &d.effects[..] else {
            panic!("{:?}", d.effects)
        };
        assert_eq!(p.name, READ);
        assert_eq!(d.next_wake_ms, None);
    }

    #[test_id(txj2ph2)]
    #[test]
    fn the_declared_key_is_read_as_a_number_and_refused_by_name_when_it_is_not() {
        let values = |max: &str| Values::of([(MAX_FILE, max)]);
        assert_eq!(
            Decide::configure(&values("3")).unwrap(),
            Config { max_file: 3 }
        );
        assert!(Decide::configure(&values("lots"))
            .unwrap_err()
            .contains(MAX_FILE));
    }
}
