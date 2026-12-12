// The requests the intake tasks make of the GitHub program, through the service's `Effects`: with
// the built program running each is answered by it, and with it not running each fails naming it
// while a request no program hosts still runs.

use std::sync::atomic::AtomicBool;
use std::sync::Arc;

use runtime::host::EffectRunner;
use runtime::ports::VirtualClock;
use runtime::EffectSpec;
use runtime_host::programs::Hosted;
use spira_runtime::Effects;

use super::{once_over, world, WORKER};

const HOSTED: &[&str] = &[
    "intake.gh.observe",
    "intake.gh.file_work",
    "intake.gh.file_untrusted",
    "intake.gh.digest",
    "intake.gh.unverifiable",
    "intake.gh_closeout.observe",
    "intake.gh_closeout.drain",
];

pub(crate) fn effects(running: bool) -> (Effects, super::World) {
    let w = world();
    let declared = runtime::programs::declared(&testkit::manifest_dir().join("..")).unwrap();
    let ours = declared.into_iter().find(|d| d.program == WORKER).unwrap();
    let once = once_over(&w, AtomicBool::new(!running));
    let programs = Hosted::new([WORKER.to_string()], Arc::new(once))
        .on_virtual_clock(VirtualClock::new(0))
        .running(WORKER, ours.effects);
    let e = Effects {
        programs: Some(Arc::new(programs)),
        ..Effects::default()
    };
    (e, w)
}

pub(crate) fn ask(e: &Effects, name: &str, input: &str) -> Result<String, String> {
    e.run("k", &EffectSpec::keyed(name, "k", input, 30_000))
}

#[test_id(tz3d8vq)]
#[test]
fn each_intake_request_that_leaves_the_store_is_answered_by_the_running_program() {
    let (e, _w) = effects(true);
    assert_eq!(
        ask(&e, "intake.gh_closeout.observe", "{}"),
        Ok(r#"{"halted":false}"#.into())
    );
    for name in HOSTED {
        if let Err(why) = ask(&e, name, "not an input") {
            assert!(
                !why.contains("runs no effect") && !why.contains("not running"),
                "{name}: {why}"
            );
        }
    }
}

#[test_id(tm8s4jc)]
#[test]
fn with_the_program_not_running_each_such_request_fails_naming_it_and_a_request_no_program_hosts_still_runs(
) {
    let (e, _w) = effects(false);
    for name in HOSTED {
        let why = ask(&e, name, "{}").unwrap_err();
        assert!(why.contains(WORKER), "{name}: {why}");
    }
    let other = ask(&e, runtime::heartbeat::PING, "");
    assert!(
        other.as_ref().err().is_none_or(|why| !why.contains(WORKER)),
        "{other:?}"
    );
}
