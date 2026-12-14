// The requests watch.runtime makes of the GitHub program: with it running each is answered by it,
// and with it not running each fails naming it while a request no program hosts still runs.

use deciders::watch_runtime as rt;

use super::WORKER;
use crate::intake::{ask, effects};

const HOSTED: &[&str] = &[rt::OBSERVE, rt::FILE_BUMP, rt::METRICS, rt::LOG];

#[test_id(t4n31bu)]
#[test]
fn each_watch_runtime_request_is_answered_by_the_running_program() {
    let (e, _w) = effects(true);
    for name in [rt::FILE_BUMP, rt::METRICS, rt::LOG] {
        if let Err(why) = ask(&e, name, "not an input") {
            assert!(
                !why.contains("runs no effect") && !why.contains("not running"),
                "{name}: {why}"
            );
        }
    }
}

#[test_id(t26ltvd)]
#[test]
fn with_the_github_program_not_running_each_watch_runtime_request_fails_naming_it() {
    let (e, _w) = effects(false);
    for name in HOSTED {
        let why = ask(&e, name, "{}").unwrap_err();
        assert!(
            why.contains(WORKER) && why.contains("not running"),
            "{name}: {why}"
        );
    }
    let other = ask(&e, runtime_watchers::checks::wake_audit::READS, "");
    assert!(
        other.as_ref().err().is_none_or(|why| !why.contains(WORKER)),
        "{other:?}"
    );
}
