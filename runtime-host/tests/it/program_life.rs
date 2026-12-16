//! What a started program is told of the scheduler's life.

use std::io::{BufRead, BufReader};

use runtime_host::programs::{Binaries, Spawn};

#[test_id(tho84os)]
#[test]
fn a_program_started_again_is_told_the_same_scheduler_life() {
    let _env = testkit::env_read();
    let bin = testkit::TempDir::new("program-life");
    testkit::write_exe(
        &bin.path().join("says-life"),
        &format!(
            "#!/bin/sh\nprintf '%s\\n' \"${}\" >&0\n",
            runtime::programs::LIFE_ENV
        ),
    );
    let spawn = Binaries(bin.path().to_path_buf());
    let said = || {
        let mut started = spawn.start("says-life").unwrap();
        let mut line = String::new();
        BufReader::new(started.socket).read_line(&mut line).unwrap();
        started.child.stop(std::time::Duration::from_secs(10));
        line.trim().to_string()
    };
    let first = said();
    assert!(!first.is_empty());
    assert_eq!(said(), first);
}
