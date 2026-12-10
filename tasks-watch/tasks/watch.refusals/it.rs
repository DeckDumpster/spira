//! `watch.refusals` through the scheduler's own call path: its row's registration, the engine
//! fetching the refused events it declares from a served `spira-lc` store under the task's name,
//! and the filing it asks for. The served store folds its refusal tally on its own sweep, so the
//! test waits on the store's answer naming the class before the turn.

#[macro_use]
extern crate spira_test_id;

use std::sync::Arc;
use std::time::{Duration, Instant};

use runtime::taskrig::TaskRig;
use runtime_host::facts::{StoreFacts, FETCH_BOUND};
use spira_store::lc_call::LcClient;
use tasks_watch::watch_refusals;
use testkit::lc_store::LcStore;

/// The tally's count of `class` refusals, once the store answers it.
fn tallied(lc: &LcClient, actor: &str) -> Option<u64> {
    let r = lc.call(&["ops-refusals", "86400"]).ok()?;
    let (_, classes) = watch_refusals::parse(&r.out).ok()?;
    classes.iter().find(|c| c.actor == actor).map(|c| c.n)
}

#[test_id(tisizsn)]
#[test]
fn a_turn_over_one_class_past_its_baseline_asks_its_filing_and_the_store_records_the_read_under_the_task(
) {
    let store = LcStore::serving("watch-refusals-it");
    store.ok(&["create-bead", "sp-one", "--repo", "spira", "--ready"]);
    let lc = LcClient::socket(store.socket());
    let over = watch_refusals::BASELINE + 1;
    for _ in 0..over {
        let r = lc
            .call(&[
                "event",
                "bead",
                "sp-one",
                "--expect",
                "READY",
                "--version",
                "0",
                "--actor",
                "it-caller",
                "--kind",
                r#"{"Submit":{"tip":"abc"}}"#,
            ])
            .expect("the store answers");
        assert_ne!(r.code, 0, "a submit from READY is refused: {}", r.out);
    }
    let cap = Instant::now() + Duration::from_secs(60); // clock-safe: caps the wait on the store's tally naming the class
    while tallied(&lc, "it-caller") != Some(over) {
        assert!(
            Instant::now() < cap,
            "the store never tallied {over} refusals: {:?}",
            lc.call(&["ops-refusals", "86400"]).map(|r| r.out)
        );
        std::thread::sleep(Duration::from_millis(100)); // clock-safe: polls the store's tally, capped above
    }
    let mut rig = TaskRig::new(1, watch_refusals::registration())
        .expect("the row boots")
        .with_facts(Arc::new(StoreFacts {
            lc_socket: store.socket().to_path_buf(),
            bound: FETCH_BOUND,
        }))
        .double(watch_refusals::FILE, |_| Ok("filed".into()));
    let (_, stream, tick) = watch_refusals::boot();
    rig.tick(stream, tick).expect("the tick runs");
    let filings: Vec<watch_refusals::Filing> = rig
        .requested()
        .iter()
        .filter(|q| q.name == watch_refusals::FILE)
        .map(|q| serde_json::from_str(&q.input).expect("a filing's input is json"))
        .collect();
    assert_eq!(filings.len(), 1, "{:?}", rig.requested());
    assert!(
        filings[0].key.starts_with("it-caller|Submit|READY|")
            && filings[0].title.starts_with("refused Submit from READY (")
            && filings[0].title.ends_with(") by it-caller")
            && filings[0]
                .body
                .contains(&format!("{over} refused `Submit` events")),
        "{:?}",
        filings[0]
    );
    let reads: std::collections::BTreeMap<String, Vec<String>> =
        serde_json::from_str(&store.ok(&["task-reads"])).expect("task-reads is json");
    assert!(
        reads
            .get(watch_refusals::NAME)
            .is_some_and(|p| p.iter().any(|k| k.starts_with("refusals/"))),
        "{reads:?}"
    );
}
