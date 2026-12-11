//! `writer-grants` through the scheduler's own call path: the row composed from its directory's
//! declaration alone, woken by the cause it declares, resuming the state the earlier release
//! journaled, and the engine fetching the store's verdict the decider declares from a served
//! `spira-lc` store under the task's name.

use std::sync::Arc;

use deciders::writer_grants as wg;
use runtime::event::EventKind;
use runtime::taskrig::TaskRig;
use runtime_host::facts::{StoreFacts, FETCH_BOUND};
use testkit::lc_store::LcStore;

use super::registration_with_row;

const DECLARATION: &str = include_str!("../task.toml");
const ROW: &str = include_str!("../row.toml");

fn row() -> (task_declaration::Declaration, runtime::event::Registration) {
    registration_with_row::<wg::Decide>(DECLARATION, ROW, &[(wg::INTERVAL_KEY, "75")])
}

#[test_id(tmj3tkq)]
#[test]
fn the_directory_alone_declares_the_probe_in_the_store_pool_the_two_topics_and_the_activation_file() {
    let (declared, _) = row();
    assert_eq!(declared.name, wg::NAME);
    assert_eq!(declared.effects, [wg::OBSERVE]);
    assert_eq!(declared.pools.get(wg::OBSERVE), Some(&task_declaration::Pool::Store));
    assert_eq!(declared.period, None, "a task runs on a cause, not on a period");
    assert_eq!(
        <wg::Decide as decider::Decider>::TOPICS,
        ["serve/spira-lc", "serve/writer-grants"]
    );
    assert_eq!(
        <wg::Decide as decider::Decider>::WATCHES,
        [decider::Watch::File(decider::Root::Run, "release/activating")]
    );
}

struct Verdict(&'static str);

impl runtime::facts::FactSource for Verdict {
    fn fetch(&self, _: &str, _: &[decider::Ask]) -> Result<decider::Facts, String> {
        Ok(decider::Facts {
            reads: [(wg::VERDICT.to_string(), self.0.to_string())].into(),
            ..decider::Facts::default()
        })
    }
}

#[test_id(t8dyxtv)]
#[test]
fn a_verdict_carrying_an_error_is_asked_beside_the_activation_record_and_an_activation_holds_nothing() {
    let (declared, reg) = row();
    let (_, stream, tick) = task_kernel::decide::boot_on(
        &declared.name,
        declared.stream.as_deref(),
        declared.tick.as_deref(),
    );
    assert_eq!((stream, tick.tag.as_str()), (wg::STREAM, wg::TICK));
    let verdict = r#"{"checked_at":5,"writer":false,"missing":[],"error":"restarting"}"#;
    let mut rig = TaskRig::new(1, reg)
        .expect("the row boots")
        .with_facts(Arc::new(Verdict(verdict)))
        .double("watch.publish", |_| Ok(String::new()))
        .double(wg::OBSERVE, |_| Ok("true".into()));
    rig.tick(stream, tick).expect("the tick runs");
    let observes: Vec<_> = rig.requested().iter().filter(|q| q.name == wg::OBSERVE).collect();
    assert_eq!(observes.len(), 1, "{:?}", rig.requested());
    assert!(observes[0].input.contains("restarting"), "the probe carries the verdict");
    assert!(
        rig.requested().iter().all(|q| q.name != "watch.publish"),
        "an activation under way explains the error: {:?}",
        rig.requested()
    );
}

#[test_id(tha1gph)]
#[test]
fn the_stores_clean_verdict_clears_the_condition_a_missing_grant_held_and_the_verb_records_no_key_read_under_the_task(
) {
    let store = LcStore::serving("writer-grants-it");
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
    let mut rig = TaskRig::new(1, row().1)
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
    let (_, stream, tick) = task_kernel::decide::boot(wg::NAME);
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
