//! `sccache-wedge-check` through the scheduler's own call path: the row composed from its
//! declaration and the source program answered by its double. A build unit flat past its bound
//! restarts the server once; a healthy reading restarts nothing.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use deciders::host_checks_wire::{Restart, SCCACHE_NOTE, UNIT_RESTART};
use deciders::sccache_wedge_check::{BuildUnit, Seen, READ};
use deciders::sentinel_wire::{ALARM, EVERY_MS};
use runtime::taskrig::TaskRig;

use super::registration;

const DECLARATION: &str = include_str!("../task.toml");
const SERVER: &str = "cache-server-under-test.service";

/// A rig whose source reports one sccache build unit with processes, its CPU counter moving by
/// `step` between readings.
fn rig(step: u64) -> (TaskRig, &'static str, runtime::event::EventKind) {
    let (declared, reg) = registration::<deciders::sccache_wedge_check::Decide>(DECLARATION, &[]);
    let (_, stream, tick) = task_kernel::decide::boot(&declared.name);
    let usec = Arc::new(AtomicU64::new(1_000));
    let rig = TaskRig::new(1, reg)
        .expect("the row boots")
        .double(READ, move |_| {
            let cpu_usec = usec.fetch_add(step, Ordering::SeqCst);
            Ok(serde_json::to_string(&Seen {
                units: vec![BuildUnit {
                    name: "spira-run-batcher-1".into(),
                    cpu_usec,
                    pids_current: 4,
                }],
                stale_secs: 60,
                server: SERVER.into(),
                noted: vec![],
            })
            .unwrap())
        })
        .double(UNIT_RESTART, |_| Ok("restarted".into()))
        .double(SCCACHE_NOTE, |_| Ok("noted".into()))
        .double(ALARM, |_| Ok(String::new()));
    (rig, stream, tick)
}

fn restarts(rig: &TaskRig) -> Vec<Restart> {
    rig.requested()
        .iter()
        .filter(|q| q.name == UNIT_RESTART)
        .map(|q| serde_json::from_str(&q.input).expect("a restart input is json"))
        .collect()
}

#[test_id(tb3jz39)]
#[test]
fn an_sccache_build_unit_flat_past_its_bound_restarts_the_server_once() {
    let (mut rig, stream, tick) = rig(0);
    rig.tick(stream, tick).expect("the tick runs");
    assert!(restarts(&rig).is_empty(), "first sight starts the window");
    rig.advance(EVERY_MS).expect("the next wake runs");
    assert_eq!(
        restarts(&rig),
        [Restart {
            unit: SERVER.into()
        }]
    );
}

#[test_id(ts5v1bs)]
#[test]
fn a_healthy_sccache_reading_restarts_nothing() {
    let (mut rig, stream, tick) = rig(500);
    rig.tick(stream, tick).expect("the tick runs");
    rig.advance(EVERY_MS).expect("the next wake runs");
    rig.advance(EVERY_MS).expect("the wake after runs");
    assert!(restarts(&rig).is_empty());
    let notes = rig
        .requested()
        .iter()
        .filter(|q| q.name == SCCACHE_NOTE)
        .count();
    assert_eq!(notes, 3, "every reading notes the ledger");
}
