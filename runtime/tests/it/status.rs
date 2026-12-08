//! `Engine::status`: what each task last did and has waiting, and how full each effector class is.

use std::sync::Arc;

use runtime::engine::{LastOutcome, StatusBoard};
use runtime::journal::MemJournal;
use runtime::ports::VirtualClock;
use runtime::*;

/// `arm` schedules a tick at 100; each tick emits its carried state and schedules the next.
struct Ticker;
impl Handler for Ticker {
    fn interests(&self) -> &[EventKindTag] {
        &["arm", "tick"]
    }
    fn handle(&self, _: &Ctx, _: &Projection, ev: &Event) -> Vec<Command> {
        let next = if ev.kind.tag == "arm" {
            100
        } else {
            ev.at + 1000
        };
        let mut cmds = vec![Command::Schedule {
            at: next,
            kind: EventKind::new("tick", ""),
        }];
        if ev.kind.tag == "tick" {
            cmds.push(Command::Emit(EventKind::new("ticked", "seven")));
        }
        cmds
    }
}

struct Builder;
impl Handler for Builder {
    fn interests(&self) -> &[EventKindTag] {
        &["build"]
    }
    fn handle(&self, _: &Ctx, _: &Projection, ev: &Event) -> Vec<Command> {
        vec![Command::Effect(EffectSpec {
            name: ev.kind.body.clone(),
            input: String::new(),
            deadline_ms: 10_000,
            key: ev.kind.body.clone(),
        })]
    }
}

struct Napper;
impl Handler for Napper {
    fn interests(&self) -> &[EventKindTag] {
        &["nap"]
    }
    fn handle(&self, _: &Ctx, _: &Projection, _: &Event) -> Vec<Command> {
        vec![]
    }
}

/// Answers a failed or timed-out effect with no commands, as a task that has nothing to do about it.
struct Shrugger;
impl Handler for Shrugger {
    fn interests(&self) -> &[EventKindTag] {
        &["build", EFFECT_FAILED, EFFECT_TIMED_OUT, EFFECT_SUCCEEDED]
    }
    fn handle(&self, _: &Ctx, _: &Projection, ev: &Event) -> Vec<Command> {
        if ev.kind.tag == "build" {
            return vec![Command::Effect(EffectSpec {
                name: ev.kind.body.clone(),
                input: String::new(),
                deadline_ms: 10_000,
                key: ev.kind.body.clone(),
            })];
        }
        vec![]
    }
}

fn engine(j: Arc<MemJournal>, clock: &VirtualClock) -> Engine {
    let regs = vec![
        Registration::new("ticker", Ticker),
        Registration::new("builder", Builder).with_mode(Mode::Act),
    ];
    Engine::open(j, Arc::new(clock.clone()), regs, 1)
        .unwrap()
        .with_classifier(Arc::new(|s: &EffectSpec| {
            if s.name == "suite" {
                "container".into()
            } else {
                "host".into()
            }
        }))
}

#[test_id(t9l7y50)]
#[test]
fn status_reflects_a_fired_tick() {
    let (j, clock) = (MemJournal::new(), VirtualClock::new(0));
    let mut e = engine(j, &clock);
    e.submit("a1", "t", EventKind::new("arm", "")).unwrap();
    e.run_until_idle().unwrap();
    let before = e.status();
    let t = before.tasks.iter().find(|t| t.name == "ticker").unwrap();
    assert_eq!(t.next_due_at, Some(100), "the armed tick is due");
    assert_eq!(t.mode, Mode::Act);

    clock.advance_to(130);
    e.run_until_idle().unwrap();
    let s = e.status();
    let t = s.tasks.iter().find(|t| t.name == "ticker").unwrap();
    assert_eq!(
        (t.last_due_at, t.last_fired_at, t.lag_ms),
        (Some(100), Some(130), Some(30)),
        "fired 30 ms after it was due"
    );
    assert_eq!(t.next_due_at, Some(1100));
    let state = t.state.as_ref().expect("the tick carried state");
    assert_eq!((state.tag.as_str(), state.body_len), ("ticked", 5));
    let b = s.tasks.iter().find(|t| t.name == "builder").unwrap();
    assert_eq!(
        (b.last_fired_at, b.next_due_at),
        (None, None),
        "a task nothing woke shows nothing"
    );
    assert_eq!(s.at, 130);
}

#[test_id(tdl8r7x)]
#[test]
fn status_reflects_an_in_flight_effect_its_outcome_and_a_deferral() {
    let (j, clock) = (MemJournal::new(), VirtualClock::new(0));
    let board = Arc::new(StatusBoard::default());
    let mut e = engine(j, &clock).with_status_board(board.clone());
    e.submit("b1", "b", EventKind::new("build", "suite"))
        .unwrap();
    e.submit("b2", "b", EventKind::new("build", "mail"))
        .unwrap();
    e.run_until_idle().unwrap();
    let s = board.get().expect("a turn publishes the status");
    let b = s.tasks.iter().find(|t| t.name == "builder").unwrap();
    assert_eq!(b.in_flight.len(), 2, "both effects are in flight: {b:?}");
    let depth = |s: &runtime::engine::SchedulerStatus, c: &str| {
        s.classes
            .iter()
            .find(|k| k.class == c)
            .map(|k| (k.depth, k.refusals))
    };
    assert_eq!(depth(&s, "container"), Some((1, 0)));
    assert_eq!(depth(&s, "host"), Some((1, 0)));

    let pending = e.pending_effects();
    let suite = pending
        .iter()
        .find(|p| p.spec.name == "suite")
        .unwrap()
        .key
        .clone();
    let mail = pending
        .iter()
        .find(|p| p.spec.name == "mail")
        .unwrap()
        .key
        .clone();
    e.note_deferred(&suite, "container");
    e.run_until_idle().unwrap();
    let s = board.get().unwrap();
    let b = s.tasks.iter().find(|t| t.name == "builder").unwrap();
    assert_eq!(b.last_outcome, Some(LastOutcome::Deferred));
    assert_eq!(
        depth(&s, "container"),
        Some((1, 1)),
        "a deferred effect is still in flight and its refusal counts"
    );

    e.complete(&mail, Outcome::Failed("no".into())).unwrap();
    e.run_until_idle().unwrap();
    let s = board.get().unwrap();
    let b = s.tasks.iter().find(|t| t.name == "builder").unwrap();
    assert_eq!(b.last_outcome, Some(LastOutcome::Failed));
    assert_eq!(b.in_flight, vec![suite.clone()]);
    assert_eq!(depth(&s, "host"), Some((0, 0)));
}

#[test_id(tzvg9vi)]
#[test]
fn status_shows_the_halt() {
    let (j, clock) = (MemJournal::new(), VirtualClock::new(0));
    let mut e = engine(j, &clock);
    e.submit("h1", HALT_STREAM, EventKind::new(SCHEDULER_HALTED, ""))
        .unwrap();
    e.submit("b1", "b", EventKind::new("build", "mail"))
        .unwrap();
    e.run_until_idle().unwrap();
    let s = e.status();
    assert!(s.halted);
    assert_eq!(s.held, 1);
    e.submit("r1", HALT_STREAM, EventKind::new(SCHEDULER_RESUMED, ""))
        .unwrap();
    e.run_until_idle().unwrap();
    let s = e.status();
    assert!(!s.halted);
    assert_eq!(s.held, 0);
}

#[test_id(tndfbvy)]
#[test]
fn a_fire_whose_handler_does_nothing_leaves_last_outcome_quiet_not_null() {
    let (j, clock) = (MemJournal::new(), VirtualClock::new(0));
    let mut e = Engine::open(
        j,
        Arc::new(clock.clone()),
        vec![Registration::new("napper", Napper)],
        1,
    )
    .unwrap();
    e.submit("n1", "n", EventKind::new("nap", "")).unwrap();
    e.run_until_idle().unwrap();
    let s = e.status();
    let t = s.tasks.iter().find(|t| t.name == "napper").unwrap();
    assert_eq!(
        (t.last_fired_at.is_some(), t.last_outcome),
        (true, Some(LastOutcome::Quiet))
    );
}

fn last_outcome_after(outcome: Outcome) -> Option<LastOutcome> {
    let (j, clock) = (MemJournal::new(), VirtualClock::new(0));
    let mut e = Engine::open(
        j,
        Arc::new(clock.clone()),
        vec![Registration::new("shrugger", Shrugger).with_mode(Mode::Act)],
        1,
    )
    .unwrap();
    e.submit("b1", "b", EventKind::new("build", "mail"))
        .unwrap();
    e.run_until_idle().unwrap();
    let key = e.pending_effects()[0].key.clone();
    e.complete(&key, outcome).unwrap();
    e.run_until_idle().unwrap();
    e.status()
        .tasks
        .iter()
        .find(|t| t.name == "shrugger")
        .unwrap()
        .last_outcome
}

#[test_id(tics897)]
#[test]
fn the_last_failure_is_kept_through_a_quiet_fire_and_a_later_success() {
    let (j, clock) = (MemJournal::new(), VirtualClock::new(0));
    let mut e = Engine::open(
        j,
        Arc::new(clock.clone()),
        vec![Registration::new("shrugger", Shrugger).with_mode(Mode::Act)],
        1,
    )
    .unwrap();
    let failure = |e: &Engine| {
        e.status()
            .tasks
            .iter()
            .find(|t| t.name == "shrugger")
            .unwrap()
            .last_failure
            .clone()
    };
    e.submit("b1", "b", EventKind::new("build", "mail"))
        .unwrap();
    e.run_until_idle().unwrap();
    assert_eq!(failure(&e), None);
    let key = e.pending_effects()[0].key.clone();
    e.complete(&key, Outcome::Failed("bus gone".into()))
        .unwrap();
    e.run_until_idle().unwrap();
    let f = failure(&e).expect("the failed effect is kept");
    assert_eq!((f.effect.as_str(), f.detail.as_str()), ("mail", "bus gone"));
    e.submit("b2", "b", EventKind::new("build", "page"))
        .unwrap();
    e.run_until_idle().unwrap();
    let key = e.pending_effects()[0].key.clone();
    e.complete(&key, Outcome::Succeeded("ok".into())).unwrap();
    e.run_until_idle().unwrap();
    let t = e
        .status()
        .tasks
        .into_iter()
        .find(|t| t.name == "shrugger")
        .unwrap();
    assert_eq!(t.last_outcome, Some(LastOutcome::Quiet));
    assert_eq!(t.last_failure, Some(f));
}

#[test_id(t4t36pk)]
#[test]
fn a_timed_out_effect_is_kept_as_the_last_failure_with_no_detail() {
    let (j, clock) = (MemJournal::new(), VirtualClock::new(0));
    let mut e = Engine::open(
        j,
        Arc::new(clock.clone()),
        vec![Registration::new("shrugger", Shrugger).with_mode(Mode::Act)],
        1,
    )
    .unwrap();
    let failure = |e: &Engine| {
        e.status()
            .tasks
            .iter()
            .find(|t| t.name == "shrugger")
            .unwrap()
            .last_failure
            .clone()
            .expect("a failure is kept")
    };
    e.submit("b1", "b", EventKind::new("build", "mail"))
        .unwrap();
    e.run_until_idle().unwrap();
    let key = e.pending_effects()[0].key.clone();
    e.complete(&key, Outcome::TimedOut).unwrap();
    e.run_until_idle().unwrap();
    let f = failure(&e);
    assert_eq!((f.effect.as_str(), f.detail.as_str()), ("mail", ""));
}

struct Bulky;
impl Handler for Bulky {
    fn interests(&self) -> &[EventKindTag] {
        &["build"]
    }
    fn handle(&self, _: &Ctx, _: &Projection, _: &Event) -> Vec<Command> {
        vec![Command::Effect(EffectSpec {
            name: "write".into(),
            input: "x".repeat(runtime::engine::EFFECT_INPUT_MAX + 1),
            deadline_ms: 10_000,
            key: "w".into(),
        })]
    }
}

#[test_id(tcjgkt4)]
#[test]
fn an_oversize_input_refused_at_request_is_the_last_failure() {
    let (j, clock) = (MemJournal::new(), VirtualClock::new(0));
    let mut e = Engine::open(
        j,
        Arc::new(clock.clone()),
        vec![Registration::new("bulky", Bulky).with_mode(Mode::Act)],
        1,
    )
    .unwrap();
    e.submit("b1", "b", EventKind::new("build", "")).unwrap();
    e.run_until_idle().unwrap();
    let f = e
        .status()
        .tasks
        .into_iter()
        .find(|t| t.name == "bulky")
        .unwrap()
        .last_failure
        .expect("the refusal is kept");
    assert_eq!(f.effect, "write");
    assert!(
        f.detail.contains("over the") && f.detail.contains("-byte bound"),
        "{f:?}"
    );
}

#[test_id(t9cn1hy)]
#[test]
fn a_failed_effect_the_handler_answers_with_nothing_stays_failed() {
    assert_eq!(
        last_outcome_after(Outcome::Failed("no".into())),
        Some(LastOutcome::Failed)
    );
}

#[test_id(tjfg99f)]
#[test]
fn a_succeeded_effect_the_handler_answers_with_nothing_ends_quiet() {
    assert_eq!(
        last_outcome_after(Outcome::Succeeded("ok".into())),
        Some(LastOutcome::Quiet)
    );
}

#[test_id(tz09fb3)]
#[test]
fn a_timed_out_effect_the_handler_answers_with_nothing_stays_timed_out() {
    assert_eq!(
        last_outcome_after(Outcome::TimedOut),
        Some(LastOutcome::TimedOut)
    );
}
