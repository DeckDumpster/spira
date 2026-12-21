//! The watchdog's script, run against a stand-in `docker` whose container has not started yet
//! when it is first asked.

use spira_test_id::test_id;
use std::time::Duration;
use testenv::docker::ProcDocker;

#[test_id(tj09lui)]
#[test]
fn the_watchdog_waits_out_the_start_and_records_the_exit_before_it_removes_the_container() {
    let dir = testkit::TempDir::new("docker-watchdog-script");
    let bin = dir.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let (calls, started) = (dir.join("calls"), dir.join("started"));
    let ended = dir.join("tier.exit");
    testkit::write_exe(
        bin.join("docker"),
        &format!(
            r#"#!/bin/sh
shift 2
case "$*" in
*ExitCode*) echo "exited 3" ;;
"container inspect"*) if [ -e {started} ]; then echo running; else : >{started}; echo created; fi ;;
wait*) echo wait >>{calls}; echo 3 ;;
rm*) echo "rm after $(cat {ended})" >>{calls} ;;
esac
"#,
            started = started.display(),
            calls = calls.display(),
            ended = ended.display(),
        ),
    );
    let path = format!(
        "{}:{}",
        bin.display(),
        std::env::var("PATH").unwrap_or_default()
    );
    let cli = ProcDocker::new("unix://nowhere", dir.path()).unwrap();
    let status = cli
        .watchdog_command(
            "c",
            Duration::from_secs(30),
            &ended,
            vec![("PATH".into(), path)],
        )
        .status()
        .unwrap();
    assert!(status.success(), "{status:?}");
    assert_eq!(
        std::fs::read_to_string(&calls).unwrap(),
        "wait\nrm after exited 3\n"
    );
    assert!(started.exists(), "the start was looked for");
}
