//! RELEASE STORE: the store holding more release trees than prune keeps, past the slack the alarm
//! allows, is a condition that stands until the count is back within the limit.

use decider::{Ask, Decider, Decision, Input, Values};
use serde::{Deserialize, Serialize};

use crate::host_checks_wire::{turn, Carry, Cond, Probe, Reading};
use crate::sentinel_wire::EVERY_MS;

pub const NAME: &str = "release-store-check";
/// The message that asks how many release trees the store holds.
pub const READ: &str = "source-disk.release-store.read";
const KEEP: &str = "SPIRA_RELEASES_KEEP";
const SLACK: &str = "SPIRA_RELEASE_STORE_SLACK";
const MAX_FILE: &str = "SPIRA_CONDITIONS_MAX_FILE";

/// The store as the source counted it; none when it names no store or cannot read it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Seen {
    pub count: Option<usize>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Config {
    pub keep: usize,
    pub slack: usize,
    pub max_file: usize,
}

/// The condition the count makes.
pub fn reading(count: Option<usize>, cfg: &Config) -> Reading {
    let Some(count) = count else {
        return Reading::Unknown;
    };
    Reading::Standing(if count > cfg.keep + cfg.slack {
        vec![Cond {
            key: "release-store".into(),
            reference: "incident:release-store-growth".into(),
            title: format!(
                "RELEASE STORE: {count} trees held, keep is {} (+{} slack)",
                cfg.keep, cfg.slack
            ),
            body: format!(
                "The release store holds {count} release trees; prune keeps {} and the alarm allows {} more.\n\nPrune is not keeping up: run `release prune` and read why it failed.\n",
                cfg.keep, cfg.slack
            ),
            priority: 2,
            sustain_secs: 0,
        }]
    } else {
        vec![]
    })
}

#[derive(Clone, Debug, Default)]
pub struct Decide;

impl Probe for Decide {
    const FACT: &'static str = READ;
    const CAUSE: &'static str = "release-store";
    type Config = Config;
    type Own = ();

    fn ask(_: &Config, _: &(), _: i64) -> String {
        String::new()
    }

    fn reading(cfg: &Config, body: &str, _: &(), _: i64) -> Result<(Reading, ()), String> {
        let seen: Seen = serde_json::from_str(body).map_err(|e| format!("{READ}: {e}"))?;
        Ok((reading(seen.count, cfg), ()))
    }

    fn max_file(cfg: &Config) -> usize {
        cfg.max_file
    }
}

impl Decider for Decide {
    type State = Carry<()>;
    type Config = Config;
    const WATCHES: &'static [decider::Watch] = &[decider::Watch::ReleaseDirs];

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
            keep: number(KEEP)?.max(1) as usize,
            slack: number(SLACK)?.max(0) as usize,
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
    use crate::host_checks_wire::{CondAct, CONDITION, NOTED};
    use decider::{Asked, Effect, Event, Outcome};

    fn cfg() -> Config {
        Config {
            keep: 5,
            slack: 2,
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

    fn counted(count: Option<usize>) -> Event {
        answered(
            READ,
            "",
            Outcome::Succeeded(serde_json::to_string(&Seen { count }).unwrap()),
        )
    }

    fn turn_at(event: &Event, carried: &Carry<()>) -> Decision<Carry<()>> {
        Decide.decide(&Input {
            event,
            now_ms: 1_000_000,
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

    #[test_id(tz2cihb)]
    #[test]
    fn one_tree_past_the_keep_and_slack_raises_the_growth_condition_and_the_limit_itself_does_not()
    {
        let over = turn_at(&counted(Some(8)), &Carry::default());
        let [CondAct::Raise {
            reference, title, ..
        }] = &acts(&over)[..]
        else {
            panic!("{:?}", over.effects)
        };
        assert_eq!(reference, "incident:release-store-growth");
        assert!(
            title.contains("8 trees held, keep is 5 (+2 slack)"),
            "{title}"
        );
        let at = turn_at(&counted(Some(7)), &Carry::default());
        assert!(at.effects.is_empty(), "{:?}", at.effects);
    }

    #[test_id(tmgygth)]
    #[test]
    fn the_condition_clears_once_the_count_is_back_within_the_limit() {
        let over = turn_at(&counted(Some(9)), &Carry::default());
        let [Effect::Request(raise)] = &over.effects[..] else {
            panic!("{:?}", over.effects)
        };
        let raised = turn_at(
            &answered(CONDITION, &raise.input, Outcome::Succeeded(NOTED.into())),
            &over.carry,
        );
        let back = turn_at(&counted(Some(6)), &raised.carry);
        let [CondAct::Clear { reference, .. }] = &acts(&back)[..] else {
            panic!("{:?}", back.effects)
        };
        assert_eq!(reference, "incident:release-store-growth");
    }

    #[test_id(tksn3d3)]
    #[test]
    fn a_source_reported_down_or_a_store_it_could_not_count_raises_and_clears_nothing() {
        let raised = Carry {
            standing: crate::host_checks_wire::Standing {
                filed: [(
                    "release-store".to_string(),
                    "incident:release-store-growth".to_string(),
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
            counted(None),
        ] {
            let d = turn_at(&event, &raised);
            assert!(d.effects.is_empty(), "{:?}", d.effects);
            assert_eq!(d.carry, raised);
        }
    }

    #[test_id(tgagzkt)]
    #[test]
    fn a_wake_asks_the_source_and_wakes_again_a_pass_later() {
        let d = turn_at(&Event::Woke, &Carry::default());
        let [Effect::Probe(p)] = &d.effects[..] else {
            panic!("{:?}", d.effects)
        };
        assert_eq!(p.name, READ);
        assert_eq!(d.next_wake_ms, None);
    }

    #[test_id(t5084i4)]
    #[test]
    fn the_declared_keys_are_read_as_numbers_and_one_that_is_not_is_refused_by_name() {
        let values = |keep: &str| Values::of([(KEEP, keep), (SLACK, "2"), (MAX_FILE, "3")]);
        assert_eq!(Decide::configure(&values("5")).unwrap(), cfg());
        assert!(Decide::configure(&values("x")).unwrap_err().contains(KEEP));
    }
}
