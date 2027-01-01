use std::os::fd::OwnedFd;
use std::process::Command;

use spira_config::contained::{self, Left};

/// The deadline falls when the program writes to `cut`, so all it does first has been done. Its
/// orphan, in a session of its own, is out of the deadline kill's reach and holds both pipes.
#[test_id(tq6m4vk)]
#[test]
fn a_program_that_outlives_its_deadline_is_cut_and_what_the_cut_missed_is_ended_and_named() {
    let d = testkit::TempDir::new("contained-cut");
    let fifos = Command::new("mkfifo")
        .args(["cut", "up", "never"])
        .current_dir(d.path())
        .status()
        .unwrap();
    assert!(fifos.success());
    // Open both ways, so neither end waits for the other.
    let cut = std::fs::File::options()
        .read(true)
        .write(true)
        .open(d.path().join("cut"))
        .unwrap();
    let script = "(setsid sh -c 'echo up > up; read x < never' left-behind & echo $! > orphan.pid)
        read x < up
        sh -c 'read x < never' & echo $! > child.pid
        echo said
        echo erred >&2
        echo > cut
        read x < never";
    let mut program = spira_config::bounded::bounded_for("sh", "1d");
    program
        .expire_when(OwnedFd::from(cut))
        .args(["-c", script])
        .env_clear()
        .env("PATH", system_paths::SYSTEM_PATH_MIN)
        .current_dir(d.path());

    let (out, left) = contained::output(&mut program).unwrap();

    assert_eq!(
        out.status.code(),
        Some(spira_config::bounded::EXIT_DEADLINE)
    );
    assert_eq!(String::from_utf8_lossy(&out.stdout), "said\n");
    assert_eq!(String::from_utf8_lossy(&out.stderr), "erred\n");
    let pid = |name: &str| -> u32 {
        let said = std::fs::read_to_string(d.path().join(name)).unwrap();
        said.trim().parse().unwrap()
    };
    let orphan = Left {
        pid: pid("orphan.pid"),
        command: "sh -c echo up > up; read x < never left-behind".into(),
        survived: false,
    };
    assert_eq!(left, [orphan]);
    for name in ["orphan.pid", "child.pid"] {
        assert!(testkit::gone(pid(name)), "{name} outlived the cut");
    }
}

#[test_id(tr8k4wd)]
#[test]
fn an_orphan_that_ends_while_the_program_runs_is_gone_to_the_program() {
    let d = testkit::TempDir::new("contained-reap");
    // Loops for ever on an orphan that ends and is never reaped.
    let script = "(sleep 1d >/dev/null 2>&1 & echo $! > orphan.pid)
        read p < orphan.pid
        kill -9 $p
        while kill -0 $p 2>/dev/null; do :; done
        echo gone";
    let mut program = spira_config::bounded::bounded_for("sh", "1d");
    program
        .args(["-c", script])
        .env_clear()
        .env("PATH", system_paths::SYSTEM_PATH_MIN)
        .current_dir(d.path());

    let (out, left) = contained::output(&mut program).unwrap();

    assert_eq!(String::from_utf8_lossy(&out.stdout), "gone\n");
    assert_eq!(left, []);
}
