use std::sync::{Arc, Mutex};

use runtime::event::EventKind;
use runtime::taskrig::TaskRig;
use spira_runtime::tasks::a::kit;
use spira_runtime::watchers::design_asks::*;
use spira_runtime::watchers::WATCH_PUBLISH;

const REL: &str = "wiki/projects/zed/designs/alpha.md";

fn registration() -> runtime::Registration {
    DesignAsks {
        interval_ms: 600_000,
    }
    .registration()
}

fn uncovered_draft() -> Snapshot {
    Snapshot {
        failure: None,
        restart_ends_at: None,
        asks: String::new(),
        pages: vec![Page {
            rel: REL.into(),
            status: "draft".into(),
            writer: "sp-w".into(),
            urls: vec![],
        }],
    }
}

fn failing() -> Snapshot {
    Snapshot {
        failure: Some("the brain is gone".into()),
        ..Snapshot::default()
    }
}

fn held_once(world: Snapshot) -> TaskRig {
    let world = Arc::new(Mutex::new(world));
    let mut r = TaskRig::new(1, registration())
        .unwrap()
        .double(OBSERVE, move |_| {
            Ok(serde_json::to_string(&*world.lock().unwrap()).unwrap())
        })
        .double(WATCH_PUBLISH, |l| Ok(l.into()));
    r.advance(10_000_000).unwrap();
    r.tick(STREAM, EventKind::new(TICK, "")).unwrap();
    r.clock.advance(1);
    r
}

#[test_id(twut94k)]
#[test]
fn the_carry_is_kept_as_rows_and_not_as_one_whole_row() {
    let rows = kit::assert_kept_as_rows(&held_once(uncovered_draft()), NAME);
    assert!(rows.iter().any(|k| k == "watch"), "{rows:?}");
}

#[test_id(t7r3x1d)]
#[test]
fn a_boot_does_not_publish_a_held_page_again() {
    kit::assert_boot_matches_an_unstopped_run(
        || held_once(uncovered_draft()),
        registration,
        STREAM,
        EventKind::new(TICK, ""),
    );
}

#[test_id(tbv3xfu)]
#[test]
fn a_boot_does_not_publish_a_held_failure_again() {
    kit::assert_boot_matches_an_unstopped_run(
        || held_once(failing()),
        registration,
        STREAM,
        EventKind::new(TICK, ""),
    );
}
