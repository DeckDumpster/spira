//! `sweep.archive` through the scheduler's own call path: the row composed from its directory's
//! declaration alone, woken by the directories and the heard log it declares, asking the program
//! to observe, store and index, and resuming the carry the earlier release journaled.

use std::sync::Arc;

use deciders::sweep_archive::{
    Carry, Decide, Index, IndexRow, Snapshot, Source, Store, ARCHIVE_KEY, CADENCE_KEY, INDEX, NAME,
    OBSERVE, PROJECTS_KEY, RECLAIM, STORE,
};
use runtime::journal::{Journal, StateRow, Turn};
use runtime::taskrig::TaskRig;

use super::{declared_wake, registered, rig_of, Given, Pins};

const DECLARATION: &str = include_str!("../task.toml");
const ROW: &str = include_str!("../row.toml");
const STATE: &str = "sweep.archive.state";

fn set() -> Vec<(&'static str, &'static str)> {
    vec![(CADENCE_KEY, "1200")]
}

fn snapshot() -> String {
    serde_json::to_string(&Snapshot {
        sources: vec![
            Source {
                rel: "a".into(),
                size: 3,
                mtime: 4,
            },
            Source {
                rel: "b".into(),
                size: 5,
                mtime: 6,
            },
        ],
        index: [(
            "b".to_string(),
            IndexRow {
                bytes: 5,
                mtime: 6,
                body_exists: true,
            },
        )]
        .into(),
        projects_dir_exists: true,
        ..Snapshot::default()
    })
    .unwrap()
}

fn rig(snapshot: String) -> (TaskRig, String, runtime::event::EventKind) {
    let (declared, reg) = registered::<Decide>(DECLARATION, ROW, &set());
    let (rig, stream, tick) = rig_of(&declared, reg, Arc::new(Given::default()));
    let rig = rig
        .double(OBSERVE, move |_| Ok(snapshot.clone()))
        .double(STORE, |input| {
            Ok(serde_json::from_str::<Store>(input).unwrap().rel)
        })
        .double(INDEX, |_| Ok("indexed".into()))
        .double(RECLAIM, |_| Ok("reclaimed".into()));
    (rig, stream, tick)
}

fn asked(rig: &TaskRig) -> Vec<(String, String, bool)> {
    rig.requested()
        .iter()
        .map(|r| (r.name.clone(), r.key.clone(), r.journaled))
        .collect()
}

fn last_state(rig: &TaskRig) -> serde_json::Value {
    let body = rig
        .journaled()
        .iter()
        .rev()
        .find(|e| e.kind.tag == STATE)
        .map(|e| e.kind.body.clone())
        .expect("a state was journaled");
    serde_json::from_str(&body).unwrap()
}

#[test_id(tmhgc1o)]
#[test]
fn the_directory_alone_declares_the_stream_the_four_requests_the_keys_and_no_period() {
    let (declared, _) = registered::<Decide>(DECLARATION, ROW, &set());
    assert_eq!(declared.name, NAME);
    assert_eq!(declared.stream.as_deref(), Some("task.sweep.archive"));
    assert_eq!(declared.effects, [OBSERVE, STORE, INDEX, RECLAIM]);
    assert_eq!(declared.keys.len(), 5);
    assert_eq!(
        declared.period, None,
        "a task runs on a cause, not on a period"
    );
    assert!(declared.wakes.is_empty() && declared.reads.is_empty());
    assert!(
        declared.pools.is_empty(),
        "every request runs in the host pool"
    );
    assert!(
        declared.signal.is_empty(),
        "nothing here runs through a halt"
    );
}

#[test_id(twfng9i)]
#[test]
fn the_row_wakes_on_the_transcript_root_its_project_directories_and_the_heard_log_at_least_the_cadence_apart(
) {
    let projects = testkit::TempDir::new("sweep-archive-projects");
    std::fs::create_dir_all(projects.path().join("proj")).unwrap();
    let archive = testkit::TempDir::new("sweep-archive-store");
    let run = testkit::TempDir::new("sweep-archive-run");
    let (projects_dir, archive_dir) = (
        projects.path().display().to_string(),
        archive.path().display().to_string(),
    );
    let config = [
        (CADENCE_KEY, "1200"),
        (PROJECTS_KEY, projects_dir.as_str()),
        (ARCHIVE_KEY, archive_dir.as_str()),
        ("SPIRA_RUN", "run"),
        ("SPIRA_TOKEN_WINDOW_H", "24"),
    ];
    let (declared, _) = registered::<Decide>(DECLARATION, ROW, &config);
    let wake = declared_wake::<Decide>(&declared, &Pins::of(&config, run.path()));
    for path in [
        projects.path().to_path_buf(),
        projects.path().join("proj"),
        archive.path().join("heard.log"),
    ] {
        assert!(wake.files.contains(&path), "{path:?} in {:?}", wake.files);
    }
    assert_eq!(wake.min_gap_ms, 1_200_000);
    assert!(wake.reads.is_empty());
}

#[test_id(twb1ltx)]
#[test]
fn a_wake_observes_then_stores_each_changed_transcript_in_turn_and_indexes_when_the_last_is_in() {
    let (mut rig, stream, tick) = rig(snapshot());
    rig.tick(&stream, tick).expect("the tick runs");
    assert_eq!(
        asked(&rig),
        [
            (OBSERVE.to_string(), OBSERVE.to_string(), false),
            (STORE.to_string(), "archive/a/3/4".to_string(), true),
            (INDEX.to_string(), "archive/index".to_string(), true),
        ]
    );
    let state = last_state(&rig);
    assert_eq!(
        state["index"], "current",
        "the index that ended the pass settled it"
    );
    assert_eq!(state["rels"], serde_json::json!({"a": "stored"}));
}

#[test_id(t95dy4s)]
#[test]
fn the_carry_the_earlier_release_journaled_is_resumed_so_the_first_turn_acts_on_it() {
    let nothing_new = snapshot().replace(r#"{"rel":"a","size":3,"mtime":4},"#, "");
    let (mut resumed, stream, tick) = rig(nothing_new);
    let local_main = serde_json::json!({
        "rels": {"gone": "storing"},
        "queue": [{"rel": "late", "size": 1, "mtime": 2}],
        "index": "stale",
    })
    .to_string();
    let parts = [
        runtime::rows::Part::Map {
            name: "rels",
            drop: &[],
        },
        runtime::rows::Part::Field("queue"),
        runtime::rows::Part::Field("index"),
    ];
    resumed
        .journal
        .commit(&Turn {
            state: runtime::rows::split(&local_main, &parts)
                .into_iter()
                .map(|(skey, value)| StateRow {
                    task: NAME.into(),
                    skey,
                    value,
                    at: 0,
                })
                .collect(),
            tasks: [NAME.to_string()].into(),
            ..Turn::default()
        })
        .expect("the carry is stored");
    let (_, reg) = registered::<Decide>(DECLARATION, ROW, &set());
    resumed.reopen(reg).expect("the runtime restarts");
    resumed.tick(&stream, tick).expect("the tick runs");
    let state = last_state(&resumed);
    let carry: Carry = serde_json::from_value(state).unwrap();
    assert_eq!(
        (carry.index, carry.rels, carry.queue),
        (Index::Stale, Default::default(), vec![]),
        "the staleness the earlier release journaled stands and the pass it left is replaced by this observe"
    );
    assert_eq!(
        asked(&resumed),
        [(OBSERVE.to_string(), OBSERVE.to_string(), false)]
    );
}
