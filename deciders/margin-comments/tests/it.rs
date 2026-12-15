//! `margin-comments` through the scheduler's own call path: the row composed from its directory's
//! declaration alone, hearing the Margin source's events, asking for the deliver and the publish,
//! and resuming the state the earlier release journaled.


use deciders::margin_comments as mc;
use runtime::taskrig::TaskRig;
use runtime::EventKind;

use super::registration_with_row;

const DECLARATION: &str = include_str!("../task.toml");
const ROW: &str = include_str!("../row.toml");
/// Pinned away from the shipped default.
const CONFIG: &[(&str, &str)] = &[(mc::SWEEP_KEY, "41")];
const SWEEP_MS: u64 = 41_000;

fn registered() -> (task_declaration::Declaration, runtime::event::Registration) {
    registration_with_row::<mc::Decide>(DECLARATION, ROW, CONFIG)
}

fn rig(deliver: Result<&'static str, &'static str>) -> (TaskRig, &'static str, EventKind) {
    let (declared, reg) = registered();
    let (_, stream, tick) = task_kernel::decide::boot_on(
        &declared.name,
        declared.stream.as_deref(),
        declared.tick.as_deref(),
    );
    let rig = TaskRig::new(1, reg)
        .expect("the row boots")
        .double(mc::DELIVER, move |_| deliver.map(str::to_string).map_err(str::to_string))
        .double(mc::PUBLISH, |_| Ok("published".into()))
        .double("watch.publish", |_| Ok(String::new()));
    (rig, stream, tick)
}

fn asked(rig: &TaskRig, name: &str) -> Vec<String> {
    rig.requested()
        .iter()
        .filter(|q| q.name == name)
        .map(|q| q.input.clone())
        .collect()
}

fn feed(changes: serde_json::Value) -> EventKind {
    EventKind::new(
        mc::MARGIN_CHANGED,
        &serde_json::json!({ "through": 40, "changes": changes }).to_string(),
    )
}

fn new_comment() -> serde_json::Value {
    serde_json::json!([
        {"kind": "comment_created", "author": "reader", "seq": 7,
         "collection_id": "col", "thread_id": "th", "comment_id": "c1"},
        {"kind": "published", "seq": 8, "collection_id": "col"},
        {"kind": "comment_created", "author": "agent", "seq": 9,
         "collection_id": "col", "thread_id": "th", "comment_id": "c2"},
    ])
}

#[test_id(t7jujhu)]
#[test]
fn the_directory_alone_declares_the_requests_the_sweep_key_and_the_streams_the_row_journals_on() {
    let (declared, _) = registered();
    assert_eq!(declared.name, mc::NAME);
    assert_eq!(declared.effects, [mc::DELIVER, mc::PUBLISH, decider::STORE_CALL]);
    assert_eq!(declared.keys, [mc::SWEEP_KEY]);
    assert_eq!(declared.stream_name(), mc::STREAM);
    assert_eq!(declared.tick.as_deref(), Some(mc::BOOT));
    assert_eq!(declared.period, None, "a task runs on a cause, not on a period");
    assert!(declared.pools.is_empty(), "both requests run in the host pool, the default");
}

#[test_id(t1qq85e)]
#[test]
fn what_the_source_says_is_heard_from_its_own_stream_each_reader_comment_is_delivered_and_a_published_collection_is_published() {
    let (mut rig, _, _) = rig(Ok("delivered"));
    rig.deliver("margin.changed", feed(new_comment())).unwrap();
    let delivers = asked(&rig, mc::DELIVER);
    assert_eq!(delivers.len(), 1, "{:?}", rig.requested());
    let deliver: mc::Deliver = serde_json::from_str(&delivers[0]).unwrap();
    assert_eq!((deliver.comment.as_str(), deliver.seq, deliver.batch), ("c1", 7, vec![7, 8]));
    let publishes = asked(&rig, mc::PUBLISH);
    assert_eq!(publishes.len(), 1, "{:?}", rig.requested());
    let keys: Vec<&str> = rig.requested().iter().map(|q| q.key.as_str()).collect();
    assert!(keys.contains(&"margin-comments:comment:c1"), "{keys:?}");
}

#[test_id(t34d29u)]
#[test]
fn a_deliver_that_failed_is_asked_again_a_sweep_later_and_one_lost_at_a_restart_is_not_run_twice_by_the_row() {
    let (mut failed, stream, tick) = rig(Err("down"));
    failed.tick(stream, tick.clone()).unwrap();
    failed.deliver("margin.changed", feed(new_comment())).unwrap();
    assert_eq!(asked(&failed, mc::DELIVER).len(), 1);
    failed.advance(SWEEP_MS).unwrap();
    assert_eq!(asked(&failed, mc::DELIVER).len(), 2, "{:?}", failed.requested());

    let mut lost = TaskRig::new(1, registered().1).unwrap().hanging(mc::DELIVER);
    lost.deliver("margin.changed", feed(new_comment())).unwrap();
    lost.reopen(registered().1).unwrap();
    lost.boot_again().unwrap();
    assert!(
        asked(&lost, mc::DELIVER).len() <= 2,
        "a lost request is asked at most once more: {:?}",
        lost.requested()
    );
}

#[test_id(t7apobd)]
#[test]
fn the_state_the_earlier_release_journaled_is_resumed_so_a_failed_act_it_carried_is_swept_on_the_first_turn() {
    let (mut rig, stream, tick) = rig(Ok("delivered"));
    let mut journaled = mc::Carry { rev: 4, ..mc::Carry::default() };
    let input = serde_json::json!({"collection":"col","thread":"th","comment":"c1","seq":7,"batch":[7],"through":40}).to_string();
    journaled.failed.insert(
        "margin-comments:comment:c1".into(),
        mc::Failed {
            spec: mc::Spec {
                name: mc::DELIVER.into(),
                input,
                deadline_ms: 60_000,
                key: "margin-comments:comment:c1".into(),
            },
            attempts: 1,
        },
    );
    rig.deliver(stream, EventKind::new(mc::STATE_TAG, &serde_json::to_string(&journaled).unwrap()))
        .unwrap();
    rig.tick(stream, tick).unwrap();
    assert_eq!(asked(&rig, mc::DELIVER).len(), 1, "{:?}", rig.requested());
    let own: Vec<mc::Carry> = rig
        .journaled()
        .iter()
        .filter(|e| e.stream.0 == stream && e.kind.tag == mc::STATE_TAG)
        .map(|e| serde_json::from_str(&e.kind.body).unwrap())
        .collect();
    assert!(own.last().is_some_and(|c| c.rev >= 4), "{own:?}");
}

struct OneRequest;

impl runtime::facts::FactSource for OneRequest {
    fn fetch(&self, _: &str, asks: &[decider::Ask]) -> Result<decider::Facts, String> {
        assert_eq!(asks.len(), 1, "{asks:?}");
        let mut facts = decider::Facts::default();
        facts.reads.insert(
            mc::DUTY_REQUESTS.into(),
            r#"{"requests":[{"request":"du-00000001.r1","thread":"th"}]}"#.into(),
        );
        Ok(facts)
    }
}

#[test_id(trsm8p2)]
#[test]
fn a_reply_on_a_duty_request_thread_is_handed_to_the_grant_call_through_the_scheduler() {
    let (rig, _, _) = rig(Ok("delivered"));
    let mut rig = rig
        .double(decider::STORE_CALL, |_| Ok(r#"{"answered":true}"#.into()))
        .with_facts(std::sync::Arc::new(OneRequest));
    rig.deliver("margin.changed", feed(new_comment())).unwrap();
    let calls = asked(&rig, decider::STORE_CALL);
    assert_eq!(calls.len(), 1, "{calls:?}");
    assert_eq!(
        decider::store_argv(&calls[0]).expect("an argv"),
        ["grant-duty", "du-00000001.r1", "--comment", "c1"]
    );
}
