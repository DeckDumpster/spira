//! `watch.transitions` through the scheduler's own call path: the row composed from its directory's
//! declaration alone, woken by the causes it declares, the engine fetching the dwell, the waiting rows
//! and the rounds from a served `spira-lc` store under the task's name, and the state the earlier
//! release journaled resumed.

use std::collections::BTreeSet;
use std::sync::Arc;

use runtime::event::{Registration, TopicChanged, TOPIC_STREAM};
use runtime::taskrig::TaskRig;
use runtime::EventKind;
use runtime_host::facts::StoreFacts;
use testkit::lc_store::LcStore;

use deciders::watch_transitions::{Config, Decide, Snapshot, KEYS, LOG_APPEND, NAME, OBSERVE, STATE};
use task_kernel::answers::WATCH_PUBLISH;

use super::{declared_wake, registration_with_row, Pins};

const DECLARATION: &str = include_str!("../task.toml");
const ROW: &str = include_str!("../row.toml");
const CUT_BOUND_S: u64 = 900;
const TIP: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

fn config() -> Vec<(String, String)> {
    KEYS.iter()
        .map(|k| {
            let v = match *k {
                "SPIRA_TRANSITIONS_CUT_BOUND" => CUT_BOUND_S.to_string(),
                "SPIRA_TRANSITIONS_TASK_BOUND" => "60".into(),
                "SPIRA_TRANSITIONS_WORKING_MIN" | "SPIRA_CERTIFY_PAR" | "SPIRA_ROUND_MAX_OPEN" => "2".into(),
                "SPIRA_TRANSITIONS_RELEASE_REPO" => "rel".into(),
                "SPIRA_HOME_REPO_SHIPS_RELEASE" => "true".into(),
                "SPIRA_RELEASES" | "SPIRA_REPO_MAP" | "SPIRA_RUN" => "unread".into(),
                _ => "1800".into(),
            };
            (k.to_string(), v)
        })
        .collect()
}

fn composed(pairs: &[(String, String)]) -> (task_declaration::Declaration, Registration) {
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

fn submitted(store: &LcStore) {
    let claim = r#"{"Claim":{"holder":"dwarf-1","lease_until":4102444800,"persona":"builder"}}"#;
    store.ok(&["create-bead", "sp-a", "--repo", "spira", "--ready"]);
    event(store, "sp-a", "READY", 0, claim);
    event(store, "sp-a", "WORKING", 1, &format!(r#"{{"Submit":{{"tip":"{TIP}"}}}}"#));
}

fn asked(rig: &TaskRig, name: &str) -> usize {
    rig.requested().iter().filter(|q| q.name == name).count()
}

fn published(rig: &TaskRig) -> Vec<String> {
    rig.requested().iter().filter(|q| q.name == WATCH_PUBLISH).map(|q| q.input.clone()).collect()
}

fn observed(body: String) -> impl Fn(&str) -> Result<String, String> {
    move |_| Ok(body.clone())
}

#[test_id(tq4ld9a)]
#[test]
fn the_directory_alone_declares_the_stream_the_wakes_the_reads_and_no_period() {
    let (declared, _) = composed(&config());
    assert_eq!(declared.name, NAME);
    assert_eq!(declared.stream.as_deref(), Some("watch.transitions"));
    assert_eq!(declared.period, None, "a task runs on a cause, not on a period");
    assert!(declared.pools.is_empty(), "every effect runs in the host pool, which is the default");
    assert_eq!(declared.wakes, ["lifecycle/", "batches/", "deliveries/", "planning/"]);
    assert_eq!(declared.reads, ["readiness/"]);
    for effect in [OBSERVE, LOG_APPEND, deciders::watch_transitions::UNANSWERED, WATCH_PUBLISH] {
        assert!(declared.effects.iter().any(|e| e == effect), "{effect}");
    }
    assert_eq!(declared.keys.len(), KEYS.len());
}

#[test_id(tn7wz2f)]
#[test]
fn a_change_to_a_round_record_the_gate_files_the_releases_the_repo_map_or_the_halt_topic_wakes_it() {
    let run = testkit::TempDir::new("transitions-wake");
    testkit::mkdirs(&[run.path().join("rounds-pace")]);
    let pairs: Vec<(String, String)> = config()
        .into_iter()
        .map(|(k, v)| match k.as_str() {
            "SPIRA_RELEASES" => (k, run.path().join("releases").display().to_string()),
            _ => (k, v),
        })
        .collect();
    let pins: Vec<(&str, &str)> = pairs.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
    let pins = Pins::of(&pins, run.path());
    let (declared, reg) = composed(&pairs);
    let wake = declared_wake::<Decide>(&declared, &pins);
    for topic in ["round/+/+", "gate/+/+", "world/state"] {
        assert!(wake.topics.iter().any(|t| t == topic), "{topic}: {:?}", wake.topics);
    }
    let body = serde_json::to_string(&Snapshot { readable: true, ..Default::default() }).unwrap();
    let mut rig = TaskRig::new(1, reg.with_wake(wake))
        .unwrap()
        .with_sweep()
        .double(OBSERVE, observed(body))
        .double(LOG_APPEND, |_| Ok("logged".into()))
        .double(WATCH_PUBLISH, |_| Ok("published".into()));
    let (stream, tick) = boot(&declared);
    rig.tick(stream, tick).unwrap();
    let mut woken = |path: std::path::PathBuf| {
        let before = asked(&rig, OBSERVE);
        rig.deliver_files(&[path.to_str().unwrap()]).unwrap();
        rig.advance(1_800_000).unwrap();
        asked(&rig, OBSERVE) - before
    };
    for file in ["release/machine", "store-maintenance.json", "rounds-pace/spira", "gate-backoff", "gate-admission", "releases", "map"] {
        assert_eq!(woken(run.path().join(file)), 1, "{file}");
    }
    assert_eq!(woken(run.path().join("elsewhere")), 0);
    let before = asked(&rig, OBSERVE);
    let halt = TopicChanged { topic: "world/state".into(), payload: "halted".into() };
    rig.deliver(TOPIC_STREAM, halt.kind()).unwrap();
    rig.advance(1_800_000).unwrap();
    assert_eq!(asked(&rig, OBSERVE) - before, 1);
}

#[test_id(tb2u6ch)]
#[test]
fn a_submitted_item_dwelt_past_its_cut_bound_is_published_as_a_stall_and_its_rows_are_read_under_the_task() {
    let store = LcStore::serving("transitions-it");
    submitted(&store);
    let pairs = config();
    let window = Config::read(&|k| Ok(pairs.iter().find(|(p, _)| p == k).unwrap().1.clone()))
        .expect("the bounds read")
        .window_s();
    let dwell: serde_json::Value = serde_json::from_str(&store.ok(&[
        "dwell", "--window", &window.to_string(), "--landed-after", "0",
    ]))
    .expect("dwell is json");
    let since = dwell["beads"]
        .as_array()
        .and_then(|b| b.iter().find(|b| b["id"] == "sp-a" && b["state"] == "SUBMITTED"))
        .unwrap_or_else(|| panic!("the store dwells sp-a SUBMITTED: {dwell}"))["since"]
        .as_u64()
        .expect("a time");
    let body = serde_json::to_string(&Snapshot { readable: true, dwell_after: Some(0), ..Default::default() })
        .expect("a snapshot");
    let (declared, reg) = composed(&pairs);
    let mut rig = TaskRig::new(1, reg)
        .expect("the row boots")
        .with_facts(Arc::new(StoreFacts {
            lc_socket: store.socket().to_path_buf(),
            bound: runtime_host::facts::FETCH_BOUND,
        }))
        .double(OBSERVE, observed(body))
        .double(LOG_APPEND, |_| Ok("logged".into()))
        .double(WATCH_PUBLISH, |_| Ok("published".into()));
    rig.advance((since + CUT_BOUND_S + 1) * 1000).expect("the clock moves");
    let (stream, tick) = boot(&declared);
    rig.tick(stream, tick).expect("the tick runs");
    let stall = published(&rig)
        .into_iter()
        .find(|p| p.contains("P0 STALL SUBMITTED→IN_DELIVERY (spira)"))
        .unwrap_or_else(|| panic!("a publish of the cut stall: {:?}", rig.requested()));
    assert!(stall.contains("oldest uncovered: sp-a SUBMITTED"), "{stall}");
    let reads: serde_json::Value = serde_json::from_str(&store.ok(&["task-reads"])).expect("json");
    let read: BTreeSet<&str> = reads[NAME]
        .as_array()
        .unwrap_or_else(|| panic!("no read recorded under {NAME}: {reads}"))
        .iter()
        .filter_map(|p| p.as_str())
        .collect();
    assert!(read.contains("lifecycle/"), "{read:?}");
    let stats: serde_json::Value = serde_json::from_str(&store.ok(&["stats"])).expect("json");
    assert!(
        stats["callers"].as_array().is_some_and(|c| c.iter().any(|c| c["verb"] == "dwell" && c["task"] == NAME)),
        "no dwell recorded under {NAME}: {stats}"
    );
    let named: Vec<&str> = declared.wakes.iter().chain(&declared.reads).map(String::as_str).collect();
    assert!(read.iter().all(|p| named.iter().any(|n| p.starts_with(n))), "{read:?}");
}

#[test_id(tv8hs5m)]
#[test]
fn a_stall_the_earlier_release_published_is_not_published_again_by_the_one_that_resumes_its_state() {
    let store = LcStore::serving("transitions-resume");
    submitted(&store);
    let pairs = config();
    let body = serde_json::to_string(&Snapshot { readable: true, dwell_after: Some(0), ..Default::default() }).unwrap();
    let dwell: serde_json::Value = serde_json::from_str(&store.ok(&["dwell", "--window", "100000", "--landed-after", "0"])).unwrap();
    let since = dwell["beads"].as_array().unwrap().iter().find(|b| b["id"] == "sp-a").unwrap()["since"].as_u64().unwrap();
    let turn = |journaled: Option<String>| {
        let (declared, reg) = composed(&pairs);
        let mut rig = TaskRig::new(1, reg)
            .unwrap()
            .with_facts(Arc::new(StoreFacts {
                lc_socket: store.socket().to_path_buf(),
                bound: runtime_host::facts::FETCH_BOUND,
            }))
            .double(OBSERVE, observed(body.clone()))
            .double(LOG_APPEND, |_| Ok("logged".into()))
            .double(WATCH_PUBLISH, |_| Ok("published".into()));
        rig.advance((since + CUT_BOUND_S + 1) * 1000).unwrap();
        let (stream, tick) = boot(&declared);
        if let Some(state) = journaled {
            rig.deliver(stream, EventKind::new(STATE, &state)).unwrap();
        }
        rig.tick(stream, tick).unwrap();
        rig
    };
    let first = turn(None);
    assert!(published(&first).iter().any(|p| p.contains("STALL SUBMITTED→IN_DELIVERY")), "{:?}", first.requested());
    let state = first
        .journaled()
        .iter()
        .rev()
        .find(|e| e.kind.tag == STATE)
        .map(|e| e.kind.body.clone())
        .expect("the first turn journals its state");
    let second = turn(Some(state));
    assert!(
        !published(&second).iter().any(|p| p.contains("STALL SUBMITTED→IN_DELIVERY")),
        "{:?}",
        second.requested()
    );
}

#[test_id(tz1rf4g)]
#[test]
fn a_state_in_the_shape_the_earlier_release_journaled_is_resumed_by_the_first_turn() {
    let legacy = r#"{"stalled":[],"in_delivery":{},"delivered":{"spira":1796000000},"unexplained":{},"working_from":{},"halted":"","resumed_at":0,"dwell_window":2400,"dwell_after":0,"conditions":[],"published":{},"logged":"","events":{},"round":null}"#;
    let (declared, reg) = composed(&config());
    let body = serde_json::to_string(&Snapshot { readable: true, ..Default::default() }).unwrap();
    let mut rig = TaskRig::new(1, reg)
        .unwrap()
        .double(OBSERVE, observed(body))
        .double(LOG_APPEND, |_| Ok("logged".into()))
        .double(WATCH_PUBLISH, |_| Ok("published".into()));
    let (stream, tick) = boot(&declared);
    rig.deliver(stream, EventKind::new(STATE, legacy)).unwrap();
    rig.tick(stream, tick).unwrap();
    let state = rig
        .journaled()
        .iter()
        .rev()
        .find(|e| e.kind.tag == STATE)
        .map(|e| e.kind.body.clone())
        .expect("the turn journals its state");
    assert!(state.contains(r#""delivered":{"spira":1796000000}"#), "{state}");
}
