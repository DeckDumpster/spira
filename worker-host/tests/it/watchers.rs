// The requests broker.exec and watch.mend make of the host program: with it running each is
// answered by it, and with it not running each fails naming it while a store write the scheduler
// runs still answers.

use deciders::{broker_exec, watch_mend};
use testkit::lc_store::LcStore;

use crate::intake::{ask, effects};
use crate::PROGRAM;

const HOSTED: &[&str] = &[
    broker_exec::RUN,
    watch_mend::OBSERVE,
    watch_mend::LOG_APPEND,
    watch_mend::LIFT_STOP,
];

#[test_id(t437tk1)]
#[test]
fn each_broker_exec_and_watch_mend_request_is_answered_by_the_running_program() {
    let store = LcStore::serving("host-watchers-up");
    let root = testkit::TempDir::new("host-watchers-up");
    let e = effects(true, &store, &root);
    for name in HOSTED {
        if let Err(why) = ask(&e, name, "not an input") {
            assert!(
                why.contains(name)
                    && !why.contains("runs no effect")
                    && !why.contains("not running"),
                "{name}: {why}"
            );
        }
    }
}

#[test_id(twh5m1z)]
#[test]
fn with_the_host_program_not_running_each_such_request_fails_naming_it_and_a_store_write_still_answers(
) {
    let store = LcStore::serving("host-watchers-down");
    let root = testkit::TempDir::new("host-watchers-down");
    let e = effects(false, &store, &root);
    for name in HOSTED {
        let why = ask(&e, name, "{}").unwrap_err();
        assert!(
            why.contains(PROGRAM) && why.contains("not running"),
            "{name}: {why}"
        );
    }
    let listed = ask(&e, "store.call", r#"{"argv":["list-duties"]}"#);
    assert!(listed.is_ok(), "{listed:?}");
}
