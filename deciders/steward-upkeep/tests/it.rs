//! `steward-upkeep` through the scheduler's own call path: the decider composed as the scheduler
//! composes one, the engine fetching the lifecycle reads it declares from a served `spira-lc`
//! store, and its observe and act answered by doubles.

use std::sync::{Arc, Mutex};

use decider::{Ask, Facts};
use deciders::steward_upkeep as su;
use runtime::facts::FactSource;
use runtime::taskrig::TaskRig;
use runtime_host::facts::{StoreFacts, FETCH_BOUND};
use testkit::lc_store::LcStore;

use super::registration;

const DECLARATION: &str = include_str!("../task.toml");
const MODES: [&str; 4] = ["sp-round", "sp-handland", "sp-textonly", "sp-push"];

/// The store's facts, the rows of `landed` marked LANDED: the served fixture cannot take an item
/// into LANDED, which asks a content store it does not have.
struct Landed {
    store: StoreFacts,
    landed: Arc<Mutex<Vec<String>>>,
}

impl FactSource for Landed {
    fn fetch(&self, task: &str, asks: &[Ask]) -> Result<Facts, String> {
        let mut facts = self.store.fetch(task, asks)?;
        let states = facts.read("states")?;
        let mut rows: Vec<serde_json::Value> =
            serde_json::from_str(states).map_err(|e| format!("states: {e}"))?;
        let landed = self.landed.lock().unwrap().clone();
        for row in rows.iter_mut() {
            if landed.iter().any(|id| row["bead_id"] == id.as_str()) {
                row["state"] = "LANDED".into();
                row["tip"] = "0123456789abcdef".into();
            }
        }
        facts
            .reads
            .insert("states".into(), serde_json::Value::from(rows).to_string());
        Ok(facts)
    }
}

fn moved(store: &LcStore, id: &str) {
    store.ok(&[
        "event",
        "bead",
        id,
        "--expect",
        "READY",
        "--version",
        "0",
        "--actor",
        "t",
        "--kind",
        r#"{"Hold":{"kind":"Manual","cause":"manual-hold","detail":"t"}}"#,
    ]);
}

fn rig(
    store: &LcStore,
    landed: Arc<Mutex<Vec<String>>>,
    observe: impl Fn(&str) -> Result<String, String> + Send + Sync + 'static,
) -> (TaskRig, &'static str, runtime::event::EventKind) {
    let (declared, reg) = registration::<su::Decide>(DECLARATION, &[]);
    let (_, stream, tick) = task_kernel::decide::boot(&declared.name);
    let rig = TaskRig::new(1, reg)
        .expect("the row boots")
        .with_facts(Arc::new(Landed {
            store: StoreFacts {
                lc_socket: store.socket().to_path_buf(),
                bound: FETCH_BOUND,
            },
            landed,
        }))
        .double(su::OBSERVE, observe)
        .double(su::ACT, |_| Ok("done".into()));
    (rig, stream, tick)
}

fn observed(rig: &TaskRig) -> Vec<su::Asked> {
    rig.requested()
        .iter()
        .filter(|q| q.name == su::OBSERVE)
        .map(|q| serde_json::from_str(&q.input).expect("an observe is json"))
        .collect()
}

#[test_id(tb9x4ne)]
#[test]
fn a_landing_in_each_land_mode_starts_one_upkeep_pass_and_the_item_is_landed_while_it_is_pending() {
    let store = LcStore::serving("steward-upkeep-it");
    let landed = Arc::new(Mutex::new(Vec::new()));
    for id in MODES {
        store.ok(&["create-bead", id, "--repo", "spira", "--ready"]);
    }
    // The observe never answers: the pass is pending, and the landings stay landed.
    let (mut rig, stream, tick) = rig(&store, landed.clone(), |_| Err("pending".into()));
    rig.tick(stream, tick.clone()).expect("the first turn reads the head");
    for id in MODES {
        landed.lock().unwrap().push(id.to_string());
        moved(&store, id);
        rig.tick(stream, tick.clone()).expect("a turn reads what moved");
        rig.advance(su::CADENCE_MS).expect("the moved item's state is read");
        let asks = observed(&rig);
        let last = asks.last().expect("a pass was started");
        assert!(
            last.landed.iter().any(|r| r.bead_id == id),
            "{id}: the pass names the landed item: {asks:?}"
        );
        let states: serde_json::Value = serde_json::from_str(&store.ok(&["list", "--bare", "--ids", id]))
            .expect("the row lists");
        assert_eq!(states[0]["bead_id"], id, "the item is still in the store");
        assert!(
            rig.requested().iter().all(|q| q.name != su::ACT),
            "{id}: no ask was filed while the pass is pending"
        );
    }
    let read = Landed {
        store: StoreFacts {
            lc_socket: store.socket().to_path_buf(),
            bound: FETCH_BOUND,
        },
        landed: landed.clone(),
    }
    .fetch(
        "steward-upkeep",
        &[Ask::read(
            "states",
            ["list", "--bare", "--ids", &MODES.join(",")]
                .map(decider::Arg::text)
                .to_vec(),
        )],
    )
    .expect("the engine's reads answer");
    let rows: Vec<serde_json::Value> =
        serde_json::from_str(read.read("states").unwrap()).expect("the states read is json");
    for id in MODES {
        let row = rows.iter().find(|r| r["bead_id"] == id).expect("the row is read");
        assert_eq!(row["state"], "LANDED", "{id} is landed while its pass is pending");
    }
    let passes = observed(&rig).len();
    assert!(passes >= MODES.len(), "each landing started a pass: {passes}");
}

#[test_id(tf6n2dz)]
#[test]
fn no_landing_path_depends_on_the_scheduler_task_that_does_the_upkeep() {
    for krate in ["queue", "landing-pass", "batcher-cut", "gate", "round-vm"] {
        let manifest = testkit::manifest_dir().join("..").join(krate).join("Cargo.toml");
        let text = std::fs::read_to_string(&manifest).unwrap_or_default();
        for dep in ["deciders", "worker-git"] {
            assert!(
                !text.lines().any(|l| l.trim_start().starts_with(&format!("{dep} "))),
                "{krate} depends on {dep}, which hosts the upkeep a landing must not wait on"
            );
        }
    }
}

#[test_id(tz4k8vq)]
#[test]
fn the_directory_alone_declares_the_two_requests_the_lifecycle_wake_and_no_period() {
    let (declared, _) = registration::<su::Decide>(DECLARATION, &[]);
    assert_eq!(declared.name, su::NAME);
    assert_eq!(declared.effects, [su::OBSERVE, su::ACT]);
    assert_eq!(declared.wakes, ["lifecycle/"]);
    assert_eq!(declared.period, None, "a task runs on a cause, not on a period");
}

/// The acts the decider asks for when the observe answers `pass` for the one landed item.
fn acts_for(pass: su::Pass) -> Vec<su::Action> {
    let store = LcStore::serving("steward-upkeep-pass");
    store.ok(&["create-bead", "sp-one", "--repo", "spira", "--ready"]);
    let landed = Arc::new(Mutex::new(vec!["sp-one".to_string()]));
    let answer = serde_json::to_string(&su::Snapshot {
        passes: vec![pass],
        ..su::Snapshot::default()
    })
    .unwrap();
    let (mut rig, stream, tick) = rig(&store, landed, move |_| Ok(answer.clone()));
    rig.tick(stream, tick.clone()).expect("the first turn reads the head");
    moved(&store, "sp-one");
    rig.tick(stream, tick).expect("a turn reads what moved");
    rig.advance(su::CADENCE_MS).expect("the moved item's state is read");
    rig.requested()
        .iter()
        .filter(|q| q.name == su::ACT)
        .map(|q| serde_json::from_str(&q.input).expect("an act is json"))
        .collect()
}

fn found(kind: &str, key: &str, text: Option<&str>) -> su::Pass {
    su::Pass {
        repo: "spira".into(),
        head: "h1".into(),
        items: vec!["sp-one".into()],
        amendments: vec![su::Amendment {
            kind: kind.into(),
            key: key.into(),
            subject: key.into(),
            why: "w".into(),
            text: text.map(str::to_string),
            covers: vec![],
        }],
        ..su::Pass::default()
    }
}

#[test_id(tg3p7ya)]
#[test]
fn a_topic_publisher_the_brief_does_not_list_a_departure_gone_and_a_clean_landing_each_ask_as_they_should() {
    let topic = acts_for(found("surface", "surface:topic:fresh/changed", Some("brief")));
    let asks: Vec<&su::Action> = topic.iter().filter(|a| matches!(a, su::Action::Amend { .. })).collect();
    assert_eq!(asks.len(), 1, "one ask for the unlisted topic: {topic:?}");
    let strike = acts_for(found("departure", "departure:sp-fixer1", Some("brief without it")));
    assert_eq!(
        strike.iter().filter(|a| matches!(a, su::Action::Amend { .. })).count(),
        1,
        "one strike proposal: {strike:?}"
    );
    let clean = acts_for(su::Pass {
        repo: "spira".into(),
        head: "h1".into(),
        items: vec!["sp-one".into()],
        ..su::Pass::default()
    });
    assert_eq!(clean.len(), 1, "{clean:?}");
    assert!(
        matches!(clean[0], su::Action::Settle(_)),
        "a landing with no candidate asks nothing and dispatches no steward session"
    );
}

#[test_id(ts7j3pw)]
#[test]
fn a_landing_that_finds_a_broken_pointer_files_one_ask_and_none_for_a_pass_that_found_nothing() {
    let store = LcStore::serving("steward-upkeep-asks");
    store.ok(&["create-bead", "sp-one", "--repo", "spira", "--ready"]);
    let landed = Arc::new(Mutex::new(vec!["sp-one".to_string()]));
    let found = Arc::new(Mutex::new(true));
    let said = found.clone();
    let (mut rig, stream, tick) = rig(&store, landed, move |input| {
        let asked: su::Asked = serde_json::from_str(input).map_err(|e| e.to_string())?;
        let mut snap = su::Snapshot::default();
        let mut pass = su::Pass {
            repo: "spira".into(),
            head: "h1".into(),
            items: asked.landed.iter().map(|r| r.bead_id.clone()).collect(),
            ..su::Pass::default()
        };
        if *said.lock().unwrap() {
            pass.amendments.push(su::Amendment {
                kind: "pointer".into(),
                key: "pointer:web/cards.rs".into(),
                subject: "web/cards.rs".into(),
                why: "renamed".into(),
                text: Some("the corrected brief".into()),
                covers: vec![],
            });
        }
        snap.passes.push(pass);
        serde_json::to_string(&snap).map_err(|e| e.to_string())
    });
    rig.tick(stream, tick.clone()).expect("the first turn reads the head");
    moved(&store, "sp-one");
    rig.tick(stream, tick.clone()).expect("a turn reads what moved");
    rig.advance(su::CADENCE_MS).expect("the moved item's state is read");
    let acts: Vec<su::Action> = rig
        .requested()
        .iter()
        .filter(|q| q.name == su::ACT)
        .map(|q| serde_json::from_str(&q.input).expect("an act is json"))
        .collect();
    let asks = acts.iter().filter(|a| matches!(a, su::Action::Amend { .. })).count();
    let sessions = acts.iter().filter(|a| matches!(a, su::Action::Session(_))).count();
    assert_eq!((asks, sessions), (1, 0), "{acts:?}");
}
