use std::sync::{Arc, Mutex};

use runtime::event::EventKind;
use runtime::taskrig::TaskRig;
use spira_runtime::tasks::a::kit;
use spira_runtime::watchers::asks::*;
use spira_runtime::watchers::WATCH_PUBLISH;

fn registration() -> runtime::Registration {
    Asks {
        interval_ms: 60_000,
    }
    .registration()
}

fn moot_ask() -> Snapshot {
    Snapshot {
        open: ["sp-a".to_string()].into(),
        moot: vec![("sp-a".into(), "its item sp-w is LANDED".into())],
    }
}

fn said_the_moot_ask() -> TaskRig {
    let world = Arc::new(Mutex::new(moot_ask()));
    let mut r = TaskRig::new(1, registration())
        .unwrap()
        .double(OBSERVE, move |_| {
            Ok(serde_json::to_string(&*world.lock().unwrap()).unwrap())
        })
        .double(WATCH_PUBLISH, |l| Ok(l.into()));
    r.tick(STREAM, EventKind::new(TICK, "")).unwrap();
    r.clock.advance(1);
    assert_eq!(
        crate::said(&r).len(),
        1,
        "control: the scenario holds a moot ask"
    );
    r
}

#[test_id(tetssed)]
#[test]
fn the_carry_is_kept_as_rows_and_not_as_one_whole_row() {
    let rows = kit::assert_kept_as_rows(&said_the_moot_ask(), NAME);
    assert!(rows.iter().any(|k| k == "watch"), "{rows:?}");
}

#[test_id(tzsl7m0)]
#[test]
fn a_boot_does_not_say_a_held_moot_ask_again() {
    kit::assert_boot_matches_an_unstopped_run(
        said_the_moot_ask,
        registration,
        STREAM,
        EventKind::new(TICK, ""),
    );
}
