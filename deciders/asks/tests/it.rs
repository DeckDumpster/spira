//! `asks` through the scheduler's own call path: the row composed from its declaration, the engine
//! fetching the items' states from a served `spira-lc` store under the task's name with the
//! `work-bead:` ids the task carried, with a double standing by for `design-asks.observe` to show it
//! is never asked. The open asks' plan read needs the content store, which a throwaway store has
//! none of, so it is handed over as printed.

use std::sync::{Arc, Mutex};

use decider::{Arg, Ask, Facts};
use deciders::asks::{ASKS, STATES};
use deciders::design_asks::{Observed, Page, OBSERVE};
use runtime::event::EventKind;
use runtime::facts::FactSource;
use runtime::taskrig::TaskRig;
use runtime_host::facts::{StoreFacts, FETCH_BOUND};
use testkit::lc_store::LcStore;

use super::{reads_and_undeclared, registration};

const DECLARATION: &str = include_str!("../task.toml");
const LABEL: &str = "needs-someone";
const INTERVAL_SECS: u64 = 60;

/// The store's facts, with the open asks read as `open` says, the items' states read as `settled`
/// says when it is given, and each states read recorded.
struct Printed {
    store: StoreFacts,
    open: String,
    settled: Option<serde_json::Value>,
    states: Arc<Mutex<Vec<Vec<Arg>>>>,
}

impl FactSource for Printed {
    fn fetch(&self, task: &str, asks: &[Ask]) -> Result<Facts, String> {
        let rest: Vec<Ask> = asks
            .iter()
            .filter(|a| !matches!(a, Ask::Read { fact, .. } if fact == ASKS))
            .cloned()
            .collect();
        for ask in &rest {
            if let Ask::Read { fact, argv } = ask {
                if fact == STATES {
                    self.states.lock().unwrap().push(argv.clone());
                }
            }
        }
        let mut facts = self.store.fetch(task, &rest)?;
        facts.reads.insert(ASKS.into(), self.open.clone());
        if let Some(settled) = &self.settled {
            facts.reads.insert(STATES.into(), settled.to_string());
        }
        Ok(facts)
    }
}

fn open_asks(asks: &[(&str, &[&str], &str)]) -> String {
    let items: Vec<_> = asks
        .iter()
        .map(|(id, beads, description)| {
            let labels: Vec<String> = beads.iter().map(|b| format!("work-bead:{b}")).collect();
            serde_json::json!({"id": id, "labels": labels, "description": description})
        })
        .collect();
    serde_json::json!({"watermark": 1, "items": items}).to_string()
}

struct Case {
    rig: TaskRig,
    stream: &'static str,
    tick: EventKind,
    asked: Arc<Mutex<Vec<String>>>,
    states: Arc<Mutex<Vec<Vec<Arg>>>>,
}

fn case(
    store: &LcStore,
    pages: Vec<Page>,
    open: &str,
    settled: Option<serde_json::Value>,
) -> Case {
    let (declared, reg) = registration::<deciders::asks::Decide>(
        DECLARATION,
        &[
            ("SPIRA_RUNTIME_SWEEP_SECS", &INTERVAL_SECS.to_string()),
            ("SPIRA_ASK_LABEL", LABEL),
        ],
    );
    assert_eq!(declared.mode, task_declaration::Mode::Act);
    let (_, stream, tick) = task_kernel::decide::boot(&declared.name);
    let (asked, states) = (Arc::new(Mutex::new(vec![])), Arc::new(Mutex::new(vec![])));
    let log = asked.clone();
    let rig = TaskRig::new(1, reg)
        .expect("the row boots")
        .with_facts(Arc::new(Printed {
            store: StoreFacts {
                lc_socket: store.socket().to_path_buf(),
                bound: FETCH_BOUND,
            },
            open: open.to_string(),
            settled,
            states: states.clone(),
        }))
        .double(OBSERVE, move |input| {
            log.lock().unwrap().push(input.to_string());
            Ok(serde_json::to_string(&Observed {
                pages: pages.clone(),
                ..Observed::default()
            })
            .unwrap())
        })
        .double("watch.publish", |_| Ok(String::new()));
    Case {
        rig,
        stream,
        tick,
        asked,
        states,
    }
}

fn publishes(rig: &TaskRig) -> Vec<serde_json::Value> {
    rig.requested()
        .iter()
        .filter(|q| q.name == "watch.publish")
        .map(|q| serde_json::from_str(&q.input).expect("a publish is json"))
        .collect()
}

/// The boot tick, and each wake at once the task then asks for: the label, then the ids.
fn run_wakes(c: &mut Case) {
    c.rig
        .tick(c.stream, c.tick.clone())
        .expect("the tick carries the label");
    for _ in 0..3 {
        c.rig.advance(0).expect("a wake at once runs");
    }
}

fn dropped() -> Option<serde_json::Value> {
    Some(serde_json::json!([{"bead_id": "sp-gone", "state": "DROPPED"}]))
}

#[test_id(t6t1ecc)]
#[test]
fn an_ask_whose_item_the_store_holds_dropped_is_published_once_with_the_items_read_under_the_task() {
    let store = LcStore::serving("asks-it");
    store.seed(&["create-bead", "sp-gone", "--repo", "spira", "--ready"]);
    let open = open_asks(&[("ask-1", &["sp-gone"], "")]);
    let mut c = case(&store, vec![], &open, dropped());
    run_wakes(&mut c);
    let sent = publishes(&c.rig);
    assert_eq!(sent.len(), 1, "{:?}", c.rig.requested());
    assert_eq!(sent[0]["prefix"], "watch/asks");
    let (subject, held) = sent[0]["set"].as_object().unwrap().iter().next().unwrap();
    assert!(subject.starts_with("ask-1-"), "{subject}");
    let line = held["text"].as_str().unwrap();
    assert_eq!(
        line,
        "MOOT ASK ask-1: resolve ask-1 \"<what decided it>\" — its item sp-gone is DROPPED"
    );
    let named = c.states.lock().unwrap().clone();
    assert_eq!(named[0].last(), Some(&Arg::text("")), "no ids carried yet");
    assert_eq!(named.last().unwrap().last(), Some(&Arg::text("sp-gone")));
    assert!(c.asked.lock().unwrap().is_empty());
    let declared = task_declaration::parse(DECLARATION).unwrap();
    let (read, undeclared) = reads_and_undeclared(&store, &declared);
    assert!(read.contains(&"lifecycle/".to_string()), "{read:?}");
    assert_eq!(undeclared, Vec::<String>::new());
}


#[test_id(tdxmlcj)]
#[test]
fn an_ask_that_lists_an_approved_design_as_read_is_not_published() {
    let store = LcStore::serving("asks-it-design");
    store.ok(&["create-bead", "sp-going", "--repo", "spira", "--ready"]);
    let rel = "wiki/projects/p/designs/a.md";
    let asked = format!("## Question\nDesign first?\n\n## What was read\n- {rel}\n");
    let open = open_asks(&[("ask-1", &["sp-going"], &asked)]);
    let page = Page {
        rel: rel.into(),
        status: "approved".into(),
        writer: String::new(),
        urls: vec![],
    };
    let going = serde_json::json!([{"bead_id": "sp-going", "state": "WORKING"}]);
    let mut c = case(&store, vec![page], &open, Some(going));
    run_wakes(&mut c);
    let named = c.states.lock().unwrap().clone();
    assert_eq!(
        named.last().unwrap().last(),
        Some(&Arg::text("sp-going")),
        "the task got as far as reading the ask's item"
    );
    assert!(publishes(&c.rig).is_empty(), "{:?}", c.rig.requested());
    assert!(c.asked.lock().unwrap().is_empty());
}

#[test_id(tvqbgqm)]
#[test]
fn a_condition_journaled_before_the_move_and_still_held_is_not_published_again() {
    let store = LcStore::serving("asks-it-resume");
    store.ok(&["create-bead", "sp-gone", "--repo", "spira", "--ready"]);
    let open = open_asks(&[("ask-1", &["sp-gone"], "")]);
    let fact = "its item sp-gone is DROPPED";
    let line = format!("MOOT ASK ask-1: resolve ask-1 \"<what decided it>\" — {fact}");
    let subject = format!("ask-1-{:016x}", conditions::fnv1a(fact));
    let journaled = serde_json::json!({"watch": {
        "held": [{"id": format!("ask-1 {fact}"), "subject": subject, "line": line}],
        "published": {subject.clone(): {"level": "P2", "text": line, "since": 1, "at": 1}},
    }});
    let mut c = case(&store, vec![], &open, dropped());
    c.rig
        .deliver(
            c.stream,
            EventKind::new("asks.state", &journaled.to_string()),
        )
        .expect("the carry is journaled");
    run_wakes(&mut c);
    assert!(publishes(&c.rig).is_empty(), "{:?}", c.rig.requested());
    let named = c.states.lock().unwrap().clone();
    assert_eq!(named.last().unwrap().last(), Some(&Arg::text("sp-gone")));
}
