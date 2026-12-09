//! The reconciler's flow pass: backlog trend, stage velocity and its floor, stage dwell and its
//! regression, round health, idle capacity, sentinel overrun and rework rate, each held to the
//! same hysteresis as the structural invariants. Each look asks the world what the series read as;
//! `judge` does no IO. A confirmed gap leaves as one mail to the Concierge, and every verdict is
//! recorded as a `reconciler-status` row.
//!
//! It keeps no period. It looks when what it reads is written, when a grace ends, and when a reading
//! is next due to change by time alone.

pub mod config;
mod effects;
pub use effects::concierge_note;
mod reads;
mod row;
pub use row::{TaskRow, CLASSES};

use std::collections::BTreeMap;

use reconciler_engine::alert::{compose_alert, should_alert};
use reconciler_engine::core::{step, HysteresisState, RawStatus, Verdict};
use reconciler_engine::effect::is_shadowed;
use reconciler_engine::io::{status_record, AlertedSinceMap, StateMap};
use reconciler_flow::core::{
    backlog_trend_raw, dwell_key, dwell_raw, dwell_regression_raw, idle_capacity_raw, rework_raw,
    round_health_raw, sentinel_overrun_raw, velocity_of_repos, BacklogObserved, BindingLimit,
    DwellObserved, DwellRegressionObserved, ReworkObserved, RoundHealthObserved, SlotsSample,
    VelocityObserved, BATCH_DWELL_STATES, BEAD_DWELL_STATES, DWELL_REGRESSION_STATES,
};
use reconciler_flow::io::{DwellReading, StateDwell};
use runtime::event::*;
use runtime::rows::Part;
use serde::{Deserialize, Serialize};

use sentinel::plan::TaskLimit;

use super::answers_observe;

pub const STREAM: &str = "watch.flow.watch";
pub const TICK: EventKindTag = "flow.watch.tick";
pub const STATE: EventKindTag = "flow.watch.state";
pub const OBSERVE: &str = "flow.watch.observe";
pub const MAIL: &str = "flow.watch.mail";
pub const STATUS: &str = "flow.watch.status";
pub const NAME: &str = "flow.watch";

const ROW_PARTS: &[Part] = &[
    Part::Map {
        name: "state",
        drop: &[],
    },
    Part::Map {
        name: "alerted",
        drop: &[],
    },
];

const OBSERVE_DEADLINE_MS: u64 = 120_000;
const ACT_DEADLINE_MS: u64 = 30_000;

#[derive(Clone, Debug, PartialEq)]
pub struct ReconcilerFlow {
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
    cfg: &'a ReconcilerFlow,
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
    cfg: &ReconcilerFlow,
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

impl ReconcilerFlow {
    pub fn registration(self) -> Registration {
        Registration::new(NAME, self).with_rows(runtime::row_codec!(STREAM, STATE, ROW_PARTS))
    }

    pub fn boot() -> (&'static str, &'static str, EventKind) {
        ("flow.watch/boot", STREAM, EventKind::new(TICK, ""))
    }

    fn params(&self, now: u64) -> Params {
        Params {
            now,
            window_hours: self.window_hours,
            baseline_hours: self.baseline_hours,
            rework_window_hours: self.rework_window_hours,
            sentinel_timer_secs: self.sentinel_timer_secs,
        }
    }
}

impl Handler for ReconcilerFlow {
    fn interests(&self) -> &[EventKindTag] {
        &[TICK, EFFECT_SUCCEEDED, EFFECT_FAILED, EFFECT_TIMED_OUT]
    }

    fn handle(&self, ctx: &Ctx, view: &Projection, ev: &Event) -> Vec<Command> {
        if ev.stream.0 != STREAM {
            return vec![];
        }
        if ev.kind.tag == TICK {
            let now = ev.at / 1000;
            return vec![Command::Probe(EffectSpec::probe(
                OBSERVE,
                serde_json::to_string(&self.params(now)).unwrap_or_default(),
                OBSERVE_DEADLINE_MS,
            ))];
        }
        if !answers_observe(view, ev, OBSERVE) {
            return vec![];
        }
        if ev.kind.tag != EFFECT_SUCCEEDED {
            // The lost look spent whatever deadline asked for it, and a quiet system gives no other cause.
            return vec![Command::Due {
                at: ev.at.saturating_add(self.look_gap_ms),
            }];
        }
        let Ok(snap) = serde_json::from_str::<FlowSnapshot>(&ev.kind.body) else {
            return vec![];
        };
        if snap.halted {
            return vec![];
        }
        let now = snap.now;
        let carry: Carry = super::carried(view, &ev.stream, STATE);
        let called: crate::Called = crate::called(view);
        let pass = judge(
            self,
            now,
            &carry,
            &snap,
            called.task_limit.as_ref(),
            called.slot_refusal.as_deref(),
        );
        ctx.event()
            .set("reconciler_flow.mails", pass.mails.len() as u64);
        ctx.event()
            .set("reconciler_flow.held", pass.held.len() as u64);
        let mut cmds = vec![];
        if pass.carry != carry {
            cmds.push(Command::Emit(EventKind::new(
                STATE,
                &serde_json::to_string(&pass.carry).unwrap_or_default(),
            )));
        }
        for m in &pass.mails {
            let input = serde_json::to_string(m).unwrap_or_default();
            cmds.push(Command::Effect(EffectSpec::keyed(
                MAIL,
                format!("{NAME}:mail:{now}:{:016x}", runtime::event::fnv1a(&input)),
                input,
                ACT_DEADLINE_MS,
            )));
        }
        let statuses = Statuses {
            ts: super::iso8601(now),
            rows: pass.statuses,
        };
        cmds.push(Command::Probe(EffectSpec::probe(
            STATUS,
            serde_json::to_string(&statuses).unwrap_or_default(),
            ACT_DEADLINE_MS,
        )));
        let grace_ends = pass.grace_ends.map(|secs| secs.saturating_mul(1000));
        let ages = snap.next_change.map(|secs| {
            secs.saturating_mul(1000)
                .max(ev.at.saturating_add(self.look_gap_ms))
        });
        cmds.extend(
            grace_ends
                .into_iter()
                .chain(ages)
                .min()
                .map(|at| Command::Due { at }),
        );
        cmds
    }
}

/// What this task asks of the host's effects.
pub trait HostBinding: crate::Host {
    fn flow_snapshot(&self, input: &str) -> Result<String, String>;
    fn flow_status(&self, input: &str) -> Result<String, String>;
    fn concierge_note(&self, input: &str) -> Result<String, String>;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scene::*;

    const GAP: u64 = 60_000;
    const SENTINEL_TIMER: u64 = 100;

    fn row(shadow: &[&str]) -> ReconcilerFlow {
        ReconcilerFlow {
            look_gap_ms: GAP,
            window_hours: 0.5,
            baseline_hours: 24.0,
            grace_secs: 0,
            unobservable_grace_secs: 1_000_000,
            rework_window_hours: 6.0,
            sentinel_timer_secs: SENTINEL_TIMER,
            shadow_kinds: shadow.iter().map(|s| s.to_string()).collect(),
        }
    }

    fn calm(now: u64) -> FlowSnapshot {
        FlowSnapshot {
            now,
            halted: false,
            export: Ok(()),
            velocity_floor: None,
            dwell_limit: None,
            backlog: Ok(0),
            baseline: Ok(0.0),
            velocity: Ok(vec![]),
            stage: Ok(Stage {
                dwell: vec![],
                round_health: (0, 0, 0, 0),
                rework: (0, 0, 0.0),
                regression: vec![],
            }),
            slots: Err("no sample".into()),
            sentinel: Ok(0),
            next_change: None,
        }
    }

    fn overrun(now: u64) -> FlowSnapshot {
        FlowSnapshot {
            sentinel: Ok(SENTINEL_TIMER * 10),
            ..calm(now)
        }
    }

    fn look() -> EffectSpec {
        EffectSpec::probe(OBSERVE, "", 1)
    }

    fn answer(s: &mut Scene, snap: &FlowSnapshot, at: u64) -> Event {
        s.outcome(
            &look(),
            EFFECT_SUCCEEDED,
            &serde_json::to_string(snap).unwrap(),
            at,
        )
    }

    fn carry_of(cmds: &[Command]) -> Carry {
        serde_json::from_str(&emits(cmds)[0].body).unwrap()
    }

    fn statuses(cmds: &[Command]) -> Statuses {
        let p = probes(cmds);
        let status = p.iter().find(|p| p.name == STATUS).expect("a status probe");
        serde_json::from_str(&status.input).unwrap()
    }

    #[test_id(terjbe1)]
    #[test]
    fn a_tick_asks_the_world_with_the_windows_and_the_instant_in_seconds() {
        let mut s = Scene::on(STREAM);
        let tick = s.hear(TICK, "", 90_500);
        let cmds = s.handle(&row(&[]), &tick);
        let params: Params = serde_json::from_str(&probes(&cmds)[0].input).unwrap();
        assert_eq!(probes(&cmds)[0].name, OBSERVE);
        assert_eq!(params, row(&[]).params(90));
        assert_eq!(
            (
                params.window_hours,
                params.baseline_hours,
                params.sentinel_timer_secs
            ),
            (0.5, 24.0, SENTINEL_TIMER)
        );
        assert!(timers(&cmds).is_empty(), "the row keeps no period");
    }

    #[test_id(tkwnyqi)]
    #[test]
    fn a_look_that_failed_or_timed_out_is_asked_again_after_the_gap() {
        for tag in [EFFECT_FAILED, EFFECT_TIMED_OUT] {
            let mut s = Scene::on(STREAM);
            let done = s.outcome(&look(), tag, "boom", 5_000);
            assert_eq!(
                dues(&s.handle(&row(&[]), &done)),
                vec![5_000 + GAP],
                "{tag}"
            );
        }
    }

    #[test_id(tpqbwsm)]
    #[test]
    fn a_halted_world_or_an_unreadable_snapshot_changes_nothing() {
        let mut s = Scene::on(STREAM);
        let done = answer(&mut s, &FlowSnapshot::halted(10), 10_000);
        assert!(s.handle(&row(&[]), &done).is_empty());
        let done = s.outcome(&look(), EFFECT_SUCCEEDED, "junk", 10_000);
        assert!(s.handle(&row(&[]), &done).is_empty());
    }

    #[test_id(tbe6a8t)]
    #[test]
    fn a_confirmed_gap_is_mailed_once_and_recorded_with_every_status() {
        let mut s = Scene::on(STREAM);
        let done = answer(&mut s, &overrun(1_000), 1_000_000);
        let cmds = s.handle(&row(&[]), &done);
        let mails = effects(&cmds);
        assert_eq!(mails.len(), 1);
        assert_eq!(mails[0].name, MAIL);
        let mail: Mail = serde_json::from_str(&mails[0].input).unwrap();
        assert_eq!(mail.subject, "FLOW: gap — flow:sentinel-overrun");
        assert_eq!(carry_of(&cmds).words["flow:sentinel-overrun"], "gap");
        let st = statuses(&cmds);
        assert_eq!(st.ts, crate::iso8601(1_000));
        assert!(st.rows.len() > 10);
    }

    #[test_id(t0c7s0p)]
    #[test]
    fn a_gap_already_alerted_for_is_not_mailed_again() {
        let mut s = Scene::on(STREAM);
        let first = answer(&mut s, &overrun(1_000), 1_000_000);
        let carry = carry_of(&s.handle(&row(&[]), &first));
        let mut s = Scene::on(STREAM).carrying(STATE, &serde_json::to_string(&carry).unwrap());
        let again = answer(&mut s, &overrun(1_030), 1_030_000);
        let cmds = s.handle(&row(&[]), &again);
        assert!(effects(&cmds).is_empty());
        assert!(
            emits(&cmds).is_empty(),
            "an unchanged verdict leaves the journal alone"
        );
        assert_eq!(probes(&cmds)[0].name, STATUS);
    }

    #[test_id(t57vlqp)]
    #[test]
    fn a_shadowed_kind_is_recorded_but_never_mailed_or_marked_alerted() {
        let mut s = Scene::on(STREAM);
        let done = answer(&mut s, &overrun(1_000), 1_000_000);
        let cmds = s.handle(&row(&["flow:sentinel-overrun"]), &done);
        assert!(effects(&cmds).is_empty());
        assert!(!carry_of(&cmds)
            .alerted
            .contains_key("flow:sentinel-overrun"));
        let cmds = s.handle(&row(&["*"]), &done);
        assert!(effects(&cmds).is_empty());
    }

    #[test_id(t3w31fe)]
    #[test]
    fn a_gap_inside_its_grace_is_not_mailed_and_wakes_when_the_grace_ends() {
        let mut cfg = row(&[]);
        cfg.grace_secs = 300;
        let mut s = Scene::on(STREAM);
        let done = answer(&mut s, &overrun(1_000), 1_000_000);
        let cmds = s.handle(&cfg, &done);
        assert!(effects(&cmds).is_empty());
        assert_eq!(dues(&cmds), vec![(1_000 + 300) * 1000]);
    }

    #[test_id(ttcdu28)]
    #[test]
    fn a_calm_world_with_no_reading_blind_mails_nothing_and_records_satisfied_keys() {
        let mut s = Scene::on(STREAM);
        let done = answer(&mut s, &calm(1_000), 1_000_000);
        let cmds = s.handle(&row(&[]), &done);
        assert!(effects(&cmds).is_empty());
        assert_eq!(carry_of(&cmds).words["flow:backlog"], "satisfied");
    }

    #[test_id(tjxtp99)]
    #[test]
    fn a_failed_export_blinds_the_stage_family_and_mails_for_it_once() {
        let mut cfg = row(&[]);
        cfg.unobservable_grace_secs = 0;
        let snap = FlowSnapshot {
            export: Err("disk".into()),
            ..calm(1_000)
        };
        let mut s = Scene::on(STREAM);
        let done = answer(&mut s, &snap, 1_000_000);
        let mails: Vec<Mail> = effects(&s.handle(&cfg, &done))
            .iter()
            .map(|e| serde_json::from_str(&e.input).unwrap())
            .collect();
        let subjects: Vec<_> = mails.iter().map(|m| m.subject.as_str()).collect();
        assert!(
            subjects.contains(&"FLOW: gap — flow:bead-stage"),
            "{subjects:?}"
        );
        assert!(
            !subjects
                .iter()
                .any(|s| s.contains("flow:rework") || s.contains("round-health")),
            "{subjects:?}"
        );
    }

    #[test_id(t2agh5r)]
    #[test]
    fn the_next_age_change_is_a_wake_no_sooner_than_a_look_gap_after_the_answer() {
        let mut s = Scene::on(STREAM);
        let soon = FlowSnapshot {
            next_change: Some(1_001),
            ..calm(1_000)
        };
        let done = answer(&mut s, &soon, 1_000_000);
        assert_eq!(dues(&s.handle(&row(&[]), &done)), vec![1_000_000 + GAP]);
        let later = FlowSnapshot {
            next_change: Some(2_000),
            ..calm(1_000)
        };
        let done = answer(&mut s, &later, 1_000_000);
        assert_eq!(dues(&s.handle(&row(&[]), &done)), vec![2_000_000]);
    }

    #[test_id(tm38tey)]
    #[test]
    fn the_earlier_of_a_grace_end_and_an_age_change_is_the_wake() {
        let mut s = Scene::on(STREAM);
        let snap = FlowSnapshot {
            next_change: Some(900_000),
            ..calm(1_000)
        };
        let done = answer(&mut s, &snap, 1_000_000);
        let due = dues(&s.handle(&row(&[]), &done));
        assert_eq!(due, vec![900_000_000]);
    }

    #[test_id(tmcc05d)]
    #[test]
    fn judge_leaves_out_of_the_carry_a_key_it_no_longer_judges() {
        let mut carry = Carry::default();
        carry.state.insert(
            "flow:retired".into(),
            step(
                1,
                RawStatus::Unobservable { reason: "x".into() },
                100,
                HysteresisState::default(),
            )
            .1,
        );
        carry.alerted.insert("flow:retired".into(), 1);
        let pass = judge(&row(&[]), 10, &carry, &calm(10), None, None);
        assert!(
            !pass.carry.state.contains_key("flow:retired")
                && !pass.carry.alerted.contains_key("flow:retired")
        );
    }

    #[test_id(toi28v3)]
    #[test]
    fn idle_capacity_is_unobservable_until_the_scheduler_has_judged_its_limit() {
        let snap = FlowSnapshot {
            slots: Ok((
                Slots {
                    live: 0,
                    ceiling: 4,
                    ready: 3,
                    capacity_paused: false,
                },
                Slots {
                    live: 0,
                    ceiling: 4,
                    ready: 3,
                    capacity_paused: false,
                },
            )),
            ..calm(10)
        };
        let pass = judge(&row(&[]), 10, &Carry::default(), &snap, None, None);
        assert_eq!(pass.carry.words["flow:idle-capacity"], "unobservable");
    }

    #[test_id(tflm1yu)]
    #[test]
    fn a_slot_refusal_makes_idle_capacity_satisfied_whatever_the_slots_read() {
        let snap = FlowSnapshot {
            slots: Ok((
                Slots {
                    live: 0,
                    ceiling: 4,
                    ready: 3,
                    capacity_paused: false,
                },
                Slots {
                    live: 0,
                    ceiling: 4,
                    ready: 3,
                    capacity_paused: false,
                },
            )),
            ..calm(10)
        };
        let limit = TaskLimit {
            name: "t".into(),
            limit: 4,
            held: 0,
            holders: vec![],
        };
        let pass = judge(
            &row(&[]),
            10,
            &Carry::default(),
            &snap,
            Some(&limit),
            Some("full"),
        );
        assert_eq!(pass.carry.words["flow:idle-capacity"], "satisfied");
    }
}
