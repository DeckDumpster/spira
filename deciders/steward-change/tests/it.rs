//! `steward-change` through the scheduler's own call path: the decider composed as the scheduler
//! composes one, the engine fetching the lifecycle reads it declares from a served `spira-lc`
//! store under the task's name, and its git read answered by a double of the observe.

use std::sync::Arc;

use decider::{Ask, Facts};
use deciders::steward_change as sc;
use runtime::facts::FactSource;
use runtime::taskrig::TaskRig;
use runtime_host::facts::{StoreFacts, FETCH_BOUND};
use testkit::lc_store::LcStore;

const TIP: &str = "0123456789abcdef";

use super::registration;

const DECLARATION: &str = "name = \"steward-change\"\nmode = \"act\"\n";

/// The store's facts, its row of the owed item marked LANDED at a tip: the served fixture cannot
/// take an item into LANDED, which asks a content store it does not have.
struct Landed {
    store: StoreFacts,
    id: &'static str,
}

impl FactSource for Landed {
    fn fetch(&self, task: &str, asks: &[Ask]) -> Result<Facts, String> {
        let mut facts = self.store.fetch(task, asks)?;
        let states = facts.read("states")?;
        let mut rows: Vec<serde_json::Value> =
            serde_json::from_str(states).map_err(|e| format!("states: {e}"))?;
        let Some(row) = rows.iter_mut().find(|r| r["bead_id"] == self.id) else {
            return Ok(facts);
        };
        assert_eq!(row["state"], "READY", "the row is the store's own");
        row["state"] = "LANDED".into();
        row["tip"] = TIP.into();
        facts
            .reads
            .insert("states".into(), serde_json::Value::from(rows).to_string());
        Ok(facts)
    }
}

/// The observe's git read: the landed item it was asked about, unrecorded.
fn git_read(input: &str) -> Result<String, String> {
    let asked: sc::Asked = serde_json::from_str(input).map_err(|e| e.to_string())?;
    let items: Vec<sc::Item> = asked
        .landed
        .iter()
        .map(|row| sc::Item {
            id: row.bead_id.clone(),
            tip: row.tip.clone().unwrap_or_default(),
            repo: "spira".into(),
            landed: true,
            express: true,
            ..sc::Item::default()
        })
        .collect();
    serde_json::to_string(&sc::Snapshot {
        items,
        ..sc::Snapshot::default()
    })
    .map_err(|e| e.to_string())
}

#[test_id(t1wdfyw)]
#[test]
fn a_landed_item_in_the_facts_is_recorded_through_its_act_and_the_store_records_the_read_under_the_task(
) {
    let store = LcStore::serving("steward-change-it");
    store.ok(&["create-bead", "sp-landed", "--repo", "spira", "--ready"]);
    let (declared, reg) = registration::<sc::Decide>(DECLARATION, &[]);
    let mut rig = TaskRig::new(1, reg)
        .expect("the row boots")
        .with_facts(Arc::new(Landed {
            store: StoreFacts {
                lc_socket: store.socket().to_path_buf(),
                bound: FETCH_BOUND,
            },
            id: "sp-landed",
        }))
        .double(sc::OBSERVE, git_read)
        .double(sc::ACT, |_| Ok("done".into()))
        .double("watch.publish", |_| Ok(String::new()));
    let (_, stream, tick) = task_kernel::decide::boot(&declared.name);
    rig.tick(stream, tick.clone())
        .expect("the first turn reads the head");
    store.ok(&[
        "event",
        "bead",
        "sp-landed",
        "--expect",
        "READY",
        "--version",
        "0",
        "--actor",
        "t",
        "--kind",
        r#"{"Hold":{"kind":"Manual","cause":"manual-hold","detail":"t"}}"#,
    ]);
    rig.tick(stream, tick)
        .expect("the next turn reads what moved");
    rig.advance(0)
        .expect("the moved item's state is read at once");
    let acts: Vec<(String, sc::Action)> = rig
        .requested()
        .iter()
        .filter(|q| q.name == sc::ACT)
        .map(|q| {
            (
                q.key.clone(),
                serde_json::from_str(&q.input).expect("an act is json"),
            )
        })
        .collect();
    assert_eq!(acts.len(), 1, "{:?}", rig.requested());
    assert_eq!(acts[0].0, format!("steward-change:landed:sp-landed:{TIP}"));
    assert!(matches!(&acts[0].1, sc::Action::Landed(item) if item.id == "sp-landed"));
    let read: serde_json::Value =
        serde_json::from_str(&store.ok(&["task-reads"])).expect("task-reads is json");
    let under = read["steward-change"]
        .as_array()
        .unwrap_or_else(|| panic!("no read recorded under steward-change: {read}"));
    assert!(
        under.iter().any(|p| p == "lifecycle/"),
        "the lifecycle reads are the task's: {read}"
    );
}
