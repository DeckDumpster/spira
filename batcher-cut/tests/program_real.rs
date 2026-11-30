//! What only a real process can answer about the port; the unit tests answer for programs
//! through `gitport::Fake`.

use std::process::{Command, Stdio};

use batcher_cut::{gitport, io};
use spira_test_id::test_id;

#[test_id(tcsi85j)]
#[test]
fn a_deny_list_asked_of_a_missing_registry_is_an_error() {
    let d = testkit::TempDir::new("program-real-no-registry");
    let env = io::lifecycle_tests_env(d.path());
    let missing = d.path().join("nonexistent/test-registry");
    let err = io::deny_list_from(missing.to_str().unwrap(), &env, 77).unwrap_err();
    assert!(err.contains("nonexistent/test-registry deny-list"), "{err}");
}

#[test_id(t4ybtkq)]
#[test]
fn a_fed_start_writes_the_payload_to_the_childs_stdin_and_closes_it() {
    let mut cmd = Command::new("cat");
    cmd.stdin(Stdio::piped()).stdout(Stdio::piped());
    let (child, fed) = gitport::start_fed(&mut cmd, b"the payload").unwrap();
    fed.unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success());
    assert_eq!(out.stdout, b"the payload");
}

#[test_id(t7jokkp)]
#[test]
fn a_started_child_is_running_until_it_is_told_to_stop() {
    use std::os::unix::process::ExitStatusExt;
    let mut child = gitport::start(Command::new("cat").stdin(Stdio::piped())).unwrap();
    assert!(child.try_wait().unwrap().is_none());
    child.terminate();
    assert_eq!(child.wait().unwrap().signal(), Some(libc::SIGTERM));
}

#[test_id(td69vfz)]
#[test]
fn each_program_the_port_really_starts_is_counted_once_in_the_callers_tally() {
    let ((), got) = spira_config::bounded::counting(|| {
        gitport::output(&mut Command::new("true")).unwrap();
        gitport::status(&mut Command::new("true")).unwrap();
        gitport::start(&mut Command::new("true")).unwrap().wait().unwrap();
        gitport::start_fed(Command::new("cat").stdin(Stdio::piped()).stdout(Stdio::null()), b"x").unwrap().0.wait().unwrap();
    });
    assert_eq!(got, std::collections::BTreeMap::from([("cat".to_string(), 1), ("true".to_string(), 3)]));
}
