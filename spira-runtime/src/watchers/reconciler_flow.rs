//! The reconciler's flow pass: backlog trend, stage velocity and its floor, stage dwell and its
//! regression, round health, idle capacity, sentinel overrun and rework rate, each held to the
//! same hysteresis as the structural invariants. Each look asks the world what the series read as;
//! `judge` does no IO. A confirmed gap leaves as one mail to the Concierge, and every verdict is
//! recorded as a `reconciler-status` row.
//!
//! It keeps no period. It looks when what it reads is written, when a grace ends, and when a reading
//! is next due to change by time alone.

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
        let called: crate::tasks::a::sentinel_call::Carry =
            crate::tasks::a::kit::carry(&crate::tasks::a::sentinel_call::SHAPE, view);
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

/// A flow verdict is recorded as a `reconciler-status` row.
pub fn status_declared() -> Vec<crate::compose::Declared> {
    use crate::compose::{run_with, Declared, Delivery};
    vec![Declared {
        delivers: Delivery::Row {
            family: reconciler_engine::io::STATUS_FAMILY,
            mark: "composition-flow",
        },
        drive: |hosted, _| {
            let statuses = Statuses {
                ts: tsd::now_iso(),
                rows: vec![serde_json::json!({ "invariant": "composition-flow", "status": "ok" })],
            };
            run_with(hosted, STATUS, &statuses)
        },
    }]
}

/// A flow alert is delivered to the Concierge's mailbox.
pub fn declared() -> Vec<crate::compose::Declared> {
    use crate::compose::{Declared, Delivery};
    let drive = |hosted: &crate::compose::Hosted, _: &crate::compose::Drive| {
        let note = Mail {
            subject: "probe".into(),
            body: "probe".into(),
        };
        hosted
            .run(
                MAIL,
                &serde_json::to_string(&note).map_err(|e| e.to_string())?,
            )
            .map(|_| ())
    };
    vec![Declared {
        delivers: Delivery::Mail {
            mailbox: "concierge",
        },
        drive,
    }]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg() -> ReconcilerFlow {
        ReconcilerFlow {
            look_gap_ms: 300_000,
            window_hours: 0.5,
            baseline_hours: 24.0,
            grace_secs: 1800,
            unobservable_grace_secs: 3600,
            rework_window_hours: 6.0,
            sentinel_timer_secs: 900,
            shadow_kinds: vec![],
        }
    }

    fn quiet() -> FlowSnapshot {
        FlowSnapshot {
            now: 1_000,
            halted: false,
            export: Ok(()),
            velocity_floor: None,
            dwell_limit: None,
            backlog: Ok(10),
            baseline: Ok(10.0),
            velocity: Ok(vec![RepoVelocity {
                repo: "spira".into(),
                landed: 1,
                landed_baseline: 24,
                waiting: 0,
            }]),
            stage: Ok(Stage {
                dwell: vec![],
                round_health: (0, 4, 0, 40),
                rework: (0, 5, 30.0),
                regression: vec![],
            }),
            slots: Ok((
                Slots {
                    live: 3,
                    ceiling: 3,
                    ready: 0,
                    capacity_paused: false,
                },
                Slots {
                    live: 3,
                    ceiling: 3,
                    ready: 0,
                    capacity_paused: false,
                },
            )),
            sentinel: Ok(10),
            next_change: None,
        }
    }

    #[test_id(tjwdvoi)]
    #[test]
    fn a_quiet_world_alerts_nobody_and_reads_the_same_twice() {
        let first = judge(&cfg(), 1_000, &Carry::default(), &quiet(), None, None);
        assert!(first.mails.is_empty());
        assert_eq!(first.statuses.len(), 22);
        let second = judge(&cfg(), 2_800, &first.carry, &quiet(), None, None);
        assert_eq!(
            second.carry, first.carry,
            "a pass whose verdicts did not change carries the same state"
        );
    }

    fn stalled() -> FlowSnapshot {
        let mut snap = quiet();
        snap.velocity_floor = Some(5.0);
        snap.velocity = Ok(vec![RepoVelocity {
            repo: "spira".into(),
            landed: 1,
            landed_baseline: 24,
            waiting: 3,
        }]);
        snap.stage = Ok(Stage {
            round_health: (10, 20, 0, 40),
            ..match quiet().stage {
                Ok(s) => s,
                Err(_) => unreachable!(),
            }
        });
        snap
    }

    #[test_id(tqzurvl)]
    #[test]
    fn a_shadowed_velocity_or_round_health_gap_is_held_not_mailed_and_an_unshadowed_one_is_mailed()
    {
        let subjects = |m: &[Mail]| m.iter().map(|m| m.subject.clone()).collect::<Vec<_>>();
        let both = vec![
            "FLOW: gap — flow:velocity:queue".to_string(),
            "FLOW: gap — flow:round-health".to_string(),
        ];
        let live = ReconcilerFlow {
            grace_secs: 0,
            ..cfg()
        };
        let sent = judge(&live, 1_000, &Carry::default(), &stalled(), None, None);
        assert_eq!(subjects(&sent.mails), both);
        assert!(sent.held.is_empty());
        let shadowed = ReconcilerFlow {
            shadow_kinds: vec!["flow:velocity:queue".into(), "flow:round-health".into()],
            ..live
        };
        let held = judge(&shadowed, 1_000, &Carry::default(), &stalled(), None, None);
        assert!(held.mails.is_empty(), "a shadowed key sends nothing");
        assert_eq!(subjects(&held.held), both);
        let after = judge(&live, 2_000, &held.carry, &stalled(), None, None);
        assert_eq!(
            subjects(&after.mails),
            both,
            "a page held while shadowed is sent once the key is unshadowed"
        );
    }

    #[test_id(tk3b04c)]
    #[test]
    fn a_gap_alerts_once_after_its_grace_and_not_again_while_it_lasts() {
        let mut snap = quiet();
        snap.backlog = Ok(500);
        let seen = judge(
            &cfg(),
            1_000,
            &Carry::default(),
            &snap,
            Some(&pool(6)),
            None,
        );
        assert!(seen.mails.is_empty(), "inside grace");
        let confirmed = judge(&cfg(), 2_900, &seen.carry, &snap, Some(&pool(6)), None);
        assert_eq!(confirmed.mails.len(), 1);
        assert_eq!(confirmed.mails[0].subject, "FLOW: gap — flow:backlog");
        let after = judge(&cfg(), 4_700, &confirmed.carry, &snap, Some(&pool(6)), None);
        assert!(after.mails.is_empty(), "one alert per gap streak");
    }

    #[test_id(tb1uorz)]
    #[test]
    fn a_reading_that_could_not_be_taken_is_unobservable_not_satisfied() {
        let mut snap = quiet();
        snap.stage = Err("metrics-store-unreachable".into());
        snap.velocity = Err("lifecycle unreadable".into());
        let p = judge(&cfg(), 1_000, &Carry::default(), &snap, None, None);
        assert_eq!(p.carry.words["flow:velocity:queue"], "unobservable");
        assert_eq!(p.carry.words["flow:dwell-regression:ready"], "unobservable");
    }

    const STAGE_DERIVED: [&str; 17] = [
        "flow:dwell:bead:ready",
        "flow:dwell:bead:working",
        "flow:dwell:bead:submitted",
        "flow:dwell:bead:in_delivery",
        "flow:dwell:bead:rework",
        "flow:dwell:batch:open",
        "flow:dwell:batch:ci_running",
        "flow:dwell:batch:green",
        "flow:dwell:batch:attributing",
        "flow:dwell:batch:rebuilding",
        "flow:round-health",
        "flow:rework",
        "flow:dwell-regression:ready",
        "flow:dwell-regression:working",
        "flow:dwell-regression:submitted",
        "flow:dwell-regression:in_delivery",
        "flow:dwell-regression:rework",
    ];

    fn no_unobservable_grace() -> ReconcilerFlow {
        ReconcilerFlow {
            unobservable_grace_secs: 0,
            ..cfg()
        }
    }

    fn subjects(mails: &[Mail]) -> Vec<&str> {
        mails.iter().map(|m| m.subject.as_str()).collect()
    }

    #[test_id(t93r54n)]
    #[test]
    fn a_failed_export_mails_once_under_its_cause_not_once_per_invariant() {
        let snap = FlowSnapshot {
            export: Err("x".into()),
            ..quiet()
        };
        let p = judge(
            &no_unobservable_grace(),
            1_000,
            &Carry::default(),
            &snap,
            Some(&pool(3)),
            None,
        );
        assert_eq!(subjects(&p.mails), ["FLOW: gap — flow:bead-stage"]);
        assert!(
            p.mails[0].body.contains("bead-stage export failed: x"),
            "{}",
            p.mails[0].body
        );
        for key in STAGE_DERIVED {
            assert_eq!(p.carry.words[key], "unobservable", "{key}");
        }
    }

    #[test_id(tgbq51u)]
    #[test]
    fn unreadable_stage_rows_mail_once_under_their_cause() {
        let snap = FlowSnapshot {
            stage: Err("metrics-store-unreachable".into()),
            ..quiet()
        };
        let p = judge(
            &no_unobservable_grace(),
            1_000,
            &Carry::default(),
            &snap,
            Some(&pool(3)),
            None,
        );
        assert_eq!(subjects(&p.mails), ["FLOW: gap — flow:bead-stage"]);
        assert!(
            p.mails[0].body.contains("metrics-store-unreachable"),
            "{}",
            p.mails[0].body
        );
    }

    #[test_id(txetwgv)]
    #[test]
    fn once_the_family_reads_again_each_invariant_mails_its_own_gap() {
        let cfg = ReconcilerFlow {
            grace_secs: 0,
            ..no_unobservable_grace()
        };
        let blind = FlowSnapshot {
            export: Err("x".into()),
            ..stalled()
        };
        let first = judge(&cfg, 1_000, &Carry::default(), &blind, Some(&pool(3)), None);
        let second = judge(&cfg, 2_000, &first.carry, &stalled(), Some(&pool(3)), None);
        assert_eq!(
            subjects(&first.mails),
            [
                "FLOW: gap — flow:bead-stage",
                "FLOW: gap — flow:velocity:queue"
            ]
        );
        assert_eq!(subjects(&second.mails), ["FLOW: gap — flow:round-health"]);
        assert_eq!(second.carry.words["flow:bead-stage"], "satisfied");
    }

    #[test_id(tsse3qs)]
    #[test]
    fn a_failed_export_blinds_every_stage_invariant() {
        let mut snap = quiet();
        snap.export = Err("exit 1".into());
        let p = judge(&cfg(), 1_000, &Carry::default(), &snap, None, None);
        for key in [
            "flow:dwell:bead:submitted",
            "flow:round-health",
            "flow:rework",
            "flow:dwell-regression:working",
        ] {
            assert_eq!(p.carry.words[key], "unobservable", "{key}");
        }
        assert_eq!(p.carry.words["flow:backlog"], "satisfied");
    }

    #[test_id(trvqxqi)]
    #[test]
    fn rework_is_report_only_until_the_history_covers_the_baseline() {
        let mut snap = quiet();
        snap.stage = Ok(Stage {
            rework: (50, 5, 2.0),
            ..match quiet().stage {
                Ok(s) => s,
                Err(_) => unreachable!(),
            }
        });
        let cfg = ReconcilerFlow {
            grace_secs: 0,
            ..cfg()
        };
        let p = judge(&cfg, 1_000, &Carry::default(), &snap, None, None);
        assert_eq!(p.carry.words["flow:rework"], "gap");
        assert!(p.mails.is_empty(), "report-only while 2h of 24h exist");
    }

    #[test_id(tbo5ktw)]
    #[test]
    fn a_dwell_regression_mail_names_the_slowest_items() {
        let cfg = ReconcilerFlow {
            grace_secs: 0,
            ..cfg()
        };
        let mut snap = quiet();
        let ready = StateDwell {
            state: "READY".into(),
            p90_seconds: 901.0,
            n: 10,
            baseline_p90_seconds: 300.0,
            baseline_n: 20,
            slowest: vec![("sp-slow".into(), 4000.0), ("sp-next".into(), 950.0)],
        };
        snap.stage = Ok(Stage {
            regression: vec![ready],
            ..match quiet().stage {
                Ok(s) => s,
                Err(_) => unreachable!(),
            }
        });
        let first = judge(&cfg, 1_000, &Carry::default(), &snap, None, None);
        let second = judge(&cfg, 2_000, &first.carry, &snap, None, None);
        let mails: Vec<_> = first
            .mails
            .iter()
            .chain(&second.mails)
            .filter(|m| m.subject.contains("flow:dwell-regression:ready"))
            .collect();
        assert_eq!(mails.len(), 1, "{mails:?}");
        assert!(
            mails[0]
                .body
                .contains("slowest: sp-slow 4000s, sp-next 950s"),
            "{}",
            mails[0].body
        );
    }

    #[test_id(tnjn5lp)]
    #[test]
    fn a_slow_submitted_stay_mails_once_after_grace_under_its_own_state() {
        let submitted = DwellReading {
            machine: "bead".into(),
            state: "SUBMITTED".into(),
            p95_seconds: 2592.0,
            n: 5,
            baseline_p95_seconds: 980.0,
            baseline_n: 40,
            slowest: vec![("sp-slow".into(), 2592.0)],
        };
        let mut snap = quiet();
        snap.stage = Ok(Stage {
            dwell: vec![submitted],
            ..match quiet().stage {
                Ok(s) => s,
                Err(_) => unreachable!(),
            }
        });
        let seen = judge(
            &cfg(),
            1_000,
            &Carry::default(),
            &snap,
            Some(&pool(3)),
            None,
        );
        assert!(seen.mails.is_empty(), "inside grace");
        let confirmed = judge(&cfg(), 2_900, &seen.carry, &snap, Some(&pool(3)), None);
        assert_eq!(
            subjects(&confirmed.mails),
            ["FLOW: gap — flow:dwell:bead:submitted"]
        );
        assert!(
            confirmed.mails[0]
                .body
                .contains("2x the trailing baseline p95 980s")
                && confirmed.mails[0].body.contains("slowest: sp-slow 2592s"),
            "{}",
            confirmed.mails[0].body
        );
        let after = judge(&cfg(), 4_700, &confirmed.carry, &snap, Some(&pool(3)), None);
        assert!(after.mails.is_empty(), "one alert per gap streak");
    }

    #[test_id(t0uhkq8)]
    #[test]
    fn a_carried_streak_for_a_key_no_longer_judged_is_dropped() {
        let retired = "flow:dwell:review".to_string();
        let mut carry = Carry::default();
        carry
            .state
            .insert(retired.clone(), HysteresisState::default());
        carry.alerted.insert(retired.clone(), 500);
        let p = judge(&cfg(), 1_000, &carry, &quiet(), None, None);
        assert!(
            !p.carry.state.contains_key(&retired) && !p.carry.alerted.contains_key(&retired),
            "{:?}",
            p.carry
        );
    }

    #[test_id(tx5ybs9)]
    #[test]
    fn the_configured_dwell_limit_binds_the_gate_stay_and_no_other_state() {
        let over_the_limit = |state: &str| DwellReading {
            machine: "bead".into(),
            state: state.into(),
            p95_seconds: 700.0,
            n: 5,
            baseline_p95_seconds: 600.0,
            baseline_n: 40,
            slowest: vec![],
        };
        let mut snap = quiet();
        snap.dwell_limit = Some(500);
        snap.stage = Ok(Stage {
            dwell: vec![over_the_limit("SUBMITTED"), over_the_limit("WORKING")],
            ..match quiet().stage {
                Ok(s) => s,
                Err(_) => unreachable!(),
            }
        });
        let p = judge(
            &ReconcilerFlow {
                grace_secs: 0,
                ..cfg()
            },
            1_000,
            &Carry::default(),
            &snap,
            Some(&pool(3)),
            None,
        );
        assert_eq!(
            subjects(&p.mails),
            ["FLOW: gap — flow:dwell:bead:submitted"]
        );
        assert!(
            p.mails[0]
                .body
                .contains("p95 <= 500s (the configured limit)"),
            "{}",
            p.mails[0].body
        );
    }

    fn waiting_on_the_pool() -> FlowSnapshot {
        let slots = Slots {
            live: 6,
            ceiling: 40,
            ready: 2,
            capacity_paused: false,
        };
        FlowSnapshot {
            slots: Ok((slots, slots)),
            ..quiet()
        }
    }

    fn pool(held: i64) -> TaskLimit {
        TaskLimit {
            name: "pool".into(),
            limit: 6,
            held,
            holders: vec![],
        }
    }

    #[test_id(tmquww1)]
    #[test]
    fn a_full_pool_under_a_roomy_ceiling_is_not_idle() {
        let cfg = ReconcilerFlow {
            grace_secs: 0,
            ..cfg()
        };
        let (snap, full) = (waiting_on_the_pool(), pool(6));
        let first = judge(&cfg, 1_000, &Carry::default(), &snap, Some(&full), None);
        let second = judge(&cfg, 2_000, &first.carry, &snap, Some(&full), None);
        assert_eq!(second.carry.words["flow:idle-capacity"], "satisfied");
        assert!(
            first.mails.is_empty() && second.mails.is_empty(),
            "{:?}",
            second.mails
        );
    }

    #[test_id(tvm3o78)]
    #[test]
    fn room_under_the_pool_with_work_waiting_mails_the_limit_it_compared() {
        let cfg = ReconcilerFlow {
            grace_secs: 0,
            ..cfg()
        };
        let (snap, room) = (waiting_on_the_pool(), pool(4));
        let first = judge(&cfg, 1_000, &Carry::default(), &snap, Some(&room), None);
        let second = judge(&cfg, 2_000, &first.carry, &snap, Some(&room), None);
        let mails: Vec<_> = first
            .mails
            .iter()
            .chain(&second.mails)
            .filter(|m| m.subject.contains("flow:idle-capacity"))
            .collect();
        assert_eq!(mails.len(), 1, "{mails:?}");
        assert!(
            mails[0].body.contains("pool 6") && mails[0].body.contains("live 4"),
            "{}",
            mails[0].body
        );
        assert!(!mails[0].body.contains("ceiling"), "{}", mails[0].body);
    }

    #[test_id(tywfz3t)]
    #[test]
    fn idle_capacity_is_unobservable_until_the_scheduler_has_judged_its_limit() {
        let p = judge(
            &cfg(),
            1_000,
            &Carry::default(),
            &waiting_on_the_pool(),
            None,
            None,
        );
        assert_eq!(p.carry.words["flow:idle-capacity"], "unobservable");
    }
}
