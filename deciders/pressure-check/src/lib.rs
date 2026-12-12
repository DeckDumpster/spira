//! PRESSURE: a tmpfs holding more than its share of memory, a temp directory short of the room
//! testenv slots need, and io or memory PSI stalled past its sustain window. An io stall that
//! progressing build, gate and landing units wrote most of is accounted for, not raised. Each pass
//! also has the pressure band and the host section published.

use std::collections::BTreeMap;

use decider::{Ask, Decider, Decision, Event, Input, Values};
use serde::{Deserialize, Serialize};

use crate::host_checks_wire::{request, turn, Carry, Cond, Probe, Reading, HOST_SECTION};
use crate::sentinel_wire::EVERY_MS;

pub const NAME: &str = "pressure-check";
/// The message that reads the temp directory, memory, PSI and the write counters.
pub const READ: &str = "source-disk.pressure.read";
const HELD_MAX_PCT: &str = "SPIRA_TMPFS_HELD_MAX_PCT";
const FULL_AVG60: &str = "SPIRA_PSI_FULL_AVG60";
const SUSTAIN: &str = "SPIRA_PSI_SUSTAIN_SECS";
const MAX_FILE: &str = "SPIRA_CONDITIONS_MAX_FILE";
/// Less than this since the last pass is a log trickle, not a build that is progressing.
const MIN_PROGRESS_BYTES: u64 = 1 << 20;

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

/// One unit cgroup's cumulative written bytes, and whether its work is build, gate or landing.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnitWrites {
    pub cgroup: String,
    pub written: u64,
    pub writer: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Writes {
    pub host: u64,
    pub units: Vec<UnitWrites>,
}

/// What the source read; a part it could not read is none.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Seen {
    pub tmp_path: String,
    pub tmp_floor_mib: i64,
    pub tmp: Option<Tmp>,
    pub psi_io: Option<f64>,
    pub psi_memory: Option<f64>,
    pub writes: Option<Writes>,
}

/// The write counters of the last readable pass. Every unit is kept, writer or not: one that
/// starts building counts only what it adds, and only a unit absent from the last pass counts whole.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Snapshot {
    pub at: i64,
    pub host: u64,
    pub units: BTreeMap<String, u64>,
}

impl Snapshot {
    /// A unit came or went, or a counter started over: the journaled baseline no longer fits.
    fn reshapes(&self, prior: &Snapshot) -> bool {
        self.host < prior.host
            || !self.units.keys().eq(prior.units.keys())
            || self
                .units
                .iter()
                .any(|(cg, n)| prior.units.get(cg).is_some_and(|p| n < p))
    }
}

/// What was written between two passes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Progress {
    pub writers_bytes: u64,
    pub host_bytes: u64,
}

impl Progress {
    /// Stuck writers advance nothing, and a stall someone else causes leaves them the minority.
    pub fn explains_stall(&self) -> bool {
        self.writers_bytes >= MIN_PROGRESS_BYTES
            && self.writers_bytes.saturating_mul(2) > self.host_bytes
    }
}

fn increase(now: u64, before: u64) -> u64 {
    if now < before {
        now
    } else {
        now - before
    }
}

/// What was written since `prior`, and the snapshot to keep. Unreadable counters keep `prior`;
/// a `prior` older than `max_age_secs` explains nothing.
pub fn observe(
    writes: Option<&Writes>,
    prior: &Option<Snapshot>,
    now: i64,
    max_age_secs: i64,
) -> (Option<Progress>, Option<Snapshot>) {
    let Some(w) = writes else {
        return (None, prior.clone());
    };
    let next = Snapshot {
        at: now,
        host: w.host,
        units: w
            .units
            .iter()
            .map(|u| (u.cgroup.clone(), u.written))
            .collect(),
    };
    let progress = prior
        .as_ref()
        .filter(|p| (0..=max_age_secs).contains(&(now - p.at)))
        .map(|p| Progress {
            writers_bytes: w
                .units
                .iter()
                .filter(|u| u.writer)
                .map(|u| increase(u.written, p.units.get(&u.cgroup).copied().unwrap_or(0)))
                .sum(),
            host_bytes: w.host.saturating_sub(p.host),
        });
    (progress, Some(next))
}

#[derive(Clone, Debug, PartialEq)]
pub struct Config {
    pub held_max_pct: i64,
    pub psi_full_avg60: f64,
    pub psi_sustain_secs: i64,
    pub max_file: usize,
}

fn cond(key: &str, title: String, body: String, sustain: i64) -> Cond {
    Cond {
        key: key.into(),
        reference: format!("incident:pressure-{key}"),
        title,
        body,
        priority: 1,
        sustain_secs: sustain,
    }
}

/// The conditions `seen` makes, given what the write counters progressed since the last pass.
pub fn reading(seen: &Seen, progress: Option<Progress>, cfg: &Config) -> Reading {
    let mut standing = Vec::new();
    let mut held = Vec::new();
    let mut readable = false;
    let path = &seen.tmp_path;
    let floor = seen.tmp_floor_mib;
    if let Some(u) = &seen.tmp {
        readable = true;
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
                0,
            ));
        }
        // A filesystem smaller than the floor can never satisfy it: that is a prerequisite
        // for install-time checking, not a condition a pass can clear.
        if u.avail_mib < floor && u.size_mib >= floor {
            standing.push(cond(
                "tmp-free",
                format!("LOW SPACE: {path} has {} MiB free, below the {floor} MiB testenv slots need", u.avail_mib),
                format!("{path} has {} MiB free; warm testenv slots shed below {floor} MiB and suites fault on quota.\n\nFind what is holding it: `du -xsh {path}/* | sort -h | tail`.\n", u.avail_mib),
                0,
            ));
        }
    }
    for (res, v) in [("io", seen.psi_io), ("memory", seen.psi_memory)] {
        let Some(v) = v else { continue };
        readable = true;
        if v < cfg.psi_full_avg60 {
            continue;
        }
        let writers = progress.filter(|_| res == "io");
        if writers.is_some_and(|w| w.explains_stall()) {
            held.push(format!("psi-{res}"));
            continue;
        }
        let share = writers.map_or(String::new(), |w| {
            format!("\nProgressing build, gate and landing units wrote {} of the host's {} MiB since the last pass, too little to explain it.\n", w.writers_bytes >> 20, w.host_bytes >> 20)
        });
        standing.push(cond(
            &format!("psi-{res}"),
            format!("PRESSURE: {res} full avg60 {v} for over {}s", cfg.psi_sustain_secs),
            format!("{res} pressure (PSI full avg60) is {v}, at or above {}, and has been for over {}s.\n\nSee what is running: `systemd-cgtop`, `cat /proc/pressure/{res}`.\n{share}", cfg.psi_full_avg60, cfg.psi_sustain_secs),
            cfg.psi_sustain_secs,
        ));
    }
    if !readable {
        Reading::Unknown
    } else if held.is_empty() {
        Reading::Standing(standing)
    } else {
        Reading::Holding { standing, held }
    }
}

#[derive(Clone, Debug, Default)]
pub struct Decide;

impl Probe for Decide {
    const FACT: &'static str = READ;
    const SAMPLED: bool = true;
    const CAUSE: &'static str = "pressure";
    type Config = Config;
    type Own = Option<Snapshot>;

    fn ask(cfg: &Config, _: &Option<Snapshot>, _: i64) -> String {
        serde_json::to_string(&Asked {
            held_max_pct: cfg.held_max_pct,
        })
        .unwrap_or_default()
    }

    fn reading(
        cfg: &Config,
        body: &str,
        prior: &Option<Snapshot>,
        now_s: i64,
    ) -> Result<(Reading, Option<Snapshot>), String> {
        let seen: Seen = serde_json::from_str(body).map_err(|e| format!("{READ}: {e}"))?;
        let (progress, next) = observe(seen.writes.as_ref(), prior, now_s, cfg.psi_sustain_secs);
        Ok((reading(&seen, progress, cfg), next))
    }

    fn max_file(cfg: &Config) -> usize {
        cfg.max_file
    }

    fn unjournaled(was: &Option<Snapshot>, next: &Option<Snapshot>, _: i64) -> bool {
        match (was, next) {
            (Some(was), Some(next)) => was != next && !next.reshapes(was),
            _ => false,
        }
    }
}

impl Decider for Decide {
    type State = Carry<Option<Snapshot>>;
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
        let raw = values.get(FULL_AVG60)?;
        let psi_full_avg60 = raw
            .trim()
            .parse::<f64>()
            .map_err(|e| format!("{FULL_AVG60} must be a number, got {raw:?}: {e}"))?;
        Ok(Config {
            held_max_pct: number(HELD_MAX_PCT)?,
            psi_full_avg60,
            psi_sustain_secs: number(SUSTAIN)?,
            max_file: number(MAX_FILE)?.max(1) as usize,
        })
    }

    fn declares(&self) -> &[Ask] {
        &[]
    }

    fn decide(
        &self,
        input: &Input<'_, Carry<Option<Snapshot>>, Config>,
    ) -> Decision<Carry<Option<Snapshot>>> {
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

    type State = Carry<Option<Snapshot>>;

    fn cfg() -> Config {
        Config {
            held_max_pct: 25,
            psi_full_avg60: 12.5,
            psi_sustain_secs: 240,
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
            psi_io: Some(1.0),
            psi_memory: Some(1.0),
            writes: None,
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

    fn writes(host: u64, build: u64, other: u64) -> Writes {
        Writes {
            host,
            units: vec![
                UnitWrites {
                    cgroup: "build.service".into(),
                    written: build,
                    writer: true,
                },
                UnitWrites {
                    cgroup: "other.service".into(),
                    written: other,
                    writer: false,
                },
            ],
        }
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

    #[test_id(tqmt9uh)]
    #[test]
    fn psi_at_its_threshold_raises_after_the_sustain_window_and_just_below_it_never_does() {
        let mut seen = quiet();
        seen.psi_memory = Some(12.5);
        let first = at(1000, &read(&seen), &State::default());
        assert!(first.effects.is_empty(), "{:?}", first.effects);
        let early = at(1239, &read(&seen), &first.carry);
        assert!(early.effects.is_empty(), "{:?}", early.effects);
        let due = at(1240, &read(&seen), &first.carry);
        let [CondAct::Raise {
            reference, title, ..
        }] = &acts(&due)[..]
        else {
            panic!("{:?}", due.effects)
        };
        assert_eq!(reference, "incident:pressure-psi-memory");
        assert_eq!(title, "PRESSURE: memory full avg60 12.5 for over 240s");
        seen.psi_memory = Some(12.4);
        let below = at(1000, &read(&seen), &State::default());
        let later = at(2000, &read(&seen), &below.carry);
        assert!(later.effects.is_empty(), "{:?}", later.effects);
    }

    #[test_id(t6wvg5c)]
    #[test]
    fn an_io_stall_progressing_writers_account_for_is_held_and_one_they_do_not_is_raised() {
        let mut seen = quiet();
        seen.writes = Some(writes(10 << 20, 0, 0));
        let base = at(1000, &read(&seen), &State::default());
        seen.psi_io = Some(20.0);
        seen.writes = Some(writes(14 << 20, 3 << 20, 1 << 20));
        let filed = State {
            standing: Standing {
                filed: [("psi-io".into(), "incident:pressure-psi-io".into())].into(),
                ..Default::default()
            },
            own: base.carry.own.clone(),
        };
        let held = at(1100, &read(&seen), &filed);
        assert!(acts(&held).is_empty(), "{:?}", held.effects);
        assert!(held.carry.standing.pending.is_empty());
        seen.writes = Some(writes(14 << 20, 1 << 20, 3 << 20));
        let unexplained = at(1100, &read(&seen), &base.carry);
        assert_eq!(unexplained.carry.standing.pending["psi-io"], 1100);
        let due = at(1340, &read(&seen), &unexplained.carry);
        let [CondAct::Raise { body, .. }] = &acts(&due)[..] else {
            panic!("{:?}", due.effects)
        };
        assert!(
            body.contains("wrote 0 of the host's 0 MiB since the last pass, too little"),
            "{body}"
        );
    }

    #[test_id(tl4tfkf)]
    #[test]
    fn write_counters_older_than_the_sustain_window_explain_nothing() {
        let prior = Some(Snapshot {
            at: 1000,
            host: 0,
            units: [("build.service".into(), 0)].into(),
        });
        let w = writes(4 << 20, 3 << 20, 0);
        let (fresh, _) = observe(Some(&w), &prior, 1240, 240);
        assert!(fresh.is_some_and(|p| p.explains_stall()));
        let (stale, next) = observe(Some(&w), &prior, 1241, 240);
        assert_eq!(stale, None);
        assert_eq!(next.unwrap().at, 1241);
        let (none, kept) = observe(None, &prior, 1100, 240);
        assert_eq!((none, kept), (None, prior));
    }

    #[test_id(tt03gze)]
    #[test]
    fn a_carry_that_changes_only_in_counters_skips_the_journal_and_a_reshaped_one_does_not() {
        let snap = |host, units: &[(&str, u64)]| {
            Some(Snapshot {
                at: 1,
                host,
                units: units.iter().map(|(c, n)| (c.to_string(), *n)).collect(),
            })
        };
        let was = snap(10, &[("a", 5)]);
        assert!(Decide::unjournaled(&was, &snap(20, &[("a", 9)]), 0));
        assert!(!Decide::unjournaled(
            &was,
            &snap(20, &[("a", 9), ("b", 1)]),
            0
        ));
        assert!(!Decide::unjournaled(&was, &snap(20, &[("a", 4)]), 0));
        assert!(!Decide::unjournaled(&was, &snap(9, &[("a", 9)]), 0));
        assert!(!Decide::unjournaled(&None, &snap(9, &[("a", 9)]), 0));
    }

    #[test_id(t2thhx2)]
    #[test]
    fn a_pass_that_moves_only_the_counters_carries_them_unjournaled() {
        let mut seen = quiet();
        seen.writes = Some(writes(10, 1, 1));
        let base = at(1000, &read(&seen), &State::default());
        assert!(!base.effects.contains(&Effect::CarryUnjournaled));
        seen.writes = Some(writes(20, 2, 2));
        let next = at(1120, &read(&seen), &base.carry);
        assert_eq!(next.effects, [Effect::CarryUnjournaled]);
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
            own: None,
        };
        let blind = Seen {
            tmp: None,
            psi_io: None,
            psi_memory: None,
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
        let values = |pct: &str, avg: &str| {
            Values::of([
                (HELD_MAX_PCT, pct),
                (FULL_AVG60, avg),
                (SUSTAIN, "240"),
                (MAX_FILE, "4"),
            ])
        };
        assert_eq!(Decide::configure(&values("25", "12.5")).unwrap(), cfg());
        assert!(Decide::configure(&values("x", "12.5"))
            .unwrap_err()
            .contains(HELD_MAX_PCT));
        assert!(Decide::configure(&values("25", "high"))
            .unwrap_err()
            .contains(FULL_AVG60));
    }
}
