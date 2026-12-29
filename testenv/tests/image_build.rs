//! What a cold image build hands the real host, against a stand-in `podman`.

use spira_config::container_backend::Backend;
use spira_test_id::test_id;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::time::Duration;
use testenv::container::{Host, RealHost, STAGE_LOCK};

/// A `podman` on PATH that runs `body`, and a host that will find it.
fn stand_in(dir: &Path, body: &str) -> (RealHost, testkit::EnvGuard) {
    let bin = dir.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    testkit::write_exe(bin.join("podman"), body);
    let path = format!(
        "{}:{}",
        bin.display(),
        std::env::var("PATH").unwrap_or_default()
    );
    let env = testkit::env(&[("PATH", Some(&path))]);
    let host = RealHost {
        scratch_root: dir.to_path_buf(),
        backend: Backend::Podman,
    };
    (host, env)
}

#[test_id(tfvf31v)]
#[test]
fn a_running_build_holds_its_stage_lock_after_testenv_lets_go() {
    let dir = testkit::TempDir::new("image-build-lease");
    // Reads its stdin to the end, as anything inheriting it may, then waits to be let go.
    let (host, _env) = stand_in(
        dir.path(),
        "#!/bin/sh\ncat >/dev/null || exit 3\nread go < \"$2\"\n",
    );
    let go = dir.join("go");
    let c = std::ffi::CString::new(go.to_str().unwrap()).unwrap();
    // SAFETY: mkfifo reads a valid NUL-terminated path.
    assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
    let stage = dir.join("image-build-1-1");
    let lock = stage.join(STAGE_LOCK);
    let lease = host.hold(&lock).unwrap();
    let args = ["build".to_string(), go.display().to_string()];
    let mut build = host.build(&args, &dir.join("log"), &stage.join("tmp"), &lease);
    drop(lease);
    assert_eq!(host.held(&lock), Some(true), "the build still runs");
    std::fs::write(&go, "go\n").unwrap();
    assert_eq!(build.wait(Duration::from_secs(30)), Some(0));
    assert_eq!(host.held(&lock), Some(false), "the build has exited");
}

#[test_id(t86atwb)]
#[test]
fn a_stage_a_plain_removal_cannot_clear_is_removed_inside_the_user_namespace() {
    let dir = testkit::TempDir::new("image-build-mnt");
    // `podman unshare rm -rf PATH`; the chmod stands in for the namespace's root.
    let (host, _env) = stand_in(
        dir.path(),
        "#!/bin/sh\n[ \"$1\" = unshare ] || exit 2\nshift\nchmod -R u+rwx \"$3\"\nexec \"$@\"\n",
    );
    let stage = dir.join("image-build-1-1");
    let mnt = stage.join("tmp/buildah1/mnt");
    std::fs::create_dir_all(mnt.join("rootfs")).unwrap();
    for (p, mode) in [(mnt.join("rootfs"), 0o000), (mnt, 0o100)] {
        std::fs::set_permissions(p, std::fs::Permissions::from_mode(mode)).unwrap();
    }
    host.remove_tree(&stage);
    assert!(!stage.exists());
}

#[derive(PartialEq)]
enum Kill {
    /// testenv alone, on a host with no user bus: the build it started runs on.
    Testenv,
    /// testenv's whole process group, as a bound does, where there is a user bus.
    Group,
}

/// macOS hands an orphan to no one of ours, but everything the build leaves names its directory
/// or, for the reaper, its stage.
#[cfg(target_os = "macos")]
fn wait_for_all_naming(dir: &Path, stage: &str) {
    use spira_config::proc_table;
    let names = [dir.to_str().unwrap().as_bytes(), stage.as_bytes()];
    let left = || {
        let me = std::process::id();
        proc_table::all().into_iter().filter(|p| *p != me).any(|p| {
            proc_table::cmdline(p)
                .is_ok_and(|c| names.iter().any(|n| c.windows(n.len()).any(|w| w == *n)))
        })
    };
    while left() {
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Kills a `testenv image` that has staged and made a working container, waits for every
/// process it left to exit, and asserts what was reclaimed with no second build run.
fn kill_a_build(kill: Kill) {
    let _env = testkit::env(&[]);
    // Every process the build leaves reparents here, so "all of them have exited" is a wait.
    // SAFETY: prctl with integer arguments.
    #[cfg(target_os = "linux")]
    assert_eq!(unsafe { libc::prctl(libc::PR_SET_CHILD_SUBREAPER, 1) }, 0);
    let dir = testkit::TempDir::new("image-build-kill");
    let (bin, fix, scratch) = (dir.mkdir("bin"), dir.mkdir("fix"), dir.mkdir("scratch"));
    for (file, body) in [
        ("h/spira/testenv/Containerfile", "FROM ubuntu:24.04\n"),
        (
            "h/spira/deps.toml",
            "[[dep]]\nname = \"bd\"\ntier = \"runtime\"\n",
        ),
        ("h/spira/testlib/complete.toml", "[spira]\n"),
        (
            "h/rust-toolchain.toml",
            "[toolchain]\nchannel = \"7.6.5\"\n",
        ),
    ] {
        let p = dir.path().join(file);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, body).unwrap();
    }
    for fifo in ["started", "go"] {
        let c = std::ffi::CString::new(fix.join(fifo).to_str().unwrap()).unwrap();
        // SAFETY: mkfifo reads a valid NUL-terminated path.
        assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
    }
    testkit::write_exe(
        bin.join("podman"),
        &format!(
            r#"#!/bin/sh
f='{fix}'
case "$1" in
  image) exit 1 ;;
  info) echo "$f/containers" ;;
  ps) cat "$f/ids" ;;
  rm) echo "$*" >> "$f/rm.log" ;;
  unshare) shift; exec "$@" ;;
  build)
    mkdir -p "$f/containers/own/userdata"
    printf '{{"defaultMountsFilePath":"%s"}}' "$3" > "$f/containers/own/userdata/buildah.json"
    echo own >> "$f/ids"
    echo up > "$f/started"
    cat "$f/go" >/dev/null ;;
esac
"#,
            fix = fix.display()
        ),
    );

    testkit::write_exe(
        bin.join("systemd-run"),
        &format!(
            "#!/bin/sh\necho \"$*\" >> '{}/scope.log'\nwhile [ \"$1\" != -- ]; do shift; done\nshift\nexec \"$@\"\n",
            fix.display()
        ),
    );

    let live = scratch.join(format!("image-build-{}-1", std::process::id()));
    let host = RealHost {
        scratch_root: scratch.clone(),
        backend: Backend::Podman,
    };
    let _lease = host.hold(&live.join(STAGE_LOCK)).unwrap();
    let record = fix.join("containers/live/userdata/buildah.json");
    std::fs::create_dir_all(record.parent().unwrap()).unwrap();
    let mark = live.join(testenv::container::STAGE_MARK);
    std::fs::write(
        record,
        format!(r#"{{"defaultMountsFilePath":"{}"}}"#, mark.display()),
    )
    .unwrap();
    std::fs::write(fix.join("ids"), "live\n").unwrap();

    let home = testkit::manifest_dir().join("../spira");
    let toml = testkit::config_fixture::fixture(
        &home,
        dir.path(),
        &[("SPIRA_TESTENV_SCRATCH_ROOT", scratch.to_str().unwrap())],
    );
    let path = format!(
        "{}:{}",
        bin.display(),
        std::env::var("PATH").unwrap_or_default()
    );
    let mut command = std::process::Command::new(testkit::bin_exe("testenv"));
    command
        .args(["container", "image"])
        .env_clear()
        .env("PATH", path)
        .env("HOME", dir.path())
        .env("SPIRA_HOME", &home)
        .env("SPIRA_TOML", &toml)
        .env("SPIRA_TESTENV_HARNESS", dir.join("h"));
    if kill == Kill::Group {
        command.envs(testenv::scope::BUS_VARS.map(|k| (k, "stand-in")));
    }
    let mut testenv = testkit::ChildGuard::spawn(&mut command);
    assert_eq!(
        std::fs::read_to_string(fix.join("started")).unwrap(),
        "up\n"
    );
    let stages = host.subdirs(&scratch);
    let stage = stages
        .iter()
        .find(|n| Some(n.as_str()) != live.file_name().unwrap().to_str())
        .map(|n| scratch.join(n))
        .expect("the build staged");
    if kill == Kill::Group {
        testenv.kill();
    } else {
        // SAFETY: signals the child this test spawned and has not reaped.
        assert_eq!(unsafe { libc::kill(testenv.id() as i32, libc::SIGKILL) }, 0);
        testenv.wait();
        assert_eq!(
            host.held(&stage.join(STAGE_LOCK)),
            Some(true),
            "the build outlives testenv"
        );
        assert!(!fix.join("rm.log").exists(), "a running build keeps all");
        std::fs::write(fix.join("go"), "go\n").unwrap();
    }

    // SAFETY: waitpid with no status pointer; -1 with ECHILD once nothing is left.
    #[cfg(target_os = "linux")]
    while unsafe { libc::waitpid(-1, std::ptr::null_mut(), 0) } > 0 {}
    #[cfg(target_os = "macos")]
    wait_for_all_naming(dir.path(), stage.file_name().unwrap().to_str().unwrap());

    assert!(!stage.exists(), "the stage stayed");
    assert_eq!(
        std::fs::read_to_string(fix.join("rm.log")).unwrap_or_default(),
        "rm -f own\n"
    );
    assert!(live.join(STAGE_LOCK).is_file(), "the live build's stage");
    assert_eq!(
        std::fs::read_to_string(fix.join("scope.log"))
            .unwrap_or_default()
            .contains("--user --scope"),
        kill == Kill::Group,
        "the reaper is scoped exactly where there is a user bus"
    );
}

#[test_id(t6895b7)]
#[test]
fn a_killed_builds_stage_and_container_go_once_its_last_process_exits() {
    kill_a_build(Kill::Testenv);
}

#[test_id(t27i1hq)]
#[test]
fn a_reaper_outlives_the_kill_of_its_builds_whole_process_group() {
    kill_a_build(Kill::Group);
}
