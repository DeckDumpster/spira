//! COLD OVERLAP: two or more cold builds running while the host's io `full avg60` is at the
//! threshold. The admission that serialises cold builds has been bypassed or raised past what the
//! box bears.

use decider::{Ask, Decider, Decision, Input, Values};
use serde::{Deserialize, Serialize};

use crate::host_checks_wire::{turn, Carry, Cond, Probe, Reading};
use crate::sentinel_wire::EVERY_MS;

pub const NAME: &str = "cold-overlap-check";
/// The message that reads io pressure and the cold-build pool.
pub const READ: &str = "source-disk.cold-overlap.read";
const FULL_AVG60: &str = "SPIRA_PSI_FULL_AVG60";
const SUSTAIN: &str = "SPIRA_PSI_SUSTAIN_SECS";
const MAX_FILE: &str = "SPIRA_CONDITIONS_MAX_FILE";

/// The io PSI `full avg60` and the cold pool's used count; none where unreadable.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Seen {
    pub io: Option<f64>,
    pub held: Option<u64>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Config {
    pub psi_full_avg60: f64,
    pub psi_sustain_secs: i64,
    pub max_file: usize,
}

/// The condition `seen` makes.
pub fn reading(seen: &Seen, cfg: &Config) -> Reading {
    let (Some(io), Some(held)) = (seen.io, seen.held) else {
        return Reading::Unknown;
    };
    if held < 2 || io < cfg.psi_full_avg60 {
        return Reading::Standing(Vec::new());
    }
    Reading::Standing(vec![Cond {
        key: "cold-overlap".into(),
        reference: "incident:pressure-cold-overlap".into(),
        title: format!("COLD BUILDS: {held} running at once with io full avg60 {io}"),
        body: format!("{held} cold builds hold the cold-build pool while io pressure (PSI full avg60) is {io}, at or above {}.\n\nSee the pool: `spira-admit status`; the cold-build slot is meant to admit one.\n", cfg.psi_full_avg60),
        priority: 1,
        sustain_secs: cfg.psi_sustain_secs,
    }])
}

#[derive(Clone, Debug, Default)]
pub struct Decide;

impl Probe for Decide {
    const FACT: &'static str = READ;
    const SAMPLED: bool = true;
    const CAUSE: &'static str = "cold-overlap";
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
    const TOPICS: &'static [&'static str] = &["host/pressure"];
    const UNITS: &'static [&'static str] = &["*"];

    fn min_gap_ms(_: &Config) -> u64 {
        EVERY_MS
    }

    fn period_ms(_: &Config) -> u64 {
        EVERY_MS
    }

    fn configure(values: &Values) -> Result<Config, String> {
        let raw = values.get(FULL_AVG60)?;
        let psi_full_avg60 = raw
            .trim()
            .parse::<f64>()
            .map_err(|e| format!("{FULL_AVG60} must be a number, got {raw:?}: {e}"))?;
        let number = |key: &str| {
            let raw = values.get(key)?;
            raw.trim()
                .parse::<i64>()
                .map_err(|e| format!("{key} must be a number, got {raw:?}: {e}"))
        };
        Ok(Config {
            psi_full_avg60,
            psi_sustain_secs: number(SUSTAIN)?,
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

    fn cfg() -> Config {
        Config {
            psi_full_avg60: 7.5,
            psi_sustain_secs: 180,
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

    fn read(io: Option<f64>, held: Option<u64>) -> Event {
        answered(
            READ,
            "",
            Outcome::Succeeded(serde_json::to_string(&Seen { io, held }).unwrap()),
        )
    }

    fn at(now_s: u64, event: &Event, carried: &Carry<()>) -> Decision<Carry<()>> {
        Decide.decide(&Input {
            event,
            now_ms: now_s * 1000,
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

    #[test_id(tk7ekyv)]
    #[test]
    fn two_cold_builds_at_the_io_threshold_raise_after_the_sustain_window_and_one_never_does() {
        let first = at(1000, &read(Some(7.5), Some(2)), &Carry::default());
        assert!(first.effects.is_empty(), "{:?}", first.effects);
        let early = at(1179, &read(Some(7.5), Some(2)), &first.carry);
        assert!(early.effects.is_empty(), "{:?}", early.effects);
        let due = at(1180, &read(Some(7.5), Some(2)), &first.carry);
        let [CondAct::Raise {
            reference, title, ..
        }] = &acts(&due)[..]
        else {
            panic!("{:?}", due.effects)
        };
        assert_eq!(reference, "incident:pressure-cold-overlap");
        assert_eq!(
            title,
            "COLD BUILDS: 2 running at once with io full avg60 7.5"
        );
        let one = at(1000, &read(Some(7.5), Some(1)), &Carry::default());
        assert!(at(2000, &read(Some(7.5), Some(1)), &one.carry)
            .effects
            .is_empty());
        let calm = at(1000, &read(Some(7.4), Some(3)), &Carry::default());
        assert!(at(2000, &read(Some(7.4), Some(3)), &calm.carry)
            .effects
            .is_empty());
    }

    #[test_id(tmlflh9)]
    #[test]
    fn the_condition_clears_once_the_overlap_ends() {
        let carried = Carry {
            standing: Standing {
                pending: [("cold-overlap".to_string(), 0)].into(),
                ..Default::default()
            },
            own: (),
        };
        let over = at(1000, &read(Some(9.0), Some(2)), &carried);
        let [Effect::Request(raise)] = &over.effects[..] else {
            panic!("{:?}", over.effects)
        };
        let filed = at(
            1000,
            &answered(CONDITION, &raise.input, Outcome::Succeeded(NOTED.into())),
            &over.carry,
        );
        let back = at(1120, &read(Some(9.0), Some(1)), &filed.carry);
        let [CondAct::Clear { reference, .. }] = &acts(&back)[..] else {
            panic!("{:?}", back.effects)
        };
        assert_eq!(reference, "incident:pressure-cold-overlap");
    }

    #[test_id(tghuvel)]
    #[test]
    fn a_source_reported_down_or_a_part_it_could_not_read_raises_and_clears_nothing() {
        let raised = Carry {
            standing: Standing {
                filed: [(
                    "cold-overlap".to_string(),
                    "incident:pressure-cold-overlap".to_string(),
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
            read(None, Some(3)),
            read(Some(1.0), None),
        ] {
            let d = at(1000, &event, &raised);
            assert!(d.effects.is_empty(), "{:?}", d.effects);
            assert_eq!(d.carry, raised);
        }
    }

    #[test_id(t8p9eaw)]
    #[test]
    fn a_wake_asks_the_source_and_wakes_again_a_pass_later() {
        let d = at(1000, &Event::Woke, &Carry::default());
        let [Effect::Probe(p)] = &d.effects[..] else {
            panic!("{:?}", d.effects)
        };
        assert_eq!(p.name, READ);
        assert_eq!(d.next_wake_ms, Some(1_000_000 + EVERY_MS));
    }

    #[test_id(tm7kzj9)]
    #[test]
    fn the_declared_keys_are_read_as_numbers_and_one_that_is_not_is_refused_by_name() {
        let values = |avg: &str, sustain: &str| {
            Values::of([(FULL_AVG60, avg), (SUSTAIN, sustain), (MAX_FILE, "4")])
        };
        assert_eq!(Decide::configure(&values("7.5", "180")).unwrap(), cfg());
        assert!(Decide::configure(&values("hot", "180"))
            .unwrap_err()
            .contains(FULL_AVG60));
        assert!(Decide::configure(&values("7.5", "x"))
            .unwrap_err()
            .contains(SUSTAIN));
    }
}
