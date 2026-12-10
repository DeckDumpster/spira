//! `batcher.local` through the scheduler's own call path: its row as the host composes it, the
//! engine fetching the store reads it declares from a served `spira-lc` store, and the reads
//! outside the store answered by a double of the observe.

#[macro_use]
extern crate spira_test_id;

use std::collections::BTreeMap;
use std::sync::Arc;

use runtime::event::EventKind;
use runtime::taskrig::TaskRig;
use runtime::units::{Exit, UnitHandle, UnitRan};
use runtime_host::facts::StoreFacts;
use tasks_batcher::batcher_local as bl;
use testkit::lc_store::LcStore;

const REPO: &str = "spira";

fn pinned() -> BTreeMap<String, String> {
    bl::KEYS
        .iter()
        .map(|k| (k.to_string(), "1".to_string()))
        .collect()
}

fn served() -> LcStore {
    let store = LcStore::serving("batcher-it");
    for id in ["sp-one", "sp-two"] {
        store.ok(&["create-bead", id, "--repo", REPO, "--submitted-tip", "abc"]);
    }
    store
}

/// What the read of the world outside the store finds in a running world with no holds: every
/// row the pool handed over is a certified member at its sifted tip, and `open` is the round the
/// queue holds, if any.
fn world(open: Option<bl::Round>) -> impl Fn(&str) -> Result<String, String> + Send + Sync {
    move |input| {
        let asked: bl::ObserveIn = serde_json::from_str(input).map_err(|e| e.to_string())?;
        let rows: Vec<serde_json::Value> =
            serde_json::from_str(asked.pool.as_deref().ok_or("no pool was handed over")?)
                .map_err(|e| e.to_string())?;
        let pool = rows
            .iter()
            .map(|r| {
                let id = r["bead_id"].as_str().ok_or("a row without a bead_id")?;
                let tip = r["tip"].as_str().ok_or("a row without a tip")?;
                Ok(bl::Member {
                    id: id.into(),
                    state: "CERTIFIED".into(),
                    tip: tip.into(),
                    sifted_tip: Some(tip.into()),
                    ..bl::Member::default()
                })
            })
            .collect::<Result<Vec<_>, String>>()?;
        let repo = bl::Repo {
            pool,
            base_sha: "base0".into(),
            open_round: open.clone(),
            ..bl::Repo::default()
        };
        let snap = bl::Snapshot {
            repos: [(REPO.to_string(), repo)].into(),
            now_ms: asked.now_ms,
            ..bl::Snapshot::default()
        };
        serde_json::to_string(&snap).map_err(|e| e.to_string())
    }
}

fn rig(store: &LcStore, open: Option<bl::Round>) -> TaskRig {
    TaskRig::new(1, bl::registration(pinned()))
        .expect("the row boots")
        .with_facts(Arc::new(StoreFacts {
            lc_socket: store.socket().to_path_buf(),
            bound: runtime_host::facts::FETCH_BOUND,
        }))
        .double(bl::OBSERVE, world(open))
        .double(bl::FETCH, |_| Ok("{}".into()))
        .double(bl::ASSEMBLE, |_| Err("git broke".into()))
        .double(bl::CERTIFY, |_| Ok("{}".into()))
        .double(bl::LC_CERTIFY, |_| Ok("{}".into()))
        .double(bl::LAND, |_| Ok("{}".into()))
}

fn read_under_the_task(store: &LcStore) {
    let read: serde_json::Value =
        serde_json::from_str(&store.ok(&["task-reads"])).expect("task-reads is json");
    assert!(
        read.get(bl::NAME).is_some(),
        "no read recorded under {}: {read}",
        bl::NAME
    );
}

#[test_id(tw9p5hk)]
#[test]
fn a_tick_over_a_store_holding_two_submitted_items_asks_to_fetch_and_assemble_a_round_of_both_and_the_store_records_the_reads_under_the_task(
) {
    let store = served();
    let mut rig = rig(&store, None);
    let (_, stream, tick) = bl::boot();
    rig.tick(stream, tick).expect("the tick runs");
    let asked: Vec<&str> = rig.requested().iter().map(|r| r.name.as_str()).collect();
    assert_eq!(asked, [bl::OBSERVE, bl::FETCH, bl::ASSEMBLE]);
    let assemble: bl::Leg = serde_json::from_str(&rig.requested()[2].input).unwrap();
    let held: Vec<&str> = assemble.members.iter().map(|(id, _)| id.as_str()).collect();
    assert_eq!(held, ["sp-one", "sp-two"]);
    read_under_the_task(&store);
}

#[test_id(tf3c8jn)]
#[test]
fn a_unit_ran_for_the_certify_leg_of_the_round_the_queue_holds_asks_to_certify_and_then_to_land() {
    let store = served();
    let round = bl::Round {
        id: "B1".into(),
        members: vec!["sp-one".into(), "sp-two".into()],
        tips: vec!["abc".into(), "abc".into()],
        head: "head0".into(),
        base: "base0".into(),
        worktree: "wt0".into(),
        phase: "opened".into(),
        age_secs: bl::UNDRIVEN_GRACE_S,
        ..bl::Round::default()
    };
    let mut rig = rig(&store, Some(round));
    let (_, stream, tick) = bl::boot();
    rig.tick(stream, tick).expect("the tick runs");
    let started = rig
        .requested()
        .iter()
        .find(|r| r.name == bl::CERTIFY)
        .expect("the certify leg is started");
    let unit = serde_json::from_str::<bl::Leg>(&started.input)
        .unwrap()
        .unit;
    let ran = UnitRan {
        handle: UnitHandle::of(bl::NAME, &unit).unwrap(),
        exit: Exit::Code(0),
        duration_ms: 1,
    };
    rig.deliver(
        stream,
        EventKind::new(runtime::units::UNIT_RAN, &ran_body(&ran)),
    )
    .expect("the leg's end is heard");
    let asked: Vec<&str> = rig.requested().iter().map(|r| r.name.as_str()).collect();
    let at = |name: &str| asked.iter().rposition(|n| *n == name).expect(name);
    assert!(at(bl::LC_CERTIFY) < at(bl::LAND), "{asked:?}");
    read_under_the_task(&store);
}

fn ran_body(ran: &UnitRan) -> String {
    ran.event_kind().body
}
