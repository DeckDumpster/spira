//! `serve_with` calls the effect runner only for a write whose request the journal committed.
//! "Committed" is the stored effect row: the history `conformance::trace` reads is shipped when
//! the event is queued, before the turn commits, so it cannot tell the two apart.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use runtime::host::{serve_with, EffectRunner, ServeOpts, Submit};
use runtime::journal::{Boot, FaultyJournal, Journal, Poison, Turn};
use runtime::offload::Pool;
use runtime::pools::PoolCaps;
use runtime::ports::WallClock;
use runtime::{
    Command, Ctx, EffectSpec, Engine, Event, EventKind, EventKindTag, Executor, Handler,
    MemJournal, Projection, Registration, RuntimeError, StreamKey, EFFECT_REQUESTED,
};
use tokio::sync::mpsc;

use crate::queued_deadline::until;

fn spec(name: &str, key: &str) -> EffectSpec {
    EffectSpec {
        name: name.into(),
        input: String::new(),
        deadline_ms: 60_000,
        key: key.into(),
    }
}

/// `start` asks for one write named by its body; `look` asks for a probe and a write in one turn.
struct Writes;
impl Handler for Writes {
    fn interests(&self) -> &[EventKindTag] {
        &["start", "look"]
    }
    fn handle(&self, _: &Ctx, _: &Projection, ev: &Event) -> Vec<Command> {
        let write = Command::Effect(spec(&ev.kind.body, &ev.kind.body));
        match ev.kind.tag.as_str() {
            "look" => vec![Command::Probe(spec("probe", "probe")), write],
            _ => vec![write],
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Run {
    name: String,
    /// The stored journal held this request's row when the runner was called.
    committed: bool,
}

struct Witness {
    store: Arc<dyn Journal>,
    runs: Mutex<Vec<Run>>,
}

impl Witness {
    fn runs(&self) -> Vec<Run> {
        self.runs.lock().unwrap().clone()
    }
}

impl EffectRunner for Witness {
    fn run(&self, key: &str, spec: &EffectSpec) -> Result<String, String> {
        let committed = self
            .store
            .boot()
            .unwrap()
            .effects
            .iter()
            .any(|r| r.request_id == key);
        self.runs.lock().unwrap().push(Run {
            name: spec.name.clone(),
            committed,
        });
        Ok(String::new())
    }
}

/// The engine's journal. Each commit first waits for every effect already launched to have run
/// (the effect pool is one FIFO worker), so an early launch is seen before the commit it beat.
struct Gate {
    faulty: Arc<FaultyJournal>,
    effects: Arc<Pool>,
    /// After the first commit that succeeds, every later one cannot tell until healed.
    out_after_first: AtomicBool,
    /// While set, a commit is stored and its reply is lost.
    losing_replies: AtomicBool,
}

impl Journal for Gate {
    fn record(&self, ev: &Event) {
        self.faulty.record(ev)
    }
    fn boot(&self) -> runtime::Result<Boot> {
        self.faulty.boot()
    }
    fn commit(&self, turn: &Turn) -> runtime::Result<()> {
        let (tx, rx) = std::sync::mpsc::channel();
        let _barrier = self
            .effects
            .offload("barrier", None, move || tx.send(()))
            .expect("the effect pool has room");
        rx.recv_timeout(Duration::from_secs(30))
            .expect("the effect pool drains");
        self.faulty.commit(turn)?;
        if self.out_after_first.swap(false, Ordering::SeqCst) {
            self.faulty.cannot_tell_times("commit", u32::MAX);
        }
        if self.losing_replies.load(Ordering::SeqCst) {
            return Err(RuntimeError::cannot_tell("cannot tell: the reply was lost"));
        }
        Ok(())
    }
    fn poison(&self, p: &Poison) -> runtime::Result<()> {
        self.faulty.poison(p)
    }
    fn poisoned(&self, stream: &StreamKey) -> runtime::Result<Option<Poison>> {
        self.faulty.poisoned(stream)
    }
    fn poisoned_all(&self) -> runtime::Result<Vec<Poison>> {
        self.faulty.poisoned_all()
    }
}

/// One more commit cannot tell, and the one after it succeeds.
fn heal(faulty: &FaultyJournal) {
    faulty.cannot_tell_next("commit");
}

struct Rig {
    store: Arc<MemJournal>,
    witness: Arc<Witness>,
    faulty: Arc<FaultyJournal>,
    gate: Arc<Gate>,
}

impl Rig {
    fn new() -> Self {
        let store = MemJournal::new();
        let witness = Arc::new(Witness {
            store: store.clone(),
            runs: Mutex::default(),
        });
        let faulty = FaultyJournal::new(store.clone());
        let gate = Arc::new(Gate {
            faulty: faulty.clone(),
            effects: Pool::new(1, 16),
            out_after_first: AtomicBool::new(false),
            losing_replies: AtomicBool::new(false),
        });
        Rig {
            store,
            witness,
            faulty,
            gate,
        }
    }

    fn engine(&self) -> Engine {
        Engine::open(
            self.gate.clone(),
            Arc::new(WallClock),
            vec![Registration::new("writes", Writes)],
            1,
        )
        .unwrap()
    }

    fn serve(
        &self,
        engine: Engine,
    ) -> (
        mpsc::Sender<Submit>,
        tokio::task::JoinHandle<runtime::Result<()>>,
    ) {
        let (tx, rx) = mpsc::channel(4);
        let opts = ServeOpts {
            pool: Some(self.gate.effects.clone()),
            ..ServeOpts::default()
        };
        (
            tx,
            tokio::spawn(serve_with(
                engine,
                Arc::new(WallClock),
                self.witness.clone(),
                PoolCaps::default(),
                rx,
                opts,
            )),
        )
    }

    fn committed_writes(&self) -> Vec<String> {
        self.store
            .commits()
            .into_iter()
            .flat_map(|t| t.effects)
            .map(|e| e.spec.name)
            .collect()
    }

    fn requests_in_history(&self) -> usize {
        runtime::conformance::trace(&*self.store)
            .iter()
            .filter(|t| t.2 == EFFECT_REQUESTED)
            .count()
    }
}

async fn drain(tx: mpsc::Sender<Submit>, serving: tokio::task::JoinHandle<runtime::Result<()>>) {
    drop(tx);
    tokio::time::timeout(Duration::from_secs(60), serving)
        .await
        .expect("the host drains")
        .unwrap()
        .expect("a clean stop");
}

fn ran(name: &str) -> Run {
    Run {
        name: name.into(),
        committed: true,
    }
}

#[test_id(t4o97ru)]
#[tokio::test]
async fn a_write_whose_own_commit_cannot_tell_runs_once_and_only_after_its_row_commits() {
    let rig = Rig::new();
    let (tx, serving) = rig.serve(rig.engine());
    rig.faulty.cannot_tell_times("commit", 2);
    tx.send(Submit::new("e1", "s", EventKind::new("start", "a")))
        .await
        .unwrap();
    until("the write to run", || !rig.witness.runs().is_empty()).await;
    drain(tx, serving).await;
    assert_eq!(rig.witness.runs(), [ran("a")]);
}

#[test_id(tmw857e)]
#[tokio::test]
async fn a_write_committed_before_a_later_commit_in_the_slice_cannot_tell_runs_during_the_retry() {
    let rig = Rig::new();
    rig.gate.out_after_first.store(true, Ordering::SeqCst);
    let mut engine = rig.engine();
    // Queued before the host starts, so both are in its first slice.
    engine
        .submit("e1", "s", EventKind::new("start", "a"))
        .unwrap();
    engine
        .submit("e2", "s", EventKind::new("start", "b"))
        .unwrap();
    let (tx, serving) = rig.serve(engine);

    until("the first write to run", || !rig.witness.runs().is_empty()).await;
    assert_eq!(rig.witness.runs(), [ran("a")]);
    assert_eq!(
        rig.committed_writes(),
        ["a"],
        "the second commit is still out"
    );

    heal(&rig.faulty);
    until("the second write to run", || rig.witness.runs().len() == 2).await;
    drain(tx, serving).await;
    assert_eq!(rig.witness.runs(), [ran("a"), ran("b")]);
}

#[test_id(t1r95rt)]
#[tokio::test]
async fn a_probe_runs_while_its_turns_commit_cannot_tell_and_the_write_beside_it_waits() {
    let rig = Rig::new();
    let (tx, serving) = rig.serve(rig.engine());
    rig.faulty.cannot_tell_times("commit", u32::MAX);
    tx.send(Submit::new("e1", "s", EventKind::new("look", "a")))
        .await
        .unwrap();

    until("the probe to run", || !rig.witness.runs().is_empty()).await;
    assert_eq!(
        rig.witness.runs(),
        [Run {
            name: "probe".into(),
            committed: false
        }]
    );
    assert!(rig.committed_writes().is_empty(), "nothing has committed");
    assert_eq!(
        rig.requests_in_history(),
        1,
        "history holds the write's request before any commit does"
    );

    heal(&rig.faulty);
    until("the write to run", || rig.witness.runs().len() == 2).await;
    drain(tx, serving).await;
    assert_eq!(
        rig.witness.runs(),
        [
            Run {
                name: "probe".into(),
                committed: false
            },
            ran("a")
        ]
    );
}

#[test_id(tgkvjqx)]
#[tokio::test]
async fn a_write_stored_by_a_commit_whose_reply_was_lost_waits_for_a_commit_that_answers() {
    let rig = Rig::new();
    rig.gate.losing_replies.store(true, Ordering::SeqCst);
    let (tx, serving) = rig.serve(rig.engine());
    tx.send(Submit::new("e1", "s", EventKind::new("start", "a")))
        .await
        .unwrap();

    until("the commit to be sent again", || {
        rig.store.commits().len() >= 2
    })
    .await;
    assert_eq!(
        rig.witness.runs(),
        [],
        "the row is stored, but no commit has answered"
    );

    rig.gate.losing_replies.store(false, Ordering::SeqCst);
    until("the write to run", || !rig.witness.runs().is_empty()).await;
    drain(tx, serving).await;
    assert_eq!(rig.witness.runs(), [ran("a")]);
}
