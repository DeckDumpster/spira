//! PRESSURE: a tmpfs holding more than its share of memory, or a temp directory short of the room
//! testenv slots need. Each pass also has the pressure band and the host section published.

use decider::{Ask, Decider, Decision, Event, Input, Values};
use serde::{Deserialize, Serialize};

use crate::host_checks_wire::{request, turn, Carry, Cond, Probe, Reading, HOST_SECTION};
use crate::sentinel_wire::EVERY_MS;

pub const NAME: &str = "pressure-check";
/// The message that reads the temp directory and memory.
pub const READ: &str = "source-disk.pressure.read";
const HELD_MAX_PCT: &str = "SPIRA_TMPFS_HELD_MAX_PCT";
const MAX_FILE: &str = "SPIRA_CONDITIONS_MAX_FILE";

/// What the source is asked with: past this share of memory it names what the tmpfs holds.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Asked {
    pub held_max_pct: i64,
}

/// The temp directory's filesystem.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Tmp {
    pub avail_mib: i64,
    pub size_mib: i64,
    pub tmpfs: bool,
    pub mem_total_mib: Option<i64>,
    /// Its top-level entries by owner class, rendered, when it holds more than the share asked.
    pub classes: Option<String>,
}

/// What the source read; a part it could not read is none.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Seen {
    pub tmp_path: String,
    pub tmp_floor_mib: i64,
    pub tmp: Option<Tmp>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Config {
    pub held_max_pct: i64,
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

/// The conditions `seen` makes; a temp directory that could not be read is unknown.
pub fn reading(seen: &Seen, cfg: &Config) -> Reading {
    let mut standing = Vec::new();
    let path = &seen.tmp_path;
    let floor = seen.tmp_floor_mib;
    let Some(u) = &seen.tmp else {
        return Reading::Unknown;
    };
    let used = u.size_mib - u.avail_mib;
    if let Some(total) = u
        .mem_total_mib
        .filter(|t| *t > 0 && u.tmpfs && used > t * cfg.held_max_pct / 100)
    {
        standing.push(cond(
            "tmp-held",
            format!(
                "TMPFS HOLDS RAM: {path} holds {used} MiB, {}% of {total} MiB memory",
                used * 100 / total
            ),
            u.classes.clone().unwrap_or_default(),
        ));
    }
    // A filesystem smaller than the floor can never satisfy it: that is a prerequisite
    // for install-time checking, not a condition a pass can clear.
    if u.avail_mib < floor && u.size_mib >= floor {
        standing.push(cond(
            "tmp-free",
            format!("LOW SPACE: {path} has {} MiB free, below the {floor} MiB testenv slots need", u.avail_mib),
            format!("{path} has {} MiB free; warm testenv slots shed below {floor} MiB and suites fault on quota.\n\nFind what is holding it: `du -xsh {path}/* | sort -h | tail`.\n", u.avail_mib),
        ));
    }
    Reading::Standing(standing)
}

#[derive(Clone, Debug, Default)]
pub struct Decide;

impl Probe for Decide {
    const FACT: &'static str = READ;
    const SAMPLED: bool = true;
    const CAUSE: &'static str = "pressure";
    type Config = Config;
    /// Nothing is kept; a `Value` so that what an earlier release journaled here still decodes.
    type Own = serde_json::Value;

    fn ask(cfg: &Config, _: &serde_json::Value, _: i64) -> String {
        serde_json::to_string(&Asked {
            held_max_pct: cfg.held_max_pct,
        })
        .unwrap_or_default()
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
            held_max_pct: number(HELD_MAX_PCT)?,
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
        let mut d = turn::<Decide>(input);
        if matches!(input.event, Event::Woke) {
            d.effects
                .push(request(HOST_SECTION, "publish", &(), input.now_ms));
        }
        d
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host_checks_wire::{CondAct, Standing, CONDITION, HOST_SECTION, NOTED};
    use decider::{Asked as Was, Effect, Event, Outcome};

    type State = Carry<serde_json::Value>;

    fn cfg() -> Config {
        Config {
            held_max_pct: 25,
            max_file: 4,
        }
    }

    fn answered(name: &str, input: &str, outcome: Outcome) -> Event {
        Event::Answered {
            asked: Was {
                name: name.into(),
                input: input.into(),
            },
            outcome,
        }
    }

    fn quiet() -> Seen {
        Seen {
            tmp_path: "tmpdir".into(),
            tmp_floor_mib: 1000,
            tmp: Some(Tmp {
                avail_mib: 4000,
                size_mib: 5000,
                tmpfs: true,
                mem_total_mib: Some(80_000),
                classes: None,
            }),
        }
    }

    fn read(seen: &Seen) -> Event {
        answered(
            READ,
            "",
            Outcome::Succeeded(serde_json::to_string(seen).unwrap()),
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

    fn raised(d: &Decision<State>) -> Vec<String> {
        acts(d)
            .into_iter()
            .filter_map(|a| match a {
                CondAct::Raise { reference, .. } => Some(reference),
                CondAct::Clear { .. } => None,
            })
            .collect()
    }

    #[test_id(t7mo75j)]
    #[test]
    fn a_tmpfs_holding_past_its_share_of_memory_raises_tmp_held_and_one_at_the_share_does_not() {
        let mut seen = quiet();
        let tmp = seen.tmp.as_mut().unwrap();
        tmp.avail_mib = 2999;
        tmp.mem_total_mib = Some(8000);
        tmp.classes = Some("by class".into());
        let over = at(1000, &read(&seen), &State::default());
        let [CondAct::Raise {
            reference,
            title,
            body,
            ..
        }] = &acts(&over)[..]
        else {
            panic!("{:?}", over.effects)
        };
        assert_eq!(reference, "incident:pressure-tmp-held");
        assert_eq!(
            title,
            "TMPFS HOLDS RAM: tmpdir holds 2001 MiB, 25% of 8000 MiB memory"
        );
        assert_eq!(body, "by class");
        seen.tmp.as_mut().unwrap().avail_mib = 3000;
        assert!(raised(&at(1000, &read(&seen), &State::default())).is_empty());
        seen.tmp.as_mut().unwrap().avail_mib = 2999;
        seen.tmp.as_mut().unwrap().tmpfs = false;
        assert!(raised(&at(1000, &read(&seen), &State::default())).is_empty());
    }

    #[test_id(t1nkoyc)]
    #[test]
    fn a_temp_directory_below_its_floor_raises_tmp_free_unless_it_is_smaller_than_the_floor() {
        let mut seen = quiet();
        seen.tmp.as_mut().unwrap().avail_mib = 999;
        assert_eq!(
            raised(&at(1000, &read(&seen), &State::default())),
            ["incident:pressure-tmp-free"]
        );
        seen.tmp.as_mut().unwrap().avail_mib = 1000;
        assert!(raised(&at(1000, &read(&seen), &State::default())).is_empty());
        let tmp = seen.tmp.as_mut().unwrap();
        (tmp.avail_mib, tmp.size_mib) = (500, 999);
        assert!(raised(&at(1000, &read(&seen), &State::default())).is_empty());
    }

    #[test_id(trl52hh)]
    #[test]
    fn a_reading_that_still_carries_psi_stall_figures_raises_nothing_and_clears_a_filed_one() {
        let mut body = serde_json::to_value(quiet()).unwrap();
        body["psi_io"] = serde_json::json!(99.0);
        body["psi_memory"] = serde_json::json!(99.0);
        let stalled = answered(READ, "", Outcome::Succeeded(body.to_string()));
        let first = at(1000, &stalled, &State::default());
        assert!(raised(&at(100_000, &stalled, &first.carry)).is_empty());
        let filed: State = serde_json::from_value(serde_json::json!({
            "standing": {"pending": {"stall": 1}, "filed": {"stall": "ref-stall"}},
            "own": {"at": 1, "host": 0, "units": {}},
        }))
        .expect("the carry an earlier release journaled still decodes");
        let cleared = at(1000, &stalled, &filed);
        let [CondAct::Clear { reference, .. }] = &acts(&cleared)[..] else {
            panic!("{:?}", cleared.effects)
        };
        assert_eq!(reference, "ref-stall");
    }

    #[test_id(t96i0ga)]
    #[test]
    fn a_tmp_condition_clears_once_the_reading_is_back_to_normal() {
        let mut seen = quiet();
        seen.tmp.as_mut().unwrap().avail_mib = 10;
        let over = at(1000, &read(&seen), &State::default());
        let [Effect::Request(raise)] = &over.effects[..] else {
            panic!("{:?}", over.effects)
        };
        let filed = at(
            1000,
            &answered(CONDITION, &raise.input, Outcome::Succeeded(NOTED.into())),
            &over.carry,
        );
        let back = at(1120, &read(&quiet()), &filed.carry);
        let [CondAct::Clear { reference, .. }] = &acts(&back)[..] else {
            panic!("{:?}", back.effects)
        };
        assert_eq!(reference, "incident:pressure-tmp-free");
    }

    #[test_id(tv36w7t)]
    #[test]
    fn a_source_reported_down_or_nothing_readable_raises_and_clears_nothing() {
        let raised = State {
            standing: Standing {
                filed: [("tmp-free".into(), "incident:pressure-tmp-free".into())].into(),
                ..Default::default()
            },
            own: serde_json::Value::Null,
        };
        let blind = Seen {
            tmp: None,
            ..quiet()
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
            read(&blind),
        ] {
            let d = at(1000, &event, &raised);
            assert!(d.effects.is_empty(), "{:?}", d.effects);
            assert_eq!(d.carry, raised);
        }
    }

    #[test_id(tdv8uft)]
    #[test]
    fn a_wake_asks_with_the_held_share_publishes_the_host_section_and_wakes_again_a_pass_later() {
        let d = at(1000, &Event::Woke, &State::default());
        let [Effect::Probe(p), Effect::Request(publish)] = &d.effects[..] else {
            panic!("{:?}", d.effects)
        };
        assert_eq!(publish.name, HOST_SECTION);
        assert_eq!(p.name, READ);
        assert_eq!(
            serde_json::from_str::<Asked>(&p.input)
                .unwrap()
                .held_max_pct,
            25
        );
        assert_eq!(d.next_wake_ms, Some(1_000_000 + EVERY_MS));
    }

    #[test_id(twmns0v)]
    #[test]
    fn the_declared_keys_are_read_as_numbers_and_one_that_is_not_is_refused_by_name() {
        let values = |pct: &str| Values::of([(HELD_MAX_PCT, pct), (MAX_FILE, "4")]);
        assert_eq!(Decide::configure(&values("25")).unwrap(), cfg());
        assert!(Decide::configure(&values("x"))
            .unwrap_err()
            .contains(HELD_MAX_PCT));
    }
}
