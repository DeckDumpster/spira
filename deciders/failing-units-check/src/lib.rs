//! FAILING UNITS: a unit that has failed a number of consecutive runs is a condition that stands
//! until it stops failing. Each run is counted once, by its invocation.

use std::collections::BTreeMap;

use decider::{Ask, Decider, Decision, Input, Values};
use serde::{Deserialize, Serialize};

use crate::host_checks_wire::{turn, Carry, Cond, Probe, Reading};
use crate::sentinel_wire::EVERY_MS;

pub const NAME: &str = "failing-units-check";
/// The message that asks for the failed units and the runs of the units named.
pub const READ: &str = "source-disk.failed-units.read";
const RUNS: &str = "SPIRA_FAILED_UNIT_RUNS";
const MAX_FILE: &str = "SPIRA_CONDITIONS_MAX_FILE";

/// Each tallied unit's last failed invocation and how many consecutive runs have failed.
pub type Tally = BTreeMap<String, (String, i64)>;

/// What the source is asked with: the units being tallied, read whether or not they are failed.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnitsAsk {
    pub units: Vec<String>,
}

/// One unit's latest run as the manager reports it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Run {
    pub active_state: String,
    pub invocation: String,
    pub result: String,
    /// Its last exit was by SIGTERM.
    pub sigterm: bool,
}

/// One unit the source read, failed or asked about; no run when it could not be read.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnitRun {
    pub unit: String,
    pub run: Option<Run>,
}

/// What the source read; no units when the manager could not be asked.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Seen {
    pub units: Option<Vec<UnitRun>>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Config {
    pub failed_runs: i64,
    pub max_file: usize,
}

/// `Some((invocation, count))` is the unit's new tally; `None` drops it.
pub fn tally(prev: Option<(&str, i64)>, run: &Run) -> Option<(String, i64)> {
    match run.active_state.as_str() {
        "failed" if run.result == "signal" && run.sigterm => None,
        "failed" => match prev {
            Some((inv, n)) if inv == run.invocation => Some((inv.to_string(), n)),
            Some((_, n)) => Some((run.invocation.clone(), n + 1)),
            None => Some((run.invocation.clone(), 1)),
        },
        "activating" | "deactivating" | "reloading" => prev.map(|(i, n)| (i.to_string(), n)),
        _ => None,
    }
}

/// The conditions the runs make, and the tally they leave. A unit read with no run keeps its
/// count; a tallied unit the source did not answer for is dropped.
pub fn reading(units: &[UnitRun], prev: &Tally, cfg: &Config) -> (Reading, Tally) {
    let mut next = Tally::new();
    let mut standing = Vec::new();
    for UnitRun { unit, run } in units {
        let Some(run) = run else {
            if let Some(p) = prev.get(unit) {
                next.insert(unit.clone(), p.clone());
            }
            continue;
        };
        let Some((inv, n)) = tally(prev.get(unit).map(|(i, n)| (i.as_str(), *n)), run) else {
            continue;
        };
        if n >= cfg.failed_runs {
            standing.push(Cond {
                key: unit.clone(),
                reference: format!("incident:failed-unit-{unit}"),
                title: format!("FAILED UNIT: {unit} failed {n} consecutive runs"),
                body: format!(
                    "{unit} has failed {n} consecutive runs.\n\nCheck: systemctl --user status {unit}\n"
                ),
                priority: 1,
                sustain_secs: 0,
            });
        }
        next.insert(unit.clone(), (inv, n));
    }
    (Reading::Standing(standing), next)
}

#[derive(Clone, Debug, Default)]
pub struct Decide;

impl Probe for Decide {
    const FACT: &'static str = READ;
    const CAUSE: &'static str = "failing-units";
    type Config = Config;
    type Own = Tally;

    fn ask(_: &Config, own: &Tally, _: i64) -> String {
        serde_json::to_string(&UnitsAsk {
            units: own.keys().cloned().collect(),
        })
        .unwrap_or_default()
    }

    fn reading(cfg: &Config, body: &str, own: &Tally, _: i64) -> Result<(Reading, Tally), String> {
        let seen: Seen = serde_json::from_str(body).map_err(|e| format!("{READ}: {e}"))?;
        Ok(match seen.units {
            Some(units) => reading(&units, own, cfg),
            None => (Reading::Unknown, own.clone()),
        })
    }

    fn max_file(cfg: &Config) -> usize {
        cfg.max_file
    }
}

impl Decider for Decide {
    type State = Carry<Tally>;
    type Config = Config;
    const UNITS: &'static [&'static str] = &["*"];

    fn min_gap_ms(_: &Config) -> u64 {
        EVERY_MS
    }

    fn configure(values: &Values) -> Result<Config, String> {
        let number = |key: &str| {
            let raw = values.get(key)?;
            raw.trim()
                .parse::<i64>()
                .map_err(|e| format!("{key} must be a number, got {raw:?}: {e}"))
        };
        Ok(Config {
            failed_runs: number(RUNS)?,
            max_file: number(MAX_FILE)?.max(1) as usize,
        })
    }

    fn declares(&self) -> &[Ask] {
        &[]
    }

    fn decide(&self, input: &Input<'_, Carry<Tally>, Config>) -> Decision<Carry<Tally>> {
        turn::<Decide>(input)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host_checks_wire::{CondAct, CONDITION, NOTED};
    use decider::{Asked, Effect, Event, Outcome};

    const UNIT: &str = "spira-loom.service";

    fn cfg() -> Config {
        Config {
            failed_runs: 4,
            max_file: 3,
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

    fn seen(units: Option<Vec<UnitRun>>) -> Event {
        answered(
            READ,
            "",
            Outcome::Succeeded(serde_json::to_string(&Seen { units }).unwrap()),
        )
    }

    fn run(active_state: &str, invocation: &str) -> Run {
        Run {
            active_state: active_state.into(),
            invocation: invocation.into(),
            result: "exit-code".into(),
            sigterm: false,
        }
    }

    fn one(run: Option<Run>) -> Event {
        seen(Some(vec![UnitRun {
            unit: UNIT.into(),
            run,
        }]))
    }

    fn tallied(inv: &str, n: i64) -> Carry<Tally> {
        Carry {
            own: [(UNIT.to_string(), (inv.to_string(), n))].into(),
            ..Default::default()
        }
    }

    fn turn_at(event: &Event, carried: &Carry<Tally>) -> Decision<Carry<Tally>> {
        Decide.decide(&Input {
            event,
            now_ms: 1_000_000,
            facts: Ok(&decider::Facts::default()),
            delivered: &[],
            carried,
            config: &cfg(),
        })
    }

    fn acts(d: &Decision<Carry<Tally>>) -> Vec<CondAct> {
        d.effects
            .iter()
            .filter_map(|e| match e {
                Effect::Request(r) if r.name == CONDITION => serde_json::from_str(&r.input).ok(),
                _ => None,
            })
            .collect()
    }

    #[test_id(t0vlx6t)]
    #[test]
    fn a_new_failed_run_reaching_the_threshold_raises_and_one_below_it_does_not() {
        let below = turn_at(&one(Some(run("failed", "i3"))), &tallied("i2", 2));
        assert!(below.effects.is_empty(), "{:?}", below.effects);
        assert_eq!(below.carry.own[UNIT], ("i3".to_string(), 3));
        let at = turn_at(&one(Some(run("failed", "i4"))), &below.carry);
        let [CondAct::Raise {
            reference,
            title,
            priority,
            ..
        }] = &acts(&at)[..]
        else {
            panic!("{:?}", at.effects)
        };
        assert_eq!(reference, "incident:failed-unit-spira-loom.service");
        assert_eq!(
            title,
            "FAILED UNIT: spira-loom.service failed 4 consecutive runs"
        );
        assert_eq!(*priority, 1);
        assert_eq!(at.carry.own[UNIT], ("i4".to_string(), 4));
    }

    #[test_id(tktowj6)]
    #[test]
    fn the_same_invocation_seen_again_is_not_counted_twice() {
        let again = turn_at(&one(Some(run("failed", "i3"))), &tallied("i3", 3));
        assert!(again.effects.is_empty(), "{:?}", again.effects);
        assert_eq!(again.carry.own[UNIT], ("i3".to_string(), 3));
    }

    #[test_id(ttvdivk)]
    #[test]
    fn a_tally_is_kept_between_runs_and_while_unreadable_and_dropped_by_a_sigterm_stop() {
        let between = turn_at(&one(Some(run("activating", "i9"))), &tallied("i3", 3));
        assert_eq!(between.carry.own[UNIT], ("i3".to_string(), 3));
        let unreadable = turn_at(&one(None), &tallied("i3", 3));
        assert_eq!(unreadable.carry.own[UNIT], ("i3".to_string(), 3));
        let stopped = Run {
            result: "signal".into(),
            sigterm: true,
            ..run("failed", "i4")
        };
        let d = turn_at(&one(Some(stopped)), &tallied("i3", 3));
        assert!(d.carry.own.is_empty(), "{:?}", d.carry.own);
        assert!(d.effects.is_empty(), "{:?}", d.effects);
    }

    #[test_id(thn4in2)]
    #[test]
    fn the_condition_clears_once_the_unit_stops_failing() {
        let at = turn_at(&one(Some(run("failed", "i4"))), &tallied("i3", 3));
        let [Effect::Request(raise)] = &at.effects[..] else {
            panic!("{:?}", at.effects)
        };
        let raised = turn_at(
            &answered(CONDITION, &raise.input, Outcome::Succeeded(NOTED.into())),
            &at.carry,
        );
        let back = turn_at(&one(Some(run("active", "i5"))), &raised.carry);
        let [CondAct::Clear { reference, .. }] = &acts(&back)[..] else {
            panic!("{:?}", back.effects)
        };
        assert_eq!(reference, "incident:failed-unit-spira-loom.service");
        assert!(back.carry.own.is_empty());
    }

    #[test_id(tk0ee1j)]
    #[test]
    fn a_source_reported_down_or_a_manager_it_could_not_ask_raises_clears_and_forgets_nothing() {
        let mut raised = tallied("i4", 4);
        raised.standing.filed.insert(
            UNIT.into(),
            "incident:failed-unit-spira-loom.service".into(),
        );
        for event in [
            answered(READ, "", Outcome::Failed("source-disk exited".into())),
            answered(
                READ,
                "",
                Outcome::TimedOut {
                    lost_at_restart: false,
                },
            ),
            seen(None),
        ] {
            let d = turn_at(&event, &raised);
            assert!(d.effects.is_empty(), "{:?}", d.effects);
            assert_eq!(d.carry, raised);
        }
    }

    #[test_id(tcq334h)]
    #[test]
    fn a_wake_asks_about_the_tallied_units_and_wakes_again_a_pass_later() {
        let d = turn_at(&Event::Woke, &tallied("i3", 3));
        let [Effect::Probe(p)] = &d.effects[..] else {
            panic!("{:?}", d.effects)
        };
        assert_eq!(p.name, READ);
        let asked: UnitsAsk = serde_json::from_str(&p.input).unwrap();
        assert_eq!(asked.units, [UNIT]);
        assert_eq!(d.next_wake_ms, None);
    }

    #[test_id(t8m9o5w)]
    #[test]
    fn the_declared_keys_are_read_as_numbers_and_one_that_is_not_is_refused_by_name() {
        let values = |runs: &str| Values::of([(RUNS, runs), (MAX_FILE, "3")]);
        assert_eq!(Decide::configure(&values("4")).unwrap(), cfg());
        assert!(Decide::configure(&values("many"))
            .unwrap_err()
            .contains(RUNS));
    }
}
