//! FLOW WATCH: the reconciler's flow pass. Backlog trend, stage velocity and its floor, stage dwell
//! and its regression, round health, idle capacity, sentinel overrun and rework rate are each held
//! to the same hysteresis as the structural invariants. A woken turn asks the row's observe what the
//! series read as; the turn that hears the answer judges it with the sentinel call's carry as its
//! one fact. A confirmed gap leaves as one mail to the Concierge, and every verdict is recorded as a
//! `reconciler-status` row.
//!
//! It keeps no period. It looks when what it reads is written, when a grace ends, and when a reading
//! is next due to change by time alone.

use std::collections::BTreeMap;

use decider::{
    Ask, Decider, Decision, Effect, Event, Input, Outcome, Request, Root, Values, Watch,
};
use reconciler_pure::alert::{compose_alert, should_alert};
use reconciler_pure::clock::iso_of;
use reconciler_pure::core::{step, HysteresisState, RawStatus, Verdict};
use reconciler_pure::flow::{
    backlog_trend_raw, dwell_key, dwell_raw, dwell_regression_raw, idle_capacity_raw, rework_raw,
    round_health_raw, sentinel_overrun_raw, velocity_of_repos, BacklogObserved, BindingLimit,
    DwellObserved, DwellReading, DwellRegressionObserved, ReworkObserved, RoundHealthObserved,
    SlotsSample, StateDwell, VelocityObserved, BATCH_DWELL_STATES, BEAD_DWELL_STATES,
    DWELL_REGRESSION_STATES,
};
use reconciler_pure::record::{status_record, AlertedSinceMap, StateMap};
use reconciler_pure::shadow::is_shadowed;
use serde::{Deserialize, Serialize};

use crate::sentinel_call::plan::TaskLimit;

pub const NAME: &str = "flow.watch";
pub const STREAM: &str = "watch.flow.watch";
pub const TICK: &str = "flow.watch.tick";
pub const STATE: &str = "flow.watch.state";
pub const HEARD: &str = "flow.watch.heard";
pub const OBSERVE: &str = "flow.watch.observe";
pub const MAIL: &str = "flow.watch.mail";
pub const STATUS: &str = "flow.watch.status";
/// The task whose carry says what the scheduler judged of the task limit and the slots.
pub const CALL: &str = crate::sentinel_call::NAME;

pub const LOOK_GAP_KEY: &str = "SPIRA_RUNTIME_RECONCILER_BACKSTOP_SECS";
pub const WINDOW_KEY: &str = "SPIRA_FLOW_WINDOW_HOURS";
pub const BASELINE_KEY: &str = "SPIRA_FLOW_BASELINE_HOURS";
pub const GRACE_KEY: &str = "SPIRA_FLOW_GRACE_SECS";
pub const UNOBSERVABLE_GRACE_KEY: &str = "SPIRA_FLOW_UNOBSERVABLE_GRACE_SECS";
pub const REWORK_WINDOW_KEY: &str = "SPIRA_FLOW_REWORK_WINDOW_HOURS";
pub const SENTINEL_PERIOD_KEY: &str = "SPIRA_FLOW_SENTINEL_PERIOD_SECS";
pub const SHADOW_KEY: &str = "SPIRA_RECONCILER_SHADOW_KINDS";
/// The `bead-stage` exporter's checkpoint and the slots samples, under the run directory.
const CHECKPOINT: &str = "tsd/.bead-stage-checkpoint-lifecycle.json";
const SLOTS_FAMILY: &str = "tsd/slots.jsonl";
/// The topic of the world's halt and drain.
pub const WORLD_STATE_TOPIC: &str = "world/state";

const OBSERVE_DEADLINE_MS: u64 = 120_000;
const ACT_DEADLINE_MS: u64 = 30_000;

#[derive(Clone, Debug, PartialEq)]
pub struct Config {
    /// The shortest time between two looks, but for a grace ending.
    pub look_gap_ms: u64,
    pub window_hours: f64,
    pub baseline_hours: f64,
    pub grace_secs: u64,
    pub unobservable_grace_secs: u64,
    pub rework_window_hours: f64,
    pub sentinel_timer_secs: u64,
    pub shadow_kinds: Vec<String>,
}

/// What the world is asked to read: the instant and the windows the series are cut by.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Params {
    pub now: u64,
    pub window_hours: f64,
    pub baseline_hours: f64,
    pub rework_window_hours: f64,
    pub sentinel_timer_secs: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Slots {
    pub live: u64,
    pub ceiling: u64,
    pub ready: u64,
    pub capacity_paused: bool,
}

impl From<SlotsSample> for Slots {
    fn from(s: SlotsSample) -> Slots {
        Slots {
            live: s.live,
            ceiling: s.ceiling,
            ready: s.ready,
            capacity_paused: s.capacity_paused,
        }
    }
}

impl From<Slots> for SlotsSample {
    fn from(s: Slots) -> SlotsSample {
        SlotsSample {
            live: s.live,
            ceiling: s.ceiling,
            ready: s.ready,
            capacity_paused: s.capacity_paused,
        }
    }
}

/// One repository's lifecycle landings in the window and in the baseline, and its unheld waiting work.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RepoVelocity {
    pub repo: String,
    pub landed: u64,
    pub landed_baseline: u64,
    pub waiting: u64,
}

/// What the `bead-stage` family read as, each metric already cut to its window.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Stage {
    pub dwell: Vec<DwellReading>,
    pub round_health: (u64, u64, u64, u64),
    pub rework: (u64, u64, f64),
    pub regression: Vec<StateDwell>,
}

/// Every reading is its own `Result`: one that could not be taken is that invariant's
/// `Unobservable`, never a pass. `now` is the instant the series were cut at, which the verdicts
/// are judged at too, as the binary judged one pass at one instant.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FlowSnapshot {
    pub now: u64,
    pub halted: bool,
    pub export: Result<(), String>,
    pub velocity_floor: Option<f64>,
    pub dwell_limit: Option<u64>,
    pub backlog: Result<u64, String>,
    pub baseline: Result<f64, String>,
    pub velocity: Result<Vec<RepoVelocity>, String>,
    pub stage: Result<Stage, String>,
    pub slots: Result<(Slots, Slots), String>,
    pub sentinel: Result<u64, String>,
    /// The first instant a reading above can differ with nothing new written.
    pub next_change: Option<u64>,
}

impl FlowSnapshot {
    pub fn halted(now: u64) -> FlowSnapshot {
        let halted = || "world is halted".to_string();
        FlowSnapshot {
            now,
            halted: true,
            export: Err(halted()),
            velocity_floor: None,
            dwell_limit: None,
            backlog: Err(halted()),
            baseline: Err(halted()),
            velocity: Err(halted()),
            stage: Err(halted()),
            slots: Err(halted()),
            sentinel: Err(halted()),
            next_change: None,
        }
    }
}

/// Carried between ticks: each invariant's streak, the streak last alerted for, and the word each
/// last read as, so a pass whose verdicts did not change leaves the journal alone.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Carry {
    pub state: StateMap,
    pub alerted: AlertedSinceMap,
    pub words: BTreeMap<String, String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Mail {
    pub subject: String,
    pub body: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Statuses {
    pub ts: String,
    pub rows: Vec<serde_json::Value>,
}

pub struct Pass {
    pub carry: Carry,
    pub statuses: Vec<serde_json::Value>,
    pub mails: Vec<Mail>,
    /// Pages a shadowed key would have sent: recorded, never mailed.
    pub held: Vec<Mail>,
    /// The first instant a gap seen inside its grace comes due.
    pub grace_ends: Option<u64>,
}

fn status_word(v: &Verdict) -> &'static str {
    match &v.status {
        RawStatus::Satisfied => "satisfied",
        RawStatus::Gap { .. } => "gap",
        RawStatus::Unobservable { .. } => "unobservable",
        RawStatus::Deliberate { .. } => "deliberate",
    }
}

fn unobservable(reason: String) -> RawStatus {
    RawStatus::Unobservable { reason }
}

/// An invariant read from `bead-stage` is only as fresh as the last export.
fn fresh(export: &Result<(), String>, raw: RawStatus) -> RawStatus {
    match export {
        Ok(()) => raw,
        Err(e) => unobservable(format!("bead-stage export failed: {e}")),
    }
}

struct Judging<'a> {
    cfg: &'a Config,
    now: u64,
    pass: Pass,
}

impl Judging<'_> {
    fn evaluate(&mut self, key: &str, raw: RawStatus, alert: bool) {
        let prev = self.pass.carry.state.remove(key).unwrap_or_default();
        let grace = match raw {
            RawStatus::Unobservable { .. } => self.cfg.unobservable_grace_secs,
            _ => self.cfg.grace_secs,
        };
        let (verdict, next) = step(self.now, raw, grace, prev);
        if let (Some(since), false) = (verdict.since, verdict.is_gap) {
            let due = since.saturating_add(grace);
            self.pass.grace_ends = Some(self.pass.grace_ends.map_or(due, |d| d.min(due)));
        }
        if next != HysteresisState::default() {
            self.pass.carry.state.insert(key.to_string(), next);
        }
        self.pass
            .statuses
            .push(serde_json::to_value(status_record(key, &verdict)).unwrap_or_default());
        if alert {
            self.alert(key, &verdict);
        }
        self.pass
            .carry
            .words
            .insert(key.to_string(), status_word(&verdict).to_string());
    }

    fn alert(&mut self, key: &str, verdict: &Verdict) {
        let shadowed = is_shadowed(&self.cfg.shadow_kinds, key);
        let (fire, next) = should_alert(verdict, self.pass.carry.alerted.get(key).copied());
        if !shadowed {
            match next {
                Some(since) => {
                    self.pass.carry.alerted.insert(key.to_string(), since);
                }
                None => {
                    self.pass.carry.alerted.remove(key);
                }
            }
        }
        if fire {
            let evidence = compose_alert(key, self.now, verdict, None);
            let mail = Mail { subject: format!("FLOW: gap — {key}"), body: format!("{evidence}\nThis has no deterministic remedy — it needs judgement, not a retry.\n") };
            if shadowed {
                self.pass.held.push(mail);
            } else {
                self.pass.mails.push(mail);
            }
        }
    }
}

/// The verdicts, mails and carried state one snapshot calls for.
pub fn judge(
    cfg: &Config,
    now: u64,
    carry: &Carry,
    snap: &FlowSnapshot,
    limit: Option<&TaskLimit>,
    slot_refusal: Option<&str>,
) -> Pass {
    let mut j = Judging {
        cfg,
        now,
        pass: Pass {
            carry: Carry {
                words: BTreeMap::new(),
                ..carry.clone()
            },
            statuses: vec![],
            mails: vec![],
            held: vec![],
            grace_ends: None,
        },
    };

    let backlog_raw = match (&snap.backlog, &snap.baseline) {
        (Ok(cur), Ok(base)) => backlog_trend_raw(&BacklogObserved {
            current: *cur,
            baseline: *base,
        }),
        (Err(e), _) | (_, Err(e)) => unobservable(e.clone()),
    };
    j.evaluate("flow:backlog", backlog_raw, true);

    // One cause blinds every stage-derived invariant, so only this key mails for it.
    let family_raw = fresh(
        &snap.export,
        match &snap.stage {
            Ok(_) => RawStatus::Satisfied,
            Err(e) => unobservable(e.clone()),
        },
    );
    let family_readable = family_raw == RawStatus::Satisfied;
    j.evaluate("flow:bead-stage", family_raw, true);

    let velocity_raw_status = match &snap.velocity {
        Ok(repos) => {
            let window_start = now.saturating_sub((cfg.window_hours * 3600.0) as u64);
            let observed: Vec<VelocityObserved> = repos
                .iter()
                .map(|r| VelocityObserved {
                    repo: r.repo.clone(),
                    landed: r.landed,
                    window_start,
                    current_per_hour: r.landed as f64 / cfg.window_hours.max(1e-9),
                    baseline_per_hour: r.landed_baseline as f64 / cfg.baseline_hours.max(1e-9),
                    waiting: r.waiting,
                })
                .collect();
            velocity_of_repos(&observed, snap.velocity_floor)
        }
        Err(e) => unobservable(e.clone()),
    };
    j.evaluate("flow:velocity:queue", velocity_raw_status, true);

    let dwell_states = BEAD_DWELL_STATES
        .map(|s| ("bead", s))
        .into_iter()
        .chain(BATCH_DWELL_STATES.map(|s| ("batch", s)));
    for (machine, state) in dwell_states {
        // The desired document's one dwell limit is the gate stay's.
        let configured = snap
            .dwell_limit
            .filter(|_| (machine, state) == ("bead", "SUBMITTED"));
        let raw = match &snap.stage {
            Ok(s) => match s
                .dwell
                .iter()
                .find(|d| d.machine == machine && d.state == state)
            {
                Some(d) => dwell_raw(
                    &DwellObserved {
                        p95_seconds: d.p95_seconds,
                        n: d.n,
                        slowest: d.slowest.clone(),
                    },
                    configured,
                    (d.baseline_n > 0).then_some(d.baseline_p95_seconds),
                ),
                None => RawStatus::Satisfied,
            },
            Err(e) => unobservable(e.clone()),
        };
        j.evaluate(
            &dwell_key(machine, state),
            fresh(&snap.export, raw),
            family_readable,
        );
    }

    let round_health_raw_status = match &snap.stage {
        Ok(Stage {
            round_health: (cur_flips, cur_transitions, base_flips, base_transitions),
            ..
        }) => {
            let baseline_flip_rate = if *base_transitions > 0 {
                *base_flips as f64 / *base_transitions as f64
            } else {
                0.0
            };
            round_health_raw(&RoundHealthObserved {
                flips: *cur_flips,
                transitions: *cur_transitions,
                baseline_flip_rate,
            })
        }
        Err(e) => unobservable(e.clone()),
    };
    j.evaluate(
        "flow:round-health",
        fresh(&snap.export, round_health_raw_status),
        family_readable,
    );

    let idle_raw_status = match (&snap.slots, limit) {
        (Err(e), _) => unobservable(e.clone()),
        (Ok(_), None) => {
            unobservable("the scheduler has not judged its task limit yet".to_string())
        }
        (Ok(_), Some(_)) if slot_refusal.is_some() => RawStatus::Satisfied,
        (Ok((prev, cur)), Some(t)) => idle_capacity_raw(
            &(*prev).into(),
            &(*cur).into(),
            &BindingLimit {
                name: t.name.clone(),
                limit: t.limit.max(0) as u64,
                held: t.held.max(0) as u64,
            },
        ),
    };
    j.evaluate("flow:idle-capacity", idle_raw_status, true);

    let sentinel_raw_status = match &snap.sentinel {
        Ok(secs) => sentinel_overrun_raw(*secs, cfg.sentinel_timer_secs),
        Err(e) => unobservable(e.clone()),
    };
    j.evaluate("flow:sentinel-overrun", sentinel_raw_status, true);

    match &snap.stage {
        Ok(Stage {
            rework: (reopens, landed, history_hours),
            ..
        }) => {
            let raw = fresh(
                &snap.export,
                rework_raw(&ReworkObserved {
                    reopens: *reopens,
                    landed: *landed,
                }),
            );
            j.evaluate(
                "flow:rework",
                raw,
                family_readable && *history_hours >= cfg.baseline_hours,
            );
        }
        Err(e) => j.evaluate("flow:rework", unobservable(e.clone()), family_readable),
    }

    for state_name in DWELL_REGRESSION_STATES {
        let key = format!("flow:dwell-regression:{}", state_name.to_ascii_lowercase());
        let raw = match &snap.stage {
            Ok(s) => {
                let observed = match s.regression.iter().find(|d| d.state == state_name) {
                    Some(d) => DwellRegressionObserved {
                        p90_seconds: d.p90_seconds,
                        n: d.n,
                        baseline_p90_seconds: d.baseline_p90_seconds,
                        baseline_n: d.baseline_n,
                        slowest: d.slowest.clone(),
                    },
                    None => DwellRegressionObserved {
                        p90_seconds: 0.0,
                        n: 0,
                        baseline_p90_seconds: 0.0,
                        baseline_n: 0,
                        slowest: Vec::new(),
                    },
                };
                fresh(&snap.export, dwell_regression_raw(&observed))
            }
            Err(e) => unobservable(e.clone()),
        };
        j.evaluate(&key, raw, family_readable);
    }
    let Carry {
        state,
        alerted,
        words,
    } = &mut j.pass.carry;
    state.retain(|key, _| words.contains_key(key));
    alerted.retain(|key, _| words.contains_key(key));
    j.pass
}

/// What the sentinel call's carried state says of the task limit and the slots.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct Called {
    pub task_limit: Option<TaskLimit>,
    pub slot_refusal: Option<String>,
}

impl Config {
    pub fn params(&self, now: u64) -> Params {
        Params {
            now,
            window_hours: self.window_hours,
            baseline_hours: self.baseline_hours,
            rework_window_hours: self.rework_window_hours,
            sentinel_timer_secs: self.sentinel_timer_secs,
        }
    }
}

fn hours(values: &Values, key: &str) -> Result<f64, String> {
    values
        .get(key)?
        .trim()
        .parse::<f64>()
        .ok()
        .filter(|h| h.is_finite() && *h > 0.0)
        .ok_or_else(|| format!("{key} must be a positive number of hours"))
}

fn count(values: &Values, key: &str) -> Result<u64, String> {
    values
        .get(key)?
        .trim()
        .parse()
        .map_err(|_| format!("{key} must be a non-negative integer"))
}

pub struct Decide {
    asks: Vec<Ask>,
}

impl Default for Decide {
    fn default() -> Self {
        Decide {
            asks: vec![Ask::carry(CALL)],
        }
    }
}

impl Decide {
    /// The pass one answered look calls for: its mails, its status rows and its next wake.
    fn judged(&self, input: &Input<'_, Carry, Config>, snap: &FlowSnapshot) -> Decision<Carry> {
        let (carry, cfg, now_ms) = (input.carried, input.config, input.now_ms);
        let called: Called = input
            .facts
            .ok()
            .and_then(|f| f.carry(CALL).ok().flatten())
            .unwrap_or_default();
        let now = snap.now;
        let pass = judge(
            cfg,
            now,
            carry,
            snap,
            called.task_limit.as_ref(),
            called.slot_refusal.as_deref(),
        );
        let mut effects: Vec<Effect> = pass
            .mails
            .iter()
            .map(|m| {
                let input = serde_json::to_string(m).unwrap_or_default();
                Effect::Request(Request {
                    name: MAIL.into(),
                    key: format!("{NAME}:mail:{now}:{:016x}", conditions::fnv1a(&input)),
                    input,
                    deadline_ms: ACT_DEADLINE_MS,
                })
            })
            .collect();
        let statuses = Statuses {
            ts: iso_of(now),
            rows: pass.statuses,
        };
        effects.push(Effect::Probe(Request {
            name: STATUS.into(),
            key: STATUS.into(),
            input: serde_json::to_string(&statuses).unwrap_or_default(),
            deadline_ms: ACT_DEADLINE_MS,
        }));
        let grace_ends = pass.grace_ends.map(|secs| secs.saturating_mul(1000));
        let ages = snap.next_change.map(|secs| {
            secs.saturating_mul(1000)
                .max(now_ms.saturating_add(cfg.look_gap_ms))
        });
        Decision {
            effects,
            carry: pass.carry,
            next_wake_ms: grace_ends.into_iter().chain(ages).min(),
        }
    }
}

impl Decider for Decide {
    type State = Carry;
    type Config = Config;

    const ROWS: &'static [decider::Row] =
        &[decider::Row::Map("state"), decider::Row::Map("alerted")];
    const WATCHES: &'static [Watch] = &[
        Watch::File(Root::Run, CHECKPOINT),
        Watch::File(Root::Run, SLOTS_FAMILY),
    ];
    const TOPICS: &'static [&'static str] = &[WORLD_STATE_TOPIC];

    fn min_gap_ms(config: &Config) -> u64 {
        config.look_gap_ms
    }

    fn configure(values: &Values) -> Result<Config, String> {
        Ok(Config {
            look_gap_ms: values.positive::<u64>(LOOK_GAP_KEY)? * 1000,
            window_hours: hours(values, WINDOW_KEY)?,
            baseline_hours: hours(values, BASELINE_KEY)?,
            grace_secs: count(values, GRACE_KEY)?,
            unobservable_grace_secs: count(values, UNOBSERVABLE_GRACE_KEY)?,
            rework_window_hours: hours(values, REWORK_WINDOW_KEY)?,
            sentinel_timer_secs: values.positive(SENTINEL_PERIOD_KEY)?,
            shadow_kinds: values
                .get(SHADOW_KEY)?
                .split_whitespace()
                .map(String::from)
                .collect(),
        })
    }

    fn declares(&self) -> &[Ask] {
        &self.asks
    }

    fn decide(&self, input: &Input<'_, Carry, Config>) -> Decision<Carry> {
        let carry = input.carried;
        let unchanged = |next_wake_ms| Decision {
            effects: vec![],
            carry: carry.clone(),
            next_wake_ms,
        };
        let Event::Answered { asked, outcome } = input.event else {
            let params = input.config.params(input.now_ms / 1000);
            return Decision {
                effects: vec![Effect::Probe(Request {
                    name: OBSERVE.into(),
                    key: OBSERVE.into(),
                    input: serde_json::to_string(&params).unwrap_or_default(),
                    deadline_ms: OBSERVE_DEADLINE_MS,
                })],
                ..unchanged(None)
            };
        };
        if asked.name != OBSERVE {
            return unchanged(None);
        }
        match outcome {
            Outcome::Succeeded(body) => match serde_json::from_str::<FlowSnapshot>(body) {
                Ok(snap) if !snap.halted => self.judged(input, &snap),
                _ => unchanged(None),
            },
            // The lost look spent whatever deadline asked for it, and a quiet system gives no other cause.
            Outcome::Failed(_) | Outcome::TimedOut { .. } | Outcome::Shadowed => {
                unchanged(Some(input.now_ms.saturating_add(input.config.look_gap_ms)))
            }
        }
    }
}

#[cfg(test)]
mod tests;
