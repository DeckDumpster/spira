//! `design-asks` through the scheduler's own call path: the row composed from its declaration, the
//! engine fetching the held asks from a served `spira-lc` store under the task's name, and the host
//! program's `design-asks.observe` answered by its double. The open asks' plan read needs the
//! content store, which a throwaway store has none of, so it is handed over as printed.

use std::sync::{Arc, Mutex};

use decider::{Ask, Facts};
use deciders::design_asks::{Observed, Page, Wanted, ASKS, OBSERVE};
use runtime::event::EventKind;
use runtime::facts::FactSource;
use runtime::taskrig::TaskRig;
use runtime_host::facts::{StoreFacts, FETCH_BOUND};
use testkit::lc_store::LcStore;

use super::{reads_and_undeclared, registration};

const DECLARATION: &str = include_str!("../task.toml");
const LABEL: &str = "needs-someone";
const INTERVAL_SECS: u64 = 600;

/// The store's facts, with the open asks read as `open` says.
struct Printed {
    store: StoreFacts,
    open: String,
    plan_reads: Arc<Mutex<Vec<Vec<decider::Arg>>>>,
}

impl FactSource for Printed {
    fn fetch(&self, task: &str, asks: &[Ask]) -> Result<Facts, String> {
        let (plan, rest): (Vec<Ask>, Vec<Ask>) = asks
            .iter()
            .cloned()
            .partition(|a| matches!(a, Ask::Read { fact, .. } if fact == ASKS));
        for ask in &plan {
            if let Ask::Read { argv, .. } = ask {
                self.plan_reads.lock().unwrap().push(argv.clone());
            }
        }
        let mut facts = self.store.fetch(task, &rest)?;
        facts.reads.insert(ASKS.into(), self.open.clone());
        Ok(facts)
    }
}

fn page(status: &str) -> Page {
    Page {
        rel: "wiki/projects/p/designs/layout.md".into(),
        status: status.into(),
        writer: "sp-writer".into(),
        urls: vec![],
    }
}

fn open_asks(descriptions: &[&str]) -> String {
    let items: Vec<_> = descriptions
        .iter()
        .enumerate()
        .map(|(n, d)| serde_json::json!({"id": format!("ask-{n}"), "description": d}))
        .collect();
    serde_json::json!({"watermark": 1, "items": items}).to_string()
}

struct Case {
    rig: TaskRig,
    stream: &'static str,
    tick: EventKind,
    asked: Arc<Mutex<Vec<String>>>,
    plan_reads: Arc<Mutex<Vec<Vec<decider::Arg>>>>,
}

fn case(store: &LcStore, mail: &testkit::TempDir, observed: Observed, open: &str) -> Case {
    let (declared, reg) = registration::<deciders::design_asks::Decide>(
        DECLARATION,
        &[
            ("SPIRA_RUNTIME_DESIGN_ASKS_SECS", &INTERVAL_SECS.to_string()),
            ("SPIRA_ASK_LABEL", LABEL),
            ("SPIRA_MAIL", &mail.path().display().to_string()),
        ],
    );
    assert_eq!(declared.mode, task_declaration::Mode::Act);
    let (_, stream, tick) = task_kernel::decide::boot(&declared.name);
    let asked = Arc::new(Mutex::new(vec![]));
    let plan_reads = Arc::new(Mutex::new(vec![]));
    let log = asked.clone();
    let rig = TaskRig::new(1, reg)
        .expect("the row boots")
        .with_facts(Arc::new(Printed {
            store: StoreFacts {
                lc_socket: store.socket().to_path_buf(),
                bound: FETCH_BOUND,
            },
            open: open.to_string(),
            plan_reads: plan_reads.clone(),
        }))
        .double(OBSERVE, move |input| {
            log.lock().unwrap().push(input.to_string());
            Ok(serde_json::to_string(&observed).unwrap())
        })
        .double("watch.publish", |_| Ok(String::new()));
    Case {
        rig,
        stream,
        tick,
        asked,
        plan_reads,
    }
}

fn publishes(rig: &TaskRig) -> Vec<serde_json::Value> {
    rig.requested()
        .iter()
        .filter(|q| q.name == "watch.publish")
        .map(|q| serde_json::from_str(&q.input).expect("a publish is json"))
        .collect()
}

fn run_wakes(c: &mut Case) {
    c.rig
        .tick(c.stream, c.tick.clone())
        .expect("the tick carries the label");
    c.rig.advance(0).expect("the wake at once reads the store");
}


#[test_id(tg6cs1q)]
#[test]
fn a_draft_page_no_ask_names_is_published_once_and_the_store_reads_are_the_tasks() {
    let store = LcStore::serving("design-asks-it");
    let observed = Observed {
        pages: vec![page("draft")],
        ..Observed::default()
    };
    let mut c = case(&store, &testkit::TempDir::new("design-asks-mail"), observed, &open_asks(&["nothing about the page"]));
    run_wakes(&mut c);
    let sent = publishes(&c.rig);
    assert_eq!(sent.len(), 1, "{:?}", c.rig.requested());
    assert_eq!(sent[0]["prefix"], "watch/design-asks");
    let line = sent[0]["set"]["all"]["text"].as_str().unwrap();
    assert!(
        line.starts_with("DESIGN WITHOUT ASK: wiki/projects/p/designs/layout.md is draft"),
        "{line}"
    );
    assert!(line.contains("written by sp-writer"), "{line}");
    let wanted: Wanted = serde_json::from_str(&c.asked.lock().unwrap()[0]).unwrap();
    assert!(wanted.mail);
    let reads = c.plan_reads.lock().unwrap().clone();
    assert!(reads[0].contains(&decider::Arg::text("")), "no label carried yet");
    assert!(reads.last().unwrap().contains(&decider::Arg::text(LABEL)));
    let (read, undeclared) = reads_and_undeclared(&store, &deciders_declared());
    assert!(
        read.contains(&"lifecycle/".to_string()),
        "the held asks are read under design-asks: {read:?}"
    );
    assert_eq!(undeclared, Vec::<String>::new());
}

fn deciders_declared() -> task_declaration::Declaration {
    task_declaration::parse(DECLARATION).expect("the declaration parses")
}


#[test_id(t0rmsyg)]
#[test]
fn a_page_an_open_ask_names_is_published_for_no_condition() {
    let store = LcStore::serving("design-asks-it-covered");
    let observed = Observed {
        pages: vec![page("draft")],
        ..Observed::default()
    };
    let mut c = case(&store, &testkit::TempDir::new("design-asks-mail"), observed, &open_asks(&["review wiki/projects/p/designs/layout.md"]));
    run_wakes(&mut c);
    assert!(publishes(&c.rig).is_empty(), "{:?}", c.rig.requested());
}


#[test_id(t1a49no)]
#[test]
fn a_condition_journaled_before_the_move_and_still_held_is_not_published_again() {
    let store = LcStore::serving("design-asks-it-resume");
    let observed = Observed {
        pages: vec![page("draft")],
        ..Observed::default()
    };
    let line = "DESIGN WITHOUT ASK: wiki/projects/p/designs/layout.md is draft and no open ask names it (written by sp-writer); post one with work ask --class design";
    let journaled = serde_json::json!({"watch": {
        "held": [{"id": "wiki/projects/p/designs/layout.md/draft", "subject": "all", "line": line}],
        "published": {"all": {"level": "P2", "text": line, "since": 1, "at": 1}},
    }});
    let mut c = case(&store, &testkit::TempDir::new("design-asks-mail"), observed, &open_asks(&[]));
    c.rig
        .deliver(
            c.stream,
            EventKind::new("design-asks.state", &journaled.to_string()),
        )
        .expect("the carry is journaled");
    run_wakes(&mut c);
    assert!(publishes(&c.rig).is_empty(), "{:?}", c.rig.requested());
    assert_eq!(c.asked.lock().unwrap().len(), 1, "the pages were asked for");
}
