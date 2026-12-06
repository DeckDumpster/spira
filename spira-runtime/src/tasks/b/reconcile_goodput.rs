//! # reconcile.goodput — contract
//!
//! Family B of the scheduler consolidation, ported. The sections below are the contract page `wiki/projects/spira/designs/tasks/reconcile-goodput.md`;
//! its Acceptance section is the test file `tests/it/task_b_reconcile_goodput.rs`.
//!
//! ## Tick
//!
//! - Cadence 60 s (timer `OnUnitActiveSec=60s`, `OnBootSec=2min`, `AccuracySec=5s`). Boot tick at +120 s.
//! - Woken also by `section.published` for any section (unverified: no such event exists today; the
//!   store's `watch` long-poll of S7b would supply it). Without it, cadence alone.
//! - Single-flight: one pass in flight per task. The store-side lock `locks/reconciler`
//!   (`desired-state/src/intent.rs:17`) stays as the fencing token every write carries; in-process
//!   single-flight does not replace it, because every write carries it.
//! - No `world guard`: the unit runs on the observability plane (`systemd/spira-reconciler-goodput.service`
//!   `[X-Spira] Plane=observability`). A halt is an input, not a skip (see Observe).
//!
//! ## Observe
//!
//! Probe `reconcile.goodput.observe` returns:
//!
//! ```text
//! Snapshot { halted: bool, section_snapshot: Value /* spira-lc section snapshot */, lock: LockAnswer }
//! ```
//!
//! - `section snapshot` — store verb (`reconciler-engine/src/goodput_pass.rs:223`), parsed by
//!   `assemble::Snapshot::parse` (`reconciler-engine/src/assemble.rs:52`). Holds sections, freshness,
//!   previous pass record, intents. No re-derivation: the ranking reads only section distances.
//! - `world.halted` — today `run_dir/world.halted` existence (`reconciler/src/goodput_pass.rs:58`),
//!   from the halt stamp (`spira_world::halt_stamp_in`). A halt makes the pass
//!   `Mode::Halted`: it records and judges nothing, it does not skip (`goodput_pass.rs:147,242`).
//! - Lock acquisition is **not** an observe: it is the first act (below). The probe reads; it never
//!   takes the lock.
//!
//! ## Decide
//!
//! `decide(carry, snapshot, cfg) -> (Carry, Plan)`: `assemble` (`assemble.rs:181`) → `rank`
//! (`goodput_pass.rs:69`) → `select` (`reconciler-engine/src/select.rs:567`). Already pure; it reads
//! time only from `now_ms` passed in. Output: judgements, steps, would-steps, refusals, the
//! `PassRecord` (`goodput_pass.rs:250-268`).
//!
//! - Carry: the last pass record's identity `{n, list_rev, gaps, steps, judged, refused}` digest, so
//!   an unchanged pass is recognised (see Silence). Mode and binding come from the snapshot.
//! - Config (pinned, S10): `SPIRA_RECONCILER_PASS_TIMEOUT_SECS` (default 50,
//!   `spira/conf.d/SPIRA_RECONCILER_PASS_TIMEOUT_SECS`; lock TTL and pass deadline,
//!   `reconciler/src/goodput_pass.rs:56`), `SPIRA_RECONCILER_SHADOW_KINDS` (default
//!   `Lifecycle Alarms`, `goodput_pass.rs:57`; already in `spira-runtime/src/settings.rs:113`).
//! - Fixtures: `reconciler-engine/src/select/tests.rs` (9 tests), `assemble/tests.rs`,
//!   `spira-lc/src/sections/tests/goodput_pass.rs` (the engine on a rig store).
//!
//! ## Act
//!
//! The pass is a short machine on one lock: acquire → judge* → (put → get)* → record → release. Each
//! leg is an effect; the next leg is decided on the previous outcome, so no effect blocks the loop.
//!
//! | Effect | Class | Deadline | Idempotency key | Refuses |
//! |---|---|---|---|---|
//! | `reconcile.goodput.lock` (`lock acquire reconciler --ttl T --holder H`, `goodput_pass.rs:197`) | store | 5 s | holder = task invocation id (`reconciler/src/goodput_pass.rs:44`) | `locked` → `reconcile.goodput.standby` |
//! | `reconcile.goodput.standby` (`pass standby --holder H`, `:202`) | store | 5 s | holder | store error |
//! | `reconcile.goodput.judge` (`intent judge <key> --token`, `:155`) | store | 5 s | intent key + token | halted, shadowed kind, deadline passed (`:147`) |
//! | `reconcile.goodput.put` (`intent put <key> --token --json`, `:177`) then read-back `intent get` (`:183`) | store | 5 s | intent key + intent id | deadline (`:175`); store refusal code; `no-read-back` (`:186`) |
//! | `reconcile.goodput.record` (`pass record --token --json`, `:271`) | store | 5 s | pass n + token | deadline passed (`:270`) |
//! | `reconcile.goodput.release` (`lock release --token --holder`, `:211`) | store | 5 s | token | none; always attempted once the token was read |
//!
//! - A leg lost at a restart gives up the pass: a lock, standby or release goes idle; a judge,
//!   put or record releases the lock.
//! - Pass deadline: `TIMEOUT_SECS` from the lock grant, on the injected clock (`goodput_pass.rs:136`).
//! - Metrics (`reconciler/src/goodput_pass.rs:62-86`) become wide-event fields on the record outcome
//!   (`ctx.event().set`), not an effect.
//!
//! ## Silence
//!
//! Idle means: no judgement due, no step planned, no refusal, and the gaps equal the carried record.
//! Today every pass writes a lock pair and a pass record each minute, idle or not. Proposed: an idle
//! tick emits the probe and nothing else. **Open question**: alarms' dead-man reads the pass
//! record's age (`incident/src/alarms_pass.rs:379`, `SPIRA_RECONCILER_DEADMAN_SECS`=180); an idle
//! pass that stops recording would trip it. Either the record is kept as a heartbeat at
//! ≤ deadman/2 (every 90 s idle), or the dead-man reads `scheduler status` (S13) instead. Default:
//! record at most every 90 s when idle; record at once on any change.
//!
//! ## Replaces
//!
//! - `spira-reconciler-goodput-prod.service` + `.timer`; `bin/reconciler goodput-pass`
//!   (`reconciler/src/main.rs:17`). `reconciler arm-check` stays a CLI.
//! - Log `run/reconciler-goodput.log` (service template `StandardOutput=append:`).
//! - Children: `spira-lc` × (4 + judgements + 2·steps) per pass via `bounded`
//!   (`reconciler/src/goodput_pass.rs:28`) → `LcClient` (S7a).
//! - Keys pinned: `SPIRA_RECONCILER_PASS_TIMEOUT_SECS`, `SPIRA_RECONCILER_SHADOW_KINDS`,
//!   `SPIRA_LC_PASSWORD_FILE` (already in `spira-runtime/src/main.rs:42`), `INVOCATION_ID` (dropped:
//!   the holder becomes `reconcile.goodput/<tick event id>`).
//!
//! ## Reverse
//!
//! Release rollback restores the unit. Without a release: set the task to `Observe` (S4); its
//! writes are journaled as `effect.shadowed`. Re-enabling the old timer while the task is in Act is
//! safe only because the store lock fences both (the loser stands by).
//!

use runtime::event::EventKindTag;
use serde::{Deserialize, Serialize};

use super::kit::{Act, Cadence, Cfg, Decision, Input, Spec};

pub const NAME: &str = "reconcile.goodput";
pub const STREAM: &str = "task.reconcile.goodput";
pub const TICK: EventKindTag = "reconcile.goodput.tick";
pub const STATE: EventKindTag = "reconcile.goodput.state";

pub const OBSERVE: &str = "reconcile.goodput.observe";
pub const LOCK: &str = "reconcile.goodput.lock";
pub const STANDBY: &str = "reconcile.goodput.standby";
pub const JUDGE: &str = "reconcile.goodput.judge";
pub const PUT: &str = "reconcile.goodput.put";
pub const RECORD: &str = "reconcile.goodput.record";
pub const RELEASE: &str = "reconcile.goodput.release";
pub const EFFECTS: &[&str] = &[OBSERVE, LOCK, STANDBY, JUDGE, PUT, RECORD, RELEASE];

pub const CADENCE_KEY: &str = "SPIRA_RUNTIME_RECONCILE_GOODPUT_SECS";
pub const PASS_TIMEOUT_KEY: &str = "SPIRA_RECONCILER_PASS_TIMEOUT_SECS";
pub const SHADOW_KINDS_KEY: &str = "SPIRA_RECONCILER_SHADOW_KINDS";
/// The idle heartbeat record is kept at most every deadman/2 (Silence, default).
pub const DEADMAN_KEY: &str = "SPIRA_RECONCILER_DEADMAN_SECS";
pub const KEYS: &[&str] = &[CADENCE_KEY, PASS_TIMEOUT_KEY, SHADOW_KINDS_KEY, DEADMAN_KEY, "SPIRA_LC_PASSWORD_FILE"];

pub const SPEC: Spec = Spec { name: NAME, stream: STREAM, tick: TICK, state: STATE, probe: OBSERVE, probe_deadline_ms: 5_000, cadence_key: CADENCE_KEY, calendar: false, effects: EFFECTS, keys: KEYS, probe_input_key: None, jitter_key: None };

/// The store's lock answer as the probe read it; the probe never takes the lock.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct LockAnswer {
    pub held_by: Option<String>,
    pub expires_at_ms: Option<u64>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Snapshot {
    pub halted: bool,
    /// The `spira-lc section snapshot`, parsed by `assemble::Snapshot::parse`.
    pub section_snapshot: serde_json::Value,
    pub lock: LockAnswer,
    /// The first moment a section's freshness lapses or an intent passes its horizon, which only time brings.
    pub next_expiry_ms: Option<u64>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    #[default]
    Idle,
    Locking,
    Standby,
    Judging,
    Stepping,
    Recording,
    Releasing,
}

/// `state × event → state` (T3). An effect asked in `stepping` once the pass deadline has passed
/// is refused naming `deadline`.
pub const TRANSITIONS: &[(Phase, &str, Phase)] = &[
    (Phase::Idle, "observed:work", Phase::Locking),
    (Phase::Locking, "lock:granted", Phase::Judging),
    (Phase::Locking, "lock:locked", Phase::Standby),
    (Phase::Standby, "standby:done", Phase::Idle),
    (Phase::Judging, "judge:done", Phase::Stepping),
    (Phase::Stepping, "put:done", Phase::Recording),
    (Phase::Recording, "record:done", Phase::Releasing),
    (Phase::Releasing, "release:done", Phase::Idle),
];

/// The identity of the last pass record, so an unchanged pass is recognised.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PassDigest {
    pub n: u64,
    pub list_rev: u64,
    pub gaps: Vec<String>,
    pub steps: Vec<String>,
    pub judged: Vec<String>,
    pub refused: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Carry {
    pub phase: Phase,
    pub last: PassDigest,
    pub recorded_at: Option<u64>,
    /// The lock grant's token and the pass deadline it set, while a pass is in flight.
    pub token: Option<String>,
    pub deadline_at: Option<u64>,
    /// This pass's identity on the lock, `reconcile.goodput/<tick ms>`, while a pass is in flight.
    pub holder: Option<String>,
    /// The in-flight pass saw the world halted: it records `Mode::Halted` and judges nothing.
    pub halted: bool,
}

pub struct ReconcileGoodput {
    pub cadence: Cadence,
    pub cfg: Cfg,
}

fn phase_name(p: Phase) -> &'static str {
    match p {
        Phase::Idle => "idle",
        Phase::Locking => "locking",
        Phase::Standby => "standby",
        Phase::Judging => "judging",
        Phase::Stepping => "stepping",
        Phase::Recording => "recording",
        Phase::Releasing => "releasing",
    }
}

fn secs(cfg: &Cfg, key: &str) -> Result<u64, String> {
    cfg.get(key).and_then(|v| v.trim().parse::<u64>().ok()).filter(|v| *v > 0).ok_or_else(|| format!("{key} must be a positive integer"))
}

fn shadow(cfg: &Cfg) -> Vec<String> {
    reconciler_engine::effect::shadowing_rows(cfg.get(SHADOW_KINDS_KEY).map(|v| v.split_whitespace().map(String::from).collect()).unwrap_or_default())
}

fn act(name: &str, key: &str, input: &impl Serialize) -> Result<Act, String> {
    Ok(Act { name: name.into(), key: format!("{NAME}/{name}/{key}"), input: serde_json::to_string(input).map_err(|e| e.to_string())?, deadline_ms: LEG_DEADLINE_MS, probe: false })
}

/// Every leg's deadline: one store call (5 s), or for the judge and step legs a few in a row,
/// each bounded by the socket client's own 5 s.
pub const LEG_DEADLINE_MS: u64 = 30_000;

/// Whether the snapshot has work for a pass: a halt (Mode::Halted still records), a judgement or
/// step due, or open gaps and refusals that differ from the last record. A snapshot the strict
/// parser refuses is read for its due intents and stale sections alone, so an unreadable answer
/// never takes the lock every minute.
pub fn has_work(cfg: &Cfg, carry: &Carry, snap: &Snapshot, now_ms: u64) -> bool {
    if snap.halted {
        return true;
    }
    match reconciler_engine::goodput_pass::legs::preview(&snap.section_snapshot, now_ms, &shadow(cfg), false) {
        Ok(p) => p.judgements > 0 || p.steps > 0 || p.gaps != carry.last.gaps || p.refused != carry.last.refused,
        Err(_) => {
            let listed = |f: &str| snap.section_snapshot.get(f).and_then(serde_json::Value::as_array).cloned().unwrap_or_default();
            listed("intents").iter().any(|i| i.get("due").and_then(serde_json::Value::as_bool) == Some(true)) || listed("sections").iter().any(|x| x.get("fresh").and_then(serde_json::Value::as_bool) == Some(false))
        }
    }
}

/// The legs' inputs, as the runners read them.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LockIn {
    pub holder: String,
    pub ttl_secs: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReleaseIn {
    pub token: String,
    pub holder: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct StepIn {
    pub leg: reconciler_engine::goodput_pass::legs::LegConfig,
    pub judged: reconciler_engine::goodput_pass::legs::Judged,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RecordIn {
    pub token: String,
    pub record: reconciler_engine::pass_record::PassRecord,
}

fn digest(r: &reconciler_engine::pass_record::PassRecord) -> PassDigest {
    use reconciler_engine::goodput_pass::legs::refusal_key;
    PassDigest { n: r.n, list_rev: r.list_rev, gaps: r.gaps.iter().map(|g| g.section.clone()).collect(), steps: r.steps.iter().map(|s| format!("{}/{}", s.section, s.action)).collect(), judged: r.judged.iter().map(|j| j.intent.clone()).collect(), refused: r.refused.iter().map(refusal_key).collect() }
}

/// `assemble` → `rank` → `select`, one leg per outcome: lock, judge, step, record,
/// release. A leg's outcome after the pass deadline is refused naming it; the next observe
/// releases the lock of a pass that ran past it.
pub fn decide(cfg: &Cfg, carry: &Carry, input: &Input<Snapshot>, now_ms: u64) -> Decision<Carry> {
    use reconciler_engine::goodput_pass::legs::{Judged, LegConfig};
    let leg = |c: &Carry| -> Result<LegConfig, String> {
        Ok(LegConfig { token: c.token.clone().ok_or("no token is carried")?, holder: c.holder.clone().unwrap_or_default(), shadow: shadow(cfg), halted: c.halted, deadline_at_ms: c.deadline_at.unwrap_or(0) })
    };
    let idle = |c: &Carry| Carry { phase: Phase::Idle, token: None, deadline_at: None, holder: None, halted: false, ..c.clone() };
    let release = |c: &Carry| -> Result<(Carry, Vec<Act>), String> {
        let r = ReleaseIn { token: c.token.clone().unwrap_or_default(), holder: c.holder.clone().unwrap_or_default() };
        Ok((Carry { phase: Phase::Releasing, ..c.clone() }, vec![act(RELEASE, &r.token, &r)?]))
    };
    let expected = |phase: Phase| match phase {
        Phase::Locking => LOCK,
        Phase::Standby => STANDBY,
        Phase::Judging => JUDGE,
        Phase::Stepping => PUT,
        Phase::Recording => RECORD,
        Phase::Releasing => RELEASE,
        Phase::Idle => "",
    };
    match input {
        Input::Fire => Ok((carry.clone(), vec![])),
        Input::Observed(snap) => {
            if carry.phase != Phase::Idle {
                if carry.deadline_at.is_some_and(|d| now_ms >= d) && carry.token.is_some() {
                    let release = ReleaseIn { token: carry.token.clone().unwrap_or_default(), holder: carry.holder.clone().unwrap_or_default() };
                    return Ok((Carry { phase: Phase::Releasing, ..carry.clone() }, vec![act(RELEASE, &release.token, &release)?]));
                }
                if carry.deadline_at.is_none_or(|d| now_ms >= d) {
                    return Ok((idle(carry), vec![]));
                }
                return Ok((carry.clone(), vec![]));
            }
            if !has_work(cfg, carry, snap, now_ms) {
                return Ok((carry.clone(), vec![]));
            }
            let timeout = secs(cfg, PASS_TIMEOUT_KEY)?;
            let holder = format!("{NAME}/{now_ms}");
            let next = Carry { phase: Phase::Locking, holder: Some(holder.clone()), token: None, deadline_at: Some(now_ms + timeout * 1000), halted: snap.halted, ..carry.clone() };
            Ok((next, vec![act(LOCK, &holder, &LockIn { holder: holder.clone(), ttl_secs: timeout })?]))
        }
        Input::Outcome { effect, ok, body } => {
            if effect != expected(carry.phase) {
                return Err(format!("{NAME}: in state {} no outcome of {effect} is expected", phase_name(carry.phase)));
            }
            let under_lock = matches!(carry.phase, Phase::Judging | Phase::Stepping | Phase::Recording);
            if under_lock && carry.deadline_at.is_some_and(|d| now_ms >= d) {
                return Err(format!("{NAME}: in state {} the pass deadline passed at {} ms; no further write is made", phase_name(carry.phase), carry.deadline_at.unwrap_or(0)));
            }
            match carry.phase {
                Phase::Locking if *ok => {
                    let v: serde_json::Value = serde_json::from_str(body.trim()).map_err(|e| format!("{NAME}: the lock grant is not JSON: {e}"))?;
                    let token = v.get("token").and_then(serde_json::Value::as_str).ok_or_else(|| format!("{NAME}: the lock grant names no token"))?.to_string();
                    let next = Carry { phase: Phase::Judging, token: Some(token), ..carry.clone() };
                    let l = leg(&next)?;
                    Ok((next, vec![act(JUDGE, &l.token, &l)?]))
                }
                Phase::Locking if body.contains("locked") => Ok((Carry { phase: Phase::Standby, ..carry.clone() }, vec![act(STANDBY, carry.holder.as_deref().unwrap_or_default(), &LockIn { holder: carry.holder.clone().unwrap_or_default(), ttl_secs: 0 })?])),
                Phase::Locking | Phase::Standby => Ok((idle(carry), vec![])),
                Phase::Judging if *ok => {
                    let judged: Judged = serde_json::from_str(body).map_err(|e| format!("{NAME}: the judge leg's answer does not decode: {e}"))?;
                    let l = leg(carry)?;
                    if judged.steps.is_empty() {
                        return Ok((Carry { phase: Phase::Recording, ..carry.clone() }, vec![act(RECORD, &l.token.clone(), &RecordIn { token: l.token, record: judged.record })?]));
                    }
                    Ok((Carry { phase: Phase::Stepping, ..carry.clone() }, vec![act(PUT, &l.token.clone(), &StepIn { leg: l, judged })?]))
                }
                Phase::Stepping if *ok => {
                    let record: reconciler_engine::pass_record::PassRecord = serde_json::from_str(body).map_err(|e| format!("{NAME}: the step leg's answer does not decode: {e}"))?;
                    Ok((Carry { phase: Phase::Recording, ..carry.clone() }, vec![act(RECORD, &leg(carry)?.token, &RecordIn { token: leg(carry)?.token, record })?]))
                }
                Phase::Recording if *ok => {
                    let last = serde_json::from_str::<RecordIn>(body).map(|r| digest(&r.record)).unwrap_or_else(|_| carry.last.clone());
                    release(&Carry { last, recorded_at: Some(now_ms), ..carry.clone() })
                }
                Phase::Judging | Phase::Stepping | Phase::Recording => release(carry),
                Phase::Releasing => Ok((idle(carry), vec![])),
                Phase::Idle => unreachable!("an idle task expects no outcome, refused above"),
            }
        }
        // A leg the pass has moved past (the observe released it first) changes nothing.
        Input::Lost(a) if a.name != expected(carry.phase) => Ok((carry.clone(), vec![])),
        Input::Lost(_) => match carry.phase {
            Phase::Judging | Phase::Stepping | Phase::Recording => release(carry),
            Phase::Locking | Phase::Standby | Phase::Releasing => Ok((idle(carry), vec![])),
            Phase::Idle => Ok((carry.clone(), vec![])),
        },
        Input::Ran(r) => Err(format!("{NAME}: in state {} no unit is expected, got {r:?}", phase_name(carry.phase))),
    }
}

use reconciler_engine::goodput_pass::Socket;

/// The runner of [`OBSERVE`]: the halt stamp and the store's `section snapshot`. It never
/// takes the lock.
pub fn observe(lc: &spira_store::lc_call::LcClient, run_dir: &std::path::Path) -> Result<String, String> {
    let section_snapshot: serde_json::Value = serde_json::from_str(lc.answer(&["section", "snapshot"]).map_err(String::from)?.trim()).map_err(|e| format!("section snapshot answered non-JSON: {e}"))?;
    let next_expiry_ms = reconciler_engine::assemble::Snapshot::parse(&section_snapshot).ok().and_then(|s| reconciler_engine::assemble::next_expiry_ms(&s, super::now_ms()));
    serde_json::to_string(&Snapshot { halted: run_dir.join("world.halted").exists(), section_snapshot, lock: LockAnswer::default(), next_expiry_ms }).map_err(|e| e.to_string())
}

/// The runner of [`LOCK`]: the grant's `{"token"}`, or a failure reading `locked`.
pub fn lock(lc: &spira_store::lc_call::LcClient, input: &str) -> Result<String, String> {
    use reconciler_engine::goodput_pass::legs::{acquire, Lock};
    let i: LockIn = serde_json::from_str(input).map_err(|e| e.to_string())?;
    match acquire(&Socket(lc.clone()), &i.holder, i.ttl_secs)? {
        Lock::Granted(token) => Ok(serde_json::json!({ "token": token }).to_string()),
        Lock::Locked => Err("locked".into()),
    }
}

/// The runner of [`STANDBY`].
pub fn standby(lc: &spira_store::lc_call::LcClient, input: &str) -> Result<String, String> {
    let i: LockIn = serde_json::from_str(input).map_err(|e| e.to_string())?;
    reconciler_engine::goodput_pass::legs::standby(&Socket(lc.clone()), &i.holder).map(|v| v.to_string())
}

/// The runner of [`JUDGE`]: the snapshot under the lock, the plan and the judgements.
pub fn judge(lc: &spira_store::lc_call::LcClient, input: &str) -> Result<String, String> {
    let l: reconciler_engine::goodput_pass::legs::LegConfig = serde_json::from_str(input).map_err(|e| e.to_string())?;
    let judged = reconciler_engine::goodput_pass::legs::judge(&Socket(lc.clone()), &runtime::ports::WallClock, &l)?;
    serde_json::to_string(&judged).map_err(|e| e.to_string())
}

/// The runner of [`PUT`]: every planned step written and read back; the record with them.
pub fn put(lc: &spira_store::lc_call::LcClient, input: &str) -> Result<String, String> {
    let i: StepIn = serde_json::from_str(input).map_err(|e| e.to_string())?;
    let (record, _) = reconciler_engine::goodput_pass::legs::step(&Socket(lc.clone()), &runtime::ports::WallClock, &i.leg, i.judged);
    serde_json::to_string(&record).map_err(|e| e.to_string())
}

/// The runner of [`RECORD`]: `pass record`; the answer echoes the record so the carry keeps
/// its digest.
pub fn record(lc: &spira_store::lc_call::LcClient, input: &str) -> Result<String, String> {
    let i: RecordIn = serde_json::from_str(input).map_err(|e| e.to_string())?;
    reconciler_engine::goodput_pass::legs::record(&Socket(lc.clone()), &i.token, &i.record)?;
    Ok(input.to_string())
}

/// The runner of [`RELEASE`].
pub fn release(lc: &spira_store::lc_call::LcClient, input: &str) -> Result<String, String> {
    let i: ReleaseIn = serde_json::from_str(input).map_err(|e| e.to_string())?;
    reconciler_engine::goodput_pass::legs::release(&Socket(lc.clone()), &i.token, &i.holder).map(|()| "released".into())
}

const ROW_PARTS: &[runtime::rows::Part] = &[runtime::rows::Part::Field("phase"), runtime::rows::Part::Field("last"), runtime::rows::Part::Field("recorded_at"), runtime::rows::Part::Field("token"), runtime::rows::Part::Field("deadline_at"), runtime::rows::Part::Field("holder"), runtime::rows::Part::Field("halted")];

/// A pass in flight is due at its deadline, which releases the lock; an idle observe is due when
/// the snapshot's first freshness or horizon lapses.
fn due_on(_: &Cfg, carry: &Carry, input: &Input<Snapshot>, now_ms: u64) -> Option<u64> {
    match (carry.phase, input) {
        (Phase::Idle, Input::Observed(s)) => s.next_expiry_ms.filter(|at| *at > now_ms),
        (Phase::Idle, _) => None,
        _ => carry.deadline_at,
    }
}

super::hosted!(ReconcileGoodput, extra = { const RETRY_PROBE: bool = true; fn due_on(cfg: &Cfg, carry: &Carry, input: &Input<Snapshot>, now_ms: u64) -> Option<u64> { due_on(cfg, carry, input, now_ms) } }, failure = super::kit::plain_failure);

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tasks::b::kit::testing::{fired_at, rig_by_wake};
    use std::sync::atomic::{AtomicBool, Ordering};

    const SET: &[(&str, &str)] = &[(CADENCE_KEY, "60"), (PASS_TIMEOUT_KEY, "300"), (SHADOW_KINDS_KEY, ""), (DEADMAN_KEY, "600")];

    fn cfg() -> Cfg {
        SET.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
    }

    fn quiet(next_expiry_ms: Option<u64>) -> Snapshot {
        Snapshot { section_snapshot: serde_json::json!({"sections": [], "intents": []}), next_expiry_ms, ..Snapshot::default() }
    }

    #[test_id(toywgn2)]
    #[test]
    fn the_goodput_loop_shadows_the_kinds_a_row_owns_whatever_the_config_says() {
        let shadow = shadow(&cfg());
        for kind in ["DwarfFleet", "Host"] {
            assert!(shadow.iter().any(|k| k == kind), "{kind} in {shadow:?}");
        }
    }

    #[test_id(twinicj)]
    #[test]
    fn the_first_freshness_or_horizon_to_lapse_in_the_snapshot_runs_the_observe_then_and_not_before() {
        let first = AtomicBool::new(true);
        let mut rig = rig_by_wake::<ReconcileGoodput>(SET, move |_| serde_json::to_string(&quiet(first.swap(false, Ordering::SeqCst).then_some(500_000))).map_err(|e| e.to_string()));
        rig.advance(499_999).unwrap();
        assert_eq!(fired_at::<ReconcileGoodput>(&rig), [0]);
        rig.advance(1).unwrap();
        assert_eq!(fired_at::<ReconcileGoodput>(&rig), [0, 500_000]);
        rig.advance(3_600_000).unwrap();
        assert_eq!(fired_at::<ReconcileGoodput>(&rig).len(), 2, "an answer with nothing left to lapse arms nothing");
    }

    #[test_id(trjkieh)]
    #[test]
    fn a_pass_stuck_in_locking_is_observed_again_at_its_deadline_and_not_before() {
        let halted = serde_json::to_string(&Snapshot { halted: true, ..quiet(None) }).unwrap();
        let mut rig = crate::tasks::b::kit::testing::booted::<ReconcileGoodput>(crate::tasks::b::kit::testing::by_wake::<ReconcileGoodput>(1, SET).double(OBSERVE, move |_| Ok(halted.clone())).hanging(LOCK));
        rig.advance(299_999).unwrap();
        assert_eq!(fired_at::<ReconcileGoodput>(&rig), [0]);
        rig.advance(1).unwrap();
        assert_eq!(fired_at::<ReconcileGoodput>(&rig), [0, 300_000], "the pass deadline woke the observe that releases the lock");
    }

    #[test_id(thvwy3u)]
    #[test]
    fn a_pass_entering_locking_is_due_at_its_deadline() {
        let halted = Snapshot { halted: true, ..quiet(None) };
        let input = Input::Observed(halted);
        let (next, _) = decide(&cfg(), &Carry::default(), &input, 10_000).unwrap();
        assert_eq!((next.phase, next.deadline_at), (Phase::Locking, Some(310_000)));
        assert_eq!(due_on(&cfg(), &next, &input, 10_000), Some(310_000));
        assert_eq!(due_on(&cfg(), &Carry::default(), &Input::Observed(quiet(Some(5_000))), 10_000), None, "an expiry already past is not armed");
    }

    #[test_id(td6ll2p)]
    #[test]
    fn an_observe_that_fails_at_its_deadline_is_asked_again_a_cadence_later_and_goes_on_to_record() {
        let halted = serde_json::to_string(&Snapshot { halted: true, ..quiet(None) }).unwrap();
        let first = AtomicBool::new(true);
        let rig = crate::tasks::b::kit::testing::by_wake::<ReconcileGoodput>(1, SET)
            .double(OBSERVE, move |_| if first.swap(false, Ordering::SeqCst) { Err("deadline".to_string()) } else { Ok(halted.clone()) })
            .double(LOCK, |_| Ok(r#"{"token":"t"}"#.to_string()))
            .double(JUDGE, |_| Ok(r#"{"record":{"n":1,"list_rev":1,"at":"t","holder":"h","mode":"halted"},"steps":[]}"#.to_string()))
            .double(RECORD, |_| Ok(String::new()))
            .double(RELEASE, |_| Ok(String::new()));
        let mut rig = crate::tasks::b::kit::testing::booted::<ReconcileGoodput>(rig);
        rig.advance(59_999).unwrap();
        assert_eq!(fired_at::<ReconcileGoodput>(&rig), [0]);
        rig.advance(1).unwrap();
        assert_eq!(fired_at::<ReconcileGoodput>(&rig), [0, 60_000]);
        rig.advance(1_000).unwrap();
        let asked: Vec<String> = rig.requested().iter().map(|q| q.name.to_string()).collect();
        assert!(asked.iter().any(|n| n == LOCK) && asked.iter().any(|n| n == RECORD), "the second observe took the lock and recorded: {asked:?}");
        let carry = crate::tasks::b::kit::testing::recorded::<ReconcileGoodput>(&rig).unwrap();
        assert_eq!((carry.phase, carry.recorded_at), (Phase::Idle, Some(60_000)));
    }
}
