//! `bead-sweep` through the scheduler's own call path: the row composed from its directory's
//! declaration alone, the engine fetching the lifecycle reads
//! the decider declares from a served `spira-lc` store under the task's name, the live content beads
//! answered at the fact source in the JSON `content list` prints, and the file reads answered by a
//! double of the observe.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use decider::{Ask, Decider, Facts};
use deciders::bead_sweep as bs;
use runtime::facts::FactSource;
use runtime::taskrig::TaskRig;
use runtime_host::facts::{StoreFacts, FETCH_BOUND};
use testkit::lc_store::LcStore;

const DECLARATION: &str = include_str!("../task.toml");
const ROW: &str = include_str!("../row.toml");

use super::registration_with_row;

const CONFIG: &[(&str, &str)] = &[
    ("SPIRA_RUNTIME_BEAD_SWEEP_SECS", "120"),
    ("SPIRA_ASK_LABEL", "asked"),
    ("SPIRA_HOME_REPO", "home"),
    ("SPIRA_BEAD_SWEEP_HOLD_MIN", "61"),
    ("SPIRA_BEAD_SWEEP_REWORK_MIN", "31"),
    ("SPIRA_BEAD_SWEEP_CERT_MIN", "31"),
    ("SPIRA_BEAD_SWEEP_WAIT_MIN", "31"),
    ("SPIRA_BEAD_SWEEP_BATCH_MIN", "21"),
    ("SPIRA_SCOPED_STOP_REVIEW_SECS", "3601"),
    ("SPIRA_INCIDENT_LABEL", "incident-x"),
    ("SPIRA_RED_TRACKER_LABEL", "red-x"),
    ("SPIRA_MENDER_LABEL", "mender-x"),
];

/// The served store answers every declared read but the content beads, which are answered here as
/// `content list` prints them; each task a fetch was made under is kept.
struct WithContent {
    store: StoreFacts,
    printed: String,
    fetched_under: Mutex<Vec<String>>,
}

impl FactSource for WithContent {
    fn fetch(&self, task: &str, asks: &[Ask]) -> Result<Facts, String> {
        let is_content = |a: &&Ask| matches!(a, Ask::Read { fact, .. } if fact == bs::CONTENT);
        if asks.iter().any(|a| is_content(&a)) {
            self.fetched_under.lock().unwrap().push(task.to_string());
        }
        let rest: Vec<Ask> = asks.iter().filter(|a| !is_content(a)).cloned().collect();
        let mut facts = self.store.fetch(task, &rest)?;
        facts
            .reads
            .insert(bs::CONTENT.to_string(), self.printed.clone());
        Ok(facts)
    }
}

#[test_id(tn2ewn3)]
#[test]
fn an_open_bead_with_no_lifecycle_row_is_sent_for_repair_and_a_blocked_one_is_not_and_the_store_records_the_reads_under_the_task(
) {
    let store = LcStore::serving("bead-sweep-it");
    store.ok(&["create-bead", "sp-rowed", "--repo", "spira", "--ready"]);
    let (declared, reg) = registration_with_row::<bs::Decide>(DECLARATION, ROW, CONFIG);
    let printed = serde_json::json!([
        {"id": "sp-rowed", "status": "open", "labels": ["repo:spira"], "priority": 2, "title": "has a row"},
        {"id": "sp-rowless", "status": "open", "labels": ["repo:spira"], "priority": 1, "title": "has none"},
        {"id": "sp-blocked", "status": "blocked", "labels": ["repo:spira"], "priority": 1, "title": "blocked, no row"},
    ])
    .to_string();
    let facts = Arc::new(WithContent {
        store: StoreFacts {
            lc_socket: store.socket().to_path_buf(),
            bound: FETCH_BOUND,
        },
        printed,
        fetched_under: Mutex::default(),
    });
    let files = serde_json::to_string(&bs::Files::default()).expect("files are json");
    assert!(!files.contains("content"), "the observe answers no content beads: {files}");
    let mut rig = TaskRig::new(1, reg)
        .expect("the row boots")
        .with_facts(facts.clone())
        .double(bs::OBSERVE, move |_| Ok(files.clone()))
        .double(bs::REPAIR, |_| Err("the repair is not run here".into()))
        .double("watch.publish", |_| Ok(String::new()));
    let (_, stream, tick) = task_kernel::decide::boot(&declared.name);
    rig.tick(stream, tick).expect("the turn reads the store");
    rig.advance(0).expect("the observe is answered at once");
    let repairs: Vec<bs::Repair> = rig
        .requested()
        .iter()
        .filter(|q| q.name == bs::REPAIR)
        .map(|q| serde_json::from_str(&q.input).expect("a repair is json"))
        .collect();
    assert_eq!(repairs.len(), 1, "{:?}", rig.requested());
    let observes = rig
        .requested()
        .iter()
        .filter(|q| q.name == bs::OBSERVE)
        .count();
    assert_eq!(
        observes, 2,
        "the first answer carries the ids to read by id and asks again"
    );
    assert_eq!(repairs[0].ids, ["sp-rowless"]);
    let under = facts.fetched_under.lock().unwrap();
    assert!(
        !under.is_empty() && under.iter().all(|t| t == "bead-sweep"),
        "{under:?}"
    );
    let read: serde_json::Value =
        serde_json::from_str(&store.ok(&["task-reads"])).expect("task-reads is json");
    let recorded = read["bead-sweep"]
        .as_array()
        .unwrap_or_else(|| panic!("no read recorded under bead-sweep: {read}"));
    assert!(
        recorded.iter().any(|p| p == "lifecycle/"),
        "the lifecycle reads are the task's: {read}"
    );
}

#[test_id(te2qikp)]
#[test]
fn the_directory_alone_declares_the_two_requests_the_causes_the_twelve_keys_and_no_period() {
    let (declared, _) = registration_with_row::<bs::Decide>(DECLARATION, ROW, CONFIG);
    assert_eq!(declared.name, bs::NAME);
    assert_eq!(declared.effects, [bs::OBSERVE, bs::REPAIR]);
    assert_eq!(declared.wakes, ["lifecycle/", "readiness/", "planning/", "bias/"]);
    assert_eq!(declared.reads, ["locks/lifecycle/", "asks/"]);
    assert_eq!(declared.keys.len(), 12);
    assert_eq!(declared.period, None, "a task runs on a cause, not on a period");
    assert_eq!(declared.pools.len(), 2, "each request runs in the store pool");
}

struct Queued {
    config: std::collections::BTreeMap<String, String>,
    queue: std::path::PathBuf,
}

impl task_kernel::Settings for Queued {
    fn task_config(&self) -> &std::collections::BTreeMap<String, String> {
        &self.config
    }
    fn run_dir(&self) -> &std::path::Path {
        std::path::Path::new("")
    }
    fn queue_dir(&self) -> &std::path::Path {
        &self.queue
    }
    fn repo_map(&self) -> &std::path::Path {
        std::path::Path::new("map")
    }
    fn wiki(&self) -> &std::path::Path {
        std::path::Path::new("")
    }
    fn observing(&self, _: &str) -> bool {
        false
    }
}

#[test_id(t3xqpju)]
#[test]
fn the_row_wakes_on_the_repository_map_each_repositorys_integrations_record_and_the_stop_topics() {
    let queue = testkit::TempDir::new("bead-sweep-queue");
    queue.mkdir("app");
    let pins = Queued {
        config: CONFIG.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect(),
        queue: queue.path().to_path_buf(),
    };
    let watched = task_kernel::decide::watched::<bs::Decide, _>(&pins);
    assert_eq!(
        watched,
        [
            std::path::PathBuf::from("map"),
            queue.path().join("app/integrations")
        ]
    );
    assert_eq!(<bs::Decide as Decider>::TOPICS, [bs::STOPS_TOPIC]);
}

#[test_id(t42wy8r)]
#[test]
fn the_rows_the_earlier_release_wrote_join_back_into_the_carry_with_each_seen_line_and_each_held_condition() {
    use std::collections::BTreeMap;
    let line = "SUSPECT sp-a READY POISONED (x)";
    let rows: BTreeMap<String, String> = [
        ("asking".to_string(), r#""sp-a,sp-b""#.to_string()),
        (
            "published/sp-a".to_string(),
            r#"{"key":"sp-a","value":{"level":"P2","text":"SUSPECT sp-a READY POISONED (x)","since":1,"at":2}}"#.to_string(),
        ),
        (format!("seen/{line}"), line.to_string()),
    ]
    .into();
    let carry: bs::Carry =
        serde_json::from_str(&task_kernel::decide::join::<bs::Decide>(&rows)).unwrap();
    assert_eq!(carry.asking, "sp-a,sp-b");
    assert_eq!(carry.seen.iter().map(String::as_str).collect::<Vec<_>>(), [line]);
    assert_eq!(carry.published["sp-a"].text, line);
    assert_eq!(task_kernel::decide::split::<bs::Decide>(&serde_json::to_string(&carry).unwrap()), rows);
}

#[test_id(t3x12wk)]
#[test]
fn an_observe_that_failed_or_was_lost_at_a_restart_repairs_nothing_and_is_asked_again_at_the_next_wake() {
    let store = LcStore::serving("bead-sweep-failed");
    store.ok(&["create-bead", "sp-rowed", "--repo", "spira", "--ready"]);
    let (declared, reg) = registration_with_row::<bs::Decide>(DECLARATION, ROW, CONFIG);
    let (_, stream, tick) = task_kernel::decide::boot(&declared.name);
    let facts = |printed: &str| {
        Arc::new(WithContent {
            store: StoreFacts {
                lc_socket: store.socket().to_path_buf(),
                bound: FETCH_BOUND,
            },
            printed: printed.to_string(),
            fetched_under: Mutex::default(),
        })
    };
    let mut failed = TaskRig::new(1, reg)
        .unwrap()
        .with_facts(facts("[]"))
        .double(bs::OBSERVE, |_| Err("worker-host exited".into()))
        .double(bs::REPAIR, |_| Ok("{}".into()))
        .double("watch.publish", |_| Ok(String::new()));
    failed.tick(stream, tick.clone()).unwrap();
    failed.advance(120_000).unwrap();
    failed.tick(stream, tick.clone()).unwrap();
    let observes = |rig: &TaskRig| rig.requested().iter().filter(|q| q.name == bs::OBSERVE).count();
    assert!(observes(&failed) >= 2, "{:?}", failed.requested());
    assert!(failed.requested().iter().all(|q| q.name != bs::REPAIR));

    let mut lost = TaskRig::new(1, registration_with_row::<bs::Decide>(DECLARATION, ROW, CONFIG).1)
        .unwrap()
        .with_facts(facts("[]"))
        .hanging(bs::OBSERVE);
    lost.tick(stream, tick).unwrap();
    lost.reopen(registration_with_row::<bs::Decide>(DECLARATION, ROW, CONFIG).1).unwrap();
    lost.boot_again().unwrap();
    assert!(lost.requested().iter().all(|q| q.name != bs::REPAIR));
}

/// Answers every declared read from a fixed world, except that each of the first `failing` turns
/// that hear an observe answer cannot read its facts. The observe double sets `answering`.
struct LostOnAnswer {
    answering: Arc<AtomicBool>,
    failing: Mutex<u32>,
}

impl FactSource for LostOnAnswer {
    fn fetch(&self, _: &str, asks: &[Ask]) -> Result<Facts, String> {
        if self.answering.swap(false, Ordering::SeqCst) {
            let mut left = self.failing.lock().unwrap();
            if *left > 0 {
                *left -= 1;
                return Err("content list finished past its deadline".into());
            }
        }
        let mut facts = Facts::default();
        for ask in asks {
            if let Ask::Read { fact, .. } = ask {
                let printed = match fact.as_str() {
                    bs::ROWS => r#"[{"bead_id":"sp-a","state":"READY","holds":["poison"],"reason":"x","claim":{}}]"#,
                    bs::CONTENT => r#"[{"id":"sp-a","status":"open","labels":[],"priority":2,"title":"t"}]"#,
                    bs::BIAS => "null",
                    _ => "[]",
                };
                facts.reads.insert(fact.clone(), printed.to_string());
            }
        }
        Ok(facts)
    }
}

/// A rig woken once, with the gap at 1800 s, losing the facts of its first `failing` answering turns.
fn losing(failing: u32) -> TaskRig {
    let config: Vec<(&str, &str)> = CONFIG
        .iter()
        .map(|&(k, v)| match k {
            "SPIRA_RUNTIME_BEAD_SWEEP_SECS" => (k, "1800"),
            _ => (k, v),
        })
        .collect();
    let (declared, reg) = registration_with_row::<bs::Decide>(DECLARATION, ROW, &config);
    let answering = Arc::new(AtomicBool::new(false));
    let heard = answering.clone();
    let files = serde_json::to_string(&bs::Files::default()).expect("files are json");
    let mut rig = TaskRig::new(1, reg)
        .expect("the row boots")
        .with_facts(Arc::new(LostOnAnswer {
            answering,
            failing: Mutex::new(failing),
        }))
        .with_sweep()
        .double(bs::OBSERVE, move |_| {
            heard.store(true, Ordering::SeqCst);
            Ok(files.clone())
        })
        .double("watch.publish", |_| Ok(String::new()));
    let (_, stream, tick) = task_kernel::decide::boot(&declared.name);
    rig.tick(stream, tick).expect("the first wake");
    rig
}

fn times_of(rig: &TaskRig, name: &str) -> Vec<u64> {
    rig.requested()
        .iter()
        .filter(|q| q.name == name)
        .map(|q| q.at)
        .collect()
}

#[test_id(txkiall)]
#[test]
fn a_pass_that_lost_its_facts_is_taken_again_a_minute_later_with_no_event_and_judged() {
    let mut rig = losing(1);
    rig.advance(1_799_000).unwrap();
    assert_eq!(times_of(&rig, bs::OBSERVE), [0, 60_000]);
    assert_eq!(times_of(&rig, "watch.publish"), [60_000], "only the second pass is judged");
}

#[test_id(tignn54)]
#[test]
fn a_store_that_stays_unreadable_is_retried_five_times_at_doubling_gaps_and_then_left() {
    let mut rig = losing(u32::MAX);
    rig.advance(24 * 3_600_000).unwrap();
    let minutes: Vec<u64> = times_of(&rig, bs::OBSERVE).iter().map(|t| t / 60_000).collect();
    assert_eq!(minutes, [0, 1, 3, 7, 15, 31]);
    assert!(times_of(&rig, "watch.publish").is_empty());
}
