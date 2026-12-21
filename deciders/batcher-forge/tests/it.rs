//! `batcher.forge` through the scheduler's own call path: its row composed from its directory
//! alone, the engine fetching the store reads it declares from a served `spira-lc` store, and the
//! reads and git outside the store answered by doubles.

use std::sync::Arc;

use deciders::batcher_forge as bf;
use deciders::batcher_local as bl;
use runtime::event::EventKind;
use runtime::journal::{Journal, StateRow, Turn};
use runtime::taskrig::TaskRig;
use runtime_host::facts::StoreFacts;
use testkit::lc_store::LcStore;

use super::registration_with_row;

const DECLARATION: &str = include_str!("../task.toml");
const ROW: &str = include_str!("../row.toml");
const REPO: &str = "spira";

fn registration() -> runtime::event::Registration {
    let pinned: Vec<(&str, &str)> = bf::KEYS.iter().map(|k| (*k, "1")).collect();
    registration_with_row::<bf::Decide>(DECLARATION, ROW, &pinned).1
}

fn boot() -> (&'static str, EventKind) {
    let (_, stream, tick) =
        task_kernel::decide::boot_on(bf::NAME, Some("task.batcher.forge"), None);
    (stream, tick)
}

/// A store holding one CERTIFIED item and one SUBMITTED one.
fn served() -> LcStore {
    let store = LcStore::serving("batcher-forge-it");
    for id in ["sp-one", "sp-two"] {
        store.ok(&["create-bead", id, "--repo", REPO, "--submitted-tip", "abc"]);
    }
    let row: serde_json::Value =
        serde_json::from_str(&store.ok(&["show", "sp-one"])).expect("show is json");
    let version = row["bead"]["version"]
        .as_str()
        .expect("the row has a version")
        .to_string();
    store.ok(&[
        "event",
        "bead",
        "sp-one",
        "--expect",
        "SUBMITTED",
        "--version",
        &version,
        "--actor",
        "gate",
        "--kind",
        r#"{"GatePass":{"tip":"abc","gate_key":"g1"}}"#,
    ]);
    store
}

/// What the read of the world outside the store finds: each CERTIFIED row the pool handed over
/// is a member at its tip.
fn world(input: &str) -> Result<String, String> {
    let asked: bf::ObserveIn = serde_json::from_str(input).map_err(|e| e.to_string())?;
    let rows: Vec<serde_json::Value> =
        serde_json::from_str(asked.pool.as_deref().ok_or("no pool was handed over")?)
            .map_err(|e| e.to_string())?;
    let pool = rows
        .iter()
        .filter(|r| r["state"] == "CERTIFIED")
        .map(|r| bf::Member {
            id: r["bead_id"].as_str().unwrap_or_default().into(),
            state: "CERTIFIED".into(),
            tip: "abc".into(),
            sifted_tip: Some("abc".into()),
            ..bf::Member::default()
        })
        .collect();
    let repo = bf::Repo {
        pool,
        base_sha: "base0".into(),
        base_confirmed: true,
        ..bf::Repo::default()
    };
    let snap = bf::Snapshot {
        repos: [(REPO.to_string(), repo)].into(),
        now_ms: asked.now_ms,
        ..bf::Snapshot::default()
    };
    serde_json::to_string(&snap).map_err(|e| e.to_string())
}

/// git's assembly of the round: every member asked for merged onto the base.
fn assembled(input: &str) -> Result<String, String> {
    let leg: bl::Leg = serde_json::from_str(input).map_err(|e| e.to_string())?;
    serde_json::to_string(&bl::Assembled {
        merged: leg.members,
        wt: "wt0".into(),
        base: "base0".into(),
        ..bl::Assembled::default()
    })
    .map_err(|e| e.to_string())
}

fn rig(store: &LcStore) -> TaskRig {
    TaskRig::new(1, registration())
        .expect("the row boots")
        .with_facts(Arc::new(StoreFacts {
            lc_socket: store.socket().to_path_buf(),
            bound: runtime_host::facts::FETCH_BOUND,
        }))
        .double(bf::OBSERVE, world)
        .double(bf::FETCH, |_| Ok("{}".into()))
        .double(bf::ASSEMBLE, assembled)
        .double(bf::BATCH_OPEN, |_| Ok(r#"{"moved":["sp-one"]}"#.into()))
        .double(bf::VERDICT_WRITE, |_| Ok("{}".into()))
}

fn asked(rig: &TaskRig) -> Vec<String> {
    rig.requested().iter().map(|r| r.name.clone()).collect()
}

#[test_id(t3as9a6)]
#[test]
fn a_tick_over_a_store_holding_one_certified_item_asks_to_open_its_batch_from_the_directorys_own_row(
) {
    let store = served();
    let mut rig = rig(&store);
    let (stream, tick) = boot();
    assert_eq!(stream, "task.batcher.forge");
    rig.tick(stream, tick).expect("the tick runs");
    let names = asked(&rig);
    assert_eq!(
        &names[..4],
        [bf::OBSERVE, bf::FETCH, bf::ASSEMBLE, bf::BATCH_OPEN],
        "{names:?}"
    );
    let open: bl::Leg = serde_json::from_str(&rig.requested()[3].input).unwrap();
    let held: Vec<&str> = open.members.iter().map(|(id, _)| id.as_str()).collect();
    assert_eq!(held, ["sp-one"]);
    let read: serde_json::Value =
        serde_json::from_str(&store.ok(&["task-reads"])).expect("task-reads is json");
    assert!(
        read.get(bf::NAME).is_some(),
        "no read recorded under {}: {read}",
        bf::NAME
    );
}

#[test_id(tr9yp2t)]
#[test]
fn a_restart_over_the_state_the_earlier_release_journaled_holds_the_round_it_held_and_cuts_no_second_batch_of_it(
) {
    let store = served();
    let (stream, tick) = boot();
    let mut earlier = rig(&store);
    earlier
        .tick(stream, tick.clone())
        .expect("the batch is asked for");
    let key = earlier
        .requested()
        .iter()
        .find(|r| r.name == bf::ASSEMBLE)
        .map(|r| serde_json::from_str::<bl::Leg>(&r.input).unwrap().round_key)
        .expect("the round is assembled");
    let mut held: serde_json::Value = serde_json::from_str(
        &earlier
            .engine()
            .carry_body(bf::NAME, bf::STATE)
            .expect("the earlier release carried its state"),
    )
    .unwrap();
    held["repos"][REPO]["held_keys"] = serde_json::json!([key]);
    let journaled_by_the_earlier_release = [
        runtime::rows::Part::Map {
            name: "repos",
            drop: &[],
        },
        runtime::rows::Part::Map {
            name: "asked",
            drop: &[],
        },
    ];
    let state: Vec<StateRow> =
        runtime::rows::split(&held.to_string(), &journaled_by_the_earlier_release)
            .into_iter()
            .map(|(skey, value)| StateRow {
                task: bf::NAME.into(),
                skey,
                value,
                at: 0,
            })
            .collect();
    assert_eq!(state.len(), 1, "{state:?}");

    let mut rig = rig(&store);
    rig.journal
        .commit(&Turn {
            state,
            tasks: [bf::NAME.to_string()].into(),
            ..Turn::default()
        })
        .expect("the earlier release's state is stored");
    rig.reopen(registration()).expect("the runtime restarts");
    rig.tick(stream, tick).expect("the first turn runs");
    assert_eq!(asked(&rig)[0], bf::OBSERVE);
    let names = asked(&rig);
    assert!(
        !names
            .iter()
            .any(|n| n == bf::ASSEMBLE || n == bf::BATCH_OPEN),
        "the held round is not cut again: {names:?}"
    );
}

#[test_id(t5aue6e)]
#[test]
fn every_batcher_forge_request_has_a_pool() {
    let mut declared = task_declaration::parse(include_str!("../task.toml")).unwrap();
    task_declaration::parse_row(&mut declared, include_str!("../row.toml")).unwrap();
    let unpooled: Vec<&String> = declared
        .effects
        .iter()
        .filter(|e| e.starts_with("batcher.forge.") && !declared.pools.contains_key(*e))
        .collect();
    assert!(unpooled.is_empty(), "requests with no pool: {unpooled:?}");
}
