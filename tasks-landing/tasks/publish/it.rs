//! `publish` through the scheduler's own call path: its row as the host composes it, the engine
//! fetching the store reads it declares from a served `spira-lc` store, and the registry, git and
//! forge reads answered by doubles.

#[macro_use]
extern crate spira_test_id;

use std::sync::Arc;

use runtime::taskrig::TaskRig;
use runtime_host::facts::StoreFacts;
use tasks_landing::publish as p;
use testkit::lc_store::LcStore;

/// One repository on a local land ref at `h2` whose forge branch is at `h1`: the forge lacks the head.
fn forge_lacking_the_head(_: &str) -> Result<String, String> {
    let repo = p::Repo {
        mode: "queue.local".into(),
        publish_mode: "pr".into(),
        forge_sha: Some("h1".into()),
        head_sha: "h2".into(),
        diverged: Some(false),
        observed_at: 1_000,
        ..p::Repo::default()
    };
    serde_json::to_string(&p::Snapshot {
        repos: [("spira".to_string(), repo)].into(),
        world_running: true,
    })
    .map_err(|e| e.to_string())
}

/// A bead cut into an open round of `elsewhere`, so the store holds a round to list.
fn a_round_cut_for_another_repository(store: &LcStore) {
    store.ok(&[
        "create-bead",
        "sp-a",
        "--repo",
        "elsewhere",
        "--submitted-tip",
        "tip1",
    ]);
    let round =
        serde_json::json!({"owner": "batcher", "head": "head1", "opened": "100"}).to_string();
    store.ok(&[
        "cut",
        "b-1",
        "--repo",
        "elsewhere",
        "--head",
        "head1",
        "--base",
        "base0",
        "--members",
        "sp-a:tip1",
        "--actor",
        "test",
        "--round",
        &round,
    ]);
}

fn pinned() -> std::collections::BTreeMap<String, String> {
    p::KEYS
        .iter()
        .map(|k| (k.to_string(), "3".to_string()))
        .collect()
}

fn rig(store: &LcStore) -> TaskRig {
    TaskRig::new(1, p::registration(pinned()))
        .expect("the row boots")
        .with_facts(Arc::new(StoreFacts {
            lc_socket: store.socket().to_path_buf(),
            bound: runtime_host::facts::FETCH_BOUND,
        }))
}

#[test_id(tvfepuk)]
#[test]
fn a_head_the_forge_lacks_is_pushed_and_then_a_pull_request_is_created_and_the_store_records_the_read_under_the_task(
) {
    let store = LcStore::serving("publish-it");
    a_round_cut_for_another_repository(&store);
    let mut rig = rig(&store)
        .double(p::OBSERVE, forge_lacking_the_head)
        .double(p::PUSH_BRANCH, |_| {
            Ok(r#"{"repo":"spira","branch":"spira/publish/1"}"#.into())
        })
        .double(p::PR_CREATE, |_| Ok(r#"{"pr":9}"#.into()))
        .double(p::RECORD, |_| Ok("{}".into()));
    let (_, stream, tick) = p::boot();
    rig.tick(stream, tick).expect("the tick runs");
    let asked: Vec<(String, String)> = rig
        .requested()
        .iter()
        .map(|q| (q.name.clone(), q.key.clone()))
        .collect();
    let push = asked
        .iter()
        .position(|(n, k)| n == p::PUSH_BRANCH && k == "spira/branch/h2")
        .unwrap_or_else(|| panic!("no push keyed by repo and head: {asked:?}"));
    let create = asked
        .iter()
        .position(|(n, _)| n == p::PR_CREATE)
        .unwrap_or_else(|| panic!("no pull request after the push: {asked:?}"));
    assert!(push < create, "{asked:?}");
    let read: serde_json::Value =
        serde_json::from_str(&store.ok(&["task-reads"])).expect("task-reads is json");
    let prefixes = read[p::NAME].to_string();
    assert!(
        prefixes.contains("batches/"),
        "no read recorded under {}: {read}",
        p::NAME
    );
}

#[test_id(tu3d3ng)]
#[test]
fn a_head_the_forge_already_has_is_asked_for_nothing_beyond_the_observe() {
    let store = LcStore::serving("publish-idle");
    let level = |_: &str| {
        let repo = p::Repo {
            mode: "queue.local".into(),
            publish_mode: "pr".into(),
            forge_sha: Some("h2".into()),
            head_sha: "h2".into(),
            diverged: Some(false),
            observed_at: 1_000,
            ..p::Repo::default()
        };
        serde_json::to_string(&p::Snapshot {
            repos: [("spira".to_string(), repo)].into(),
            world_running: true,
        })
        .map_err(|e| e.to_string())
    };
    let mut rig = rig(&store).double(p::OBSERVE, level);
    let (_, stream, tick) = p::boot();
    rig.tick(stream, tick).expect("the tick runs");
    let asked: Vec<String> = rig.requested().iter().map(|q| q.name.clone()).collect();
    assert_eq!(asked, [p::OBSERVE], "{asked:?}");
}

#[test_id(tx4akab)]
#[test]
fn what_the_decider_copies_of_the_queues_and_the_kits_rules_decide_is_what_the_originals_decide() {
    use deciders::publish::rules;
    use queue::ops::publish as q;

    assert_eq!(p::STREAM, task_kernel::shape::PUBLISH_STREAM);
    assert_eq!(p::CADENCE_MS, task_kernel::shape::PUBLISH_CADENCE_MS);
    assert_eq!(p::LOST_AT_RESTART, runtime::engine::LOST_AT_RESTART);
    assert_eq!(p::FORGE_DELIVERY, runtime::engine::FORGE_KIND_PREFIX);
    assert_eq!(p::RECORD_FIELDS, queue::ops::verdict::PUBLISH_RECORD_FIELDS);
    for status in [
        "green",
        "red",
        "pending",
        "provision_fault",
        "harness_fault",
        "pending\nno-run: none yet",
        "",
    ] {
        let (ours, theirs) = (rules::ci_of(status), q::ci_of(status));
        assert_eq!(format!("{ours:?}"), format!("{theirs:?}"), "{status:?}");
    }
    let cis = [
        (rules::Ci::Green, q::Ci::Green),
        (rules::Ci::Red, q::Ci::Red),
        (rules::Ci::Untested, q::Ci::Untested),
        (rules::Ci::Pending, q::Ci::Pending),
    ]
    .into_iter()
    .chain([true, false].into_iter().flat_map(|past| {
        [true, false].into_iter().map(move |started| {
            (
                rules::Ci::NoRun { past, started },
                q::Ci::NoRun { past, started },
            )
        })
    }));
    for (ours, theirs) in cis {
        for (behind, tries) in [(false, 0), (true, 0), (false, 1), (true, 1), (false, 2)] {
            assert_eq!(
                format!(
                    "{:?}",
                    rules::decide(Some(rules::Pr::Open {
                        ci: ours,
                        behind,
                        tries
                    }))
                ),
                format!(
                    "{:?}",
                    q::decide(Some(q::Pr::Open {
                        ci: theirs,
                        behind,
                        tries
                    }))
                ),
                "{ours:?} behind={behind} tries={tries}"
            );
        }
    }
    for (ours, theirs) in [
        (None, None),
        (Some(rules::Pr::Gone), Some(q::Pr::Gone)),
        (Some(rules::Pr::Unknown), Some(q::Pr::Unknown)),
    ] {
        assert_eq!(
            format!("{:?}", rules::decide(ours)),
            format!("{:?}", q::decide(theirs))
        );
    }
    for secs in [0, 86_399, 1_709_164_799, 1_709_164_800, 4_102_444_800] {
        assert_eq!(p::iso8601(secs), task_kernel::time::iso8601(secs));
    }
    let topics: task_kernel::pr_told::Topics =
        [("pr/r/7".to_string(), serde_json::json!({"state": "OPENED"}))].into();
    let (a, b) = (
        deciders::queue_step::told::act(p::PR_TOPIC, &topics),
        task_kernel::pr_told::act(p::PR_TOPIC, &topics),
    );
    assert_eq!((a.key, a.input), (b.key, b.input));
}
