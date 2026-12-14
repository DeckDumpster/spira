//! DISK ROOM: each watched filesystem below its free-space floor.

use std::collections::BTreeMap;

use decider::{Ask, Decider, Decision, Input, Values};
use serde::{Deserialize, Serialize};

use crate::host_checks_wire::{safe, turn, Carry, Cond, Probe, Reading};
use crate::sentinel_wire::EVERY_MS;

pub const NAME: &str = "disk-room-check";
/// The message that reads each watched path's filesystem.
pub const READ: &str = "source-disk.disk.read";
const FLOOR_PCT: &str = "SPIRA_DISK_FLOOR_PCT";
const MAX_FILE: &str = "SPIRA_CONDITIONS_MAX_FILE";

/// One watched path's filesystem.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Watched {
    pub path: String,
    pub dev: u64,
    pub avail_mib: i64,
    pub size_mib: i64,
    pub used_pct: i64,
}

/// The watched paths the source could read, in watch order.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Seen {
    pub watched: Vec<Watched>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Config {
    pub floor_pct: i64,
    pub max_file: usize,
}

fn cond(key: &str, title: String, body: String) -> Cond {
    Cond {
        key: key.into(),
        reference: format!("incident:pressure-{key}"),
        title,
        body,
        priority: 1,
        sustain_secs: 0,
    }
}

/// The conditions `seen` makes; no readable path is unknown.
pub fn reading(seen: &Seen, cfg: &Config) -> Reading {
    let mut by_dev: BTreeMap<u64, &Watched> = BTreeMap::new();
    for w in &seen.watched {
        by_dev.entry(w.dev).or_insert(w);
    }
    if by_dev.is_empty() {
        return Reading::Unknown;
    }
    let mut standing = Vec::new();
    for r in by_dev.values() {
        let (path, free) = (&r.path, 100 - r.used_pct);
        let key = safe(path);
        if free < cfg.floor_pct {
            standing.push(cond(
                &format!("disk-free-{key}"),
                format!("LOW DISK: {path} has {free}% free ({} MiB), below the {}% floor", r.avail_mib, cfg.floor_pct),
                format!("The filesystem holding {path} has {free}% free ({} of {} MiB; floor {}%).\n\nFind what holds it: `du -xh --max-depth=2 {path} | sort -h | tail -30`.\n", r.avail_mib, r.size_mib, cfg.floor_pct),
            ));
        }
    }
    Reading::Standing(standing)
}

#[derive(Clone, Debug, Default)]
pub struct Decide;

impl Probe for Decide {
    const FACT: &'static str = READ;
    const SAMPLED: bool = true;
    const CAUSE: &'static str = "disk-room";
    type Config = Config;
    /// Nothing is kept; a `Value` so that what an earlier release journaled here still decodes.
    type Own = serde_json::Value;

    fn ask(_: &Config, _: &serde_json::Value, _: i64) -> String {
        String::new()
    }

    fn reading(
        cfg: &Config,
        body: &str,
        _: &serde_json::Value,
        _: i64,
    ) -> Result<(Reading, serde_json::Value), String> {
        let seen: Seen = serde_json::from_str(body).map_err(|e| format!("{READ}: {e}"))?;
        Ok((reading(&seen, cfg), serde_json::Value::Null))
    }

    fn max_file(cfg: &Config) -> usize {
        cfg.max_file
    }
}

impl Decider for Decide {
    type State = Carry<serde_json::Value>;
    type Config = Config;

    fn min_gap_ms(_: &Config) -> u64 {
        EVERY_MS
    }

    fn period_ms(_: &Config) -> u64 {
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
            floor_pct: number(FLOOR_PCT)?,
            max_file: number(MAX_FILE)?.max(1) as usize,
        })
    }

    fn declares(&self) -> &[Ask] {
        &[]
    }

    fn decide(
        &self,
        input: &Input<'_, Carry<serde_json::Value>, Config>,
    ) -> Decision<Carry<serde_json::Value>> {
        turn::<Decide>(input)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host_checks_wire::{CondAct, Standing, CONDITION, NOTED};
    use decider::{Asked, Effect, Event, Outcome};

    type State = Carry<serde_json::Value>;

    fn cfg() -> Config {
        Config {
            floor_pct: 12,
            max_file: 4,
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

    fn fs(path: &str, dev: u64, avail_mib: i64, used_pct: i64) -> Watched {
        Watched {
            path: path.into(),
            dev,
            avail_mib,
            size_mib: 100_000,
            used_pct,
        }
    }

    fn read(watched: Vec<Watched>) -> Event {
        answered(
            READ,
            "",
            Outcome::Succeeded(serde_json::to_string(&Seen { watched }).unwrap()),
        )
    }

    fn at(now_s: u64, event: &Event, carried: &State) -> Decision<State> {
        Decide.decide(&Input {
            event,
            now_ms: now_s * 1000,
            facts: Ok(&decider::Facts::default()),
            delivered: &[],
            carried,
            config: &cfg(),
        })
    }

    fn acts(d: &Decision<State>) -> Vec<CondAct> {
        d.effects
            .iter()
            .filter_map(|e| match e {
                Effect::Request(r) if r.name == CONDITION => serde_json::from_str(&r.input).ok(),
                _ => None,
            })
            .collect()
    }

    #[test_id(txl9g8m)]
    #[test]
    fn free_space_at_the_floor_raises_nothing_and_one_percent_below_it_raises_disk_free() {
        let at_floor = at(
            10_000,
            &read(vec![fs("data", 1, 12_000, 88)]),
            &State::default(),
        );
        assert!(acts(&at_floor).is_empty(), "{:?}", at_floor.effects);
        let below = at(
            10_000,
            &read(vec![fs("data", 1, 11_000, 89)]),
            &State::default(),
        );
        let [CondAct::Raise {
            reference, title, ..
        }] = &acts(&below)[..]
        else {
            panic!("{:?}", below.effects)
        };
        assert_eq!(reference, "incident:pressure-disk-free-data");
        assert_eq!(
            title,
            "LOW DISK: data has 11% free (11000 MiB), below the 12% floor"
        );
    }

    #[test_id(ty2ghw0)]
    #[test]
    fn two_paths_on_one_device_are_judged_once_under_the_first_watched() {
        let d = at(
            10_000,
            &read(vec![fs("run/x", 1, 5, 99), fs("other", 1, 5, 99)]),
            &State::default(),
        );
        let [CondAct::Raise { reference, .. }] = &acts(&d)[..] else {
            panic!("{:?}", d.effects)
        };
        assert_eq!(reference, "incident:pressure-disk-free-run_x");
    }

    #[test_id(t88sg7a)]
    #[test]
    fn a_filesystem_losing_room_fast_raises_nothing_above_its_floor_and_clears_a_filed_projection() {
        let carried: State = serde_json::from_value(serde_json::json!({
            "standing": {"pending": {"room-fill": 1}, "filed": {"room-fill": "ref-fill"}},
            "own": {"by_dev": {"1": [[2800, 40000], [6400, 30000]]}, "journaled_at": 9000},
        }))
        .expect("the carry an earlier release journaled still decodes");
        let d = at(10_000, &read(vec![fs("data", 1, 20_000, 50)]), &carried);
        let [CondAct::Clear { reference, .. }] = &acts(&d)[..] else {
            panic!("{:?}", d.effects)
        };
        assert_eq!(reference, "ref-fill");
    }

    #[test_id(t9s5c9x)]
    #[test]
    fn the_condition_clears_once_the_filesystem_is_back_above_its_floor() {
        let over = at(
            10_000,
            &read(vec![fs("data", 1, 5_000, 95)]),
            &State::default(),
        );
        let [Effect::Request(raise)] = &over.effects[..] else {
            panic!("{:?}", over.effects)
        };
        let filed = at(
            10_000,
            &answered(CONDITION, &raise.input, Outcome::Succeeded(NOTED.into())),
            &over.carry,
        );
        let back = at(10_120, &read(vec![fs("data", 1, 50_000, 50)]), &filed.carry);
        let [CondAct::Clear { reference, .. }] = &acts(&back)[..] else {
            panic!("{:?}", back.effects)
        };
        assert_eq!(reference, "incident:pressure-disk-free-data");
    }

    #[test_id(tfmu6gl)]
    #[test]
    fn a_source_reported_down_or_no_readable_path_raises_and_clears_nothing() {
        let raised = State {
            standing: Standing {
                filed: [(
                    "disk-free-data".to_string(),
                    "incident:pressure-disk-free-data".to_string(),
                )]
                .into(),
                ..Default::default()
            },
            own: serde_json::Value::Null,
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
            read(vec![]),
        ] {
            let d = at(10_000, &event, &raised);
            assert!(d.effects.is_empty(), "{:?}", d.effects);
            assert_eq!(d.carry, raised);
        }
    }

    #[test_id(tfbx451)]
    #[test]
    fn a_wake_asks_the_source_and_wakes_again_a_pass_later() {
        let d = at(1_000, &Event::Woke, &State::default());
        let [Effect::Probe(p)] = &d.effects[..] else {
            panic!("{:?}", d.effects)
        };
        assert_eq!(p.name, READ);
        assert_eq!(d.next_wake_ms, Some(1_000_000 + EVERY_MS));
    }

    #[test_id(toy057v)]
    #[test]
    fn the_declared_keys_are_read_as_numbers_and_one_that_is_not_is_refused_by_name() {
        let values = |floor: &str| Values::of([(FLOOR_PCT, floor), (MAX_FILE, "4")]);
        assert_eq!(Decide::configure(&values("12")).unwrap(), cfg());
        assert!(Decide::configure(&values("x"))
            .unwrap_err()
            .contains(FLOOR_PCT));
    }
}
