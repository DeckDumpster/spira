// The requests watch.skew makes of the git program: with it running each is answered by it, and
// with it not running each fails naming it while a request no program hosts still runs.

use deciders::watch_skew as skew;

use super::{ask, ask_in, world, OTHER_TASK, WORKER};

const HOSTED: &[&str] = &[skew::OBSERVE, skew::REFRESH, skew::ESCALATE, skew::LOG];

#[test_id(ten26s3)]
#[test]
fn each_watch_skew_request_is_answered_by_the_running_program() {
    for name in HOSTED {
        if let Err(why) = ask(true, name, "not an input") {
            assert!(
                !why.contains("runs no effect") && !why.contains("not running"),
                "{name}: {why}"
            );
        }
    }
}

#[test_id(txm935v)]
#[test]
fn with_the_git_program_not_running_each_watch_skew_request_fails_naming_it() {
    for name in HOSTED {
        let why = ask(false, name, "{}").unwrap_err();
        assert!(
            why.contains(WORKER) && why.contains("not running"),
            "{name}: {why}"
        );
    }
    let other = ask(false, OTHER_TASK, "");
    assert!(
        other.as_ref().err().is_none_or(|why| !why.contains(WORKER)),
        "{other:?}"
    );
}

#[test_id(t1b2668)]
#[test]
fn the_running_program_appends_the_refresh_alarm_line_under_the_run_directory() {
    let w = world();
    let said = ask_in(&w, true, skew::LOG, "refresh declined: tamper").unwrap();
    assert!(said.contains("skew-refresh"), "{said}");
    let log = std::fs::read_to_string(w.root.path().join("run/skew-refresh.log")).unwrap();
    assert_eq!(log, "refresh declined: tamper\n");
}
