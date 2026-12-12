//! RELEASE CURRENCY: a unit that has run off the current release for the stale window is a
//! condition that stands until the unit is back on it.

use decider::{Ask, Decider, Decision, Input, Values};
use serde::{Deserialize, Serialize};

use crate::host_checks_wire::{turn, Carry, Cond, Probe, Reading};
use crate::sentinel_wire::EVERY_MS;

pub const NAME: &str = "release-currency-check";
/// The message that asks for the current release and the units off it.
pub const READ: &str = "source-disk.release-currency.read";
const STALE: &str = "SPIRA_RELEASE_STALE_SECS";
const MAX_FILE: &str = "SPIRA_CONDITIONS_MAX_FILE";

/// One unit off the current release, and the release it started from.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Off {
    pub unit: String,
    pub started: String,
}

/// What the source read; no current release when it names no store, the store has no `current`
/// link, or the unit manager could not be asked.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Seen {
    pub current: Option<String>,
    pub off: Vec<Off>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Config {
    pub stale_secs: i64,
    pub max_file: usize,
}

/// The conditions the units off the current release make.
pub fn reading(seen: &Seen, cfg: &Config) -> Reading {
    let Some(current) = &seen.current else {
        return Reading::Unknown;
    };
    Reading::Standing(
        seen.off
            .iter()
            .map(|Off { unit, started }| Cond {
                key: unit.clone(),
                reference: format!("incident:release-stale-{unit}"),
                title: format!("STALE RELEASE: {unit} renders {started}, current is {current}"),
                body: format!(
                    "{unit} has rendered release {started} for over {}s; the current release is {current}.\n\nLanded fixes are not in force in this unit. Re-render and restart it (`release status`, then `release activate {current}`).\n",
                    cfg.stale_secs
                ),
                priority: 1,
                sustain_secs: cfg.stale_secs,
            })
            .collect(),
    )
}

#[derive(Clone, Debug, Default)]
pub struct Decide;

impl Probe for Decide {
    const FACT: &'static str = READ;
    const CAUSE: &'static str = "release-currency";
    type Config = Config;
    type Own = ();

    fn ask(_: &Config, _: &(), _: i64) -> String {
        String::new()
    }

    fn reading(cfg: &Config, body: &str, _: &(), _: i64) -> Result<(Reading, ()), String> {
        let seen: Seen = serde_json::from_str(body).map_err(|e| format!("{READ}: {e}"))?;
        Ok((reading(&seen, cfg), ()))
    }

    fn max_file(cfg: &Config) -> usize {
        cfg.max_file
    }
}

impl Decider for Decide {
    type State = Carry<()>;
    type Config = Config;
    const WATCHES: &'static [decider::Watch] = &[decider::Watch::ReleaseDirs];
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
            stale_secs: number(STALE)?,
            max_file: number(MAX_FILE)?.max(1) as usize,
        })
    }

    fn declares(&self) -> &[Ask] {
        &[]
    }

    fn decide(&self, input: &Input<'_, Carry<()>, Config>) -> Decision<Carry<()>> {
        turn::<Decide>(input)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host_checks_wire::{CondAct, Standing, CONDITION, NOTED};
    use decider::{Asked, Effect, Event, Outcome};

    const T0: u64 = 1_000_000_000;

    fn cfg() -> Config {
        Config {
            stale_secs: 900,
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

    fn seen(current: Option<&str>, off: &[(&str, &str)]) -> Event {
        let seen = Seen {
            current: current.map(String::from),
            off: off
                .iter()
                .map(|(u, s)| Off {
                    unit: u.to_string(),
                    started: s.to_string(),
                })
                .collect(),
        };
        answered(
            READ,
            "",
            Outcome::Succeeded(serde_json::to_string(&seen).unwrap()),
        )
    }

    fn turn_at(now_ms: u64, event: &Event, carried: &Carry<()>) -> Decision<Carry<()>> {
        Decide.decide(&Input {
            event,
            now_ms,
            facts: Ok(&decider::Facts::default()),
            delivered: &[],
            carried,
            config: &cfg(),
        })
    }

    fn acts(d: &Decision<Carry<()>>) -> Vec<CondAct> {
        d.effects
            .iter()
            .filter_map(|e| match e {
                Effect::Request(r) if r.name == CONDITION => serde_json::from_str(&r.input).ok(),
                _ => None,
            })
            .collect()
    }

    #[test_id(t9r8tfn)]
    #[test]
    fn a_unit_off_the_current_release_is_raised_once_it_has_stood_the_stale_window_and_not_a_second_before(
    ) {
        let off = seen(Some("c0ffee"), &[("spira-loom.service", "abc123")]);
        let first = turn_at(T0, &off, &Carry::default());
        assert!(first.effects.is_empty(), "{:?}", first.effects);
        let early = turn_at(T0 + 899_000, &off, &first.carry);
        assert!(early.effects.is_empty(), "{:?}", early.effects);
        let due = turn_at(T0 + 900_000, &off, &first.carry);
        let [CondAct::Raise {
            reference,
            title,
            priority,
            ..
        }] = &acts(&due)[..]
        else {
            panic!("{:?}", due.effects)
        };
        assert_eq!(reference, "incident:release-stale-spira-loom.service");
        assert_eq!(
            title,
            "STALE RELEASE: spira-loom.service renders abc123, current is c0ffee"
        );
        assert_eq!(*priority, 1);
    }

    #[test_id(t81pinu)]
    #[test]
    fn the_condition_clears_once_the_unit_is_back_on_the_current_release() {
        let off = seen(Some("c0ffee"), &[("spira-loom.service", "abc123")]);
        let first = turn_at(T0, &off, &Carry::default());
        let due = turn_at(T0 + 900_000, &off, &first.carry);
        let [Effect::Request(raise)] = &due.effects[..] else {
            panic!("{:?}", due.effects)
        };
        let raised = turn_at(
            T0 + 901_000,
            &answered(CONDITION, &raise.input, Outcome::Succeeded(NOTED.into())),
            &due.carry,
        );
        let back = turn_at(T0 + 1_020_000, &seen(Some("c0ffee"), &[]), &raised.carry);
        let [CondAct::Clear { reference, .. }] = &acts(&back)[..] else {
            panic!("{:?}", back.effects)
        };
        assert_eq!(reference, "incident:release-stale-spira-loom.service");
    }

    #[test_id(tdrreka)]
    #[test]
    fn a_source_reported_down_or_a_release_it_could_not_read_raises_and_clears_nothing() {
        let raised = Carry {
            standing: Standing {
                filed: [(
                    "spira-loom.service".to_string(),
                    "incident:release-stale-spira-loom.service".to_string(),
                )]
                .into(),
                ..Default::default()
            },
            own: (),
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
            seen(None, &[]),
        ] {
            let d = turn_at(T0, &event, &raised);
            assert!(d.effects.is_empty(), "{:?}", d.effects);
            assert_eq!(d.carry, raised);
        }
    }

    #[test_id(t7gdj15)]
    #[test]
    fn a_wake_asks_the_source_and_wakes_again_a_pass_later() {
        let d = turn_at(T0, &Event::Woke, &Carry::default());
        let [Effect::Probe(p)] = &d.effects[..] else {
            panic!("{:?}", d.effects)
        };
        assert_eq!(p.name, READ);
        assert_eq!(d.next_wake_ms, None);
    }

    #[test_id(tbnjdie)]
    #[test]
    fn the_declared_keys_are_read_as_numbers_and_one_that_is_not_is_refused_by_name() {
        let values = |stale: &str| Values::of([(STALE, stale), (MAX_FILE, "3")]);
        assert_eq!(Decide::configure(&values("900")).unwrap(), cfg());
        assert!(Decide::configure(&values("soon"))
            .unwrap_err()
            .contains(STALE));
    }
}
