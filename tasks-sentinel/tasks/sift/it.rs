//! `sift` through the scheduler's own call path: its row as the host composes it, the engine
//! fetching the pool it declares from a served `spira-lc` store, and the git reads answered by
//! a double of the observe that merges every candidate clean.

#[macro_use]
extern crate spira_test_id;

use std::sync::Arc;

use runtime::event::EFFECT_SUCCEEDED;
use runtime::taskrig::TaskRig;
use runtime_host::facts::StoreFacts;
use tasks_sentinel::sift;
use testkit::lc_store::LcStore;

/// A repository whose every row the pool handed over is a candidate at its branch's tip, merging
/// clean onto the base.
fn clean_merge(input: &str) -> Result<String, String> {
    let asked: sift::ObserveIn = serde_json::from_str(input).map_err(|e| e.to_string())?;
    let pool: Vec<serde_json::Value> =
        serde_json::from_str(asked.pool.as_deref().ok_or("no pool was handed over")?)
            .map_err(|e| e.to_string())?;
    let mut repo = sift::Repo {
        fetched: true,
        read_at_ms: asked.now_ms,
        identity_pages: Some(vec![]),
        ..sift::Repo::default()
    };
    for (n, row) in pool.iter().enumerate() {
        let id = row["bead_id"].as_str().ok_or("a row without a bead_id")?;
        let tip = row["tip"].as_str().ok_or("a row without a tip")?;
        repo.rows.push(sift::PoolRow {
            id: id.into(),
            state: row["state"].as_str().unwrap_or_default().into(),
            tip: tip.into(),
            ..sift::PoolRow::default()
        });
        repo.branch_tips.insert(id.into(), tip.into());
        repo.items.insert(id.into(), "plain".into());
        repo.candidates.insert(
            id.into(),
            sift::Candidate {
                base: "base1".into(),
                patch_id: Some(format!("patch{n}")),
                ..sift::Candidate::default()
            },
        );
    }
    let snap = sift::Snapshot {
        repos: [("spira".to_string(), repo)].into(),
    };
    serde_json::to_string(&snap).map_err(|e| e.to_string())
}

fn pinned() -> std::collections::BTreeMap<String, String> {
    sift::KEYS
        .iter()
        .map(|k| (k.to_string(), String::new()))
        .collect()
}

#[test_id(tcn8y2v)]
#[test]
fn a_turn_over_a_store_holding_one_submitted_item_records_its_pass_hands_it_to_the_batchers_and_the_store_records_the_read_under_the_task(
) {
    let store = LcStore::serving("sift-it");
    store.ok(&[
        "create-bead",
        "sp-one",
        "--repo",
        "spira",
        "--submitted-tip",
        "abc",
    ]);
    let mut rig = TaskRig::new(1, sift::registration(pinned()))
        .expect("the row boots")
        .with_facts(Arc::new(StoreFacts {
            lc_socket: store.socket().to_path_buf(),
            bound: runtime_host::facts::FETCH_BOUND,
        }))
        .double(sift::OBSERVE, clean_merge)
        .double(sift::RECORD_PASS, |_| Ok("sifted sp-one".into()));
    let (_, stream, tick) = sift::boot();
    rig.tick(stream, tick).expect("the tick runs");
    let passes: Vec<sift::Write> = rig
        .requested()
        .iter()
        .filter(|q| q.name == sift::RECORD_PASS)
        .map(|q| serde_json::from_str(&q.input).expect("a pass input is json"))
        .collect();
    assert_eq!(
        passes
            .iter()
            .map(|w| (w.id.as_str(), w.tip.as_str()))
            .collect::<Vec<_>>(),
        [("sp-one", "abc")],
        "{:?}",
        rig.requested()
    );
    let journal = rig.journaled();
    let recorded = journal
        .iter()
        .position(|e| e.kind.tag == EFFECT_SUCCEEDED && e.kind.body == "sifted sp-one")
        .expect("the pass's success is journaled");
    let handed = journal
        .iter()
        .position(|e| e.kind.tag == sift::WORK_SUBMITTED)
        .expect("work.submitted is handed on");
    assert!(
        recorded < handed,
        "work.submitted came before the pass was recorded"
    );
    assert!(
        journal[handed].kind.body.contains("\"tip\":\"abc\""),
        "{}",
        journal[handed].kind.body
    );
    let read: serde_json::Value =
        serde_json::from_str(&store.ok(&["task-reads"])).expect("task-reads is json");
    assert!(
        read.get(sift::NAME).is_some(),
        "no read recorded under {}: {read}",
        sift::NAME
    );
}
