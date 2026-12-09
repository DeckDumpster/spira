//! The built `batcher` program, started with an empty environment.

use std::process::Command;

use spira_test_id::test_id;

#[test_id(t20s81a)]
#[test]
fn a_run_with_no_command_exits_two() {
    let out = Command::new(testkit::bin_exe("batcher"))
        .env_clear()
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2), "{out:?}");
}
