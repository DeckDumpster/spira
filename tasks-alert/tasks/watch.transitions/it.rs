//! `watch.transitions` through the scheduler's own call path: its registration with pinned bounds, the
//! engine fetching the dwell, the waiting rows and the rounds from a served `spira-lc` store, and the
//! observe answered by a double that makes no store call and hands the decider no dwell of its own.

#[macro_use]
extern crate spira_test_id;

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use runtime::taskrig::TaskRig;
use runtime_host::facts::StoreFacts;
use tasks_alert::watch_transitions as t;
use testkit::lc_store::LcStore;

const CUT_BOUND_S: u64 = 900;
const TIP: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

fn pinned() -> BTreeMap<String, String> {
    t::KEYS
        .iter()
        .map(|k| {
            let v = match *k {
                "SPIRA_TRANSITIONS_CUT_BOUND" => CUT_BOUND_S.to_string(),
                "SPIRA_TRANSITIONS_TASK_BOUND" => "60".into(),
                "SPIRA_TRANSITIONS_WORKING_MIN" | "SPIRA_CERTIFY_PAR" | "SPIRA_ROUND_MAX_OPEN" => {
                    "2".into()
                }
                "SPIRA_TRANSITIONS_RELEASE_REPO" => "rel".into(),
                "SPIRA_RELEASES" | "SPIRA_REPO_MAP" | "SPIRA_RUN" => "unread".into(),
                _ => "1800".into(),
            };
            (k.to_string(), v)
        })
        .collect()
}

fn event(store: &LcStore, id: &str, expect: &str, version: u32, kind: &str) {
    store.ok(&[
        "event",
        "bead",
        id,
        "--expect",
        expect,
        "--version",
        &version.to_string(),
        "--actor",
        "t",
        "--kind",
        kind,
    ]);
}

/// `sp-a` claimed and submitted at `TIP` in the repo `spira`.
fn submitted(store: &LcStore) {
    let claim = r#"{"Claim":{"holder":"dwarf-1","lease_until":4102444800,"persona":"builder"}}"#;
    store.ok(&["create-bead", "sp-a", "--repo", "spira", "--ready"]);
    event(store, "sp-a", "READY", 0, claim);
    event(
        store,
        "sp-a",
        "WORKING",
        1,
        &format!(r#"{{"Submit":{{"tip":"{TIP}"}}}}"#),
    );
}

#[test_id(tb2u6ch)]
#[test]
fn a_submitted_item_dwelt_past_its_cut_bound_is_published_as_a_stall_and_its_rows_are_read_under_the_task(
) {
    let store = LcStore::serving("transitions-it");
    submitted(&store);
    let window = t::Config::read(&|k| Ok(pinned()[k].clone()))
        .expect("the bounds read")
        .window_s();
    let dwell: serde_json::Value = serde_json::from_str(&store.ok(&[
        "dwell",
        "--window",
        &window.to_string(),
        "--landed-after",
        "0",
    ]))
    .expect("dwell is json");
    let since = dwell["beads"]
        .as_array()
        .and_then(|b| {
            b.iter()
                .find(|b| b["id"] == "sp-a" && b["state"] == "SUBMITTED")
        })
        .unwrap_or_else(|| panic!("the store dwells sp-a SUBMITTED: {dwell}"))["since"]
        .as_u64()
        .expect("a time");
    let body = serde_json::to_string(&t::Snapshot {
        readable: true,
        dwell_after: Some(0),
        ..Default::default()
    })
    .expect("a snapshot");
    let mut rig = TaskRig::new(1, t::registration(&pinned()))
        .expect("the row boots")
        .with_facts(Arc::new(StoreFacts {
            lc_socket: store.socket().to_path_buf(),
            bound: runtime_host::facts::FETCH_BOUND,
        }))
        .double(t::OBSERVE, move |_| Ok(body.clone()))
        .double(t::LOG_APPEND, |_| Ok("logged".into()))
        .double(decider::PUBLISH, |_| Ok("published".into()));
    rig.advance((since + CUT_BOUND_S + 1) * 1000)
        .expect("the clock moves");
    let (_, stream, tick) = t::boot();
    rig.tick(stream, tick).expect("the tick runs");
    let published: Vec<String> = rig
        .requested()
        .iter()
        .filter(|q| q.name == decider::PUBLISH)
        .map(|q| q.input.clone())
        .collect();
    let stall = published
        .iter()
        .find(|p| p.contains("P0 STALL SUBMITTED→IN_DELIVERY (spira)"))
        .unwrap_or_else(|| panic!("a publish of the cut stall: {:?}", rig.requested()));
    assert!(
        stall.contains("oldest uncovered: sp-a SUBMITTED"),
        "{stall}"
    );
    let reads: serde_json::Value =
        serde_json::from_str(&store.ok(&["task-reads"])).expect("task-reads is json");
    let read: BTreeSet<&str> = reads[t::NAME]
        .as_array()
        .unwrap_or_else(|| panic!("no read recorded under {}: {reads}", t::NAME))
        .iter()
        .filter_map(|p| p.as_str())
        .collect();
    assert!(read.contains("lifecycle/"), "{read:?}");
    let stats: serde_json::Value =
        serde_json::from_str(&store.ok(&["stats"])).expect("stats is json");
    let dwelt_under_task = stats["callers"].as_array().is_some_and(|callers| {
        callers
            .iter()
            .any(|c| c["verb"] == "dwell" && c["task"] == t::NAME)
    });
    assert!(
        dwelt_under_task,
        "no dwell recorded under {}: {stats}",
        t::NAME
    );
    let declared = t::READS.declared();
    assert!(read.iter().all(|p| declared.contains(p)), "{read:?}");
}
