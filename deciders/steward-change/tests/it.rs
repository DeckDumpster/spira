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

const DECLARATION: &str = include_str!("../task.toml");
const CONFIG: &[(&str, &str)] = &[(sc::DEADLINE_KEY, "7200")];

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
    let (declared, reg) = registration::<sc::Decide>(DECLARATION, CONFIG);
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
    rig.advance(sc::CADENCE_MS)
        .expect("the moved item's state is read at the next turn the gap allows");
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

#[test_id(t8x5637)]
#[test]
fn the_directory_alone_declares_the_two_requests_the_wakes_the_reads_and_no_period() {
    let (declared, _) = registration::<sc::Decide>(DECLARATION, CONFIG);
    assert_eq!(declared.name, sc::NAME);
    assert_eq!(declared.effects, [sc::OBSERVE, sc::ACT]);
    assert_eq!(declared.wakes, ["lifecycle/", "planning/", "facts/"]);
    assert_eq!(declared.reads, ["locks/lifecycle/", "readiness/"]);
    assert_eq!(declared.keys, [sc::DEADLINE_KEY]);
    assert_eq!(declared.period, None, "a task runs on a cause, not on a period");
}

/// A store in memory whose states read answers one landed row, whichever ids it was asked for.
struct Landing;

impl FactSource for Landing {
    fn fetch(&self, _: &str, asks: &[Ask]) -> Result<Facts, String> {
        let mut facts = Facts::default();
        for ask in asks {
            let Ask::Read { fact, .. } = ask else {
                continue;
            };
            let printed = match fact.as_str() {
                "head" | "moved" => r#"{"seq":5,"keys":[]}"#.to_string(),
                "states" => format!(
                    r#"[{{"bead_id":"sp-owed","state":"LANDED","tip":"{TIP}"}}]"#
                ),
                _ => "[]".to_string(),
            };
            facts.reads.insert(fact.clone(), printed);
        }
        Ok(facts)
    }
}

/// The ids the observe was asked about as landed.
fn landed_asked(rig: &TaskRig) -> Vec<String> {
    rig.requested()
        .iter()
        .filter(|q| q.name == sc::OBSERVE)
        .flat_map(|q| serde_json::from_str::<sc::Asked>(&q.input).unwrap().landed)
        .map(|row| row.bead_id)
        .collect()
}

fn landing_rig(journaled: Option<&sc::Carry>) -> TaskRig {
    let (declared, reg) = registration::<sc::Decide>(DECLARATION, CONFIG);
    let mut rig = TaskRig::new(1, reg)
        .expect("the row boots")
        .with_facts(Arc::new(Landing))
        .double(sc::OBSERVE, |_| Ok("{}".into()))
        .double("watch.publish", |_| Ok(String::new()));
    let (_, stream, tick) = task_kernel::decide::boot(&declared.name);
    if let Some(carry) = journaled {
        rig.deliver(
            stream,
            runtime::EventKind::new(sc::STATE, &serde_json::to_string(carry).unwrap()),
        )
        .expect("the journaled carry is delivered");
    }
    rig.tick(stream, tick).expect("the first turn reads");
    rig
}

#[test_id(tdid9at)]
#[test]
fn the_state_the_earlier_release_journaled_is_resumed_so_an_owed_landing_is_asked_about_on_the_first_turn(
) {
    let owing = sc::Carry {
        through: Some(5),
        owing: vec!["sp-owed".into()],
        ids: "sp-owed".into(),
        ..sc::Carry::default()
    };
    assert_eq!(landed_asked(&landing_rig(Some(&owing))), ["sp-owed"]);
    assert!(
        landed_asked(&landing_rig(None)).is_empty(),
        "with nothing journaled the same row is not owed"
    );
}
