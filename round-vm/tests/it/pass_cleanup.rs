//! The support a stopped-pass test stands on, run with a stand-in pass and client: what it
//! spawns and makes goes with the test process, however that ends.

use crate::rootless_docker::pass_support::Cleanup;
use spira_config::container_backend::Backend;
use std::io::{BufRead, Read};
use std::path::Path;
use std::process::{Command, Stdio};

/// Set for the re-run of this program that is killed.
const SPAWNER: &str = "ROUND_VM_PASS_SPAWNER";

fn mkfifo(path: &Path) {
    let path = std::ffi::CString::new(path.as_os_str().as_encoded_bytes()).unwrap();
    // SAFETY: a NUL-terminated path owned by this frame.
    assert_eq!(unsafe { libc::mkfifo(path.as_ptr(), 0o600) }, 0);
}

/// A client that records the calls made of it in `calls`, beside itself.
fn client(work: &Path) -> Command {
    let at = work.join("docker");
    testkit::write_exe(&at, "#!/bin/sh\necho \"$*\" >> \"${0%/*}/calls\"\n");
    Command::new(at)
}

/// Spawns `body` as the pass under a run directory of `work`, and waits on it as the tests do.
fn pass(work: &Path, body: &str) -> String {
    let dir = work.join("run");
    let mut cleanup = Cleanup::arm(&client(work), &dir);
    let home = cleanup.home().to_path_buf();
    std::fs::create_dir_all(&home).unwrap();
    cleanup.image("localhost/stand-in");
    cleanup.container("stand-in-unrelated");
    cleanup.image("localhost/spira-testenv:stand-in");
    let endpoint = "unix:///stand-in".into();
    spira_config::pass_fixtures::create(
        &home,
        "spira-batch-stand-in",
        std::process::id(),
        &Backend::Docker { endpoint },
    )
    .unwrap();
    testkit::write_exe(work.join("pass"), body);
    let mut shell = Cleanup::shell("exec \"$0\" \"$1\"");
    shell.arg(work.join("pass")).arg(work.join("members"));
    let mut group = cleanup.spawn(shell);
    let up = home.join("held");
    mkfifo(&up);
    cleanup.held(&mut group, &up)
}

#[test_id(t23v02e)]
#[test]
fn the_spawner_a_kill_test_runs() {
    let _env = testkit::env_read();
    let Some(work) = std::env::var_os(SPAWNER) else {
        return;
    };
    // A pass with a child of its own, which neither holds a fixture nor exits.
    pass(
        Path::new(&work),
        "#!/bin/sh\necho the stand-in pass says this\nexec 9>\"$1\"\nsleep 600 &\necho $$ >&9\nwait\n",
    );
}

#[test_id(t8ow3qb)]
#[test]
fn a_killed_test_process_takes_the_passs_group_and_what_the_run_made_with_it() {
    let _env = testkit::env_read();
    let work = testkit::TempDir::new("pass-cleanup");
    let members = work.join("members");
    mkfifo(&members);
    let mut c = Command::new(std::env::current_exe().unwrap());
    c.arg("pass_cleanup::the_spawner_a_kill_test_runs::")
        .arg("--nocapture")
        .env(SPAWNER, work.path())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    let mut spawner = testkit::ChildGuard::spawn(&mut c);
    // Every member of the pass's group holds the write end, so its end of file is theirs.
    let mut members = std::io::BufReader::new(std::fs::File::open(members).unwrap());
    let mut leader = String::new();
    members.read_line(&mut leader).unwrap();
    let leader: i32 = leader.trim().parse().unwrap();

    spawner.kill();
    // The removal holds the spawner's stderr until it is over.
    let mut said = String::new();
    let mut errors = spawner.pipes().1.unwrap();
    errors.read_to_string(&mut said).unwrap();

    let calls = std::fs::read_to_string(work.join("calls")).unwrap_or_default();
    let mut open = libc::pollfd {
        fd: std::os::fd::AsRawFd::as_raw_fd(members.get_ref()),
        events: libc::POLLIN,
        revents: 0,
    };
    // SAFETY: one pollfd owned by this frame; a zero timeout only reads the state.
    let alive = unsafe { libc::poll(&mut open, 1, 0) } == 0;
    let left = work.join("run").exists();
    if left {
        // SAFETY: a plain signal(2) to the stand-in's group, so a failure leaves none of it.
        unsafe { libc::kill(-leader, libc::SIGKILL) };
    }
    assert_eq!(
        (calls.lines().collect::<Vec<_>>(), left),
        (
            vec![
                "rm --force --volumes stand-in-unrelated",
                "rm --force --volumes spira-batch-stand-in",
                "rmi localhost/stand-in",
                "rmi localhost/spira-testenv:stand-in",
            ],
            false
        ),
        "the pass's group still alive: {alive}; the spawner said: {said}"
    );
    // Returns once every process of the group has ended.
    members.read_to_end(&mut Vec::new()).unwrap();
    assert!(said.contains("the stand-in pass says this"), "{said}");
}

#[test_id(txhfx60)]
#[test]
fn a_pass_that_exits_without_holding_its_fixture_fails_the_wait_with_its_log() {
    let _env = testkit::env_read();
    let work = testkit::TempDir::new("pass-exit");
    let failed = std::panic::catch_unwind(|| {
        pass(
            work.path(),
            "#!/bin/sh\necho no room for a fixture\nexit 3\n",
        )
    })
    .unwrap_err();
    let said = failed.downcast_ref::<String>().unwrap();
    assert!(
        said.starts_with("the pass never held its fixture") && said.contains("no room"),
        "{said}"
    );
}
