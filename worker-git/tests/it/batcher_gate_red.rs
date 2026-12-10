//! `batcher.local`'s observe over an open round whose member's own gate has gone red: the row the
//! service composes from the decider's directory, the store reads it declares made from a served
//! `spira-lc` store, and the program's observe answering from the facts it was handed alone.

use std::sync::Arc;

use deciders::batcher_local as bl;
use runtime::event::EventKind;
use runtime::taskrig::TaskRig;
use runtime::units::{Exit, UnitHandle, UnitRan};
use runtime_host::facts::StoreFacts;
use testkit::lc_store::LcStore;

const REPO: &str = "spira";
const TIP: &str = "abc";

fn lc_event(store: &LcStore, id: &str, state: &str, kind: &str) {
    let shown: serde_json::Value =
        serde_json::from_str(&store.ok(&["show", id])).expect("show is json");
    let version = shown["bead"]["version"].to_string();
    let version = version.trim_matches('"');
    store.ok(&[
        "event",
        "bead",
        id,
        "--expect",
        state,
        "--version",
        version,
        "--actor",
        "test",
        "--kind",
        kind,
    ]);
}

/// A store whose round `B1` is open on `sp-one`, whose own gate has gone red at the tip the round holds.
fn serving_a_round_holding_a_gate_red_member() -> LcStore {
    let store = LcStore::serving("batcher-it");
    for id in ["sp-one", "sp-two"] {
        store.ok(&["create-bead", id, "--repo", REPO, "--submitted-tip", TIP]);
    }
    let round = serde_json::json!({
        "members": format!("sp-one:{TIP}"), "head": "head0", "base": "base0",
        "worktree": "wt0", "opened": "1",
    });
    store.ok(&[
        "cut",
        "B1",
        "--repo",
        REPO,
        "--head",
        "head0",
        "--base",
        "base0",
        "--members",
        &format!("sp-one:{TIP}"),
        "--actor",
        "test",
        "--round",
        &round.to_string(),
    ]);
    lc_event(
        &store,
        "sp-one",
        "IN_DELIVERY",
        &format!(r#"{{"GateRed":{{"tip":"{TIP}","reason":"suites-failed"}}}}"#),
    );
    store
}

/// The observe's read of the store, run on the facts it was handed in an environment with no
/// store to call: any read it made beyond them would fail instead of answering.
fn observe_with_no_store(input: &str) -> Result<String, String> {
    let asked: bl::ObserveIn = serde_json::from_str(input).map_err(|e| e.to_string())?;
    let dir = testkit::TempDir::new("batcher-it-observe");
    let env = batcher_cut::io::lifecycle_tests_env(&dir);
    assert!(env.lc_bin.is_none());
    let pool: Vec<serde_json::Value> =
        serde_json::from_str(asked.pool.as_deref().ok_or("no pool was handed over")?)
            .map_err(|e| e.to_string())?;
    *env.lc_handed.lock().unwrap() = Some(pool);
    let handed = Arc::new(batcher_cut::handed::Handed::new(
        asked.batches.as_deref(),
        asked.rows.as_deref(),
        &asked.rows_for,
        &asked.shown,
    ));
    *env.handed.lock().unwrap() = Some(handed.clone());
    let repo = batcher_cut::io::Repo {
        name: REPO.into(),
        path: dir.join("repo"),
        base: "main".into(),
        forge: dir.join("forge"),
        land: batcher_cut::io::Land::Local,
    };
    let mut open = batcher_cut::io::open_rounds(&env, &repo)?
        .into_iter()
        .map(|r| {
            let gate_red = batcher_cut::io::gate_red_rows(&env, &r.members);
            worker_git::batcher_local::round_of(r, false, None, gate_red, None)
        });
    let snap = bl::Snapshot {
        repos: [(
            REPO.to_string(),
            bl::Repo {
                base_sha: "base0".into(),
                open_round: open.next(),
                ..bl::Repo::default()
            },
        )]
        .into(),
        now_ms: asked.now_ms,
        rows_asked: handed.asked(),
        rows_covered: handed.covered(),
        ..bl::Snapshot::default()
    };
    serde_json::to_string(&snap).map_err(|e| e.to_string())
}

#[test_id(tc2oz2y)]
#[test]
fn a_tick_over_an_open_round_holding_a_gate_red_member_reads_the_store_only_as_declared_facts_and_ejects_the_member_once_its_row_has_arrived(
) {
    let store = serving_a_round_holding_a_gate_red_member();
    let settings = crate::settings();
    let row = spira_runtime::groups::all()
        .find(|t| t.name == bl::NAME)
        .expect("the service composes batcher.local");
    let (_, stream, tick) = (row.boot)();
    let mut rig = TaskRig::new(1, (row.build)(&settings))
        .expect("the row boots")
        .with_facts(Arc::new(StoreFacts {
            lc_socket: store.socket().to_path_buf(),
            bound: runtime_host::facts::FETCH_BOUND,
        }))
        .double(bl::OBSERVE, observe_with_no_store)
        .double(bl::EJECT_GATE_RED, |_| Ok("{}".into()))
        .double(bl::CERTIFY, |_| Ok("{}".into()))
        .double(bl::LC_CERTIFY, |_| Ok("{}".into()))
        .double(bl::LAND, |_| Ok("{}".into()));
    let names =
        |rig: &TaskRig| -> Vec<String> { rig.requested().iter().map(|r| r.name.clone()).collect() };
    rig.tick(stream, tick.clone()).expect("the first tick runs");
    assert_eq!(
        names(&rig),
        [bl::OBSERVE, bl::OBSERVE, bl::CERTIFY],
        "the first observe asked for the member's row, which was no fact yet, so it decided nothing; the second adopted the round"
    );
    let unit = serde_json::from_str::<bl::Leg>(&rig.requested()[2].input)
        .unwrap()
        .unit;
    rig.tick(stream, tick).expect("the second tick runs");
    let ran = UnitRan {
        handle: UnitHandle::of(bl::NAME, &unit).unwrap(),
        exit: Exit::Code(1),
        duration_ms: 1,
    };
    rig.deliver(
        stream,
        EventKind::new(runtime::units::UNIT_RAN, &ran.event_kind().body),
    )
    .expect("the leg's end is heard");
    let eject = rig
        .requested()
        .iter()
        .find(|r| r.name == bl::EJECT_GATE_RED)
        .unwrap_or_else(|| panic!("no eject: {:?}", names(&rig)));
    let leg: bl::Leg = serde_json::from_str(&eject.input).unwrap();
    assert_eq!((leg.batch.as_str(), leg.bead.as_str()), ("B1", "sp-one"));
    let read: serde_json::Value =
        serde_json::from_str(&store.ok(&["task-reads"])).expect("task-reads is json");
    assert_eq!(
        read.as_object().unwrap().keys().collect::<Vec<_>>(),
        [bl::NAME],
        "{read}"
    );
    let read_prefixes: Vec<&str> = read[bl::NAME]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|p| p.as_str())
        .collect();
    assert_eq!(
        read_prefixes,
        [
            "batch-ids/",
            "batches/",
            "batches/spira/",
            "deliveries/",
            "lifecycle/",
            "planning/",
            "readiness/"
        ],
        "the prefixes the declared facts read, and no others"
    );
}

fn last_observe(rig: &TaskRig) -> bl::ObserveIn {
    let asked = rig
        .requested()
        .iter()
        .rev()
        .find(|r| r.name == bl::OBSERVE)
        .expect("an observe was asked");
    serde_json::from_str(&asked.input).expect("the observe's input")
}

#[test_id(tr7s1de)]
#[test]
fn a_tick_after_a_restart_hands_the_observe_every_store_read_the_decider_declared() {
    let store = served();
    let mut rig = rig(&store, None);
    let (_, stream, tick) = bl::boot();
    rig.tick(stream, tick.clone()).expect("the first tick runs");
    rig.reopen(bl::registration(pinned()))
        .expect("the row boots again");
    rig.tick(stream, tick)
        .expect("the tick after the restart runs");
    let observed = last_observe(&rig);
    assert!(observed.pool.is_some(), "{observed:?}");
    assert!(observed.batches.is_some(), "{observed:?}");
    assert!(observed.rows.is_some(), "{observed:?}");
}

struct Unreachable;

impl runtime::facts::FactSource for Unreachable {
    fn fetch(&self, _: &str, _: &[decider::Ask]) -> Result<decider::Facts, String> {
        Err("the store did not answer".into())
    }
}

#[test_id(tf0r5ee)]
#[test]
fn a_tick_whose_facts_could_not_be_fetched_sends_no_observe() {
    let store = served();
    let mut rig = rig(&store, None).with_facts(Arc::new(Unreachable));
    let (_, stream, tick) = bl::boot();
    rig.tick(stream, tick).expect("the tick runs");
    let asked: Vec<&str> = rig.requested().iter().map(|r| r.name.as_str()).collect();
    assert!(!asked.contains(&bl::OBSERVE), "{asked:?}");
}
