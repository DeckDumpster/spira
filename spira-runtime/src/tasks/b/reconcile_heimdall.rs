//! # heimdall.watch — contract
//!
//! Family B of the scheduler consolidation, ported. The sections below are the contract page `wiki/projects/spira/designs/tasks/reconcile-heimdall.md`;
//! its Acceptance section is the test file `tests/it/task_b_reconcile_heimdall.rs`.
//!
//! **Scope (rulings of 2026-11-03, S15).** Only heimdall's in-scheduler checks move here. The
//! outside watch, the one that sees the scheduler itself wedged or absent, is the watchdog
//! watcher on the platform's timer, not this task. So the task reads the sentinel through
//! `scheduler status` and never forks `systemctl`; it does not judge its own scheduler.
//!
//! ## Tick
//!
//! - `Timer`, every 2 min. The unit uses `OnUnitActiveSec=2min`, `OnBootSec=420`, `AccuracySec=30s` and `TimeoutStartSec=60`.
//! - The first tick is at boot + 420 s. No event wakes it. It runs single-flight.
//!
//! ## Observe
//!
//! `heimdall.watch.observe` is a Probe. Its snapshot is [`Snapshot`], each field from the component that owns it:
//!
//! | Field | Source |
//! |---|---|
//! | `sentinel`, `sentinel_unread` | the `sentinel.pass` task's row of `scheduler status` (S13) |
//! | `db_reachable`, `conditions_unread`, `alert_rows`, `closed_rows` | the store's `condition list --owner heimdall` |
//! | `world_halted`, `world_draining` | the run-dir stamps' presence |
//! | `gate_runs`, `gate_runs_unread` | the `Gate/gate` section (`heimdall::gather::gate_runs`) |
//! | `stills` | `$SPIRA_RUN/dwarf/<bead>.still` of each builder whose lease is live |
//! | `broker` | one connect (`heimdall::broker::check`) |
//!
//! The observe writes nothing to the store: whether it takes writes is known from the writes an effect needs.
//!
//! ## Decide
//!
//! `decide(cfg, carry, input, now_ms)` composes two pure functions:
//!
//! - `heimdall::hosted::classify(&readings, &thresholds)`
//! - `heimdall::hosted::step`, which is `heimdall::reconcile::step_keys` with `confirm=2, clear=2, refresh=3600` and its counters saturated
//!
//! With the gate rows unread, `heimdall::streak::hold` keeps a raised streak firing. The raised keys are the listed rows, or, with the list unread too, those the carry holds raised.
//!
//! **Carry** is [`Carry`]: per-key counters ([`KeyState`]), the alarms and the broker outage. It is the journaled `heimdall.watch.state` Emit, written only when it changes.
//!
//! ## Act
//!
//! | Effect | Class | Deadline | Idempotency key | Refuses |
//! |---|---|---|---|---|
//! | `heimdall.watch.raise` → `condition set <key> --type Alert --status True --owner heimdall` | store | 10 s | `heimdall/<key>/raise/<flaps>`, because the store counts flaps | any write while `db_reachable=false` |
//! | `heimdall.watch.clear` → `condition clear <key>` | store | 10 s | `heimdall/<key>/clear/<flaps>` | a key that is not firing (a no-op success) |
//! | `heimdall.watch.refresh` → `condition set` on a firing key after 3600 s | store | 10 s | `heimdall/<key>/refresh/<refreshed>` | a key in `closed_rows` whose row's flaps exceed the `row_flaps` recorded at its raise: that raise landed and the row was closed by hand since |
//! | `heimdall.watch.fallback` → write `$SPIRA_RUN/heimdall.alerts.json` while the store is unreachable (`heimdall::fallback`); the observe removes it | host | 2 s | `heimdall/fallback/<now>` | nothing |
//!
//! A `condition list` that times out is *saturated*, not unreachable (`heimdall::conditions::Failure`): the store stays reachable, `conditions_unread` is set, and a raise or refresh that comes due is held for the next pass whose list answers.
//!
//! | `heimdall.watch.alarms` → retained `alarm/<key>` on the broker, as `heimdall` (`heimdall::alarm`); a memory-only probe, sent on each tick that is not refused while an alarm or an undelivered clear is carried, and republished when its publisher reconnects | host | 10 s | `heimdall/alarms/<now>` | nothing: an unreachable broker is logged and is not the effect's failure |
//!
//! | `heimdall.watch.broker` → `condition set|clear broker-down` and the one operator mail of an outage (`heimdall::broker`), neither through the broker; a memory-only probe, sent while something is owed | host | 30 s | `heimdall/broker/<now>` | nothing: what did not get through is owed again by the next pass |
//!
//! The observe makes one connect to the broker. The outage is carried: the second failed pass running raises and mails, whether or not the store is reachable, and the first pass that connects clears.
//!
//! An alarm follows the sighting, not the debounce: it is set by the first pass that sees the key
//! firing and cleared by the first whose check ran and did not. The topics do not wait for the store: with it
//! unreachable and a raise pending, a pass is refused only when its alarms have nothing new to
//! send; otherwise it sends and carries them, and leaves the debounce counters as they were.
//!
//! ## Silence
//!
//! A tick where nothing is firing and every counter is unchanged emits no store write.
//!
//! The pass's liveness is `scheduler status` (S13); no per-pass file is written.
//!
//! ## Settings
//!
//! [`KEYS`] lists them; all join `Settings::KEYS` (S10).
//!
//! ## Reverse
//!
//! Release rollback restores the unit. With the task in `Observe` mode, raise and clear are shadowed. The observe probe keeps running. Conditions that are already raised stay raised until the task acts again.
//!

use std::collections::BTreeMap;

use runtime::event::EventKindTag;
use serde::{Deserialize, Serialize};

use super::kit::{Act, Cadence, Cfg, Decision, Input, Spec};
pub use heimdall::hosted::Still;

pub const NAME: &str = "heimdall.watch";
pub const STREAM: &str = "task.heimdall.watch";
pub const TICK: EventKindTag = "heimdall.watch.tick";
pub const STATE: EventKindTag = "heimdall.watch.state";

pub const OBSERVE: &str = "heimdall.watch.observe";
pub const RAISE: &str = "heimdall.watch.raise";
pub const CLEAR: &str = "heimdall.watch.clear";
pub const REFRESH: &str = "heimdall.watch.refresh";
pub const FALLBACK: &str = "heimdall.watch.fallback";
pub const ALARMS: &str = "heimdall.watch.alarms";
pub const BROKER: &str = "heimdall.watch.broker";
pub const EFFECTS: &[&str] = &[OBSERVE, RAISE, CLEAR, REFRESH, FALLBACK, ALARMS, BROKER];

pub const CADENCE_KEY: &str = "SPIRA_RUNTIME_HEIMDALL_WATCH_SECS";
/// The in-scheduler checks' keys only. `SPIRA_SYSTEMCTL`, `SPIRA_HEIMDALL_SENTINEL_LOG` and
/// `SPIRA_HEIMDALL_TAIL_BYTES` are not read: the sentinel is a sibling task read through
/// `scheduler status` (S13), and the scheduler itself is watched from outside by the watchdog
/// (S15), not by this task.
/// The scheduler's own control socket, where the observe reads `scheduler status` (S13).
pub const CONTROL_SOCKET_KEY: &str = "SPIRA_RUNTIME_SOCKET";
pub const KEYS: &[&str] = &[
    CADENCE_KEY,
    CONTROL_SOCKET_KEY,
    "SPIRA_RUN",
    "SPIRA_DB",
    "SPIRA_EXPORTER",
    "SPIRA_INSTANCE",
    "SPIRA_TZ",
    "SPIRA_HEIMDALL_CONFIRM",
    "SPIRA_HEIMDALL_CLEAR",
    "SPIRA_HEIMDALL_REFRESH",
    "SPIRA_HEIMDALL_PASS_STALE",
    "SPIRA_HEIMDALL_RED_STREAK",
    "SPIRA_HEIMDALL_NOVERDICT_STREAK",
    "SPIRA_HEIMDALL_COLD_STREAK",
    "SPIRA_HEIMDALL_STILL_SECS",
];

pub const SPEC: Spec = Spec {
    name: NAME,
    stream: STREAM,
    tick: TICK,
    state: STATE,
    probe: OBSERVE,
    probe_deadline_ms: 10_000,
    cadence_key: CADENCE_KEY,
    calendar: false,
    effects: EFFECTS,
    keys: KEYS,
    probe_input_key: Some(CONTROL_SOCKET_KEY),
    jitter_key: None,
};

/// A sibling task as `scheduler status` (S13) reports it.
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
    /// What one connect to the broker found.
    pub broker: heimdall::broker::Reading,
}

/// Per key (T3).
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

/// `state × event → state` per key. A raise while the store is unreachable is refused, naming
/// `unreachable`.
pub const TRANSITIONS: &[(Phase, &str, Phase)] = &[
    (Phase::Quiet, "seen", Phase::Seen),
    (Phase::Seen, "seen:confirm", Phase::Firing),
    (Phase::Seen, "unseen", Phase::Quiet),
    (Phase::Firing, "unseen", Phase::Unseen),
    (Phase::Firing, "refresh:due", Phase::Refreshed),
    (Phase::Refreshed, "seen", Phase::Firing),
    (Phase::Unseen, "seen", Phase::Firing),
    (Phase::Unseen, "unseen:clear", Phase::Cleared),
    (Phase::Cleared, "seen", Phase::Seen),
];

/// `heimdall::state::KeyState`.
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

/// `heimdall::state::State`, journaled only when it changes.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Carry {
    pub first_run: bool,
    pub keys: BTreeMap<String, KeyState>,
    pub probe_id: Option<String>,
    /// What stands on `alarm/<key>`, and the clears the broker has not taken.
    pub alarms: heimdall::alarm::Alarms,
    pub broker: heimdall::broker::Outage,
}

pub struct ReconcileHeimdall {
    pub cadence: Cadence,
    pub cfg: Cfg,
}

/// The sentinel task, as `scheduler status` names it.
pub const SENTINEL_TASK: &str = super::super::a::sentinel_pass::NAME;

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
fn raised(phase: Phase) -> bool {
    matches!(phase, Phase::Firing | Phase::Unseen | Phase::Refreshed)
}

fn to_heimdall(k: &KeyState) -> heimdall::state::KeyState {
    let firing = raised(k.phase);
    heimdall::state::KeyState {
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

fn from_heimdall(h: &heimdall::state::KeyState, phase: Phase, row_flaps: Option<u64>) -> KeyState {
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

/// The readings `heimdall::hosted::classify` takes, from the snapshot.
fn readings(snap: &Snapshot, now: i64) -> heimdall::hosted::Readings {
    heimdall::hosted::Readings {
        now,
        sentinel_armed: snap.sentinel.armed,
        sentinel_next_due: snap.sentinel.next_due_ms.map(|ms| (ms / 1000) as i64),
        world_halted: snap.world_halted,
        world_draining: snap.world_draining,
        gate_runs: snap.gate_runs.clone(),
        stills: snap.stills.clone(),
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

fn act(
    name: &str,
    key: String,
    input: &impl Serialize,
    deadline_ms: u64,
    probe: bool,
) -> Result<Act, String> {
    Ok(Act {
        name: name.into(),
        key,
        input: serde_json::to_string(input).map_err(|e| e.to_string())?,
        deadline_ms,
        probe,
    })
}

/// Longer than a condition write and the page's own deadline together.
pub const BROKER_DEADLINE_MS: u64 = 30_000;

/// Whether the check that decides `key` could not run, so its absence says nothing.
fn unread(snap: &Snapshot, key: &str) -> bool {
    match key {
        "sentinel-stale" => snap.sentinel_unread,
        _ => snap.gate_runs_unread && heimdall::streak::is_streak(key),
    }
}

/// `hosted::classify` then `hosted::step` (`reconcile::step_keys` with its counters saturated).
/// A raise is a journaled effect; a refresh rewrites an alert already raised and goes as a
/// memory-only probe, its time carried. With the store unreachable nothing is written to it:
/// a pass that would raise is refused naming `unreachable`, and any other writes the fallback
/// channel. See Act for what the alarms do meanwhile. A raise that fails or is lost is
/// retried by the next refresh: a closed row reads as closed by hand only once its flaps exceed
/// the key's `row_flaps`, which the store bumps when a raise lands. A key carried with no
/// `row_flaps` cannot be told apart over an older row, and it is skipped. Both writes are decided
/// against the listed rows, so with the list unread (`conditions_unread`) they are held. With the
/// gate rows unread, a raised streak is held: raised as the list says, or as the carry says when
/// the list is unread.
pub fn decide(cfg: &Cfg, carry: &Carry, input: &Input<Snapshot>, now_ms: u64) -> Decision<Carry> {
    let snap = match input {
        Input::Observed(s) => s,
        Input::Outcome {
            effect,
            ok: true,
            body,
        } if effect == ALARMS => {
            let cleared: Vec<String> =
                serde_json::from_str(body).map_err(|e| format!("{ALARMS}: {e}"))?;
            let mut next = carry.clone();
            heimdall::alarm::delivered(&mut next.alarms, &cleared);
            return Ok((next, vec![]));
        }
        Input::Outcome {
            effect,
            ok: true,
            body,
        } if effect == BROKER => {
            let done: heimdall::broker::Done =
                serde_json::from_str(body).map_err(|e| format!("{BROKER}: {e}"))?;
            let mut next = carry.clone();
            next.broker.apply(&done);
            return Ok((next, vec![]));
        }
        Input::Fire | Input::Outcome { .. } | Input::Lost(_) => return Ok((carry.clone(), vec![])),
        Input::Ran(r) => return Err(format!("{NAME}: no unit is expected, got {r:?}")),
    };
    let (confirm, clear_n, refresh) = (
        num(cfg, "SPIRA_HEIMDALL_CONFIRM")?,
        num(cfg, "SPIRA_HEIMDALL_CLEAR")?,
        num(cfg, "SPIRA_HEIMDALL_REFRESH")?,
    );
    let th = heimdall::hosted::Thresholds {
        pass_stale: num(cfg, "SPIRA_HEIMDALL_PASS_STALE")?,
        red_streak: count(cfg, "SPIRA_HEIMDALL_RED_STREAK")?,
        noverdict_streak: count(cfg, "SPIRA_HEIMDALL_NOVERDICT_STREAK")?,
        cold_streak: count(cfg, "SPIRA_HEIMDALL_COLD_STREAK")?,
        still_secs: optional(cfg, "SPIRA_HEIMDALL_STILL_SECS").unwrap_or(i64::MAX),
    };
    let now = (now_ms / 1000) as i64;
    let mut firing = heimdall::hosted::classify(&readings(snap, now), &th);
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
    if snap.gate_runs_unread {
        heimdall::streak::hold(&held, &mut firing);
    } else if th.cold_streak > 0 {
        heimdall::streak::hold_cold(&held, &snap.gate_runs, &mut firing);
    }
    let alarms = heimdall::alarm::step(&carry.alarms, &firing, |key| unread(snap, key), now);
    let announce = (!alarms.is_empty())
        .then(|| {
            act(
                ALARMS,
                format!("heimdall/alarms/{now}"),
                &alarms,
                ALARMS_DEADLINE_MS,
                true,
            )
        })
        .transpose()?;
    let row_firing = snap.alert_rows.iter().any(|k| k == heimdall::broker::KEY);
    let (outage, todos) = heimdall::broker::step(&carry.broker, &snap.broker, row_firing, now);
    let owed = (!todos.is_empty())
        .then(|| {
            act(
                BROKER,
                format!("heimdall/broker/{now}"),
                &todos,
                BROKER_DEADLINE_MS,
                true,
            )
        })
        .transpose()?;
    let prior: BTreeMap<String, heimdall::state::KeyState> = carry
        .keys
        .iter()
        .map(|(k, v)| (k.clone(), to_heimdall(v)))
        .collect();
    if !snap.db_reachable {
        let would = heimdall::hosted::raises(&heimdall::hosted::step(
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
                "{NAME}: the store is unreachable; the raise of {} is refused and waits for it",
                would.join(", ")
            ));
        }
        let mut listed = firing.clone();
        if let (heimdall::broker::Reading::Down(why), Some(since), true) = (
            &snap.broker,
            outage.down_since,
            carry.broker.down_since.is_some(),
        ) {
            listed.push(heimdall::broker::firing(
                &crate::watchers::iso8601(since.max(0) as u64),
                why,
            ));
        }
        let doc = heimdall::fallback::build(now, false, None, &listed);
        let mut acts = vec![act(
            FALLBACK,
            format!("heimdall/fallback/{now}"),
            &doc,
            HOST_DEADLINE_MS,
            true,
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
    let by_key: BTreeMap<&str, &heimdall::classify::Firing> =
        firing.iter().map(|f| (f.key.as_str(), f)).collect();
    let when = |s: i64| crate::watchers::iso8601(s.max(0) as u64);
    let mut next = Carry {
        keys: BTreeMap::new(),
        alarms,
        broker: outage,
        ..carry.clone()
    };
    let mut acts: Vec<Act> = announce.into_iter().chain(owed).collect();
    for st in heimdall::hosted::step(now, confirm, clear_n, refresh, true, &firing, &prior) {
        let was = carry.keys.get(&st.key).map(|k| k.phase).unwrap_or_default();
        let row_flaps = carry.keys.get(&st.key).and_then(|k| k.row_flaps);
        let closed = snap.closed_rows.get(&st.key).copied();
        let closed_by_hand =
            closed.is_some_and(|now_at| row_flaps.is_none_or(|raised_at| now_at > raised_at));
        let is_firing = by_key.contains_key(st.key.as_str());
        let write = |k: &heimdall::state::KeyState| -> Write {
            let f = by_key.get(st.key.as_str());
            Write {
                key: st.key.clone(),
                title: f.map(|f| f.title.clone()).unwrap_or_default(),
                body: heimdall::hosted::body_at(
                    &st.key,
                    &when(k.first),
                    k.flaps,
                    f.map_or("", |f| f.evidence.as_str()),
                ),
            }
        };
        let ks = match st.trigger {
            // The carried state, not `st.counters`: those already hold the raise's `first` and flap.
            heimdall::reconcile::Trigger::ConfirmRaise if snap.conditions_unread => {
                next.keys
                    .extend(carry.keys.get(&st.key).map(|k| (st.key.clone(), k.clone())));
                continue;
            }
            // The counters keep this sighting, so misses either side of it do not add up to a clear.
            heimdall::reconcile::Trigger::Refresh if snap.conditions_unread => {
                from_heimdall(&st.counters, Phase::Firing, row_flaps)
            }
            heimdall::reconcile::Trigger::ConfirmRaise => {
                let k = st.on_success(now);
                acts.push(act(
                    RAISE,
                    format!("heimdall/{}/raise/{}", st.key, k.flaps),
                    &write(&k),
                    WRITE_DEADLINE_MS,
                    false,
                )?);
                from_heimdall(&k, Phase::Firing, Some(closed.unwrap_or(0)))
            }
            heimdall::reconcile::Trigger::ConfirmClear => {
                let k = st.on_success(now);
                acts.push(act(
                    CLEAR,
                    format!("heimdall/{}/clear/{}", st.key, k.flaps),
                    &Clear {
                        key: st.key.clone(),
                        reason: heimdall::alerts::clear_reason_with(
                            &when(k.first),
                            k.flaps,
                            clear_n,
                        ),
                    },
                    WRITE_DEADLINE_MS,
                    false,
                )?);
                from_heimdall(&k, Phase::Cleared, row_flaps)
            }
            heimdall::reconcile::Trigger::Refresh if closed_by_hand => {
                from_heimdall(&st.on_refresh_skip_closed(now), Phase::Firing, row_flaps)
            }
            heimdall::reconcile::Trigger::Refresh => {
                let k = st.on_success(now);
                acts.push(act(
                    REFRESH,
                    format!("heimdall/{}/refresh/{}", st.key, k.refreshed),
                    &write(&k),
                    WRITE_DEADLINE_MS,
                    true,
                )?);
                from_heimdall(&k, Phase::Firing, row_flaps)
            }
            heimdall::reconcile::Trigger::None => {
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

/// The sentinel task's row of a `scheduler status` document. No document or no row is "cannot
/// tell", and nothing is judged stale on it.
pub fn sentinel_status(status: Option<&serde_json::Value>) -> TaskStatus {
    let row = status.and_then(|s| {
        s["tasks"]
            .as_array()?
            .iter()
            .find(|t| t["name"] == SENTINEL_TASK)
    });
    match row {
        Some(t) => TaskStatus {
            armed: t["mode"] == "act",
            next_due_ms: t["next_due_at"].as_u64(),
            effect_failures: u64::from(t["last_outcome"] == "failed"),
        },
        None => TaskStatus {
            armed: true,
            next_due_ms: None,
            effect_failures: 0,
        },
    }
}

/// The still files of builders whose lease is live; a file left by a dead dwarf is not read.
pub fn stills(run_dir: &std::path::Path) -> Vec<Still> {
    let Ok(rd) = std::fs::read_dir(run_dir.join("dwarf")) else {
        return vec![];
    };
    let mut out: Vec<Still> = rd
        .flatten()
        .filter_map(|e| {
            let path = e.path();
            let bead = path
                .file_name()?
                .to_str()?
                .strip_suffix(".still")?
                .to_string();
            let doc: serde_json::Value =
                serde_json::from_str(&std::fs::read_to_string(&path).ok()?).ok()?;
            let since = doc["since"].as_i64()?;
            hel::reap::holder_alive(run_dir, &bead).then(|| Still {
                bead,
                command: doc["command"].as_str().unwrap_or_default().to_string(),
                since,
                command_secs: doc["command_secs"].as_i64().unwrap_or(0),
            })
        })
        .collect();
    out.sort_by(|a, b| a.bead.cmp(&b.bead));
    out
}

/// The observe probe: the sentinel task from `scheduler status` on `control`, the store's heimdall conditions, the run dir's halt and drain
/// stamps. It writes nothing to the store. A store that answers removes a fallback file left by
/// an outage.
pub fn observe(
    lc: &spira_store::lc_call::LcClient,
    run_dir: &std::path::Path,
    control: &str,
    broker: &heimdall::broker::Bus,
) -> Result<String, String> {
    use heimdall::conditions::{Conditions, Failure, LcConditions};
    let status: Option<serde_json::Value> =
        runtime::socket::lc_call(std::path::Path::new(control), &["scheduler", "status"])
            .ok()
            .and_then(|t| serde_json::from_str(&t).ok());
    let task = |name: &str| {
        status.as_ref().and_then(|s| {
            s["tasks"]
                .as_array()?
                .iter()
                .find(|t| t["name"] == name)
                .cloned()
        })
    };
    let sentinel = sentinel_status(status.as_ref());
    let sentinel_unread = task(SENTINEL_TASK).is_none();
    let ops = LcConditions { client: lc.clone() };
    let (db_reachable, conditions_unread, alert_rows, closed_rows) = match ops.list() {
        Ok(rows) => {
            let (firing, closed): (Vec<_>, Vec<_>) = rows.into_iter().partition(|c| c.firing());
            (
                true,
                false,
                firing.into_iter().map(|c| c.key).collect(),
                closed.into_iter().map(|c| (c.key, c.flaps)).collect(),
            )
        }
        Err(Failure::Saturated) => (true, true, vec![], BTreeMap::new()),
        Err(Failure::Other) => (false, false, vec![], BTreeMap::new()),
    };
    if db_reachable {
        heimdall::fallback::remove(&run_dir.join("heimdall.alerts.json"));
    }
    let gate_runs = heimdall::gather::gate_runs(lc);
    let snap = Snapshot {
        sentinel,
        db_reachable,
        conditions_unread,
        alert_rows,
        closed_rows,
        world_halted: run_dir.join("world.halted").exists(),
        world_draining: run_dir.join("world.draining").exists(),
        gate_runs: gate_runs.clone().unwrap_or_default(),
        gate_runs_unread: gate_runs.is_none(),
        sentinel_unread,
        stills: stills(run_dir),
        broker: heimdall::broker::check(broker),
    };
    serde_json::to_string(&snap).map_err(|e| e.to_string())
}

/// The runner of [`BROKER`]: what a down or returned broker owes the store and the operator.
/// `page_env` is the operator's mail environment.
pub fn broker(
    lc: &spira_store::lc_call::LcClient,
    page_env: Result<mail::env::Env, String>,
    input: &str,
) -> Result<String, String> {
    let todos: Vec<heimdall::broker::Todo> =
        serde_json::from_str(input).map_err(|e| e.to_string())?;
    let page_env = page_env.map(heimdall::broker::pager_env);
    let pager =
        |subject: &str, body: String| heimdall::broker::send_page(page_env.clone(), subject, body);
    let done = heimdall::broker::perform(&todos, &ops(lc), &pager, &|at| {
        crate::watchers::iso8601(at.max(0) as u64)
    });
    done.errors.iter().for_each(|e| eprintln!("{NAME}: {e}"));
    serde_json::to_string(&done).map_err(|e| e.to_string())
}

fn ops(lc: &spira_store::lc_call::LcClient) -> heimdall::conditions::LcConditions {
    heimdall::conditions::LcConditions { client: lc.clone() }
}

/// The runner of [`RAISE`] and [`REFRESH`]: `condition set <key> --status True`.
pub fn raise(lc: &spira_store::lc_call::LcClient, input: &str) -> Result<String, String> {
    let w: Write = serde_json::from_str(input).map_err(|e| e.to_string())?;
    heimdall::alerts::alert_write(&ops(lc), &w.key, &w.title, &w.body)
        .map_err(|f| format!("{}: {f:?}", w.key))
}

/// The runner of [`CLEAR`]: `condition clear <key>`; nothing firing is success.
pub fn clear(lc: &spira_store::lc_call::LcClient, input: &str) -> Result<String, String> {
    use heimdall::conditions::Conditions;
    let c: Clear = serde_json::from_str(input).map_err(|e| e.to_string())?;
    ops(lc)
        .clear(&c.key, "Cleared", &c.reason)
        .map(|()| c.key.clone())
        .map_err(|f| format!("{}: {f:?}", c.key))
}

/// The runner of [`FALLBACK`]: the fallback document, written whole.
pub fn fallback(run_dir: &std::path::Path, input: &str) -> Result<String, String> {
    let doc: serde_json::Value = serde_json::from_str(input).map_err(|e| e.to_string())?;
    heimdall::fallback::write(&run_dir.join("heimdall.alerts.json"), &doc)
        .map(|()| "written".into())
        .map_err(|e| e.to_string())
}

const ROW_PARTS: &[runtime::rows::Part] = &[
    runtime::rows::Part::Field("broker"),
    runtime::rows::Part::Map {
        name: "keys",
        drop: &[],
    },
    runtime::rows::Part::Map {
        name: "alarms",
        drop: &[],
    },
];

/// What an observe showed that is owed at a time, the earliest of: a debounce still counting
/// passes, a broker outage unsettled, each time threshold the readings
/// would cross (sentinel overdue, builder still), and a raised key's refresh.
fn due_on(cfg: &Cfg, carry: &Carry, input: &Input<Snapshot>, now_ms: u64) -> Option<u64> {
    let Input::Observed(snap) = input else {
        return None;
    };
    let cadence_ms = cfg
        .get(CADENCE_KEY)
        .and_then(|v| v.trim().parse::<u64>().ok())?
        * 1000;
    let secs = |key: &str| optional(cfg, key).map(|v| v.max(0) as u64);
    let at_s = |s: u64| s.saturating_add(1) * 1000;
    let mut due = vec![];
    let counting = carry
        .keys
        .values()
        .any(|k| matches!(k.phase, Phase::Seen | Phase::Unseen));
    let broker_owed = snap.broker != heimdall::broker::Reading::Unchecked
        && (carry.broker.down_since.is_some() || carry.broker.raised);
    if counting || broker_owed {
        due.push(now_ms + cadence_ms);
    }
    if !snap.world_halted && !snap.world_draining {
        if let (true, Some(next), Some(stale)) = (
            snap.sentinel.armed,
            snap.sentinel.next_due_ms,
            secs("SPIRA_HEIMDALL_PASS_STALE"),
        ) {
            due.push(at_s(next / 1000 + stale));
        }
        for still in &snap.stills {
            due.extend(
                secs("SPIRA_HEIMDALL_STILL_SECS")
                    .map(|limit| at_s((still.since.max(0) as u64) + limit)),
            );
        }
    }
    if let Some(refresh) = secs("SPIRA_HEIMDALL_REFRESH") {
        due.extend(
            carry
                .keys
                .values()
                .filter(|k| raised(k.phase))
                .filter_map(|k| k.refreshed.or(k.first))
                .map(|at| at / 1000 + refresh)
                .map(at_s),
        );
    }
    due.into_iter().filter(|at| *at > now_ms).min()
}

super::hosted!(
    ReconcileHeimdall,
    extra = {
        const RETRY_REFUSED: bool = true;
        fn due_on(cfg: &Cfg, carry: &Carry, input: &Input<Snapshot>, now_ms: u64) -> Option<u64> {
            due_on(cfg, carry, input, now_ms)
        }
    },
    failure = super::kit::plain_failure
);

/// A firing alarm is retained on `alarm/<key>`.
pub fn declared() -> Vec<crate::compose::Declared> {
    use crate::compose::{Declared, Delivery};
    let drive = |hosted: &crate::compose::Hosted, _: &crate::compose::Drive| {
        let alarms: heimdall::alarm::Alarms = [(
            "probe".to_string(),
            heimdall::alarm::Raised {
                since: 1,
                text: "probe".into(),
                clearing: false,
            },
        )]
        .into();
        hosted
            .run(
                ALARMS,
                &serde_json::to_string(&alarms).map_err(|e| e.to_string())?,
            )
            .map(|_| ())
    };
    vec![Declared {
        delivers: Delivery::Topic {
            family: "alarm/<key>",
            sample: "alarm/probe",
        },
        drive,
    }]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tasks::b::kit::testing::{fired_at, rig_by_wake};

    const SET: &[(&str, &str)] = &[
        (CADENCE_KEY, "60"),
        ("SPIRA_HEIMDALL_CONFIRM", "2"),
        ("SPIRA_HEIMDALL_CLEAR", "2"),
        ("SPIRA_HEIMDALL_REFRESH", "3600"),
        ("SPIRA_HEIMDALL_PASS_STALE", "600"),
        ("SPIRA_HEIMDALL_STILL_SECS", "300"),
        ("SPIRA_HEIMDALL_COLD_STREAK", "8"),
        ("SPIRA_HEIMDALL_RED_STREAK", "4"),
        ("SPIRA_HEIMDALL_NOVERDICT_STREAK", "4"),
    ];

    fn cfg() -> Cfg {
        SET.iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    fn snap(json: &str) -> Snapshot {
        serde_json::from_str(json).unwrap()
    }

    fn due(snap: Snapshot, now_ms: u64) -> Option<u64> {
        due_on(&cfg(), &Carry::default(), &Input::Observed(snap), now_ms)
    }

    #[test_id(theqftp)]
    #[test]
    fn an_unset_or_unreadable_streak_length_refuses_the_pass_naming_the_key() {
        let seen = Input::Observed(snap(r#"{"db_reachable":true}"#));
        for key in [
            "SPIRA_HEIMDALL_RED_STREAK",
            "SPIRA_HEIMDALL_NOVERDICT_STREAK",
            "SPIRA_HEIMDALL_COLD_STREAK",
        ] {
            let pass = |value: Option<&str>| {
                let mut cfg = cfg();
                match value {
                    Some(v) => cfg.insert(key.into(), v.into()),
                    None => cfg.remove(key),
                };
                decide(&cfg, &Carry::default(), &seen, 5_000).map(|_| ())
            };
            for bad in [None, Some(""), Some("eight"), Some("-1")] {
                let err = pass(bad).unwrap_err();
                assert!(err.contains(key), "{key} {bad:?}: {err}");
            }
            assert_eq!(pass(Some("0")), Ok(()), "{key}");
        }
    }

    #[test_id(tk33ux3)]
    #[test]
    fn a_raised_cold_streak_outlives_its_rows_and_clears_at_a_warm_gate() {
        const KEY: &str = "gate-cold-streak/spira";
        let seen = |gate_runs: &str| {
            Input::Observed(snap(&format!(
                r#"{{"db_reachable":true,"sentinel":{{"armed":true}},"alert_rows":["{KEY}"],"gate_runs":{gate_runs}}}"#
            )))
        };
        let clears_with = |cfg: &Cfg, input: &Input<Snapshot>| {
            let mut carry = Carry {
                keys: BTreeMap::from([(
                    KEY.to_string(),
                    KeyState {
                        phase: Phase::Firing,
                        seen: 2,
                        first: Some(1_000),
                        refreshed: Some(1_000),
                        ..KeyState::default()
                    },
                )]),
                ..Carry::default()
            };
            let mut cleared = 0;
            for now_ms in [60_000, 120_000, 180_000] {
                let (next, acts) = decide(cfg, &carry, input, now_ms).unwrap();
                cleared += acts.iter().filter(|a| a.name == CLEAR).count();
                carry = next;
            }
            cleared
        };
        let clears = |input: &Input<Snapshot>| clears_with(&cfg(), input);
        assert_eq!(clears(&seen("[]")), 0);
        assert_eq!(
            clears(&seen(r#"[["spira",[{"build_dir":"warm from abc"}]]]"#)),
            1
        );
        let rows_unread = r#"{"db_reachable":true,"sentinel":{"armed":true},"gate_runs_unread":true,"alert_rows":["gate-cold-streak/spira"]}"#;
        assert_eq!(clears(&Input::Observed(snap(rows_unread))), 0);
        let list_unread =
            r#"{"db_reachable":true,"sentinel":{"armed":true},"conditions_unread":true}"#;
        assert_eq!(clears(&Input::Observed(snap(list_unread))), 0);
        let mut off = cfg();
        off.insert("SPIRA_HEIMDALL_COLD_STREAK".into(), "0".into());
        assert_eq!(clears_with(&off, &seen("[]")), 1);
    }

    #[test_id(ta48q80)]
    #[test]
    fn a_condition_seen_once_is_confirmed_at_first_sight_plus_a_cadence_with_no_tick_between() {
        let answer = r#"{"db_reachable":true}"#;
        let mut rig = rig_by_wake::<ReconcileHeimdall>(SET, move |_| Ok(answer.into()));
        rig.advance(59_999).unwrap();
        assert_eq!(fired_at::<ReconcileHeimdall>(&rig), [0]);
        rig.advance(1).unwrap();
        assert_eq!(
            fired_at::<ReconcileHeimdall>(&rig),
            [0, 60_000],
            "the second sighting confirmed it"
        );
        rig.advance(3_660_999 - 60_000).unwrap();
        assert_eq!(
            fired_at::<ReconcileHeimdall>(&rig),
            [0, 60_000],
            "a raised condition owes nothing before its refresh"
        );
        rig.advance(2).unwrap();
        assert_eq!(
            fired_at::<ReconcileHeimdall>(&rig),
            [0, 60_000, 3_661_000],
            "the refresh came an interval after the raise"
        );
    }

    #[test_id(tx4bvca)]
    #[test]
    fn an_extra_wake_inside_the_cadence_adds_no_pass_to_the_debounce() {
        let answer = r#"{"db_reachable":true}"#;
        let mut rig = rig_by_wake::<ReconcileHeimdall>(SET, move |_| Ok(answer.into()));
        rig.advance(10_000).unwrap();
        crate::tasks::b::kit::testing::store_moved(&mut rig, 5, "conditions/x");
        rig.advance(49_999).unwrap();
        assert_eq!(
            fired_at::<ReconcileHeimdall>(&rig),
            [0],
            "the wake waits out the cadence, so two sightings are a cadence apart at least"
        );
        rig.advance(1).unwrap();
        assert_eq!(fired_at::<ReconcileHeimdall>(&rig), [0, 60_000]);
    }

    #[test_id(t26h5ai)]
    #[test]
    fn each_time_threshold_runs_the_observe_at_its_second_through_the_rig() {
        for (snapshot, at_ms) in [
            (
                r#"{"db_reachable":true,"sentinel":{"armed":true,"next_due_ms":100000}}"#,
                701_000,
            ),
            (
                r#"{"db_reachable":true,"sentinel":{"armed":true},"stills":[{"bead":"sp-x","command":"c","since":100,"command_secs":9}]}"#,
                401_000,
            ),
        ] {
            let mut rig = rig_by_wake::<ReconcileHeimdall>(SET, move |_| Ok(snapshot.into()));
            rig.advance(at_ms - 1).unwrap();
            assert_eq!(fired_at::<ReconcileHeimdall>(&rig), [0], "{snapshot}");
            rig.advance(1).unwrap();
            assert_eq!(
                fired_at::<ReconcileHeimdall>(&rig).get(1),
                Some(&at_ms),
                "{snapshot}"
            );
        }
    }

    #[test_id(tjwz46y)]
    #[test]
    fn the_sentinel_and_a_still_builder_each_arm_the_second_they_would_cross_their_bound() {
        let overdue =
            snap(r#"{"db_reachable":true,"sentinel":{"armed":true,"next_due_ms":1000000}}"#);
        assert_eq!(due(overdue, 1_000), Some((1_000 + 600 + 1) * 1_000));
        let still = snap(
            r#"{"db_reachable":true,"stills":[{"bead":"sp-x","command":"c","since":500,"command_secs":9}]}"#,
        );
        assert_eq!(due(still, 1_000), Some((500 + 300 + 1) * 1_000));
        let halted = snap(
            r#"{"db_reachable":true,"world_halted":true,"sentinel":{"armed":true,"next_due_ms":1000000}}"#,
        );
        assert_eq!(
            due(halted, 1_000),
            None,
            "a halted world judges no sentinel"
        );
    }

    #[test_id(tvuci46)]
    #[test]
    fn a_debounce_still_counting_and_an_unsettled_broker_outage_are_asked_again_a_cadence_later() {
        assert_eq!(
            due(snap(r#"{"db_reachable":false}"#), 5_000),
            None,
            "an unreachable store with nothing owed arms nothing"
        );
        let counting = Carry {
            keys: BTreeMap::from([(
                "k".to_string(),
                KeyState {
                    phase: Phase::Seen,
                    ..KeyState::default()
                },
            )]),
            ..Carry::default()
        };
        assert_eq!(
            due_on(
                &cfg(),
                &counting,
                &Input::Observed(snap(r#"{"db_reachable":false}"#)),
                5_000
            ),
            Some(65_000)
        );
        let down = Carry {
            broker: heimdall::broker::Outage {
                down_since: Some(1),
                ..Default::default()
            },
            ..Carry::default()
        };
        let seen = Input::Observed(snap(r#"{"db_reachable":true,"broker":{"Down":"x"}}"#));
        assert_eq!(due_on(&cfg(), &down, &seen, 5_000), Some(65_000));
        assert_eq!(due(snap(r#"{"db_reachable":true}"#), 5_000), None);
    }
}
