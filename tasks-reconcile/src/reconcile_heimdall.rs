//! # heimdall.watch — contract
//!
//! Family B of the scheduler consolidation, ported. The sections below are the contract page `wiki/projects/spira/designs/tasks/reconcile-heimdall.md`.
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

pub use heimdall::hosted::Still;
use task_kernel::kit::{Act, Cadence, Cfg, Decision, Input, Spec};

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
pub const SENTINEL_TASK: &str = task_kernel::answers::SENTINEL_PASS;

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
                &reconciler_engine::clock::iso_of(since.max(0) as u64),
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
    let when = |s: i64| reconciler_engine::clock::iso_of(s.max(0) as u64);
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
        reconciler_engine::clock::iso_of(at.max(0) as u64)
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

task_kernel::hosted!(
    ReconcileHeimdall,
    extra = {
        const RETRY_REFUSED: bool = true;
        fn due_on(cfg: &Cfg, carry: &Carry, input: &Input<Snapshot>, now_ms: u64) -> Option<u64> {
            due_on(cfg, carry, input, now_ms)
        }
    },
    failure = task_kernel::kit::plain_failure
);

// ---- the task's row ----

/// What this task needs of the host beyond the group's `Host`.
pub trait Needs: 'static {
    fn mail(&self) -> Option<&mail::env::Env>;
    fn broker(&self) -> &heimdall::broker::Bus;
    /// Puts `alarm/<key>` on the broker, answering the keys whose clear it took.
    fn heimdall_alarms(&self, input: &str) -> Result<String, String>;
}

/// This task's row for a host whose settings are `S` and whose effects are `E`.
pub struct Row<S, E>(std::marker::PhantomData<(S, E)>);

impl<S: task_kernel::Settings + 'static, E: crate::Host + Needs> Row<S, E> {
    pub const TASK: task_kernel::Task<S, E> = task_kernel::Task {
        name: NAME,
        reads: task_kernel::Reads::Only(&["conditions/", "telemetry/sections/"]),
        plane: runtime::Plane::Work,
        signal: &[],
        boot: ReconcileHeimdall::boot,
        cadence_ms: task_kernel::kit::cadence_ms::<ReconcileHeimdall, S>,
        files: files,
        units: |_| vec![],
        forge: &[],
        topics: task_kernel::topics::HEARS_WORLD,
        period: None,
        effects: EFFECTS,
        runners: &[
            (OBSERVE, |e, _, s| {
                observe(&crate::lc(e), e.run_dir(), &s.input, e.broker())
            }),
            (RAISE, |e, _, s| raise(&crate::lc(e), &s.input)),
            (CLEAR, |e, _, s| clear(&crate::lc(e), &s.input)),
            (REFRESH, |e, _, s| raise(&crate::lc(e), &s.input)),
            (FALLBACK, |e, _, s| fallback(e.run_dir(), &s.input)),
            (ALARMS, |e, _, s| e.heimdall_alarms(&s.input)),
            (BROKER, |e, _, s| {
                broker(
                    &crate::lc(e),
                    e.mail()
                        .cloned()
                        .ok_or_else(|| "no mail environment configured".into()),
                    &s.input,
                )
            }),
        ],
        keys: &[KEYS],
        wake: task_kernel::wake::keep,
        build: task_kernel::kit::build::<ReconcileHeimdall, S>,
    };
}

#[cfg(test)]
impl Needs for crate::tests::Nowhere {
    fn mail(&self) -> Option<&mail::env::Env> {
        None
    }
    fn broker(&self) -> &heimdall::broker::Bus {
        unreachable!()
    }
    fn heimdall_alarms(&self, _: &str) -> Result<String, String> {
        unreachable!()
    }
}

/// The class each of this task's effects runs under.
pub const CLASSES: &[(&str, runtime::pools::EffectClass)] = &[
    ("heimdall.watch.alarms", runtime::pools::EffectClass::Host),
    ("heimdall.watch.broker", runtime::pools::EffectClass::Host),
    ("heimdall.watch.clear", runtime::pools::EffectClass::Store),
    ("heimdall.watch.fallback", runtime::pools::EffectClass::Host),
    ("heimdall.watch.observe", runtime::pools::EffectClass::Store),
    ("heimdall.watch.raise", runtime::pools::EffectClass::Store),
    ("heimdall.watch.refresh", runtime::pools::EffectClass::Store),
];

pub(crate) fn files(s: &impl task_kernel::Settings) -> Vec<std::path::PathBuf> {
    vec![s.run_dir().join("dwarf")]
}

#[cfg(test)]
mod tests {
    use super::*;
    use heimdall::broker::{Done, Outage, Reading};
    use serde_json::json;

    const KEY: &str = "sentinel-stale";
    const NOW_MS: u64 = 10_000_000;

    fn cfg() -> Cfg {
        [
            (CADENCE_KEY, "30"),
            ("SPIRA_HEIMDALL_CONFIRM", "2"),
            ("SPIRA_HEIMDALL_CLEAR", "2"),
            ("SPIRA_HEIMDALL_REFRESH", "100"),
            ("SPIRA_HEIMDALL_PASS_STALE", "60"),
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
            conditions_unread: false,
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

    fn observed(snap: Snapshot) -> Input<Snapshot> {
        Input::Observed(snap)
    }

    fn run(carry: &Carry, snap: Snapshot) -> (Carry, Vec<Act>) {
        decide(&cfg(), carry, &observed(snap), NOW_MS).unwrap()
    }

    fn named<'a>(acts: &'a [Act], name: &str) -> Vec<&'a Act> {
        acts.iter().filter(|a| a.name == name).collect()
    }

    fn firing_key(first: u64, refreshed: Option<u64>) -> KeyState {
        KeyState {
            phase: Phase::Firing,
            seen: 2,
            first: Some(first),
            refreshed,
            row_flaps: Some(0),
            ..Default::default()
        }
    }

    fn carrying(k: KeyState) -> Carry {
        Carry {
            keys: BTreeMap::from([(KEY.to_string(), k)]),
            ..Default::default()
        }
    }

    fn act(name: &str) -> Act {
        Act {
            name: name.into(),
            input: String::new(),
            deadline_ms: 0,
            key: String::new(),
            probe: false,
        }
    }

    #[test_id(tlx3rxc)]
    #[test]
    fn a_first_sighting_is_counted_and_raises_nothing() {
        let (next, acts) = run(&Carry::default(), stale());
        assert_eq!(next.keys[KEY].phase, Phase::Seen);
        assert!(named(&acts, RAISE).is_empty());
    }

    #[test_id(tk2jqjy)]
    #[test]
    fn a_firing_key_is_announced_on_the_alarms_as_a_memory_only_probe() {
        let (next, acts) = run(&Carry::default(), stale());
        let alarms = named(&acts, ALARMS);
        assert_eq!(alarms.len(), 1);
        assert!(alarms[0].probe);
        assert_eq!(alarms[0].key, "heimdall/alarms/10000");
        assert_eq!(alarms[0].deadline_ms, ALARMS_DEADLINE_MS);
        assert!(next.alarms.contains_key(KEY));
    }

    #[test_id(tu096ah)]
    #[test]
    fn a_key_seen_the_confirming_number_of_passes_is_raised_once_with_its_flap_in_the_key() {
        let (first, _) = run(&Carry::default(), stale());
        let (next, acts) = run(&first, stale());
        let raises = named(&acts, RAISE);
        assert_eq!(raises.len(), 1);
        assert_eq!(raises[0].key, "heimdall/sentinel-stale/raise/1");
        assert_eq!(raises[0].deadline_ms, WRITE_DEADLINE_MS);
        assert!(!raises[0].probe);
        let write: Write = serde_json::from_str(&raises[0].input).unwrap();
        assert_eq!(write.key, KEY);
        assert!(write.title.contains("sentinel"), "{}", write.title);
        assert_eq!(next.keys[KEY].phase, Phase::Firing);
        assert_eq!(next.keys[KEY].flaps, 1);
    }

    #[test_id(tnn66bq)]
    #[test]
    fn a_raise_records_the_closed_rows_flap_count_it_was_decided_against() {
        let (first, _) = run(&Carry::default(), stale());
        let mut snap = stale();
        snap.closed_rows.insert(KEY.into(), 4);
        let (next, _) = run(&first, snap);
        assert_eq!(next.keys[KEY].row_flaps, Some(4));
    }

    #[test_id(t0jpgxk)]
    #[test]
    fn a_raise_is_held_while_the_condition_list_is_unread() {
        let (first, _) = run(&Carry::default(), stale());
        let mut snap = stale();
        snap.conditions_unread = true;
        let (next, acts) = run(&first, snap);
        assert!(named(&acts, RAISE).is_empty());
        assert_eq!(next.keys[KEY], first.keys[KEY]);
    }

    #[test_id(to85edz)]
    #[test]
    fn a_raised_key_is_rewritten_by_a_memory_only_refresh_once_its_period_has_passed() {
        let carry = carrying(firing_key(1_000_000, Some(1_000_000)));
        let (next, acts) = run(&carry, stale());
        let refreshes = named(&acts, REFRESH);
        assert_eq!(refreshes.len(), 1);
        assert!(refreshes[0].probe);
        assert_eq!(refreshes[0].key, "heimdall/sentinel-stale/refresh/10000");
        assert_eq!(next.keys[KEY].refreshed, Some(NOW_MS));
        assert_eq!(next.keys[KEY].phase, Phase::Firing);
    }

    #[test_id(thwylts)]
    #[test]
    fn a_raised_key_inside_its_refresh_period_is_not_rewritten() {
        let carry = carrying(firing_key(9_990_000, Some(9_990_000)));
        let (_, acts) = run(&carry, stale());
        assert!(named(&acts, REFRESH).is_empty());
    }

    #[test_id(tc8kov0)]
    #[test]
    fn a_refresh_skips_a_row_closed_by_hand_after_the_raise() {
        let carry = carrying(firing_key(1_000_000, Some(1_000_000)));
        let mut snap = stale();
        snap.closed_rows.insert(KEY.into(), 3);
        let (next, acts) = run(&carry, snap);
        assert!(named(&acts, REFRESH).is_empty());
        assert_eq!(next.keys[KEY].phase, Phase::Firing);
    }

    #[test_id(t6ystn6)]
    #[test]
    fn a_closed_row_no_newer_than_the_raise_is_not_closed_by_hand() {
        let carry = carrying(firing_key(1_000_000, Some(1_000_000)));
        let mut snap = stale();
        snap.closed_rows.insert(KEY.into(), 0);
        let (_, acts) = run(&carry, snap);
        assert_eq!(named(&acts, REFRESH).len(), 1);
    }

    #[test_id(tujyjpr)]
    #[test]
    fn a_refresh_with_the_condition_list_unread_writes_nothing_and_keeps_the_sighting() {
        let carry = carrying(firing_key(1_000_000, Some(1_000_000)));
        let mut snap = stale();
        snap.conditions_unread = true;
        let (next, acts) = run(&carry, snap);
        assert!(named(&acts, REFRESH).is_empty());
        assert_eq!(next.keys[KEY].phase, Phase::Firing);
    }

    #[test_id(tg3ka2p)]
    #[test]
    fn a_raised_key_that_stops_firing_is_counted_unseen_then_cleared() {
        let carry = carrying(firing_key(9_990_000, Some(9_990_000)));
        let (once, acts) = run(&carry, healthy());
        assert!(named(&acts, CLEAR).is_empty());
        assert_eq!(once.keys[KEY].phase, Phase::Unseen);
        let (twice, acts) = run(&once, healthy());
        let clears = named(&acts, CLEAR);
        assert_eq!(clears.len(), 1);
        assert_eq!(clears[0].key, "heimdall/sentinel-stale/clear/0");
        assert!(!clears[0].probe);
        let clear: Clear = serde_json::from_str(&clears[0].input).unwrap();
        assert_eq!(clear.key, KEY);
        assert_eq!(twice.keys[KEY].phase, Phase::Cleared);
    }

    #[test_id(tsk1jry)]
    #[test]
    fn a_quiet_key_with_no_history_is_not_carried() {
        let (next, acts) = run(&Carry::default(), healthy());
        assert!(next.keys.is_empty());
        assert!(named(&acts, RAISE).is_empty());
    }

    #[test_id(t0p3g6x)]
    #[test]
    fn an_unreachable_store_gets_no_raise_and_the_fallback_channel_is_written_instead() {
        let mut snap = stale();
        snap.db_reachable = false;
        let (next, acts) = run(&Carry::default(), snap);
        let fallback = named(&acts, FALLBACK);
        assert_eq!(fallback.len(), 1);
        assert!(fallback[0].probe);
        assert_eq!(fallback[0].deadline_ms, HOST_DEADLINE_MS);
        assert!(named(&acts, RAISE).is_empty());
        assert!(next.keys.is_empty());
    }

    #[test_id(thiiu10)]
    #[test]
    fn a_raise_owed_while_the_store_is_unreachable_announces_the_alarm_and_waits() {
        let (first, _) = run(&Carry::default(), stale());
        let mut snap = stale();
        snap.db_reachable = false;
        let mut carry = first.clone();
        carry.alarms.clear();
        let (next, acts) = run(&carry, snap);
        assert_eq!(named(&acts, ALARMS).len(), 1);
        assert!(named(&acts, RAISE).is_empty());
        assert_eq!(next.keys, carry.keys);
    }

    #[test_id(thzcb8v)]
    #[test]
    fn a_raise_owed_while_the_store_is_unreachable_with_nothing_to_announce_is_refused() {
        let (first, _) = run(&Carry::default(), stale());
        let mut snap = stale();
        snap.db_reachable = false;
        let err = decide(&cfg(), &first, &observed(snap), NOW_MS).unwrap_err();
        assert!(err.contains("the store is unreachable"), "{err}");
        assert!(err.contains(KEY), "{err}");
    }

    #[test_id(tjg6k49)]
    #[test]
    fn a_broker_that_has_been_down_a_pass_owes_a_raise_and_a_page() {
        let mut carry = Carry::default();
        carry.broker.down_since = Some(1);
        let mut snap = healthy();
        snap.broker = Reading::Down("refused".into());
        let (_, acts) = run(&carry, snap);
        let owed = named(&acts, BROKER);
        assert_eq!(owed.len(), 1);
        assert!(owed[0].probe);
        assert_eq!(owed[0].key, "heimdall/broker/10000");
        assert_eq!(owed[0].deadline_ms, BROKER_DEADLINE_MS);
        assert!(owed[0].input.contains("Raise") && owed[0].input.contains("Page"));
    }

    #[test_id(tg9nnae)]
    #[test]
    fn a_broker_first_found_down_is_noted_in_the_carry_and_owes_nothing_yet() {
        let mut snap = healthy();
        snap.broker = Reading::Down("refused".into());
        let (next, acts) = run(&Carry::default(), snap);
        assert_eq!(next.broker.down_since, Some(10_000));
        assert!(named(&acts, BROKER).is_empty());
    }

    #[test_id(t4lsdxo)]
    #[test]
    fn a_delivered_alarm_clear_leaves_the_carry_without_it() {
        let (first, _) = run(&Carry::default(), stale());
        let (clearing, _) = run(&first, healthy());
        assert!(clearing.alarms.values().any(|r| r.clearing));
        let name = clearing.alarms.keys().next().unwrap().clone();
        let body = serde_json::to_string(&[name]).unwrap();
        let ok = Input::Outcome {
            effect: ALARMS.into(),
            ok: true,
            body,
        };
        let (next, acts) = decide(&cfg(), &clearing, &ok, NOW_MS).unwrap();
        assert!(acts.is_empty());
        assert!(next.alarms.is_empty());
    }

    #[test_id(tj5cup9)]
    #[test]
    fn a_malformed_alarms_or_broker_outcome_is_refused_naming_the_effect() {
        for effect in [ALARMS, BROKER] {
            let bad = Input::Outcome {
                effect: effect.into(),
                ok: true,
                body: "nope".into(),
            };
            let err = decide(&cfg(), &Carry::default(), &bad, 0).unwrap_err();
            assert!(err.starts_with(effect), "{err}");
        }
    }

    #[test_id(tsegpf2)]
    #[test]
    fn a_broker_outcome_is_applied_to_the_outage_the_carry_holds() {
        let carry = Carry {
            broker: Outage {
                down_since: Some(5),
                paged: false,
                raised: false,
            },
            ..Default::default()
        };
        let done = Done {
            since: Some(5),
            raised: true,
            paged: true,
            ..Default::default()
        };
        let ok = Input::Outcome {
            effect: BROKER.into(),
            ok: true,
            body: serde_json::to_string(&done).unwrap(),
        };
        let (next, acts) = decide(&cfg(), &carry, &ok, 0).unwrap();
        assert!(acts.is_empty());
        assert!(next.broker.raised && next.broker.paged);
    }

    #[test_id(tz3xhtg)]
    #[test]
    fn a_tick_a_failed_outcome_and_a_lost_effect_change_nothing() {
        let c = carrying(firing_key(1, None));
        let failed = Input::Outcome {
            effect: RAISE.into(),
            ok: false,
            body: "x".into(),
        };
        for input in [Input::Fire, failed, Input::Lost(act(RAISE))] {
            assert_eq!(decide(&cfg(), &c, &input, 0).unwrap(), (c.clone(), vec![]));
        }
    }

    #[test_id(tgavdxo)]
    #[test]
    fn the_end_of_a_unit_is_refused() {
        let r = runtime::units::UnitRan {
            handle: runtime::units::UnitHandle::of("heimdall.watch", "leg").unwrap(),
            exit: runtime::units::Exit::Code(0),
            duration_ms: 1,
        };
        let err = decide(&cfg(), &Carry::default(), &Input::Ran(r), 0).unwrap_err();
        assert!(err.contains("no unit is expected"), "{err}");
    }

    #[test_id(tcihlbt)]
    #[test]
    fn an_observe_is_refused_naming_a_threshold_the_config_lacks_or_zeroes() {
        let mut c = cfg();
        c.remove("SPIRA_HEIMDALL_CONFIRM");
        let err = decide(&c, &Carry::default(), &observed(healthy()), 0).unwrap_err();
        assert!(
            err.contains("SPIRA_HEIMDALL_CONFIRM must be a positive integer"),
            "{err}"
        );
        let mut c = cfg();
        c.insert("SPIRA_HEIMDALL_CLEAR".into(), "0".into());
        assert!(decide(&c, &Carry::default(), &observed(healthy()), 0).is_err());
        let mut c = cfg();
        c.insert("SPIRA_HEIMDALL_RED_STREAK".into(), "-1".into());
        let err = decide(&c, &Carry::default(), &observed(healthy()), 0).unwrap_err();
        assert!(
            err.contains("RED_STREAK must be a non-negative integer"),
            "{err}"
        );
    }

    #[test_id(tusain4)]
    #[test]
    fn a_threshold_is_a_positive_number_a_count_may_be_zero_and_an_optional_is_off_otherwise() {
        let c: Cfg = [("a", " 5 "), ("z", "0"), ("w", "x")]
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        assert_eq!(num(&c, "a"), Ok(5));
        assert!(num(&c, "z").is_err());
        assert_eq!(count(&c, "z"), Ok(0));
        assert!(count(&c, "w").is_err());
        assert_eq!(optional(&c, "a"), Some(5));
        assert_eq!(optional(&c, "z"), None);
        assert_eq!(optional(&c, "missing"), None);
    }

    #[test_id(t97fiez)]
    #[test]
    fn a_key_is_raised_in_the_carry_while_firing_unseen_or_refreshed() {
        for p in [Phase::Firing, Phase::Unseen, Phase::Refreshed] {
            assert!(raised(p), "{p:?}");
        }
        for p in [Phase::Quiet, Phase::Seen, Phase::Cleared] {
            assert!(!raised(p), "{p:?}");
        }
    }

    #[test_id(t6aer6d)]
    #[test]
    fn a_key_state_round_trips_through_heimdalls_in_seconds_and_a_raised_phase() {
        let k = KeyState {
            phase: Phase::Firing,
            seen: 2,
            unseen: 1,
            first: Some(5_000),
            flaps: 3,
            refreshed: Some(7_000),
            bead: Some("sp-1".into()),
            row_flaps: Some(9),
        };
        let h = to_heimdall(&k);
        assert_eq!(
            (h.state.as_str(), h.first, h.refreshed, h.flaps),
            ("firing", 5, 7, 3)
        );
        assert_eq!(h.bead, "sp-1");
        assert_eq!(from_heimdall(&h, Phase::Firing, Some(9)), k);
        let quiet = to_heimdall(&KeyState::default());
        assert_eq!(
            (quiet.state.as_str(), quiet.first, quiet.bead.as_str()),
            ("clear", 0, "")
        );
        let back = from_heimdall(&quiet, Phase::Quiet, None);
        assert_eq!((back.first, back.refreshed, back.bead), (None, None, None));
    }

    #[test_id(tklc0mf)]
    #[test]
    fn the_readings_take_the_snapshot_in_whole_seconds() {
        let mut snap = stale();
        snap.world_halted = true;
        let r = readings(&snap, 77);
        assert_eq!(r.now, 77);
        assert!(r.sentinel_armed && r.world_halted && !r.world_draining);
        assert_eq!(r.sentinel_next_due, Some(1_000));
    }

    #[test_id(teewgjl)]
    #[test]
    fn a_check_that_could_not_run_is_unread_for_the_key_it_decides() {
        let mut snap = Snapshot::default();
        assert!(!unread(&snap, KEY));
        snap.sentinel_unread = true;
        assert!(unread(&snap, KEY));
        assert!(!unread(&snap, "some-other-key"));
        snap.gate_runs_unread = true;
        assert!(!unread(&snap, "some-other-key"));
    }

    #[test_id(t3wlmz6)]
    #[test]
    fn the_sentinel_row_of_a_status_document_is_armed_in_act_mode_and_failed_on_a_failed_outcome() {
        let doc = json!({"tasks": [
            {"name": "other", "mode": "observe"},
            {"name": SENTINEL_TASK, "mode": "act", "next_due_at": 42, "last_outcome": "failed"},
        ]});
        assert_eq!(
            sentinel_status(Some(&doc)),
            TaskStatus {
                armed: true,
                next_due_ms: Some(42),
                effect_failures: 1
            }
        );
        let observe = json!({"tasks": [{"name": SENTINEL_TASK, "mode": "observe"}]});
        let s = sentinel_status(Some(&observe));
        assert!(!s.armed);
        assert_eq!((s.next_due_ms, s.effect_failures), (None, 0));
    }

    #[test_id(t4ug43l)]
    #[test]
    fn a_status_with_no_sentinel_row_or_no_document_cannot_tell_and_is_taken_as_armed() {
        let cannot = TaskStatus {
            armed: true,
            next_due_ms: None,
            effect_failures: 0,
        };
        assert_eq!(sentinel_status(None), cannot);
        assert_eq!(sentinel_status(Some(&json!({"tasks": []}))), cannot);
        assert_eq!(sentinel_status(Some(&json!({}))), cannot);
    }

    fn due(carry: &Carry, snap: Snapshot) -> Option<u64> {
        due_on(&cfg(), carry, &observed(snap), NOW_MS)
    }

    #[test_id(tdwos8y)]
    #[test]
    fn nothing_is_due_for_an_input_that_is_not_an_observe_or_a_config_with_no_cadence() {
        assert_eq!(
            due_on(&cfg(), &Carry::default(), &Input::Fire, NOW_MS),
            None
        );
        let mut c = cfg();
        c.remove(CADENCE_KEY);
        assert_eq!(
            due_on(&c, &Carry::default(), &observed(healthy()), NOW_MS),
            None
        );
    }

    #[test_id(tai6w6m)]
    #[test]
    fn a_key_still_counting_passes_is_looked_at_again_a_cadence_on() {
        let counting = carrying(KeyState {
            phase: Phase::Seen,
            ..Default::default()
        });
        assert_eq!(due(&counting, healthy()), Some(NOW_MS + 30_000));
        assert_eq!(due(&Carry::default(), healthy()), None);
    }

    #[test_id(t0hk9dg)]
    #[test]
    fn a_broker_outage_unsettled_is_looked_at_again_a_cadence_on_but_an_unchecked_one_is_not() {
        let mut carry = Carry::default();
        carry.broker.down_since = Some(1);
        let mut snap = healthy();
        snap.broker = Reading::Up;
        assert_eq!(due(&carry, snap), Some(NOW_MS + 30_000));
        assert_eq!(due(&carry, healthy()), None);
    }

    #[test_id(toccbb7)]
    #[test]
    fn a_raised_keys_refresh_is_due_the_second_after_its_period_ends() {
        let carry = carrying(firing_key(9_950_000, Some(9_950_000)));
        assert_eq!(due(&carry, healthy()), Some((9_950 + 100 + 1) * 1000));
        let first_only = carrying(firing_key(9_950_000, None));
        assert_eq!(due(&first_only, healthy()), Some((9_950 + 100 + 1) * 1000));
    }

    #[test_id(tlt3rxl)]
    #[test]
    fn a_refresh_already_overdue_is_not_asked_for_in_the_past() {
        let carry = carrying(firing_key(1_000_000, Some(1_000_000)));
        assert_eq!(due(&carry, healthy()), None);
    }

    #[test_id(t2bcdbk)]
    #[test]
    fn a_sentinel_wake_due_is_watched_for_the_second_it_crosses_the_stale_threshold() {
        let mut snap = healthy();
        snap.sentinel.next_due_ms = Some(9_990_000);
        assert_eq!(
            due(&Carry::default(), snap.clone()),
            Some((9_990 + 60 + 1) * 1000)
        );
        snap.world_halted = true;
        assert_eq!(due(&Carry::default(), snap.clone()), None);
        snap.world_halted = false;
        snap.sentinel.armed = false;
        assert_eq!(due(&Carry::default(), snap), None);
    }

    #[test_id(tl2xmut)]
    #[test]
    fn a_still_builder_is_watched_for_the_second_it_crosses_the_still_limit() {
        let mut c = cfg();
        c.insert("SPIRA_HEIMDALL_STILL_SECS".into(), "300".into());
        let mut snap = healthy();
        snap.stills = vec![Still {
            bead: "sp-1".into(),
            command: "cargo".into(),
            since: 9_900,
            command_secs: 10,
        }];
        let at = due_on(&c, &Carry::default(), &observed(snap.clone()), NOW_MS);
        assert_eq!(at, Some((9_900 + 300 + 1) * 1000));
        snap.world_draining = true;
        assert_eq!(due_on(&c, &Carry::default(), &observed(snap), NOW_MS), None);
    }

    #[test_id(tr22xo0)]
    #[test]
    fn the_earliest_of_several_owed_times_is_the_one_asked_for() {
        let mut carry = carrying(firing_key(9_950_000, Some(9_950_000)));
        carry.broker.down_since = Some(1);
        let mut snap = healthy();
        snap.broker = Reading::Up;
        assert_eq!(due(&carry, snap), Some(NOW_MS + 30_000));
    }
}
