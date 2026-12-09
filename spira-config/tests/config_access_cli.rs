//! `spira-config set` through the binary: the replacement keeps who may read the file.

#[macro_use]
extern crate spira_test_id;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;

const REPO: &str = "[repo.r]\npath = \"/x\"\nmode = \"queue.local\"\nbase = \"local/main\"\n";

fn fixture(dir: &Path) -> PathBuf {
    let target = dir.join("target.toml");
    std::fs::write(&target, REPO).unwrap();
    std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o640)).unwrap();
    target
}

fn set_base(dir: &Path, target: &Path) -> Command {
    let home = spira_config::resolve::locate_home_for_process().unwrap();
    let mut c = Command::new(testkit::bin_exe("spira-config"));
    c.env_clear()
        .env("SPIRA_TOML", spira_config::process::fixture_toml(dir, &[]))
        .env("SPIRA_HOME", home)
        .args(["set", "repo.r.base", "local/other"])
        .arg(target);
    c
}

fn mode(p: &Path) -> u32 {
    std::fs::metadata(p).unwrap().mode() & 0o7777
}

/// Makes every `fsetxattr` in the child fail with `EPERM`.
fn refuse_fsetxattr(c: &mut Command) {
    let stmt = |code: u32, jt: u8, jf: u8, k: u32| libc::sock_filter {
        code: code as u16,
        jt,
        jf,
        k,
    };
    let mut filter = [
        // seccomp_data.nr
        stmt(libc::BPF_LD | libc::BPF_W | libc::BPF_ABS, 0, 0, 0),
        stmt(
            libc::BPF_JMP | libc::BPF_JEQ | libc::BPF_K,
            0,
            1,
            libc::SYS_fsetxattr as u32,
        ),
        stmt(
            libc::BPF_RET | libc::BPF_K,
            0,
            0,
            libc::SECCOMP_RET_ERRNO | libc::EPERM as u32,
        ),
        stmt(libc::BPF_RET | libc::BPF_K, 0, 0, libc::SECCOMP_RET_ALLOW),
    ];
    // SAFETY: only prctl runs between fork and exec, on memory the closure owns.
    unsafe {
        c.pre_exec(move || {
            let program = libc::sock_fprog {
                len: filter.len() as u16,
                filter: filter.as_mut_ptr(),
            };
            if libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) != 0
                || libc::prctl(libc::PR_SET_SECCOMP, libc::SECCOMP_MODE_FILTER, &program) != 0
            {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
}

#[test_id(t373b1y)]
#[test]
fn the_set_verb_keeps_the_files_permission_bits() {
    let d = testkit::TempDir::new("config-access-mode");
    let target = fixture(d.path());

    assert!(set_base(d.path(), &target).status().unwrap().success());

    assert_eq!(mode(&target), 0o640);
    assert!(std::fs::read_to_string(&target)
        .unwrap()
        .contains("local/other"));
}

#[test_id(tj295o2)]
#[test]
fn the_set_verb_keeps_the_files_access_acl_on_the_file_and_its_backup() {
    let d = testkit::TempDir::new("config-access-acl");
    let target = fixture(d.path());
    let acl = testkit::acl::named_user();
    if !testkit::acl::set(&target, testkit::acl::ACCESS, &acl) {
        return;
    }

    assert!(set_base(d.path(), &target).status().unwrap().success());

    assert_eq!(testkit::acl::access(&target), Some(acl.clone()));
    assert_eq!(mode(&target), 0o640);
    let backup = std::fs::read_dir(d.path())
        .unwrap()
        .map(|e| e.unwrap().path())
        .find(|p| p.to_string_lossy().contains("target.toml.bak."))
        .expect("a backup");
    assert_eq!(testkit::acl::access(&backup), Some(acl));
}

#[test_id(tsxnriy)]
#[test]
fn a_file_without_an_acl_does_not_gain_the_directorys_default_one() {
    let d = testkit::TempDir::new("config-access-default-acl");
    let target = fixture(d.path());
    let acl = testkit::acl::named_user();
    if !testkit::acl::set(d.path(), testkit::acl::DEFAULT, &acl) {
        return;
    }

    assert!(set_base(d.path(), &target).status().unwrap().success());

    assert_eq!(testkit::acl::access(&target), None);
    assert_eq!(mode(&target), 0o640);
}

#[test_id(tk4tjxr)]
#[test]
fn the_set_verb_refuses_when_the_acl_cannot_be_applied_and_leaves_the_file_alone() {
    let d = testkit::TempDir::new("config-access-refused");
    let target = fixture(d.path());
    let acl = testkit::acl::named_user();
    if !testkit::acl::set(&target, testkit::acl::ACCESS, &acl) {
        return;
    }
    let inode = std::fs::metadata(&target).unwrap().ino();

    let mut c = set_base(d.path(), &target);
    refuse_fsetxattr(&mut c);
    let out = c.output().unwrap();

    assert!(!out.status.success(), "{out:?}");
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        err.contains(target.to_str().unwrap()) && err.contains("POSIX access ACL"),
        "{err}"
    );
    assert_eq!(std::fs::metadata(&target).unwrap().ino(), inode);
    assert_eq!(std::fs::read_to_string(&target).unwrap(), REPO);
    let strays: Vec<_> = std::fs::read_dir(d.path())
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .filter(|n| n.to_string_lossy().contains(".tmp."))
        .collect();
    assert!(strays.is_empty(), "{strays:?}");
}
