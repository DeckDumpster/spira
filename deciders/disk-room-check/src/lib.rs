//! DISK ROOM: each watched filesystem below its free-space floor, or losing space fast enough to
//! be empty within the fill window with no recovery across it.

use std::collections::BTreeMap;

use decider::{Ask, Decider, Decision, Input, Values};
use serde::{Deserialize, Serialize};

use crate::host_checks_wire::{safe, turn, Carry, Cond, Probe, Reading};
use crate::sentinel_wire::EVERY_MS;

pub const NAME: &str = "disk-room-check";
/// The message that reads each watched path's filesystem.
pub const READ: &str = "source-disk.disk.read";
const FLOOR_PCT: &str = "SPIRA_DISK_FLOOR_PCT";
const FILL_HOURS: &str = "SPIRA_DISK_FILL_HOURS";
const MAX_FILE: &str = "SPIRA_CONDITIONS_MAX_FILE";
/// A fill is measured over no less than the window less this.
const MIN_SPAN_SECS: i64 = 600;
/// The samples are journaled at most this often, so a restart loses less than this much trend.
const JOURNAL_SECS: i64 = 3600;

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

/// Free MiB sampled per device, and when the samples were last journaled.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Samples {
    pub by_dev: BTreeMap<u64, Vec<(i64, i64)>>,
    pub journaled_at: Option<i64>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Config {
    pub floor_pct: i64,
    pub fill_hours: i64,
    pub max_file: usize,
}

/// Seconds the window's loss would take to consume what is left, when the samples cover the whole
/// `window` and free space never recovered across it. Any recovery (an eviction) beyond `noise_mib`
/// means the series is a sawtooth, not a fill, so there is nothing to report.
pub fn secs_to_empty(
    samples: &[(i64, i64)],
    now: i64,
    avail_mib: i64,
    window: i64,
    noise_mib: i64,
) -> Option<i64> {
    let points: Vec<(i64, i64)> = samples
        .iter()
        .copied()
        .filter(|(t, _)| now - t <= window)
        .chain([(now, avail_mib)])
        .collect();
    let (start, first) = *points.first()?;
    if now - start < window - MIN_SPAN_SECS
        || points.windows(2).any(|w| w[1].1 - w[0].1 > noise_mib)
    {
        return None;
    }
    let lost = first - avail_mib;
    (lost > 0 && lost >= avail_mib).then(|| {
        i64::try_from(i128::from(avail_mib) * i128::from(now - start) / i128::from(lost))
            .unwrap_or(i64::MAX)
    })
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

/// The conditions `seen` makes against the samples `was` holds, and the samples to keep.
pub fn reading(seen: &Seen, was: &Samples, now: i64, cfg: &Config) -> (Reading, Samples) {
    let window = cfg.fill_hours.max(1) * 3600;
    let mut by_dev: BTreeMap<u64, &Watched> = BTreeMap::new();
    for w in &seen.watched {
        by_dev.entry(w.dev).or_insert(w);
    }
    if by_dev.is_empty() {
        return (Reading::Unknown, was.clone());
    }
    let mut next = was.clone();
    let mut standing = Vec::new();
    for (dev, r) in &by_dev {
        let (path, free) = (&r.path, 100 - r.used_pct);
        let key = safe(path);
        if free < cfg.floor_pct {
            standing.push(cond(
                &format!("disk-free-{key}"),
                format!("LOW DISK: {path} has {free}% free ({} MiB), below the {}% floor", r.avail_mib, cfg.floor_pct),
                format!("The filesystem holding {path} has {free}% free ({} of {} MiB; floor {}%).\n\nFind what holds it: `du -xh --max-depth=2 {path} | sort -h | tail -30`.\n", r.avail_mib, r.size_mib, cfg.floor_pct),
            ));
        }
        let samples = next.by_dev.entry(*dev).or_default();
        if let Some(secs) = secs_to_empty(samples, now, r.avail_mib, window, r.size_mib / 100) {
            let gib_per_hour = r.avail_mib as f64 / secs.max(1) as f64 * 3600.0 / 1024.0;
            standing.push(cond(
                &format!("disk-fill-{key}"),
                format!("FILLING: {path} empties in about {}h at its {}h loss, with no recovery in the window", secs / 3600, cfg.fill_hours),
                format!("The filesystem holding {path} has {} MiB free of {} MiB and is losing {gib_per_hour:.1} GiB/h over a window with no recovery, fast enough to be empty in about {}m.\n\nFind what is growing: `du -xh --max-depth=2 {path} | sort -h | tail -30`.\n", r.avail_mib, r.size_mib, secs / 60),
            ));
        }
        samples.push((now, r.avail_mib));
        samples.retain(|(t, _)| now - t <= window);
    }
    next.by_dev.retain(|d, _| by_dev.contains_key(d));
    if was
        .journaled_at
        .is_none_or(|at| !(0..JOURNAL_SECS).contains(&(now - at)))
    {
        next.journaled_at = Some(now);
    }
    (Reading::Standing(standing), next)
}

#[derive(Clone, Debug, Default)]
pub struct Decide;

impl Probe for Decide {
    const FACT: &'static str = READ;
    const SAMPLED: bool = true;
    const CAUSE: &'static str = "disk-room";
    type Config = Config;
    type Own = Samples;

    fn ask(_: &Config, _: &Samples, _: i64) -> String {
        String::new()
    }

    fn reading(
        cfg: &Config,
        body: &str,
        was: &Samples,
        now_s: i64,
    ) -> Result<(Reading, Samples), String> {
        let seen: Seen = serde_json::from_str(body).map_err(|e| format!("{READ}: {e}"))?;
        Ok(reading(&seen, was, now_s, cfg))
    }

    fn max_file(cfg: &Config) -> usize {
        cfg.max_file
    }

    fn unjournaled(was: &Samples, next: &Samples, _: i64) -> bool {
        was != next && was.journaled_at == next.journaled_at
    }
}

impl Decider for Decide {
    type State = Carry<Samples>;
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
            fill_hours: number(FILL_HOURS)?,
            max_file: number(MAX_FILE)?.max(1) as usize,
        })
    }

    fn declares(&self) -> &[Ask] {
        &[]
    }

    fn decide(&self, input: &Input<'_, Carry<Samples>, Config>) -> Decision<Carry<Samples>> {
        turn::<Decide>(input)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host_checks_wire::{CondAct, Standing, CONDITION, NOTED};
    use decider::{Asked, Effect, Event, Outcome};

    type State = Carry<Samples>;

    fn cfg() -> Config {
        Config {
            floor_pct: 12,
            fill_hours: 2,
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

    #[test_id(tpan8mp)]
    #[test]
    fn a_filesystem_losing_its_room_across_the_whole_window_raises_disk_fill() {
        let window = 2 * 3600;
        let carried = State {
            own: Samples {
                by_dev: [(1, vec![(10_000 - window, 40_000), (10_000 - 3600, 30_000)])].into(),
                journaled_at: Some(9_000),
            },
            ..Default::default()
        };
        let d = at(10_000, &read(vec![fs("data", 1, 20_000, 50)]), &carried);
        let [CondAct::Raise {
            reference, title, ..
        }] = &acts(&d)[..]
        else {
            panic!("{:?}", d.effects)
        };
        assert_eq!(reference, "incident:pressure-disk-fill-data");
        assert_eq!(
            title,
            "FILLING: data empties in about 2h at its 2h loss, with no recovery in the window"
        );
        let short = State {
            own: Samples {
                by_dev: [(1, vec![(10_000 - 3600, 40_000)])].into(),
                journaled_at: Some(9_000),
            },
            ..Default::default()
        };
        assert!(acts(&at(10_000, &read(vec![fs("data", 1, 20_000, 50)]), &short)).is_empty());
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

    #[test_id(tzhcm5o)]
    #[test]
    fn samples_are_journaled_at_most_once_an_hour() {
        let first = at(
            10_000,
            &read(vec![fs("data", 1, 50_000, 50)]),
            &State::default(),
        );
        assert!(!first.effects.contains(&Effect::CarryUnjournaled));
        assert_eq!(first.carry.own.by_dev[&1], [(10_000, 50_000)]);
        let within = at(13_599, &read(vec![fs("data", 1, 50_000, 50)]), &first.carry);
        assert_eq!(within.effects, [Effect::CarryUnjournaled]);
        assert_eq!(within.carry.own.journaled_at, Some(10_000));
        let hour = at(
            13_600,
            &read(vec![fs("data", 1, 50_000, 50)]),
            &within.carry,
        );
        assert!(hour.effects.is_empty(), "{:?}", hour.effects);
        assert_eq!(hour.carry.own.journaled_at, Some(13_600));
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
            own: Samples {
                by_dev: [(1, vec![(9_000, 5)])].into(),
                journaled_at: Some(9_000),
            },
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
        let values =
            |floor: &str| Values::of([(FLOOR_PCT, floor), (FILL_HOURS, "2"), (MAX_FILE, "4")]);
        assert_eq!(Decide::configure(&values("12")).unwrap(), cfg());
        assert!(Decide::configure(&values("x"))
            .unwrap_err()
            .contains(FLOOR_PCT));
    }
}
