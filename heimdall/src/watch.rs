//! One pass of heimdall's decision: the sightings of the loop in, the conditions to write, the
//! alarms to publish and the carried debounce counters out. Pure: `now` and the snapshot are
//! handed in, and nothing is read or written here.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

pub use crate::hosted::Still;

/// The settings a pass reads, by key.
pub type Cfg = BTreeMap<String, String>;

pub const RAISE: &str = "heimdall.watch.raise";
pub const CLEAR: &str = "heimdall.watch.clear";
pub const REFRESH: &str = "heimdall.watch.refresh";
pub const FALLBACK: &str = "heimdall.watch.fallback";
pub const ALARMS: &str = "heimdall.watch.alarms";
pub const BROKER: &str = "heimdall.watch.broker";

pub const CONTROL_SOCKET_KEY: &str = "SPIRA_RUNTIME_SOCKET";
pub const KEYS: &[&str] = &[
    CONTROL_SOCKET_KEY,
    "SPIRA_RUN",
    "SPIRA_HEIMDALL_CONFIRM",
    "SPIRA_HEIMDALL_CLEAR",
    "SPIRA_HEIMDALL_REFRESH",
    "SPIRA_HEIMDALL_PASS_STALE",
    "SPIRA_HEIMDALL_RED_STREAK",
    "SPIRA_HEIMDALL_NOVERDICT_STREAK",
    "SPIRA_HEIMDALL_COLD_STREAK",
    "SPIRA_HEIMDALL_STILL_SECS",
    "SPIRA_HEIMDALL_FACTS_SECS",
    crate::wake::SIGHT_KEY,
    crate::wake::BROKER_KEY,
];

/// One effect a pass asks for: its name, its idempotency key, its input and its deadline.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Act {
    pub name: String,
    pub key: String,
    pub input: String,
    pub deadline_ms: u64,
}

/// What a pass decided: the carry for the next pass and the effects to perform.
pub type Decision = Result<(Carry, Vec<Act>), String>;

/// The sentinel task as `scheduler status` reports it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct TaskStatus {
    pub armed: bool,
    pub next_due_ms: Option<u64>,
    pub effect_failures: u64,
}

/// `classify::Observation`, each field from the component that owns it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Snapshot {
    /// `sentinel.pass` from `scheduler status`, replacing its log tail and its timer.
    pub sentinel: TaskStatus,
    pub db_reachable: bool,
    /// The condition list timed out; `alert_rows` and `closed_rows` say nothing.
    #[serde(default)]
    pub conditions_unread: bool,
    /// Keys of the conditions the store holds raised with owner heimdall.
    pub alert_rows: Vec<String>,
    /// Heimdall-owned conditions the store lists at a status other than True, with each
    /// row's flap count.
    pub closed_rows: BTreeMap<String, u64>,
    pub world_halted: bool,
    pub world_draining: bool,
    /// Per repo, its newest gate-run rows from the `Gate/gate` section.
    pub gate_runs: Vec<(String, Vec<serde_json::Value>)>,
    /// The Gate section could not be read; a raised streak is held, not cleared.
    pub gate_runs_unread: bool,
    /// `scheduler status` held no row for the sentinel.
    pub sentinel_unread: bool,
    /// Live builders whose command tree has stopped moving.
    pub stills: Vec<Still>,
    /// Tasks whose turns have all lacked facts, from `scheduler status`.
    pub facts_runs: Vec<crate::hosted::FactsRun>,
    /// `scheduler status` could not be read; a raised facts alert is held, not cleared.
    pub facts_unread: bool,
    /// What one connect to the broker found.
    pub broker: crate::broker::Reading,
}

/// Per key.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    #[default]
    Quiet,
    Seen,
    Firing,
    Unseen,
    Cleared,
    Refreshed,
}

/// `crate::state::KeyState`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct KeyState {
    pub phase: Phase,
    pub seen: u32,
    pub unseen: u32,
    pub first: Option<u64>,
    pub flaps: u32,
    pub refreshed: Option<u64>,
    pub bead: Option<String>,
    /// The closed row's flap count in the snapshot that decided the key's raise; 0 when that
    /// snapshot held no closed row for it.
    #[serde(default)]
    pub row_flaps: Option<u64>,
}

/// `crate::state::State`, journaled only when it changes.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Carry {
    pub keys: BTreeMap<String, KeyState>,
    /// What stands on `alarm/<key>`, and the clears the broker has not taken.
    pub alarms: crate::alarm::Alarms,
    pub broker: crate::broker::Outage,
}

fn num(cfg: &Cfg, key: &str) -> Result<i64, String> {
    cfg.get(key)
        .and_then(|v| v.trim().parse::<i64>().ok())
        .filter(|v| *v > 0)
        .ok_or_else(|| format!("{key} must be a positive integer"))
}

/// A streak length, where 0 turns the check off.
fn count(cfg: &Cfg, key: &str) -> Result<i64, String> {
    cfg.get(key)
        .and_then(|v| v.trim().parse::<u32>().ok())
        .map(i64::from)
        .ok_or_else(|| format!("{key} must be a non-negative integer"))
}

/// A threshold whose check is off when it is not a positive number: the check is not run,
/// rather than run on an invented value.
fn optional(cfg: &Cfg, key: &str) -> Option<i64> {
    cfg.get(key)
        .and_then(|v| v.trim().parse::<i64>().ok())
        .filter(|v| *v > 0)
}

/// Whether the carry holds the key's alert as raised.
pub fn raised(phase: Phase) -> bool {
    matches!(phase, Phase::Firing | Phase::Unseen | Phase::Refreshed)
}

fn to_heimdall(k: &KeyState) -> crate::state::KeyState {
    let firing = raised(k.phase);
    crate::state::KeyState {
        state: if firing { "firing" } else { "clear" }.into(),
        seen: k.seen.into(),
        unseen: k.unseen.into(),
        since: 0,
        first: k.first.map_or(0, |ms| (ms / 1000) as i64),
        flaps: k.flaps.into(),
        bead: k.bead.clone().unwrap_or_default(),
        refreshed: k.refreshed.map_or(0, |ms| (ms / 1000) as i64),
    }
}

fn from_heimdall(h: &crate::state::KeyState, phase: Phase, row_flaps: Option<u64>) -> KeyState {
    let ms = |s: i64| (s > 0).then_some(s as u64 * 1000);
    KeyState {
        phase,
        seen: h.seen.max(0) as u32,
        unseen: h.unseen.max(0) as u32,
        first: ms(h.first),
        flaps: h.flaps.max(0) as u32,
        refreshed: ms(h.refreshed),
        bead: Some(h.bead.clone()).filter(|b| !b.is_empty()),
        row_flaps,
    }
}

/// The readings `crate::hosted::classify` takes, from the snapshot.
fn readings(snap: &Snapshot, now: i64) -> crate::hosted::Readings {
    crate::hosted::Readings {
        now,
        sentinel_armed: snap.sentinel.armed,
        sentinel_next_due: snap.sentinel.next_due_ms.map(|ms| (ms / 1000) as i64),
        world_halted: snap.world_halted,
        world_draining: snap.world_draining,
        gate_runs: snap.gate_runs.clone(),
        stills: snap.stills.clone(),
        facts_runs: snap.facts_runs.clone(),
    }
}

/// What a raise or refresh writes.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Write {
    pub key: String,
    pub title: String,
    pub body: String,
}

/// What a clear writes.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Clear {
    pub key: String,
    pub reason: String,
}

/// Each condition's deadline: a fixed 10 s.
pub const WRITE_DEADLINE_MS: u64 = 10_000;
/// The host writes' deadline.
pub const HOST_DEADLINE_MS: u64 = 2_000;
/// Longer than the publisher's own connect and flush bounds together.
pub const ALARMS_DEADLINE_MS: u64 = 10_000;
/// Longer than a condition write and the page's own deadline together.
pub const BROKER_DEADLINE_MS: u64 = 30_000;

/// Whether the check that decides `key` could not run, so its absence says nothing.
fn unread(snap: &Snapshot, key: &str) -> bool {
    match key {
        "sentinel-stale" => snap.sentinel_unread,
        _ if key.starts_with(crate::hosted::FACTS_PREFIX) => snap.facts_unread,
        _ => snap.gate_runs_unread && crate::streak::is_streak(key),
    }
}

fn act(name: &str, key: String, input: &impl Serialize, deadline_ms: u64) -> Result<Act, String> {
    Ok(Act {
        name: name.into(),
        key,
        input: serde_json::to_string(input).map_err(|e| e.to_string())?,
        deadline_ms,
    })
}

/// `hosted::classify`, then `hosted::step` over the debounce counters. With the store unreachable
/// nothing is written to it: a pass that would raise is refused, and any other writes the fallback.
/// With the condition list or the gate rows unread, what was raised stays raised.
pub fn decide(cfg: &Cfg, carry: &Carry, snap: &Snapshot, now_ms: u64) -> Decision {
    let (confirm, clear_n, refresh) = (
        num(cfg, "SPIRA_HEIMDALL_CONFIRM")?,
        num(cfg, "SPIRA_HEIMDALL_CLEAR")?,
        num(cfg, "SPIRA_HEIMDALL_REFRESH")?,
    );
    let th = crate::hosted::Thresholds {
        pass_stale: num(cfg, "SPIRA_HEIMDALL_PASS_STALE")?,
        red_streak: count(cfg, "SPIRA_HEIMDALL_RED_STREAK")?,
        noverdict_streak: count(cfg, "SPIRA_HEIMDALL_NOVERDICT_STREAK")?,
        cold_streak: count(cfg, "SPIRA_HEIMDALL_COLD_STREAK")?,
        still_secs: optional(cfg, "SPIRA_HEIMDALL_STILL_SECS").unwrap_or(i64::MAX),
        facts_secs: num(cfg, "SPIRA_HEIMDALL_FACTS_SECS")?,
    };
    let now = (now_ms / 1000) as i64;
    let mut firing = crate::hosted::classify(&readings(snap, now), &th);
    let held: Vec<String> = if snap.conditions_unread {
        carry
            .keys
            .iter()
            .filter(|(_, k)| raised(k.phase))
            .map(|(key, _)| key.clone())
            .collect()
    } else {
        snap.alert_rows.clone()
    };
    if snap.facts_unread {
        crate::hosted::hold_facts(&held, &mut firing);
    }
    if snap.gate_runs_unread {
        crate::streak::hold(&held, &mut firing);
    } else if th.cold_streak > 0 {
        crate::streak::hold_cold(&held, &snap.gate_runs, &mut firing);
    }
    let alarms = crate::alarm::step(&carry.alarms, &firing, |key| unread(snap, key), now);
    let announce = (!alarms.is_empty())
        .then(|| {
            act(
                ALARMS,
                format!("heimdall/alarms/{now}"),
                &alarms,
                ALARMS_DEADLINE_MS,
            )
        })
        .transpose()?;
    let row_firing = snap.alert_rows.iter().any(|k| k == crate::broker::KEY);
    let (outage, todos) = crate::broker::step(&carry.broker, &snap.broker, row_firing, now);
    let owed = (!todos.is_empty())
        .then(|| {
            act(
                BROKER,
                format!("heimdall/broker/{now}"),
                &todos,
                BROKER_DEADLINE_MS,
            )
        })
        .transpose()?;
    let prior: BTreeMap<String, crate::state::KeyState> = carry
        .keys
        .iter()
        .map(|(k, v)| (k.clone(), to_heimdall(v)))
        .collect();
    if !snap.db_reachable {
        let would = crate::hosted::raises(&crate::hosted::step(
            now, confirm, clear_n, refresh, true, &firing, &prior,
        ));
        if !would.is_empty() {
            let mut acts: Vec<Act> = announce
                .filter(|_| alarms != carry.alarms)
                .into_iter()
                .collect();
            acts.extend(owed);
            if !acts.is_empty() || outage != carry.broker {
                return Ok((
                    Carry {
                        alarms,
                        broker: outage,
                        ..carry.clone()
                    },
                    acts,
                ));
            }
            return Err(format!(
                "heimdall: the store is unreachable; the raise of {} is refused and waits for it",
                would.join(", ")
            ));
        }
        let mut listed = firing.clone();
        if let (crate::broker::Reading::Down(why), Some(since), true) = (
            &snap.broker,
            outage.down_since,
            carry.broker.down_since.is_some(),
        ) {
            listed.push(crate::broker::firing(
                &reconciler_engine::clock::iso_of(since.max(0) as u64),
                why,
            ));
        }
        let doc = crate::fallback::build(now, false, None, &listed);
        let mut acts = vec![act(
            FALLBACK,
            format!("heimdall/fallback/{now}"),
            &doc,
            HOST_DEADLINE_MS,
        )?];
        acts.extend(announce);
        acts.extend(owed);
        return Ok((
            Carry {
                alarms,
                broker: outage,
                ..carry.clone()
            },
            acts,
        ));
    }
    let by_key: BTreeMap<&str, &crate::classify::Firing> =
        firing.iter().map(|f| (f.key.as_str(), f)).collect();
    let when = |s: i64| reconciler_engine::clock::iso_of(s.max(0) as u64);
    let mut next = Carry {
        keys: BTreeMap::new(),
        alarms,
        broker: outage,
    };
    let mut acts: Vec<Act> = announce.into_iter().chain(owed).collect();
    for st in crate::hosted::step(now, confirm, clear_n, refresh, true, &firing, &prior) {
        let was = carry.keys.get(&st.key).map(|k| k.phase).unwrap_or_default();
        let row_flaps = carry.keys.get(&st.key).and_then(|k| k.row_flaps);
        let closed = snap.closed_rows.get(&st.key).copied();
        let closed_by_hand =
            closed.is_some_and(|now_at| row_flaps.is_none_or(|raised_at| now_at > raised_at));
        let is_firing = by_key.contains_key(st.key.as_str());
        let write = |k: &crate::state::KeyState| -> Write {
            let f = by_key.get(st.key.as_str());
            Write {
                key: st.key.clone(),
                title: f.map(|f| f.title.clone()).unwrap_or_default(),
                body: crate::hosted::body_at(
                    &st.key,
                    &when(k.first),
                    k.flaps,
                    f.map_or("", |f| f.evidence.as_str()),
                ),
            }
        };
        let ks = match st.trigger {
            // The carried state, not `st.counters`: those already hold the raise's `first` and flap.
            crate::reconcile::Trigger::ConfirmRaise if snap.conditions_unread => {
                next.keys
                    .extend(carry.keys.get(&st.key).map(|k| (st.key.clone(), k.clone())));
                continue;
            }
            // The counters keep this sighting, so misses either side of it do not add up to a clear.
            crate::reconcile::Trigger::Refresh if snap.conditions_unread => {
                from_heimdall(&st.counters, Phase::Firing, row_flaps)
            }
            crate::reconcile::Trigger::ConfirmRaise => {
                let k = st.on_success(now);
                acts.push(act(
                    RAISE,
                    format!("heimdall/{}/raise/{}", st.key, k.flaps),
                    &write(&k),
                    WRITE_DEADLINE_MS,
                )?);
                from_heimdall(&k, Phase::Firing, Some(closed.unwrap_or(0)))
            }
            crate::reconcile::Trigger::ConfirmClear => {
                let k = st.on_success(now);
                acts.push(act(
                    CLEAR,
                    format!("heimdall/{}/clear/{}", st.key, k.flaps),
                    &Clear {
                        key: st.key.clone(),
                        reason: crate::alerts::clear_reason_with(&when(k.first), k.flaps, clear_n),
                    },
                    WRITE_DEADLINE_MS,
                )?);
                from_heimdall(&k, Phase::Cleared, row_flaps)
            }
            crate::reconcile::Trigger::Refresh if closed_by_hand => {
                from_heimdall(&st.on_refresh_skip_closed(now), Phase::Firing, row_flaps)
            }
            crate::reconcile::Trigger::Refresh => {
                let k = st.on_success(now);
                acts.push(act(
                    REFRESH,
                    format!("heimdall/{}/refresh/{}", st.key, k.refreshed),
                    &write(&k),
                    WRITE_DEADLINE_MS,
                )?);
                from_heimdall(&k, Phase::Firing, row_flaps)
            }
            crate::reconcile::Trigger::None => {
                let phase = match (st.counters.state == "firing", is_firing) {
                    (true, true) => Phase::Firing,
                    (true, false) => Phase::Unseen,
                    (false, true) => Phase::Seen,
                    (false, false) => Phase::Quiet,
                };
                from_heimdall(&st.counters, phase, row_flaps)
            }
        };
        if ks.phase == Phase::Quiet && ks.flaps == 0 && was != Phase::Cleared {
            continue;
        }
        next.keys.insert(st.key.clone(), ks);
    }
    Ok((next, acts))
}

/// The carry once the alarms effect has answered with the keys whose clear the broker took.
pub fn alarms_delivered(carry: &Carry, body: &str) -> Result<Carry, String> {
    let cleared: Vec<String> = serde_json::from_str(body).map_err(|e| format!("{ALARMS}: {e}"))?;
    let mut next = carry.clone();
    crate::alarm::delivered(&mut next.alarms, &cleared);
    Ok(next)
}

/// The carry once the broker effect has answered with what it got through.
pub fn broker_done(carry: &Carry, body: &str) -> Result<Carry, String> {
    let done: crate::broker::Done =
        serde_json::from_str(body).map_err(|e| format!("{BROKER}: {e}"))?;
    let mut next = carry.clone();
    next.broker.apply(&done);
    Ok(next)
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEY: &str = "sentinel-stale";
    const NOW_MS: u64 = 10_000_000;

    fn cfg(confirm: &str, clear: &str) -> Cfg {
        [
            ("SPIRA_HEIMDALL_CONFIRM", confirm),
            ("SPIRA_HEIMDALL_CLEAR", clear),
            ("SPIRA_HEIMDALL_REFRESH", "100"),
            ("SPIRA_HEIMDALL_PASS_STALE", "60"),
            ("SPIRA_HEIMDALL_FACTS_SECS", "60"),
            ("SPIRA_HEIMDALL_RED_STREAK", "0"),
            ("SPIRA_HEIMDALL_NOVERDICT_STREAK", "0"),
            ("SPIRA_HEIMDALL_COLD_STREAK", "0"),
        ]
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
    }

    fn stale() -> Snapshot {
        Snapshot {
            db_reachable: true,
            sentinel: TaskStatus {
                armed: true,
                next_due_ms: Some(1_000_000),
                effect_failures: 0,
            },
            ..Default::default()
        }
    }

    fn healthy() -> Snapshot {
        Snapshot {
            db_reachable: true,
            sentinel: TaskStatus {
                armed: true,
                next_due_ms: None,
                effect_failures: 0,
            },
            ..Default::default()
        }
    }

    fn step(c: &Cfg, carry: &Carry, snap: Snapshot, at: u64) -> (Carry, Vec<Act>) {
        decide(c, carry, &snap, at).unwrap()
    }

    fn named<'a>(acts: &'a [Act], name: &str) -> Vec<&'a Act> {
        acts.iter().filter(|a| a.name == name).collect()
    }

    fn restarted(carry: &Carry) -> Carry {
        serde_json::from_str(&serde_json::to_string(carry).unwrap()).unwrap()
    }

    #[test_id(thyyboe)]
    #[test]
    fn a_first_sighting_is_counted_and_raises_nothing() {
        let (next, acts) = step(&cfg("2", "2"), &Carry::default(), stale(), NOW_MS);
        assert_eq!(next.keys[KEY].phase, Phase::Seen);
        assert!(named(&acts, RAISE).is_empty());
    }

    #[test_id(tj221q4)]
    #[test]
    fn a_key_seen_the_confirming_number_of_passes_is_raised_once_with_its_flap_in_the_key() {
        let c = cfg("2", "2");
        let (first, _) = step(&c, &Carry::default(), stale(), NOW_MS);
        let (next, acts) = step(&c, &first, stale(), NOW_MS);
        let raises = named(&acts, RAISE);
        assert_eq!(raises.len(), 1);
        assert_eq!(raises[0].key, "heimdall/sentinel-stale/raise/1");
        assert_eq!(raises[0].deadline_ms, WRITE_DEADLINE_MS);
        assert_eq!(next.keys[KEY].phase, Phase::Firing);
    }

    #[test_id(tx3n0bi)]
    #[test]
    fn the_debounce_confirms_and_clears_on_the_same_sightings_across_a_restart() {
        let c = cfg("3", "2");
        let (one, acts) = step(&c, &Carry::default(), stale(), NOW_MS);
        assert!(named(&acts, RAISE).is_empty());
        let (two, acts) = step(&c, &one, stale(), NOW_MS + 120_000);
        assert!(named(&acts, RAISE).is_empty());
        let reloaded = restarted(&two);
        assert_eq!(reloaded, two);
        let (three, acts) = step(&c, &reloaded, stale(), NOW_MS + 240_000);
        assert_eq!(named(&acts, RAISE).len(), 1);
        assert_eq!(three.keys[KEY].phase, Phase::Firing);

        let (gone, acts) = step(&c, &three, healthy(), NOW_MS + 360_000);
        assert!(named(&acts, CLEAR).is_empty());
        assert_eq!(gone.keys[KEY].phase, Phase::Unseen);
        let (cleared, acts) = step(&c, &restarted(&gone), healthy(), NOW_MS + 480_000);
        assert_eq!(named(&acts, CLEAR).len(), 1);
        assert_eq!(cleared.keys[KEY].phase, Phase::Cleared);
    }

    #[test_id(tqa6050)]
    #[test]
    fn a_firing_key_is_announced_on_the_alarms_before_it_is_raised() {
        let (next, acts) = step(&cfg("2", "2"), &Carry::default(), stale(), NOW_MS);
        let alarms = named(&acts, ALARMS);
        assert_eq!(alarms.len(), 1);
        assert_eq!(alarms[0].key, "heimdall/alarms/10000");
        assert_eq!(alarms[0].deadline_ms, ALARMS_DEADLINE_MS);
        assert!(next.alarms.contains_key(KEY));
    }

    #[test_id(teigy9j)]
    #[test]
    fn a_raised_key_is_rewritten_once_its_refresh_period_has_passed_and_not_before() {
        let c = cfg("1", "2");
        let (raised, _) = step(&c, &Carry::default(), stale(), NOW_MS);
        let (_, inside) = step(&c, &raised, stale(), NOW_MS + 99_000);
        assert!(named(&inside, REFRESH).is_empty());
        let closed = Snapshot {
            alert_rows: vec![KEY.into()],
            ..stale()
        };
        let (_, due) = step(&c, &raised, closed, NOW_MS + 101_000);
        assert_eq!(named(&due, REFRESH).len(), 1);
    }

    #[test_id(tb31hpb)]
    #[test]
    fn an_unreachable_store_gets_no_raise_and_the_fallback_is_written_instead() {
        let down = Snapshot {
            db_reachable: false,
            ..stale()
        };
        let (_, acts) = step(&cfg("2", "2"), &Carry::default(), down, NOW_MS);
        assert!(named(&acts, RAISE).is_empty());
        assert_eq!(named(&acts, FALLBACK).len(), 1);
    }

    #[test_id(tuve1n6)]
    #[test]
    fn a_raise_owed_while_the_store_is_unreachable_with_nothing_to_announce_is_refused() {
        let c = cfg("1", "2");
        let (carry, _) = step(&c, &Carry::default(), stale(), NOW_MS);
        let carry = Carry {
            keys: BTreeMap::new(),
            ..carry
        };
        let down = Snapshot {
            db_reachable: false,
            ..stale()
        };
        let err = decide(&c, &carry, &down, NOW_MS).unwrap_err();
        assert!(err.contains("the store is unreachable"), "{err}");
    }

    #[test_id(t6frlr1)]
    #[test]
    fn a_refused_threshold_names_the_key_the_config_lacks() {
        let mut c = cfg("2", "2");
        c.remove("SPIRA_HEIMDALL_PASS_STALE");
        let err = decide(&c, &Carry::default(), &stale(), NOW_MS).unwrap_err();
        assert!(err.contains("SPIRA_HEIMDALL_PASS_STALE"), "{err}");
    }

    #[test_id(tbfq7iu)]
    #[test]
    fn a_delivered_alarm_clear_leaves_the_carry_without_it() {
        let c = cfg("2", "2");
        let (carry, _) = step(&c, &Carry::default(), stale(), NOW_MS);
        let (carry, acts) = step(&c, &carry, healthy(), NOW_MS + 120_000);
        let owed = named(&acts, ALARMS)[0];
        assert!(carry.alarms[KEY].clearing, "{owed:?}");
        let next = alarms_delivered(&carry, &format!("[\"{KEY}\"]")).unwrap();
        assert!(!next.alarms.contains_key(KEY));
        assert!(alarms_delivered(&carry, "not json").is_err());
    }
    fn raised_key(first: u64, refreshed: Option<u64>) -> Carry {
        Carry {
            keys: BTreeMap::from([(
                KEY.to_string(),
                KeyState {
                    phase: Phase::Firing,
                    seen: 2,
                    first: Some(first),
                    refreshed,
                    row_flaps: Some(0),
                    ..Default::default()
                },
            )]),
            ..Default::default()
        }
    }

    #[test_id(tpw4jl8)]
    #[test]
    fn a_raise_is_held_while_the_condition_list_is_unread() {
        let c = cfg("2", "2");
        let (first, _) = step(&c, &Carry::default(), stale(), NOW_MS);
        let unread = Snapshot {
            conditions_unread: true,
            ..stale()
        };
        let (next, acts) = step(&c, &first, unread, NOW_MS);
        assert!(named(&acts, RAISE).is_empty());
        assert_eq!(next.keys[KEY], first.keys[KEY]);
    }

    #[test_id(tcnsnai)]
    #[test]
    fn a_refresh_skips_a_row_closed_by_hand_after_the_raise_and_keeps_one_that_is_not() {
        let c = cfg("2", "2");
        let carry = raised_key(1_000_000, Some(1_000_000));
        let by_hand = Snapshot {
            closed_rows: BTreeMap::from([(KEY.to_string(), 1)]),
            ..stale()
        };
        let (_, skipped) = step(&c, &carry, by_hand, NOW_MS);
        assert!(named(&skipped, REFRESH).is_empty());
        let same_row = Snapshot {
            closed_rows: BTreeMap::from([(KEY.to_string(), 0)]),
            ..stale()
        };
        let (next, written) = step(&c, &carry, same_row, NOW_MS);
        assert_eq!(named(&written, REFRESH).len(), 1);
        assert_eq!(next.keys[KEY].refreshed, Some(NOW_MS));
    }

    #[test_id(t3oh3l9)]
    #[test]
    fn a_raise_records_the_closed_rows_flap_count_it_was_decided_against() {
        let c = cfg("2", "2");
        let (first, _) = step(&c, &Carry::default(), stale(), NOW_MS);
        let mut snap = stale();
        snap.closed_rows.insert(KEY.into(), 4);
        let (next, _) = step(&c, &first, snap, NOW_MS);
        assert_eq!(next.keys[KEY].row_flaps, Some(4));
    }

    #[test_id(tg40hns)]
    #[test]
    fn a_broker_first_found_down_is_noted_and_owes_nothing_then_a_second_pass_owes_a_raise_and_a_page(
    ) {
        let c = cfg("2", "2");
        let down = Snapshot {
            broker: crate::broker::Reading::Down("refused".into()),
            ..healthy()
        };
        let (noted, acts) = step(&c, &Carry::default(), down.clone(), NOW_MS);
        assert_eq!(noted.broker.down_since, Some(10_000));
        assert!(named(&acts, BROKER).is_empty());
        let (_, acts) = step(&c, &restarted(&noted), down, NOW_MS + 120_000);
        let owed = named(&acts, BROKER);
        assert_eq!(owed.len(), 1);
        assert_eq!(owed[0].deadline_ms, BROKER_DEADLINE_MS);
        assert!(owed[0].input.contains("Raise") && owed[0].input.contains("Page"));
    }

    #[test_id(tks31j9)]
    #[test]
    fn a_broker_outcome_is_applied_to_the_outage_the_carry_holds() {
        let carry = Carry {
            broker: crate::broker::Outage {
                down_since: Some(5),
                paged: false,
                raised: false,
            },
            ..Default::default()
        };
        let done = crate::broker::Done {
            since: Some(5),
            raised: true,
            paged: true,
            ..Default::default()
        };
        let next = broker_done(&carry, &serde_json::to_string(&done).unwrap()).unwrap();
        assert!(next.broker.raised && next.broker.paged);
    }

    #[test_id(t8omi59)]
    #[test]
    fn a_malformed_alarms_or_broker_outcome_is_refused_naming_the_effect() {
        let err = alarms_delivered(&Carry::default(), "nope").unwrap_err();
        assert!(err.starts_with(ALARMS), "{err}");
        let err = broker_done(&Carry::default(), "nope").unwrap_err();
        assert!(err.starts_with(BROKER), "{err}");
    }

    #[test_id(t3kx5iy)]
    #[test]
    fn a_raised_streak_stands_while_the_gate_rows_are_unread() {
        let mut c = cfg("1", "1");
        c.insert("SPIRA_HEIMDALL_RED_STREAK".into(), "2".into());
        let key = "gate-red-streak/planted";
        let row = |bead: &str| serde_json::json!({"bead": bead, "status": "FAIL", "reason": "branch-red", "red_unit": "u", "red_line": "l"});
        let red = Snapshot {
            gate_runs: vec![("planted".into(), vec![row("sp-b"), row("sp-a")])],
            ..healthy()
        };
        let (raised, acts) = step(&c, &Carry::default(), red, NOW_MS);
        assert_eq!(named(&acts, RAISE).len(), 1);
        let held = Snapshot {
            gate_runs_unread: true,
            alert_rows: vec![key.into()],
            ..healthy()
        };
        let (next, acts) = step(&c, &raised, held, NOW_MS + 120_000);
        assert!(named(&acts, CLEAR).is_empty());
        assert_eq!(next.keys[key].phase, Phase::Firing);
    }

    fn without_facts() -> Snapshot {
        Snapshot {
            facts_runs: vec![crate::hosted::FactsRun {
                task: "batcher.local".into(),
                since: 1_000,
                at: Some(1_000),
                turns: 9,
                why: "seq: gone".into(),
            }],
            ..healthy()
        }
    }

    #[test_id(tq4v8zr)]
    #[test]
    fn a_facts_alert_confirms_on_the_configured_sightings_and_clears_when_a_turn_gets_its_facts() {
        let key = "facts-unavailable/batcher.local";
        let c = cfg("2", "2");
        let (carry, acts) = step(&c, &Carry::default(), without_facts(), NOW_MS);
        assert!(named(&acts, RAISE).is_empty());
        assert_eq!(carry.keys[key].phase, Phase::Seen);
        let (carry, acts) = step(&c, &carry, without_facts(), NOW_MS + 120_000);
        let raises = named(&acts, RAISE);
        assert_eq!(raises.len(), 1);
        assert!(
            raises[0].input.contains("batcher.local"),
            "{}",
            raises[0].input
        );
        assert!(carry.alarms.contains_key(key));
        let (carry, acts) = step(&c, &carry, healthy(), NOW_MS + 240_000);
        assert!(named(&acts, CLEAR).is_empty());
        let (carry, acts) = step(&c, &carry, healthy(), NOW_MS + 360_000);
        assert_eq!(named(&acts, CLEAR).len(), 1);
        assert_eq!(carry.keys[key].phase, Phase::Cleared);
    }

    #[test_id(t5s1g3p)]
    #[test]
    fn a_raised_facts_alert_stands_while_scheduler_status_is_unread() {
        let key = "facts-unavailable/batcher.local";
        let c = cfg("1", "1");
        let (raised, acts) = step(&c, &Carry::default(), without_facts(), NOW_MS);
        assert_eq!(named(&acts, RAISE).len(), 1);
        let held = Snapshot {
            facts_unread: true,
            alert_rows: vec![key.into()],
            ..healthy()
        };
        let (next, acts) = step(&c, &raised, held, NOW_MS + 120_000);
        assert!(named(&acts, CLEAR).is_empty());
        assert_eq!(next.keys[key].phase, Phase::Firing);
        assert!(!next.alarms[key].clearing);
    }
}
