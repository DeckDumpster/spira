//! `roundvm.section` through the scheduler's own call path: the row composed from its directory's
//! declaration alone, woken by the files it declares, asking the program that owns the pool for the
//! reading and to publish it, and resuming the reading the earlier release journaled.

use std::sync::Arc;

use deciders::roundvm_section::{Decide, Reading, NAME, OBSERVE, PUBLISH, STATE_DIR_KEY};
use runtime::journal::{Journal, StateRow, Turn};
use runtime::taskrig::TaskRig;

use super::{declared_wake, registered, rig_of, Given, Pins};

const DECLARATION: &str = include_str!("../task.toml");
const ROW: &str = include_str!("../row.toml");

fn set() -> Vec<(&'static str, &'static str)> {
    vec![(STATE_DIR_KEY, "")]
}

fn reading(passes: u64) -> Reading {
    Reading {
        passes,
        infra_incomplete_share: 0.25,
        over_cap_share: 0.0,
        slots_in_use: vec![("slot-a".into(), 2)],
        oldest_leaves_in: Some(90),
    }
}

/// The row over a program that reads `reading` and publishes whatever it reads.
fn rig() -> (TaskRig, String, runtime::event::EventKind) {
    let (declared, reg) = registered::<Decide>(DECLARATION, ROW, &set());
    let (rig, stream, tick) = rig_of(&declared, reg, Arc::new(Given::default()));
    let rig = rig
        .double(OBSERVE, |_| Ok(serde_json::to_string(&reading(4)).unwrap()))
        .double(PUBLISH, |_| Ok(serde_json::to_string(&reading(4)).unwrap()));
    (rig, stream, tick)
}

fn asked(rig: &TaskRig) -> Vec<(String, String, bool)> {
    rig.requested()
        .iter()
        .map(|r| (r.name.clone(), r.key.clone(), r.journaled))
        .collect()
}

#[test_id(tuju8ou)]
#[test]
fn the_directory_alone_declares_the_stream_what_it_reads_its_two_requests_and_the_pool_of_the_publish() {
    let (declared, _) = registered::<Decide>(DECLARATION, ROW, &set());
    assert_eq!(declared.name, NAME);
    assert_eq!(declared.stream.as_deref(), Some("task.roundvm.section"));
    assert_eq!(declared.reads, ["telemetry/sections/"]);
    assert_eq!(declared.effects, [OBSERVE, PUBLISH]);
    assert_eq!(declared.keys, [STATE_DIR_KEY]);
    assert_eq!(declared.pools.get(PUBLISH), Some(&task_declaration::Pool::Store));
    assert_eq!(declared.pools.get(OBSERVE), None, "the observe runs in the host pool");
    assert_eq!(
        declared.period.map(|p| p.duty),
        Some(task_declaration::Duty::Heartbeat),
        "the section's freshness is a heartbeat"
    );
    assert!(declared.signal.is_empty(), "nothing here runs through a halt");
}

#[test_id(txw1g25)]
#[test]
fn the_row_wakes_on_the_pass_family_and_the_pools_state_file_at_least_five_minutes_apart() {
    let run = testkit::TempDir::new("roundvm-section-wake");
    let (declared, _) = registered::<Decide>(DECLARATION, ROW, &set());
    let wake = declared_wake::<Decide>(&declared, &Pins::of(&[(STATE_DIR_KEY, "")], run.path()));
    assert_eq!(
        wake.files,
        [run.path().join("tsd/cert-pass.jsonl"), run.path().join("round-vm/pool.json")]
    );
    assert_eq!(wake.min_gap_ms, 300_000);
    assert!(wake.reads.is_empty(), "the telemetry sections are looked at, never woken on");
    let far = testkit::TempDir::new("roundvm-section-far");
    let far_dir = far.path().display().to_string();
    let named = declared_wake::<Decide>(&declared, &Pins::of(&[(STATE_DIR_KEY, &far_dir)], run.path()));
    assert_eq!(named.files, [run.path().join("tsd/cert-pass.jsonl"), far.path().join("pool.json")]);
}

#[test_id(tydjvt9)]
#[test]
fn a_wake_asks_for_the_reading_and_then_publishes_it_as_a_journaled_request() {
    let (mut rig, stream, tick) = rig();
    rig.tick(&stream, tick).expect("the tick runs");
    assert_eq!(
        asked(&rig),
        [
            (OBSERVE.to_string(), OBSERVE.to_string(), false),
            (PUBLISH.to_string(), "VmPool/pool".to_string(), true),
        ]
    );
}

#[test_id(te5eub2)]
#[test]
fn the_reading_the_earlier_release_journaled_is_resumed_so_an_unchanged_reading_is_published_unjournaled() {
    let (_, stream, tick) = rig();
    let (mut resumed, _, _) = rig();
    resumed
        .journal
        .commit(&Turn {
            state: vec![StateRow {
                task: NAME.into(),
                skey: "published".into(),
                value: serde_json::to_string(&reading(4)).unwrap(),
                at: 0,
            }],
            tasks: [NAME.to_string()].into(),
            ..Turn::default()
        })
        .expect("the carry is stored");
    let (declared, reg) = registered::<Decide>(DECLARATION, ROW, &set());
    let _ = declared;
    resumed.reopen(reg).expect("the runtime restarts");
    resumed.tick(&stream, tick).expect("the tick runs");
    assert_eq!(
        asked(&resumed),
        [
            (OBSERVE.to_string(), OBSERVE.to_string(), false),
            (PUBLISH.to_string(), "VmPool/pool".to_string(), false),
        ],
        "the same reading is published in memory only"
    );
}
