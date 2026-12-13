//! `watch.refusals` through the scheduler's own call path: the row composed from its directory's
//! declaration alone, woken by a change under `refusals/`, the engine fetching the refused events
//! it declares from a served `spira-lc` store, the filing it asks `worker-surfaces` for, and the
//! state the earlier release journaled resumed.

use std::sync::Arc;

use deciders::watch_refusals::{Carry, Decide, Filing, BASELINE, FILE, NAME, REPEAT_SECS, STATE};
use runtime::taskrig::TaskRig;
use runtime::EventKind;
use runtime_host::facts::{StoreFacts, FETCH_BOUND};
use spira_store::lc_call::LcClient;
use testkit::lc_store::LcStore;

use super::{declared_wake, reads_and_undeclared, registration_with_row, Given, Pins};

const DECLARATION: &str = include_str!("../task.toml");
const ROW: &str = include_str!("../row.toml");

fn registered() -> (task_declaration::Declaration, runtime::event::Registration) {
    registration_with_row::<Decide>(DECLARATION, ROW, &[])
}

fn boot(declared: &task_declaration::Declaration) -> (&'static str, EventKind) {
    let (_, stream, tick) = task_kernel::decide::boot_on(
        &declared.name,
        declared.stream.as_deref(),
        declared.tick.as_deref(),
    );
    (stream, tick)
}

fn class(n: u64) -> serde_json::Value {
    serde_json::json!({
        "actor": "it-caller", "event": "Submit", "from_state": "READY", "refusal": "illegal",
        "n": n, "first_at": 10, "last_at": 20, "examples": "sp-one@20",
    })
}

fn refusals(n: u64) -> String {
    serde_json::json!({"now": 30, "classes": [class(n)]}).to_string()
}

fn filings(rig: &TaskRig) -> Vec<Filing> {
    rig.requested()
        .iter()
        .filter(|q| q.name == FILE)
        .map(|q| serde_json::from_str(&q.input).expect("a filing's input is json"))
        .collect()
}

#[test_id(tpk2nhs)]
#[test]
fn the_directory_alone_declares_the_filing_in_the_store_pool_the_refusal_prefix_that_wakes_it_and_no_period() {
    let (declared, _) = registered();
    assert_eq!(declared.name, NAME);
    assert_eq!(declared.stream.as_deref(), Some("watch.refusals"));
    assert_eq!(declared.effects, [FILE]);
    assert_eq!(declared.wakes, ["refusals/"]);
    assert_eq!(declared.period, None, "a task runs on a cause, not on a period");
    assert_eq!(declared.pools.get(FILE), Some(&task_declaration::Pool::Store));
    assert!(declared.signal.is_empty());
    let wake = declared_wake::<Decide>(&declared, &Pins::of(&[], std::path::Path::new("run")));
    assert_eq!(wake.min_gap_ms, deciders::watch_refusals::CADENCE_MS);
}

#[test_id(trgv94i)]
#[test]
fn a_wake_over_a_class_past_its_baseline_asks_its_filing_once_and_one_at_the_baseline_asks_none() {
    let (declared, reg) = registered();
    let (stream, tick) = boot(&declared);
    let over = Arc::new(Given::of(&[("refusals", &refusals(BASELINE + 1))]));
    let mut rig = TaskRig::new(1, reg).unwrap().with_facts(over).double(FILE, |_| Ok("filed".into()));
    rig.tick(stream, tick.clone()).unwrap();
    let asked = filings(&rig);
    assert_eq!(asked.len(), 1, "{:?}", rig.requested());
    assert_eq!(asked[0].key, "it-caller|Submit|READY|illegal");
    assert_eq!(asked[0].title, "refused Submit from READY (illegal) by it-caller");

    let (declared, reg) = registered();
    let (stream, tick) = boot(&declared);
    let at = Arc::new(Given::of(&[("refusals", &refusals(BASELINE))]));
    let mut quiet = TaskRig::new(1, reg).unwrap().with_facts(at).double(FILE, |_| Ok("filed".into()));
    quiet.tick(stream, tick).unwrap();
    assert!(filings(&quiet).is_empty(), "{:?}", quiet.requested());
}

#[test_id(tjqfgmt)]
#[test]
fn the_state_the_earlier_release_journaled_is_resumed_so_a_class_filed_inside_its_window_is_not_filed_again() {
    let legacy = r#"{"filed":{"it-caller|Submit|READY|illegal":0}}"#;
    let turn = |journaled: Option<&str>, at_ms: u64| {
        let (declared, reg) = registered();
        let (stream, tick) = boot(&declared);
        let given = Arc::new(Given::of(&[("refusals", &refusals(BASELINE + 1))]));
        let mut rig = TaskRig::new(1, reg).unwrap().with_facts(given).double(FILE, |_| Ok("filed".into()));
        rig.advance(at_ms).unwrap();
        if let Some(body) = journaled {
            rig.deliver(stream, EventKind::new(STATE, body)).unwrap();
        }
        rig.tick(stream, tick).unwrap();
        filings(&rig).len()
    };
    assert_eq!(turn(None, 1_000), 1);
    assert_eq!(turn(Some(legacy), 1_000), 0, "filed an hour ago as local/main wrote it");
    assert_eq!(turn(Some(legacy), (REPEAT_SECS + 1) * 1_000), 1, "its window has ended");
    let carried: Carry = serde_json::from_str(legacy).unwrap();
    assert_eq!(carried.filed.len(), 1);
}

#[test_id(ttu79le)]
#[test]
fn a_filing_that_failed_is_not_recorded_and_a_read_that_failed_files_nothing() {
    let (declared, reg) = registered();
    let (stream, tick) = boot(&declared);
    let given = Arc::new(Given::of(&[("refusals", &refusals(BASELINE + 1))]));
    let mut failed = TaskRig::new(1, reg).unwrap().with_facts(given).double(FILE, |_| Err("worker-surfaces exited".into()));
    failed.tick(stream, tick.clone()).unwrap();
    let recorded = failed
        .journaled()
        .iter()
        .filter(|e| e.stream.0 == stream && e.kind.tag == STATE)
        .filter_map(|e| serde_json::from_str::<Carry>(&e.kind.body).ok())
        .any(|c| !c.filed.is_empty());
    assert!(!recorded, "{:?}", failed.journaled());

    let (declared, reg) = registered();
    let (stream, tick) = boot(&declared);
    let mut blind = TaskRig::new(1, reg).unwrap().with_facts(Arc::new(Given::of(&[("refusals", "not json")])));
    blind.tick(stream, tick).unwrap();
    assert!(filings(&blind).is_empty());
}

/// Returns once the store's tally holds `n` refusals of this test's caller: asked again only when
/// the store says `refusals/` changed, under one deadline over every change.
fn tallied(lc: &LcClient, n: u64) {
    let deadline = testkit::Deadline::after(std::time::Duration::from_secs(30));
    let mut from = 0u64;
    loop {
        let counted = lc
            .call(&["ops-refusals", "86400"])
            .ok()
            .and_then(|r| deciders::watch_refusals::parse(&r.out).ok())
            .is_some_and(|(_, classes)| classes.iter().any(|c| c.actor == "it-caller" && c.n == n));
        if counted {
            return;
        }
        let left = deadline.left("the store never tallied the refusals").as_millis().max(1);
        let watched = lc
            .call(&["watch", "refusals/", "--from-rev", &from.to_string(), "--wait-ms", &left.to_string()])
            .expect("the store answers a watch");
        let said: serde_json::Value = serde_json::from_str(&watched.out).expect("a watch is json");
        from = said["through"]
            .as_u64()
            .or_else(|| said["progress_rev"].as_u64())
            .unwrap_or_else(|| panic!("a watch of the tally answered {said}"));
    }
}

#[test_id(tqbkkg0)]
#[test]
fn a_wake_over_a_served_store_asks_the_filing_of_the_class_the_store_tallied_and_records_the_read_under_the_task() {
    let store = LcStore::serving("watch-refusals-it");
    store.ok(&["create-bead", "sp-one", "--repo", "spira", "--ready"]);
    let lc = LcClient::socket(store.socket());
    let over = BASELINE + 1;
    for _ in 0..over {
        let r = lc
            .call(&[
                "event", "bead", "sp-one", "--expect", "READY", "--version", "0", "--actor",
                "it-caller", "--kind", r#"{"Submit":{"tip":"abc"}}"#,
            ])
            .expect("the store answers");
        assert_ne!(r.code, 0, "a submit from READY is refused: {}", r.out);
    }
    tallied(&lc, over);
    let (declared, reg) = registered();
    let (stream, tick) = boot(&declared);
    let mut rig = TaskRig::new(1, reg)
        .expect("the row boots")
        .with_facts(Arc::new(StoreFacts { lc_socket: store.socket().to_path_buf(), bound: FETCH_BOUND }))
        .double(FILE, |_| Ok("filed".into()));
    rig.tick(stream, tick).expect("the tick runs");
    let asked = filings(&rig);
    assert_eq!(asked.len(), 1, "{:?}", rig.requested());
    assert!(
        asked[0].key.starts_with("it-caller|Submit|READY|")
            && asked[0].body.contains(&format!("{over} refused `Submit` events")),
        "{:?}",
        asked[0]
    );
    let (read, undeclared) = reads_and_undeclared(&store, &declared);
    assert!(read.iter().any(|k| k.starts_with("refusals/")), "{read:?}");
    assert!(undeclared.is_empty(), "{undeclared:?}");
}
