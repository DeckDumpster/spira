//! `intake.filings` through the scheduler's own call path: the task composed from its decider's
//! directory alone, the engine fetching the live items from a served `spira-lc` store, the
//! outbox answered by a double, and the state a handler journaled resumed on the first turn.

use std::sync::Arc;

use deciders::intake_filings as filings;
use runtime::journal::{Journal, StateRow, Turn};
use runtime::taskrig::TaskRig;
use runtime_host::facts::{StoreFacts, FETCH_BOUND};
use testkit::lc_store::LcStore;

use super::{names, registered, rig_of, Given};

const DECLARATION: &str = include_str!("../task.toml");
const ROW: &str = include_str!("../row.toml");
const HOSTS: &str = "h=ssh-h:home-h";

fn snapshot() -> String {
    let filing = filings::Filing {
        class: "c".into(),
        action: "open".into(),
        repo: "r".into(),
        title: "t".into(),
        body: "b".into(),
    };
    serde_json::to_string(&filings::Snapshot {
        hosts: vec![filings::Host { name: "h".into(), ssh: "ssh-h".into(), home: "home-h".into() }],
        outbox: [(
            "h".to_string(),
            Ok(vec![filings::Outboxed { name: "a.json".into(), filing: Ok(filing) }]),
        )]
        .into(),
    })
    .unwrap()
}

fn rig(store: &LcStore) -> (TaskRig, String, runtime::event::EventKind, task_declaration::Declaration) {
    let (declared, reg) = registered::<filings::Decide>(
        DECLARATION,
        ROW,
        &[("SPIRA_FILINGS_HOSTS", HOSTS), (filings::CADENCE_KEY, "60")],
    );
    let facts = StoreFacts { lc_socket: store.socket().to_path_buf(), bound: FETCH_BOUND };
    let (rig, stream, tick) = rig_of(&declared, reg, Arc::new(Given::default()));
    let rig = rig
        .with_facts(Arc::new(facts))
        .double(filings::OBSERVE, |_| Ok(snapshot()))
        .double(filings::FILE, |input| {
            let apply: filings::Apply = serde_json::from_str(input).unwrap();
            Ok(serde_json::to_string(&filings::Filed { key: apply.key, id: "sp-new".into() }).unwrap())
        })
        .double(filings::APPEND, |_| Ok("sp-new".into()))
        .double(filings::ACK, |_| Ok("h/a.json".into()))
        .double(decider::PUBLISH, |_| Ok(String::new()));
    (rig, stream, tick, declared)
}

#[test_id(tf8o2pj)]
#[test]
fn the_task_registers_from_its_directory_alone_and_a_wake_reads_the_outbox_and_files_each_class_once() {
    let store = LcStore::serving("filings-it");
    let (mut rig, stream, tick, declared) = rig(&store);
    assert_eq!(declared.stream.as_deref(), Some("task.intake.filings"));
    assert!(declared.period.is_some(), "the outboxes are read on a period");
    rig.tick(&stream, tick).expect("the wake runs");
    rig.advance(0).expect("the turn runs");
    let asked = names(&rig);
    assert_eq!(asked, [filings::OBSERVE, filings::FILE]);
    assert_eq!(rig.requested()[1].key, "h/a.json");
}

#[test_id(tj2d6ka)]
#[test]
fn a_filing_the_handler_journaled_as_in_flight_is_not_filed_again_on_the_first_turn() {
    let store = LcStore::serving("filings-resume");
    let (mut rig, stream, tick, declared) = rig(&store);
    let (_, reg) = registered::<filings::Decide>(
        DECLARATION,
        ROW,
        &[("SPIRA_FILINGS_HOSTS", HOSTS), (filings::CADENCE_KEY, "60")],
    );
    rig.journal
        .commit(&Turn {
            state: vec![StateRow {
                task: declared.name.clone(),
                skey: "inflight".into(),
                value: r#"{"h/a.json":"h/c"}"#.into(),
                at: 0,
            }],
            tasks: [declared.name.clone()].into(),
            ..Turn::default()
        })
        .expect("the carry is stored");
    rig.reopen(reg).expect("the runtime restarts");
    rig.tick(&stream, tick).expect("the wake runs");
    rig.advance(0).expect("the turn runs");
    let asked = names(&rig);
    assert!(asked.contains(&filings::OBSERVE.to_string()), "{asked:?}");
    assert!(!asked.contains(&filings::FILE.to_string()), "{asked:?}");
}
