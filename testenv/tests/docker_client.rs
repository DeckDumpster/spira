//! The Docker client `testenv` runs, through a stand-in `docker` that records what it was
//! started with.

use spira_test_id::test_id;
use std::time::Duration;
use testenv::docker::{DockerCli, ProcDocker};

#[path = "docker_client/access_probe.rs"]
mod access_probe;
#[path = "docker_client/daemon_lock.rs"]
mod daemon_lock;
#[path = "docker_client/verbs.rs"]
mod verbs;
#[path = "docker_client/watchdog.rs"]
mod watchdog;

#[test_id(tp2971l)]
#[test]
fn the_client_reaches_the_configured_daemon_whatever_docker_host_and_context_say() {
    let dir = testkit::TempDir::new("docker-client-env");
    let bin = dir.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let record = dir.join("calls");
    testkit::write_exe(
        bin.join("docker"),
        &format!(
            "#!/bin/sh\nprintf '%s|%s|%s\\n' \"$DOCKER_HOST\" \"$DOCKER_CONTEXT\" \"$*\" >> {}\necho answer\n",
            record.display()
        ),
    );
    let path = format!(
        "{}:{}",
        bin.display(),
        std::env::var("PATH").unwrap_or_default()
    );
    let other = format!("unix://{}", dir.join("other.sock").display());
    let _env = testkit::env(&[
        ("PATH", Some(&path)),
        ("DOCKER_HOST", Some(&other)),
        ("DOCKER_CONTEXT", Some("elsewhere")),
    ]);
    let endpoint = format!("unix://{}", dir.join("daemon.sock").display());
    let cli = ProcDocker::new(&endpoint, dir.path()).unwrap();
    let said = cli.query(&["info".to_string()], None);
    assert_eq!((said.rc, said.output.trim()), (0, "answer"), "{said:?}");
    let out = dir.join("run.out");
    let rc = cli.run(
        &["start".to_string(), "-a".to_string(), "c".to_string()],
        &out,
        Some(Duration::from_secs(30)),
        None,
    );
    assert_eq!(rc, 0);
    let calls = std::fs::read_to_string(&record).unwrap();
    let lines: Vec<&str> = calls.lines().collect();
    assert_eq!(
        lines,
        [
            format!("||-H {endpoint} info"),
            format!("||-H {endpoint} start -a c")
        ]
    );
}
