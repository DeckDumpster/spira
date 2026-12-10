//! `writer-grants` through the scheduler's own call path: the row the scheduler runs (its stream,
//! row codec and wrapper, from `runtime_watchers::writer_grants`) and the engine fetching the
//! store's verdict the decider declares from a served `spira-lc` store under the task's name.

use std::sync::Arc;

use decider::{Decider, Values};
use deciders::writer_grants as wg;
use runtime::event::EventKind;
use runtime::taskrig::TaskRig;
use runtime_host::facts::{StoreFacts, FETCH_BOUND};
use testkit::lc_store::LcStore;

#[test_id(tha1gph)]
#[test]
fn the_stores_clean_verdict_clears_the_condition_a_missing_grant_held_and_the_verb_records_no_key_read_under_the_task(
) {
    let store = LcStore::serving("writer-grants-it");
    let config = wg::Decide::configure(&Values::of([(wg::INTERVAL_KEY, "75")]))
        .expect("the config reads");
    let mut held = wg::Carry::default();
    held.watch.held.push(conditions::Standing {
        id: "missing:beads".into(),
        subject: "all".into(),
        line: "WRITER GRANTS: the content writer lacks write grants on beads".into(),
    });
    held.watch.published.insert(
        "all".into(),
        conditions::Condition {
            level: "P2".into(),
            text: "WRITER GRANTS: the content writer lacks write grants on beads".into(),
            since: 1,
            at: 1,
        },
    );
    let mut rig = TaskRig::new(1, runtime_watchers::writer_grants::registration(config))
        .expect("the row boots")
        .with_facts(Arc::new(StoreFacts {
            lc_socket: store.socket().to_path_buf(),
            bound: FETCH_BOUND,
        }))
        .double("watch.publish", |_| Ok(String::new()))
        .double(wg::OBSERVE, |_| Err("no activation is asked about here".into()));
    rig.deliver(
        wg::STREAM,
        EventKind::new(wg::STATE, &serde_json::to_string(&held).unwrap()),
    )
    .expect("the carry is journaled");
    let (_, stream, tick) = runtime_watchers::writer_grants::boot();
    rig.tick(stream, tick).expect("the turn reads the store");
    let published: Vec<serde_json::Value> = rig
        .requested()
        .iter()
        .filter(|q| q.name == "watch.publish")
        .map(|q| serde_json::from_str(&q.input).expect("a publish is json"))
        .collect();
    assert_eq!(published.len(), 1, "{:?}", rig.requested());
    assert_eq!(published[0]["prefix"], "watch/writer-grants");
    assert_eq!(published[0]["clear"], serde_json::json!(["all"]));
    assert!(
        rig.requested().iter().all(|q| q.name != wg::OBSERVE),
        "a verdict with no error asks nothing of the release"
    );
    let read: serde_json::Value =
        serde_json::from_str(&store.ok(&["task-reads"])).expect("task-reads is json");
    assert!(
        read.get("writer-grants").is_none(),
        "the verb answers from the server's kept verdict and reads no key: {read}"
    );
}
