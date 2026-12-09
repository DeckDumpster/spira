use std::collections::BTreeMap;

use runtime::event::Mode;
use runtime::taskrig::TaskRig;

use crate::{landing, publish, queue_step};

fn rig(reg: runtime::event::Registration) -> TaskRig {
    TaskRig::new(1, reg.with_mode(Mode::Act)).expect("the rig boots")
}

#[test_id(t00zqsk)]
#[test]
fn queue_step_asks_to_push_a_green_batch_the_observe_answered_and_lands_it_when_the_push_succeeds()
{
    let snap = queue_step::Snapshot {
        repos: [(
            "r".to_string(),
            queue_step::Repo {
                mode: "queue.local".into(),
                lc_ok: true,
                open_batch: Some(queue_step::OpenBatch {
                    id: "b1".into(),
                    version: 1,
                    pr: Some(4),
                    branch: "queue/b1".into(),
                    sealed_head: "h".into(),
                    members: vec!["sp-a".into()],
                    batcher_owned: true,
                    owner: "batcher".into(),
                    ..Default::default()
                }),
                pr_state: queue_step::PrState::Open,
                check: queue_step::Check::Green,
                base_sha: "base".into(),
                ..Default::default()
            },
        )]
        .into(),
        world_running: true,
        batches_on_store: true,
    };
    let answer = serde_json::to_string(&snap).unwrap();
    let mut rig = rig(queue_step::QueueStep::new(BTreeMap::new()).registration())
        .double(queue_step::OBSERVE, move |_| Ok(answer.clone()))
        .double(queue_step::PUSH, |_| Ok(String::new()))
        .double(queue_step::LAND, |_| Ok(String::new()));
    let (_, stream, kind) = queue_step::QueueStep::boot();
    rig.tick(stream, kind).unwrap();
    let asked: Vec<&str> = rig.requested().iter().map(|r| r.name.as_str()).collect();
    assert!(asked.contains(&queue_step::PUSH), "{asked:?}");
    assert!(asked.contains(&queue_step::LAND), "{asked:?}");
}

#[test_id(t02nr7h)]
#[test]
fn publish_asks_to_push_a_head_the_forge_lacks_and_then_to_create_the_pr_on_the_branch_answered() {
    let snap = publish::Snapshot {
        repos: [(
            "r".to_string(),
            publish::Repo {
                mode: "queue.local".into(),
                publish_mode: "pr".into(),
                forge_sha: Some("h1".into()),
                head_sha: "h2".into(),
                diverged: Some(false),
                ..Default::default()
            },
        )]
        .into(),
        world_running: true,
    };
    let answer = serde_json::to_string(&snap).unwrap();
    let mut rig = rig(publish::Publish::new(BTreeMap::new()).registration())
        .double(publish::OBSERVE, move |_| Ok(answer.clone()))
        .double(publish::PUSH_BRANCH, |_| {
            Ok(r#"{"repo":"r","branch":"publish/h2"}"#.into())
        })
        .double(publish::PR_CREATE, |_| Ok(r#"{"pr":9}"#.into()))
        .double(publish::RECORD, |_| Ok(String::new()));
    let (_, stream, kind) = publish::Publish::boot();
    rig.tick(stream, kind).unwrap();
    let asked: Vec<&str> = rig.requested().iter().map(|r| r.name.as_str()).collect();
    assert!(asked.contains(&publish::PUSH_BRANCH), "{asked:?}");
    assert!(asked.contains(&publish::PR_CREATE), "{asked:?}");
    assert!(asked.contains(&publish::RECORD), "{asked:?}");
}

#[test_id(tj67q1k)]
#[test]
fn landing_asks_to_rebase_a_handed_on_branch_the_observe_answered_and_goes_on_to_confine_it() {
    let snap = landing::Snapshot {
        forge_enabled: true,
        at: 1,
        repos: vec![landing::Repo {
            name: "r".into(),
            path: "r".into(),
            base_sha: "b".into(),
            branches: vec![landing::Branch {
                br: "spira/a".into(),
                tip: "t".into(),
                bead: Some(landing::BeadRow {
                    id: "a".into(),
                    repo: "r".into(),
                    handed_on: true,
                    ..Default::default()
                }),
                ..Default::default()
            }],
            ..Default::default()
        }],
        in_flight: None,
    };
    let answer = serde_json::to_string(&snap).unwrap();
    let mut rig = rig(landing::Landing::new(BTreeMap::new()).registration())
        .double(landing::OBSERVE, move |_| Ok(answer.clone()))
        .double(landing::REBASE, |_| Ok(r#"{"outcome":"ok"}"#.into()))
        .double(landing::CONFINE, |_| {
            Ok(r#"{"status":2,"detail":"x"}"#.into())
        })
        .double(landing::REOPEN, |_| Ok(String::new()));
    let (_, stream, kind) = landing::Landing::boot();
    rig.tick(stream, kind).unwrap();
    let asked: Vec<&str> = rig.requested().iter().map(|r| r.name.as_str()).collect();
    for effect in [landing::REBASE, landing::CONFINE, landing::REOPEN] {
        assert!(asked.contains(&effect), "{effect} not in {asked:?}");
    }
}
