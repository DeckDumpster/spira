//! `queue.step` through the scheduler's own call path: its row as the host composes it, the
//! engine fetching the store reads it declares from a served `spira-lc` store, and the registry,
//! git and forge reads answered by doubles.

#[macro_use]
extern crate spira_test_id;

use std::sync::Arc;

use runtime::taskrig::TaskRig;
use runtime_host::facts::StoreFacts;
use tasks_landing::queue_step as qs;
use testkit::lc_store::LcStore;

const TIP: &str = "tip1";
const HEAD: &str = "head1";

fn bead_event(store: &LcStore, id: &str, expect: &str, version: &str, kind: &str) {
    store.ok(&[
        "event",
        "bead",
        id,
        "--expect",
        expect,
        "--version",
        version,
        "--actor",
        "test",
        "--kind",
        kind,
    ]);
}

/// Bead `id` certified at `TIP` and cut into an open forge batch `b-1` of `spira`, so it is
/// IN_DELIVERY.
fn batch_in_delivery(store: &LcStore, id: &str) {
    store.ok(&["create-bead", id, "--repo", "spira", "--submitted-tip", TIP]);
    let row: serde_json::Value =
        serde_json::from_str(&store.ok(&["list", "--ids", id])).expect("list is json");
    let version = row[0]["version"].to_string().trim_matches('"').to_string();
    let pass = format!(r#"{{"GatePass":{{"tip":"{TIP}","gate_key":"k1"}}}}"#);
    bead_event(store, id, "SUBMITTED", &version, &pass);
    let round = serde_json::json!({
        "forge.phase": "armed", "owner": "batcher", "branch": "queue/b-1", "head": HEAD,
        "members": format!("{id}:{TIP}"), "pr": "41", "opened": "100",
    })
    .to_string();
    store.ok(&[
        "cut",
        "b-1",
        "--repo",
        "spira",
        "--head",
        HEAD,
        "--base",
        "base0",
        "--members",
        &format!("{id}:{TIP}"),
        "--actor",
        "test",
        "--round",
        &round,
    ]);
}

/// The registry, files and git as they stand: one repository landing on a local ref at `base1`.
fn registry_and_git(_: &str) -> Result<String, String> {
    let repo = qs::Repo {
        mode: "queue.local".into(),
        base_sha: "base1".into(),
        ..qs::Repo::default()
    };
    serde_json::to_string(&qs::Snapshot {
        repos: [("spira".to_string(), repo)].into(),
        world_running: true,
        batches_on_store: true,
    })
    .map_err(|e| e.to_string())
}

/// A green pull request for every repository asked about.
fn green_forge(input: &str) -> Result<String, String> {
    let ask: qs::ForgeAsk = serde_json::from_str(input).map_err(|e| e.to_string())?;
    let said = |reads: &qs::RepoReads| match reads.batch {
        Some(qs::ForgePlan::Read(_)) => qs::RepoAnswer {
            pr_state: Some("OPEN".into()),
            status: Some("green".into()),
            ..qs::RepoAnswer::default()
        },
        _ => qs::RepoAnswer::default(),
    };
    serde_json::to_string(&qs::ForgeAnswer {
        repos: ask
            .repos
            .iter()
            .map(|(n, r)| (n.clone(), said(r)))
            .collect(),
    })
    .map_err(|e| e.to_string())
}

fn pinned() -> std::collections::BTreeMap<String, String> {
    qs::KEYS
        .iter()
        .map(|k| (k.to_string(), String::new()))
        .collect()
}

#[test_id(tpm6z2e)]
#[test]
fn a_green_batch_in_the_store_is_pushed_by_its_branch_and_head_then_landed_and_the_store_records_the_read_under_the_task(
) {
    let store = LcStore::serving("queue-step-it");
    batch_in_delivery(&store, "sp-a");
    let mut rig = TaskRig::new(1, qs::registration(pinned()))
        .expect("the row boots")
        .with_facts(Arc::new(StoreFacts {
            lc_socket: store.socket().to_path_buf(),
            bound: runtime_host::facts::FETCH_BOUND,
        }))
        .double(qs::OBSERVE, registry_and_git)
        .double(qs::FORGE_READ, green_forge)
        .double(qs::PUSH, |_| Ok("{}".into()))
        .double(qs::LAND, |_| Ok("{}".into()))
        .double(qs::CLOSE_BEAD, |_| Ok("{}".into()));
    let (_, stream, tick) = qs::boot();
    rig.tick(stream, tick).expect("the tick runs");
    let asked: Vec<(String, String)> = rig
        .requested()
        .iter()
        .map(|q| (q.name.clone(), q.key.clone()))
        .collect();
    let push = asked
        .iter()
        .position(|(n, k)| n == qs::PUSH && k == &format!("spira/queue/b-1/{HEAD}"))
        .unwrap_or_else(|| panic!("no push keyed by branch and head: {asked:?}"));
    let land = asked
        .iter()
        .position(|(n, _)| n == qs::LAND)
        .unwrap_or_else(|| panic!("no land after the push: {asked:?}"));
    assert!(push < land, "{asked:?}");
    let landed = asked
        .iter()
        .position(|(n, _)| n == qs::CLOSE_BEAD)
        .expect("each member is closed once it landed");
    assert!(land < landed, "{asked:?}");
    let read: serde_json::Value =
        serde_json::from_str(&store.ok(&["task-reads"])).expect("task-reads is json");
    assert!(
        read.get(qs::NAME).is_some(),
        "no read recorded under {}: {read}",
        qs::NAME
    );
}

#[test_id(tzc3wq9)]
#[test]
fn a_store_holding_no_open_batch_asks_the_forge_nothing_and_pushes_nothing() {
    let store = LcStore::serving("queue-step-idle");
    let mut rig = TaskRig::new(1, qs::registration(pinned()))
        .expect("the row boots")
        .with_facts(Arc::new(StoreFacts {
            lc_socket: store.socket().to_path_buf(),
            bound: runtime_host::facts::FETCH_BOUND,
        }))
        .double(qs::OBSERVE, registry_and_git);
    let (_, stream, tick) = qs::boot();
    rig.tick(stream, tick).expect("the tick runs");
    let asked: Vec<String> = rig.requested().iter().map(|q| q.name.clone()).collect();
    assert_eq!(asked, [qs::OBSERVE], "{asked:?}");
}

#[test_id(tj9ya4h)]
#[test]
fn what_the_decider_copies_of_the_queues_and_the_kits_rules_decide_is_what_the_originals_decide() {
    assert_eq!(qs::CARRY_BYTES, task_kernel::CARRY_BYTES);
    let samples = [
        "red\nred-suite: unit lint\nred-suite: unit",
        "green",
        "red-suite: \n",
        "",
    ];
    for s in samples {
        assert_eq!(
            qs::red_suites_csv(s),
            queue::ops::verdict::red_suites_csv(s),
            "{s:?}"
        );
    }
    for status in ["provision_fault", "green", "red", "pending", ""] {
        assert_eq!(
            qs::normalize_status(status),
            queue::ops::verdict::normalize_status(status)
        );
    }
    for (owner, actor) in [
        ("concierge", "verdict"),
        ("concierge", "concierge"),
        ("batcher", "verdict"),
    ] {
        assert_eq!(
            qs::concierge_claimed(owner, actor),
            queue::ops::concierge_claimed(owner, actor),
            "{owner} {actor}"
        );
    }
    for (retries, max) in [(0, 2), (1, 2), (2, 2), (3, 2)] {
        assert_eq!(
            qs::classify_fault_rerun(retries, max),
            queue::ops::verdict::classify_fault_rerun(retries, max)
        );
    }
    for tag in [qs::CUT_WANTED, qs::PUBLISH_WANTED, qs::SETTLE_WANTED, "x"] {
        let ours: Vec<&str> = qs::hand_off_targets(tag).to_vec();
        let theirs: Vec<&str> = task_kernel::shape::targets(tag).to_vec();
        assert_eq!(
            ours,
            if tag == qs::SETTLE_WANTED {
                vec![]
            } else {
                theirs
            },
            "{tag}"
        );
    }
    assert_eq!(qs::STREAM, task_kernel::shape::QUEUE_STEP_STREAM);
    assert_eq!(
        qs::unit_key("r", "b1", "judgement", 1),
        task_kernel::akit::unit_key("r", "b1", "judgement", 1)
    );
}
