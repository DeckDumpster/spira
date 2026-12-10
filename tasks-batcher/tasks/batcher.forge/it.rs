//! `batcher.forge` through the scheduler's own call path: its row as the host composes it, the
//! engine fetching the store reads it declares from a served `spira-lc` store, and the reads
//! and git outside the store answered by doubles.

#[macro_use]
extern crate spira_test_id;

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;

use runtime::taskrig::TaskRig;
use runtime_host::facts::StoreFacts;
use tasks_batcher::batcher_forge as bf;
use tasks_batcher::batcher_local as bl;
use testkit::lc_store::LcStore;

const REPO: &str = "spira";

/// The host's settings: each key the row declares read as `1`.
struct Pins(BTreeMap<String, String>);

impl task_kernel::Settings for Pins {
    fn task_config(&self) -> &BTreeMap<String, String> {
        &self.0
    }
    fn run_dir(&self) -> &Path {
        Path::new("run")
    }
    fn queue_dir(&self) -> &Path {
        Path::new("queue")
    }
    fn repo_map(&self) -> &Path {
        Path::new("repos.json")
    }
    fn wiki(&self) -> &Path {
        Path::new("wiki")
    }
    fn observing(&self, _: &str) -> bool {
        false
    }
}

fn pins() -> Pins {
    Pins(
        bf::KEYS
            .iter()
            .map(|k| (k.to_string(), "1".to_string()))
            .collect(),
    )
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

#[test_id(tk1cbhi)]
#[test]
fn a_tick_over_a_store_holding_one_certified_item_asks_to_open_its_batch_and_the_store_records_the_reads_under_the_task(
) {
    let store = served();
    let mut rig = TaskRig::new(1, (bf::Row::<Pins, ()>::TASK.build)(&pins()))
        .expect("the row boots")
        .with_facts(Arc::new(StoreFacts {
            lc_socket: store.socket().to_path_buf(),
            bound: runtime_host::facts::FETCH_BOUND,
        }))
        .double(bf::OBSERVE, world)
        .double(bf::FETCH, |_| Ok("{}".into()))
        .double(bf::ASSEMBLE, assembled)
        .double(bf::BATCH_OPEN, |_| Ok("{}".into()))
        .double(bf::VERDICT_WRITE, |_| Ok("{}".into()));
    let (_, stream, tick) = bf::boot();
    rig.tick(stream, tick).expect("the tick runs");
    let asked: Vec<&str> = rig.requested().iter().map(|r| r.name.as_str()).collect();
    assert_eq!(
        &asked[..4],
        [bf::OBSERVE, bf::FETCH, bf::ASSEMBLE, bf::BATCH_OPEN],
        "{asked:?}"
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
