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
