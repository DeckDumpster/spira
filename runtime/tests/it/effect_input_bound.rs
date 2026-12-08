//! An effect input over `EFFECT_INPUT_MAX` is refused at request, so no turn grows too big for
//! the journal to commit; `passed_at` marks the last turn that did commit.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use runtime::engine::EFFECT_INPUT_MAX;
use runtime::host::{serve_with, EffectRunner, ServeOpts, Submit};
use runtime::journal::{
    Boot, FaultyJournal, Journal, Poison, StateRow, Turn, HALTED_KEY, HELD_KEY, SCHEDULER_TASK,
};
use runtime::pools::PoolCaps;
use runtime::ports::{Clock, VirtualClock};
use runtime::*;
use tokio::sync::mpsc;

use crate::queued_deadline::until;

/// What spira-lc's deadline amounts to: a turn encoding past this never commits.
const TURN_ENCODED_MAX: usize = 8 << 20;
/// Just past what could commit: a bigger input only lengthens the turn that tick 1 waits behind.
const BIG: usize = TURN_ENCODED_MAX + 1;

struct Deadlined(Arc<MemJournal>);

impl Journal for Deadlined {
    fn record(&self, ev: &Event) {
        self.0.record(ev)
    }
    fn boot(&self) -> runtime::Result<Boot> {
        self.0.boot()
    }
    fn commit(&self, turn: &Turn) -> runtime::Result<()> {
        if serde_json::to_vec(turn).unwrap().len() > TURN_ENCODED_MAX {
            return Err(RuntimeError::cannot_tell("cannot tell: deadline"));
        }
        self.0.commit(turn)
    }
    fn poison(&self, p: &Poison) -> runtime::Result<()> {
        self.0.poison(p)
    }
    fn poisoned(&self, stream: &StreamKey) -> runtime::Result<Option<Poison>> {
        self.0.poisoned(stream)
    }
    fn poisoned_all(&self) -> runtime::Result<Vec<Poison>> {
        self.0.poisoned_all()
    }
}

/// Each outcome heard, and the effect name its request in the view gives.
type Heard = Arc<Mutex<Vec<(String, Option<String>)>>>;

/// Asks once for an effect of `len` bytes on `go`, and keeps what it hears of it.
struct Asker {
    len: usize,
    failed: Heard,
}

impl Handler for Asker {
    fn interests(&self) -> &[EventKindTag] {
        &["go", EFFECT_FAILED, EFFECT_SUCCEEDED, EFFECT_TIMED_OUT]
    }
    fn handle(&self, _: &Ctx, view: &Projection, ev: &Event) -> Vec<Command> {
        if ev.kind.tag == "go" {
            return vec![Command::Effect(EffectSpec {
                name: "write".into(),
                input: String::from_utf8(vec![b'x'; self.len]).unwrap(),
                deadline_ms: 30_000,
                key: "w".into(),
            })];
        }
        let asked = view
            .events(&ev.stream)
            .iter()
            .rev()
            .find(|e| ev.cause.as_ref() == Some(&e.id) && e.kind.tag == EFFECT_REQUESTED);
        let name = asked.map(|e| {
            serde_json::from_str::<serde_json::Value>(&e.kind.body).unwrap()["spec"]["name"]
                .as_str()
                .unwrap()
                .to_string()
        });
        self.failed
            .lock()
            .unwrap()
            .push((format!("{} {}", ev.kind.tag, ev.kind.body), name));
        vec![]
    }
}

struct Heartbeat(Arc<AtomicUsize>);

impl Handler for Heartbeat {
    fn interests(&self) -> &[EventKindTag] {
        &["arm", "beat"]
    }
    fn handle(&self, ctx: &Ctx, _: &Projection, ev: &Event) -> Vec<Command> {
        if ev.kind.tag == "beat" {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
        vec![Command::Timer {
            at: ctx.now() + 1000,
            kind: EventKind::new("beat", ""),
        }]
    }
}

struct Succeeds(Arc<Mutex<Vec<usize>>>);

impl EffectRunner for Succeeds {
    fn run(&self, _: &str, spec: &runtime::EffectSpec) -> std::result::Result<String, String> {
        self.0.lock().unwrap().push(spec.input.len());
        Ok(String::new())
    }
}

fn refusals(sink: &MemSink) -> Vec<Fields> {
    sink.records()
        .into_iter()
        .filter(|r| r.get("unit").is_some_and(|u| *u == "effect.refused".into()))
        .collect()
}

#[test_id(tjzetei)]
#[tokio::test]
async fn an_input_too_big_to_commit_is_refused_and_the_other_task_keeps_ticking() {
    let mem = MemJournal::new();
    let clock = VirtualClock::new(1_000);
    let failed = Arc::new(Mutex::new(vec![]));
    let beats = Arc::new(AtomicUsize::new(0));
    let regs = vec![
        Registration::new(
            "task.a",
            Asker {
                len: BIG,
                failed: failed.clone(),
            },
        )
        .with_mode(Mode::Act),
        Registration::new("task.b", Heartbeat(beats.clone())),
    ];
    let engine = Engine::open(
        Arc::new(Deadlined(mem.clone())),
        Arc::new(clock.clone()),
        regs,
        1,
    )
    .unwrap();
    let sink = MemSink::new();
    let engine = engine.with_sink(sink.clone());
    let ran = Arc::new(Mutex::new(vec![]));
    let opts = ServeOpts {
        sink: Some(sink.clone()),
        max_sleep_ms: Some(5),
        ..ServeOpts::default()
    };
    let (tx, rx) = mpsc::channel::<Submit>(4);
    let serving = tokio::spawn(serve_with(
        engine,
        Arc::new(clock.clone()),
        Arc::new(Succeeds(ran.clone())),
        PoolCaps::default(),
        rx,
        opts,
    ));
    tx.send(Submit::new("b1", "b", EventKind::new("arm", "")))
        .await
        .unwrap();
    let armed = || {
        sink.records().iter().any(|r| {
            r.get("unit") == Some(&"dispatch".into()) && r.get("event.kind") == Some(&"arm".into())
        })
    };
    until("b arm", armed).await;
    tx.send(Submit::new("a1", "a", EventKind::new("go", "")))
        .await
        .unwrap();
    for second in 1..=10 {
        clock.advance(1000);
        until(&format!("tick {second} of task.b"), || {
            beats.load(Ordering::SeqCst) >= second
        })
        .await;
    }
    until("task.a's failed outcome", || {
        !failed.lock().unwrap().is_empty()
    })
    .await;
    drop(tx);
    tokio::time::timeout(Duration::from_secs(60), serving)
        .await
        .expect("the host drains")
        .unwrap()
        .expect("a clean stop");

    let failed = failed.lock().unwrap().clone();
    let want = format!("effect.failed task.a: effect write input is {BIG} bytes, over the {EFFECT_INPUT_MAX}-byte bound");
    assert_eq!(
        failed,
        vec![(want, Some("write".to_string()))],
        "one failed outcome, its request readable from the view"
    );
    let refused = refusals(&sink);
    assert_eq!(refused.len(), 1, "{refused:?}");
    for (field, value) in [
        ("handler", Value::from("task.a")),
        ("effect.kind", "write".into()),
        ("effect.key", "w".into()),
        ("outcome", "refused".into()),
        ("effect.refusal", "input_over_bound".into()),
        ("effect.input_bytes", (BIG as u64).into()),
        ("effect.input_max", (EFFECT_INPUT_MAX as u64).into()),
    ] {
        assert_eq!(refused[0].get(field), Some(&value), "{field}");
    }
    assert!(
        ran.lock().unwrap().is_empty(),
        "a refused effect never runs"
    );
    assert!(
        mem.commits()
            .iter()
            .all(|t| serde_json::to_vec(t).unwrap().len() < EFFECT_INPUT_MAX),
        "no journaled turn holds the input"
    );
    assert!(
        mem.log()
            .iter()
            .all(|e| e.kind.body.len() < EFFECT_INPUT_MAX),
        "no history event holds the input"
    );
}

fn asking(len: usize) -> (Arc<MemJournal>, Engine, Arc<MemSink>, Heard) {
    let (j, sink, failed) = (
        MemJournal::new(),
        MemSink::new(),
        Arc::new(Mutex::new(vec![])),
    );
    let regs = vec![Registration::new(
        "task.a",
        Asker {
            len,
            failed: failed.clone(),
        },
    )
    .with_mode(Mode::Act)];
    let e = Engine::open(j.clone(), Arc::new(VirtualClock::new(0)), regs, 1)
        .unwrap()
        .with_sink(sink.clone());
    (j, e, sink, failed)
}

#[test_id(tes8zor)]
#[test]
fn an_input_of_exactly_the_bound_is_journaled_and_run() {
    let (j, mut e, sink, failed) = asking(EFFECT_INPUT_MAX);
    e.submit("a1", "a", EventKind::new("go", "")).unwrap();
    e.run_until_idle().unwrap();
    let pending = e.pending_effects();
    assert_eq!(
        pending
            .iter()
            .map(|p| p.spec.input.len())
            .collect::<Vec<_>>(),
        vec![EFFECT_INPUT_MAX]
    );
    assert!(
        j.commits().iter().any(|t| t
            .effects
            .iter()
            .any(|r| r.spec.input.len() == EFFECT_INPUT_MAX)),
        "journaled"
    );
    assert!(refusals(&sink).is_empty());
    e.complete(&pending[0].key, Outcome::Succeeded("done".into()))
        .unwrap();
    e.run_until_idle().unwrap();
    assert_eq!(
        *failed.lock().unwrap(),
        vec![(
            "effect.succeeded done".to_string(),
            Some("write".to_string())
        )]
    );
}

#[test_id(tzolt6v)]
#[test]
fn a_halted_scheduler_refuses_an_oversize_write_rather_than_holding_it() {
    let (j, mut e, sink, failed) = asking(EFFECT_INPUT_MAX + 1);
    e.submit("h1", HALT_STREAM, EventKind::new(SCHEDULER_HALTED, ""))
        .unwrap();
    e.submit("a1", "a", EventKind::new("go", "")).unwrap();
    e.run_until_idle().unwrap();
    assert_eq!(e.status().held, 0);
    assert_eq!(refusals(&sink).len(), 1);
    assert_eq!(failed.lock().unwrap().len(), 1);
    assert!(e.status().tasks[0].in_flight.is_empty() && e.pending_effects().is_empty());
    assert!(j
        .commits()
        .iter()
        .all(|t| serde_json::to_vec(t).unwrap().len() < EFFECT_INPUT_MAX));
}

#[test_id(tz2wfg6)]
#[test]
fn a_resume_refuses_an_oversize_write_already_in_the_held_list() {
    let (j, sink, failed) = (MemJournal::new(), MemSink::new(), Heard::default());
    let spec = EffectSpec {
        name: "write".into(),
        input: "x".repeat(EFFECT_INPUT_MAX + 1),
        deadline_ms: 30_000,
        key: "w".into(),
    };
    let body = serde_json::json!({ "stream": "a", "task": "task.a", "spec": spec }).to_string();
    let held = Event {
        id: EventId("held-1".into()),
        stream: StreamKey(HALT_STREAM.into()),
        kind: EventKind::new(EFFECT_HELD, &body),
        at: 0,
        cause: None,
        correlation: CorrelationId("c".into()),
    };
    let row = |skey: &str, value: String| StateRow {
        task: SCHEDULER_TASK.into(),
        skey: skey.into(),
        value,
        at: 0,
    };
    j.commit(&Turn {
        state: vec![
            row(HALTED_KEY, "1".into()),
            row(HELD_KEY, serde_json::to_string(&[held]).unwrap()),
        ],
        ..Turn::default()
    })
    .unwrap();
    let regs = vec![Registration::new(
        "task.a",
        Asker {
            len: 0,
            failed: failed.clone(),
        },
    )
    .with_mode(Mode::Act)];
    let mut e = Engine::open(j.clone(), Arc::new(VirtualClock::new(0)), regs, 1)
        .unwrap()
        .with_sink(sink.clone());
    assert_eq!(e.status().held, 1, "the old write is held");
    e.submit("r1", HALT_STREAM, EventKind::new(SCHEDULER_RESUMED, ""))
        .unwrap();
    e.run_until_idle().unwrap();
    assert_eq!(e.status().held, 0);
    assert!(e.pending_effects().is_empty());
    assert_eq!(refusals(&sink).len(), 1);
    assert_eq!(failed.lock().unwrap().len(), 1);
    assert!(j
        .commits()
        .iter()
        .skip(1)
        .all(|t| serde_json::to_vec(t).unwrap().len() < EFFECT_INPUT_MAX));
}

struct Echo;
impl Handler for Echo {
    fn interests(&self) -> &[EventKindTag] {
        &["ping"]
    }
    fn handle(&self, _: &Ctx, _: &Projection, ev: &Event) -> Vec<Command> {
        vec![Command::Emit(EventKind::new("pong", &ev.id.0))]
    }
}

#[test_id(th270rt)]
#[test]
fn passed_at_stays_at_the_last_committed_turn_while_every_commit_cannot_tell() {
    let faulty = FaultyJournal::new(MemJournal::new());
    let clock = VirtualClock::new(5_000);
    let mut e = Engine::open(
        faulty.clone(),
        Arc::new(clock.clone()),
        vec![Registration::new("echo", Echo)],
        1,
    )
    .unwrap();
    assert_eq!(e.status().passed_at, None, "no turn has run");
    e.submit("p1", "s", EventKind::new("ping", "")).unwrap();
    e.run_slice(100).unwrap();
    assert_eq!(e.status().passed_at, Some(5_000));
    faulty.cannot_tell_times("commit", u32::MAX);
    e.submit("p2", "s", EventKind::new("ping", "")).unwrap();
    for _ in 0..20 {
        clock.advance(10_000);
        assert!(e.run_slice(100).unwrap_err().is_cannot_tell());
        let s = e.status();
        assert_eq!((s.at, s.passed_at), (clock.now_ms(), Some(5_000)));
    }
    assert_eq!(clock.now_ms(), 205_000);
}

fn echoing() -> (Arc<FaultyJournal>, VirtualClock, Engine) {
    let faulty = FaultyJournal::new(MemJournal::new());
    let clock = VirtualClock::new(5_000);
    let e = Engine::open(
        faulty.clone(),
        Arc::new(clock.clone()),
        vec![Registration::new("echo", Echo)],
        1,
    )
    .unwrap();
    (faulty, clock, e)
}

/// One slice 10 s later, with a `ping` on `stream` if one is named: the `passed_at` it leaves.
/// A refused turn quarantines its stream, so each ping that must reach the store takes a new one.
fn slice(e: &mut Engine, clock: &VirtualClock, ping: Option<&str>) -> Option<u64> {
    clock.advance(10_000);
    if let Some(stream) = ping {
        e.submit(
            &format!("ping-{stream}"),
            stream,
            EventKind::new("ping", ""),
        )
        .unwrap();
    }
    e.run_slice(100).unwrap();
    e.status().passed_at
}

#[test_id(te8uwtp)]
#[test]
fn passed_at_stays_at_the_last_committed_turn_while_the_store_refuses_every_commit() {
    let (faulty, clock, mut e) = echoing();
    e.submit("p1", "s", EventKind::new("ping", "")).unwrap();
    e.run_slice(100).unwrap();
    assert_eq!(e.status().passed_at, Some(5_000));
    faulty.refuse_times("commit", u32::MAX);
    for i in 0..20 {
        assert_eq!(
            slice(&mut e, &clock, Some(&format!("s{i}"))),
            Some(5_000),
            "refused slice {i}"
        );
        assert_eq!(
            slice(&mut e, &clock, None),
            Some(5_000),
            "idle slice after refusal {i}"
        );
    }
}

#[test_id(ta17eej)]
#[test]
fn after_one_refusal_passed_at_moves_again_only_once_a_turn_commits() {
    let (faulty, clock, mut e) = echoing();
    assert_eq!(slice(&mut e, &clock, Some("a")), Some(15_000));
    faulty.refuse_next("commit");
    let refused = slice(&mut e, &clock, Some("b"));
    assert_eq!(
        slice(&mut e, &clock, None),
        refused,
        "an idle slice after the refusal"
    );
    assert_eq!(refused, Some(15_000), "the refused slice");
    assert_eq!(
        slice(&mut e, &clock, Some("c")),
        Some(45_000),
        "a committed turn"
    );
    assert_eq!(slice(&mut e, &clock, None), Some(55_000), "idle again");
}

#[test_id(t9zo0p0)]
#[test]
fn a_turn_committed_after_a_refused_one_in_the_same_slice_advances_passed_at() {
    let (faulty, clock, mut e) = echoing();
    faulty.refuse_next("commit");
    e.submit("a", "a", EventKind::new("ping", "")).unwrap();
    assert_eq!(slice(&mut e, &clock, Some("b")), Some(15_000));
}

#[test_id(tpu0gd1)]
#[test]
fn an_idle_runtime_that_was_never_refused_keeps_passed_at_fresh() {
    let (_, clock, mut e) = echoing();
    assert_eq!(slice(&mut e, &clock, None), Some(15_000));
    assert_eq!(slice(&mut e, &clock, None), Some(25_000));
}
