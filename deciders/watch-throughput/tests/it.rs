//! `watch.throughput` through the scheduler's own call path: the row composed from its directory's
//! declaration alone, woken by the causes it declares, the engine fetching the live rows, the idle
//! prerequisites' rows and the day's rounds from a served `spira-lc` store under the task's name, the
//! observe, the close asked of the programs that run them, and the state the earlier
//! release journaled resumed.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use decider::Decider;
use runtime::event::{Registration, TopicChanged, TOPIC_STREAM};
use runtime::taskrig::TaskRig;
use runtime::EventKind;
use runtime_host::facts::StoreFacts;
use testkit::lc_store::LcStore;

use deciders::watch_throughput::{
    Carry, Closing, Decide, RepoLanding, Snapshot, CLEAR, CLOSE, LIVE_ROWS, OBSERVE, STATE,
};
use task_kernel::answers::WATCH_PUBLISH;

use super::{declared_wake, registration_with_row, Pins};

const DECLARATION: &str = include_str!("../task.toml");
const ROW: &str = include_str!("../row.toml");
const TIP: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

fn config(stall: &str) -> Vec<(String, String)> {
    task_declaration::parse(DECLARATION)
        .unwrap()
        .keys
        .into_iter()
        .map(|k| {
            let v = if k == "SPIRA_THROUGHPUT_STALL_SECS" { stall } else { "60" };
            (k, v.to_string())
        })
        .collect()
}

fn composed(stall: &str) -> (task_declaration::Declaration, Registration) {
    let pairs = config(stall);
    let pins: Vec<(&str, &str)> = pairs.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
    registration_with_row::<Decide>(DECLARATION, ROW, &pins)
}

fn boot(declared: &task_declaration::Declaration) -> (&'static str, EventKind) {
    let (_, stream, tick) = task_kernel::decide::boot_on(
        &declared.name,
        declared.stream.as_deref(),
        declared.tick.as_deref(),
    );
    (stream, tick)
}

fn event(store: &LcStore, id: &str, expect: &str, version: u32, kind: &str) {
    store.ok(&[
        "event", "bead", id, "--expect", expect, "--version", &version.to_string(), "--actor", "t",
        "--kind", kind,
    ]);
}

/// `sp-a` claimed and submitted at `TIP` in the repo `spira`, behind `sp-dep`, which no live row holds.
fn submitted_behind_an_idle_prerequisite(store: &LcStore) {
    let claim = r#"{"Claim":{"holder":"dwarf-1","lease_until":4102444800,"persona":"builder"}}"#;
    store.ok(&["create-bead", "sp-dep", "--repo", "spira", "--ready"]);
    store.ok(&["create-bead", "sp-a", "--repo", "spira", "--ready"]);
    event(store, "sp-a", "READY", 0, claim);
    event(store, "sp-a", "WORKING", 1, &format!(r#"{{"Submit":{{"tip":"{TIP}"}}}}"#));
    let judged = r#"{"computed_at":"2026-12-10T00:00:00Z","entries":[{"id":"sp-a","claimable":false,"blocked_by":["sp-dep"]}]}"#;
    store.ok(&["publish-readiness", "--json", judged]);
}

/// The store's rows for a stalled `b1` behind the live `dep`.
struct Rows;

impl runtime::facts::FactSource for Rows {
    fn fetch(&self, _: &str, asks: &[decider::Ask]) -> Result<decider::Facts, String> {
        let rows = |fact: &str| match fact {
            LIVE_ROWS => serde_json::json!([
                {"bead_id": "b1", "state": "SUBMITTED", "repo": "r", "since": "8000", "holds": "[]", "blocked_by": []},
                {"bead_id": "dep", "state": "SUBMITTED", "repo": "q", "since": "9000", "holds": "[]", "blocked_by": []},
            ]),
            _ => serde_json::json!([]),
        };
        let reads = asks.iter().filter_map(|a| match a {
            decider::Ask::Read { fact, .. } => Some((fact.clone(), rows(fact).to_string())),
            _ => None,
        });
        Ok(decider::Facts { reads: reads.collect(), ..Default::default() })
    }
}

fn stalled_snapshot() -> String {
    serde_json::to_string(&Snapshot {
        readable: true,
        released: BTreeMap::from([("b1".to_string(), None)]),
        landings: vec![RepoLanding { repo: "r".into(), ..Default::default() }],
        ..Default::default()
    })
    .unwrap()
}

fn asked(rig: &TaskRig, name: &str) -> usize {
    rig.requested().iter().filter(|q| q.name == name).count()
}

/// Whether the row last carried a stall episode for `r`.
fn stall_held(rig: &TaskRig) -> bool {
    let journal = rig.journaled();
    let state = journal.iter().rev().find(|e| e.kind.tag == STATE);
    state.is_some_and(|e| e.kind.body.contains(r#""stalled":{"r":"#))
}

/// A rig over `regs`, the first being this row, whose observe answers `body`.
fn stalled_rig(regs: Vec<Registration>, body: String) -> TaskRig {
    TaskRig::among(1, regs)
        .unwrap()
        .with_facts(Arc::new(Rows))
        .double(OBSERVE, move |_| Ok(body.clone()))
        .double(CLOSE, |_| Ok("closed".into()))
        .double(WATCH_PUBLISH, |_| Ok("published".into()))
}

#[test_id(t6bn1rj)]
#[test]
fn the_directory_alone_declares_the_stream_the_pool_of_the_close_and_what_wakes_it() {
    let (declared, _) = composed("600");
    assert_eq!(declared.name, "watch.throughput");
    assert_eq!(declared.stream.as_deref(), Some("watch.throughput"));
    assert_eq!(declared.period, None, "a task runs on a cause, not on a period");
    assert!(declared.signal.is_empty());
    assert_eq!(declared.pools.get(CLOSE), Some(&task_declaration::Pool::Store));
    assert_eq!(declared.pools.len(), 1, "the observe and the clear run in the host pool, which is the default");
    assert_eq!(declared.wakes, ["lifecycle/", "batches/", "deliveries/", "planning/", "mendings/"]);
    assert_eq!(declared.reads, ["locks/lifecycle/", "readiness/", "incidents/", "history/"]);
    for effect in [OBSERVE, CLEAR, CLOSE, WATCH_PUBLISH] {
        assert!(declared.effects.iter().any(|e| e == effect), "{effect}");
    }
    assert_eq!(boot(&declared).0, "watch.throughput");
}

#[test_id(tm8vp3w)]
#[test]
fn a_change_to_the_halt_topic_the_release_records_or_the_repo_map_wakes_the_row_and_another_file_does_not() {
    let run = testkit::TempDir::new("throughput-wake");
    testkit::mkdirs(&[run.path().join("queue/spira")]);
    let pairs = config("600");
    let pins: Vec<(&str, &str)> = pairs.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
    let pins = Pins::of(&pins, run.path());
    let (declared, reg) = composed("600");
    let wake = declared_wake::<Decide>(&declared, &pins);
    assert!(wake.topics.iter().any(|t| t == "world/state"), "{:?}", wake.topics);
    let mut rig = TaskRig::new(1, reg.with_wake(wake))
        .unwrap()
        .with_sweep()
        .with_facts(Arc::new(Rows))
        .double(OBSERVE, |_| Ok(stalled_snapshot()))
        .double(WATCH_PUBLISH, |_| Ok("published".into()));
    let (stream, tick) = boot(&declared);
    rig.tick(stream, tick).unwrap();
    let woken = |rig: &mut TaskRig, path: std::path::PathBuf| {
        let before = asked(rig, OBSERVE);
        rig.deliver_files(&[path.to_str().unwrap()]).unwrap();
        rig.advance(120_000).unwrap();
        asked(rig, OBSERVE) - before
    };
    assert_eq!(woken(&mut rig, run.path().join("release/machine")), 1);
    assert_eq!(woken(&mut rig, run.path().join("store-maintenance.json")), 1);
    assert_eq!(woken(&mut rig, run.path().join("queue/spira/round-1")), 1);
    assert_eq!(woken(&mut rig, run.path().join("map")), 1);
    assert_eq!(woken(&mut rig, run.path().join("elsewhere")), 0);
    let before = asked(&rig, OBSERVE);
    let halt = TopicChanged { topic: "world/state".into(), payload: "halted".into() };
    rig.deliver(TOPIC_STREAM, halt.kind()).unwrap();
    rig.advance(120_000).unwrap();
    assert_eq!(asked(&rig, OBSERVE) - before, 1);
}

#[test_id(tr0aq7y)]
#[test]
fn the_live_rows_the_prerequisite_rows_and_the_days_rounds_are_read_from_the_store_under_the_task() {
    let store = LcStore::serving("throughput-it");
    submitted_behind_an_idle_prerequisite(&store);
    let body = serde_json::to_string(&Snapshot {
        readable: true,
        landings: vec![RepoLanding { repo: "spira".into(), ..Default::default() }],
        released: BTreeMap::from([("sp-a".to_string(), None)]),
        ..Default::default()
    })
    .expect("a snapshot");
    let (declared, reg) = composed("600");
    let mut rig = TaskRig::new(1, reg)
        .expect("the row boots")
        .with_facts(Arc::new(StoreFacts {
            lc_socket: store.socket().to_path_buf(),
            bound: runtime_host::facts::FETCH_BOUND,
        }))
        .double(OBSERVE, move |_| Ok(body.clone()))
        .double(WATCH_PUBLISH, |_| Ok("published".into()));
    let (stream, tick) = boot(&declared);
    rig.tick(stream, tick).expect("the tick runs");
    rig.advance(0).expect("the observe is answered at once");
    let reads: serde_json::Value =
        serde_json::from_str(&store.ok(&["task-reads"])).expect("task-reads is json");
    let read: BTreeSet<&str> = reads[declared.name.as_str()]
        .as_array()
        .unwrap_or_else(|| panic!("no read recorded under {}: {reads}", declared.name))
        .iter()
        .filter_map(|p| p.as_str())
        .collect();
    assert_eq!(
        asked(&rig, OBSERVE),
        2,
        "the live rows name an idle prerequisite, so the observe is asked again once its row is read by id: {:?}",
        rig.requested()
    );
    for prefix in ["lifecycle/", "batches/"] {
        assert!(read.contains(prefix), "{prefix} is read under the task: {read:?}");
    }
    let named: Vec<&str> = declared.wakes.iter().chain(&declared.reads).map(String::as_str).collect();
    assert!(read.iter().all(|p| named.iter().any(|n| p.starts_with(n))), "{read:?}");
}

#[test_id(tk2cy5s)]
#[test]
fn a_stall_past_its_bound_is_held_on_its_repos_topic_and_asks_for_no_item() {
    let (declared, reg) = composed("600");
    let (stream, tick) = boot(&declared);
    let mut rig = stalled_rig(vec![reg], stalled_snapshot());
    rig.advance(10_000_000).unwrap();
    rig.tick(stream, tick).unwrap();
    rig.advance(60_000).unwrap();
    assert!(stall_held(&rig), "{:?}", rig.requested());
    assert_eq!(asked(&rig, WATCH_PUBLISH), 1, "{:?}", rig.requested());
    let others = rig.requested().iter().filter(|q| q.name != OBSERVE && q.name != WATCH_PUBLISH).count();
    assert_eq!(others, 0, "{:?}", rig.requested());
}

#[test_id(t9hw4ud)]
#[test]
fn an_episode_the_earlier_release_filed_stays_open_and_its_unclosed_incident_is_closed_once() {
    let (declared, reg) = composed("600");
    let (stream, tick) = boot(&declared);
    let filed = r#"{"stalled":{"r":0}}"#;
    let mut resumed = stalled_rig(vec![reg], stalled_snapshot());
    resumed.advance(10_000_000).unwrap();
    resumed.deliver(stream, EventKind::new(STATE, filed)).unwrap();
    resumed.tick(stream, tick.clone()).unwrap();
    assert_eq!(asked(&resumed, CLOSE), 0, "{:?}", resumed.requested());

    let closing = Closing { reference: "ref-1".into(), evidence: "landed again".into() };
    let state = serde_json::to_string(&Carry {
        closing: BTreeMap::from([("ref-1".to_string(), closing)]),
        ..Default::default()
    })
    .unwrap();
    let (_, reg) = composed("600");
    let healthy = serde_json::to_string(&Snapshot { readable: true, ..Default::default() }).unwrap();
    let mut closing_rig = stalled_rig(vec![reg], healthy);
    closing_rig.deliver(stream, EventKind::new(STATE, &state)).unwrap();
    closing_rig.tick(stream, tick).unwrap();
    assert_eq!(asked(&closing_rig, CLOSE), 1, "{:?}", closing_rig.requested());
}

fn forge_blocking() -> Registration {
    use deciders::batcher_forge as forge;

    #[derive(Default)]
    struct ForgeBlocking;

    impl Decider for ForgeBlocking {
        type State = forge::Carry;
        type Config = ();

        fn configure(_: &decider::Values) -> Result<(), String> {
            Ok(())
        }

        fn declares(&self) -> &[decider::Ask] {
            &[]
        }

        fn decide(&self, _: &decider::Input<'_, Self::State, ()>) -> decider::Decision<Self::State> {
            let repo = forge::RepoCarry {
                blocked: BTreeMap::from([("b1".to_string(), "dep".to_string())]),
                ..Default::default()
            };
            decider::Decision {
                effects: vec![],
                carry: forge::Carry { repos: BTreeMap::from([("r".to_string(), repo)]) },
                next_wake_ms: None,
            }
        }
    }

    task_kernel::decide::registration_on::<ForgeBlocking>(
        forge::NAME,
        Some(forge::STREAM),
        None,
        false,
        &[],
        &[],
        &BTreeMap::new(),
    )
}

#[test_id(tx3jd8e)]
#[test]
fn a_member_the_forge_batcher_carries_as_blocked_waits_on_its_prerequisite_instead_of_stalling() {
    let stalled_with = |among: Vec<Registration>| {
        let forge = !among.is_empty();
        let (declared, reg) = composed("600");
        let mut regs = vec![reg];
        regs.extend(among);
        let snap = serde_json::to_string(&Snapshot {
            readable: true,
            released: BTreeMap::from([("b1".to_string(), None)]),
            landings: vec![RepoLanding { repo: "r".into(), ..Default::default() }],
            ..Default::default()
        })
        .unwrap();
        let mut rig = stalled_rig(regs, snap);
        rig.advance(10_000_000).unwrap();
        if forge {
            rig.tick(deciders::batcher_forge::STREAM, EventKind::new(deciders::batcher_forge::TICK, ""))
                .unwrap();
        }
        let (stream, tick) = boot(&declared);
        rig.tick(stream, tick).unwrap();
        rig
    };
    assert!(stall_held(&stalled_with(vec![])));
    let beside = stalled_with(vec![forge_blocking()]);
    assert!(!stall_held(&beside), "{:?}", beside.requested());
    let state = beside
        .journaled()
        .iter()
        .rev()
        .find(|e| e.kind.tag == STATE && e.kind.body.contains("waiting_on"))
        .map(|e| e.kind.body.clone())
        .unwrap_or_default();
    assert!(state.contains("b1 waiting on dep (SUBMITTED)"), "{state}");
}

#[test_id(tj6ku2z)]
#[test]
fn the_decider_parks_a_provisional_member_by_the_reason_the_lifecycle_gives_it() {
    assert_eq!(
        deciders::watch_throughput::rows::PARKED_PROVISIONAL,
        lifecycle::bead::DELIVERED_CERTIFIES_NOTHING
    );
}

#[test_id(tz5mq1c)]
#[test]
fn a_refused_bound_stops_this_row_alone_naming_the_key_and_a_good_one_asks_the_observe() {
    let (declared, refused) = composed("soon");
    let (stream, tick) = boot(&declared);
    let mut rig = TaskRig::new(1, refused).unwrap();
    rig.tick(stream, tick.clone()).unwrap();
    assert!(rig.requested().is_empty());
    let why = rig.engine().status().tasks[0].refused.clone().unwrap();
    assert!(why.contains("SPIRA_THROUGHPUT_STALL_SECS"), "{why}");
    let (_, good) = composed("600");
    let mut built = TaskRig::new(1, good).unwrap();
    built.tick(stream, tick).unwrap();
    let names: Vec<_> = built.requested().iter().map(|q| q.name.as_str()).collect();
    assert_eq!(names, [OBSERVE]);
}

#[test_id(tgrnqbw)]
#[test]
fn a_batchers_refused_land_wakes_the_row_on_its_own_stream() {
    let (declared, reg) = composed("600");
    let mut rig = TaskRig::new(1, reg).unwrap();
    assert_eq!(boot(&declared).0, task_names::WATCH_THROUGHPUT_STREAM);
    let refused = EventKind::new(task_names::ROUND_LAND_REFUSED, r#"{"repo":"r"}"#);
    rig.tick(task_names::WATCH_THROUGHPUT_STREAM, refused)
        .unwrap();
    assert_eq!(asked(&rig, OBSERVE), 1, "{:?}", rig.requested());
}
