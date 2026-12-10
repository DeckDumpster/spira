//! `readiness-dependents` through the scheduler's own call path: the decider composed from its
//! declaration, the engine fetching what moved from a served `spira-lc` store under the task's
//! name, and its judgements asked of that store as `store.call`s.

use std::sync::{Arc, Mutex};

use decider::{Arg, Ask, Facts};
use deciders::readiness_dependents as rd;
use runtime::event::EventKind;
use runtime::facts::FactSource;
use runtime::journal::{Journal, StateRow, Turn};
use runtime::taskrig::TaskRig;
use runtime_host::facts::{store_call, StoreFacts, FETCH_BOUND, STORE_CALL};
use testkit::lc_store::LcStore;

use super::registration;

const DECLARATION: &str = include_str!("../task.toml");
const STATE: &str = "readiness-dependents.state";

/// The store's facts, remembering the revision each read of what moved started from.
struct Recording {
    store: StoreFacts,
    since: Arc<Mutex<Vec<String>>>,
}

impl FactSource for Recording {
    fn fetch(&self, task: &str, asks: &[Ask]) -> Result<Facts, String> {
        for ask in asks {
            if let Ask::Read { argv, .. } = ask {
                if let Some(Arg::Text(from)) = argv.iter().skip_while(|a| **a != Arg::text("--since")).nth(1) {
                    self.since.lock().unwrap().push(from.clone());
                }
            }
        }
        self.store.fetch(task, asks)
    }
}

struct World {
    rig: TaskRig,
    stream: &'static str,
    tick: EventKind,
    since: Arc<Mutex<Vec<String>>>,
}

fn registration_of() -> runtime::event::Registration {
    registration::<rd::Decide>(
        DECLARATION,
        &[("SPIRA_RUNTIME_READINESS_DEPENDENTS_SECS", "45")],
    )
    .1
}

/// The row over `store`; a store call runs on the store unless `judged` answers it.
fn world(store: &LcStore, judged: Option<&'static str>) -> World {
    let reg = registration_of();
    let (_, stream, tick) = task_kernel::decide::boot(rd::NAME);
    let socket = store.socket().to_path_buf();
    let since = Arc::new(Mutex::new(vec![]));
    let rig = TaskRig::new(1, reg)
        .expect("the row boots")
        .with_facts(Arc::new(Recording {
            store: StoreFacts {
                lc_socket: socket.clone(),
                bound: FETCH_BOUND,
            },
            since: since.clone(),
        }))
        .double(STORE_CALL, move |input| match judged {
            Some(answer) => Ok(answer.to_string()),
            None => runtime::ports::task_scope::as_task(rd::NAME, || {
                store_call(&socket, FETCH_BOUND, input)
            }),
        });
    World {
        rig,
        stream,
        tick,
        since,
    }
}

impl World {
    /// The carry a predecessor journaled, as main stores it (a row for each field of the carry),
    /// handed to a runtime that restarts.
    fn resumed_from(&mut self, through: &str) {
        let row = StateRow {
            task: rd::NAME.into(),
            skey: "through".into(),
            value: through.into(),
            at: 0,
        };
        self.rig
            .journal
            .commit(&Turn {
                state: vec![row],
                tasks: [rd::NAME.to_string()].into(),
                ..Turn::default()
            })
            .expect("the carry is stored");
        self.rig.reopen(registration_of()).expect("the runtime restarts");
    }

    fn woken(&mut self) {
        self.rig
            .tick(self.stream, self.tick.clone())
            .expect("the turn reads the store");
        self.rig.advance(0).expect("the turns that follow run");
    }

    fn calls(&self) -> Vec<Vec<String>> {
        self.rig
            .requested()
            .iter()
            .filter(|q| q.name == STORE_CALL)
            .filter_map(|q| decider::store_argv(&q.input))
            .collect()
    }

    fn states(&self) -> usize {
        self.rig
            .journaled()
            .iter()
            .filter(|e| e.kind.tag == STATE)
            .count()
    }
}

fn head(store: &LcStore) -> u64 {
    let seen: serde_json::Value =
        serde_json::from_str(&store.ok(&["event-seq", "--head"])).expect("event-seq is json");
    seen["seq"].as_u64().expect("event-seq names a seq")
}

fn hold(store: &LcStore, id: &str) {
    store.ok(&[
        "event",
        "bead",
        id,
        "--expect",
        "READY",
        "--version",
        "0",
        "--actor",
        "t",
        "--kind",
        r#"{"Hold":{"kind":"Manual","cause":"manual-hold","detail":"t"}}"#,
    ]);
}

#[test_id(tn29lno)]
#[test]
fn a_record_changed_after_the_carried_revision_is_judged_through_the_stores_new_verb_and_the_read_is_the_tasks(
) {
    let store = LcStore::serving("readiness-dependents-judged");
    store.ok(&["create-bead", "sp-a", "--repo", "spira", "--ready"]);
    let carried = head(&store);
    hold(&store, "sp-a");
    let mut w = world(&store, None);
    w.resumed_from(&carried.to_string());
    w.woken();
    assert_eq!(
        w.since.lock().unwrap().last().map(String::as_str),
        Some(carried.to_string().as_str()),
        "the look starts at the revision the predecessor journaled"
    );
    assert_eq!(
        w.calls(),
        [["republish-dependents", "--changed", "sp-a"].map(String::from)]
    );
    let said: Vec<String> = w
        .rig
        .journaled()
        .iter()
        .filter(|e| e.kind.tag == runtime::event::EFFECT_FAILED)
        .map(|e| e.kind.body.clone())
        .collect();
    assert!(
        said.iter().any(|b| b.contains("republish-dependents") && !b.contains("usage: spira-lc")),
        "the store served the verb, and a store with no planning plane cannot tell: {said:?}"
    );
    let stats: serde_json::Value =
        serde_json::from_str(&store.ok(&["stats"])).expect("stats is json");
    let under_the_task = |verb: &str| {
        stats["callers"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|c| c["verb"] == verb && c["task"] == "readiness-dependents")
    };
    assert!(under_the_task("event-seq"), "the reads are the task's: {stats}");
    assert!(under_the_task("republish-dependents"), "the judgement is the task's: {stats}");
}

#[test_id(tju3oq1)]
#[test]
fn a_turn_that_moves_only_the_revision_journals_nothing_and_the_next_reads_from_it_and_a_judged_slice_journals(
) {
    let store = LcStore::serving("readiness-dependents-journal");
    store.ok(&["create-bead", "sp-a", "--repo", "spira", "--ready"]);
    let carried = head(&store);
    store.ok(&["create-bead", "sp-b", "--repo", "spira", "--ready"]);
    let moved = head(&store);
    assert!(moved > carried);
    let mut w = world(&store, Some("1\n"));
    w.resumed_from(&carried.to_string());
    w.woken();
    assert_eq!(w.states(), 0, "the quiet look journaled nothing");
    assert!(w.calls().is_empty());
    w.rig.boot_again().expect("the next turn runs");
    assert_eq!(
        w.since.lock().unwrap().last().map(String::as_str),
        Some(moved.to_string().as_str()),
        "the next look starts at the revision the quiet one moved to"
    );
    hold(&store, "sp-a");
    w.rig.boot_again().expect("the next turn runs");
    w.rig.advance(0).expect("the judgement is answered");
    assert_eq!(w.calls().len(), 1, "{:?}", w.calls());
    assert_eq!(w.states(), 1, "the judged slice moved the revision and journaled it");
}

#[test_id(tgi8mf8)]
#[test]
fn a_carry_with_no_revision_takes_the_head_as_its_baseline_and_journals_it_once() {
    let store = LcStore::serving("readiness-dependents-baseline");
    store.ok(&["create-bead", "sp-a", "--repo", "spira", "--ready"]);
    hold(&store, "sp-a");
    let mut w = world(&store, Some("1\n"));
    w.resumed_from("null");
    w.woken();
    assert!(w.calls().is_empty(), "nothing before the baseline is judged");
    assert_eq!(w.states(), 1);
    let journaled = w
        .rig
        .journaled()
        .into_iter()
        .rfind(|e| e.kind.tag == STATE)
        .expect("the baseline is journaled");
    let carry: rd::Carry = serde_json::from_str(&journaled.kind.body).expect("the carry parses");
    assert_eq!(carry.through, Some(head(&store)));
}
