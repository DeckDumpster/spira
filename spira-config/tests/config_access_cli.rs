//! `spira-config set` through the binary: the replacement keeps who may read the file.

#[macro_use]
extern crate spira_test_id;
use std::ffi::CString;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;

const REPO: &str = "[repo.r]\npath = \"/x\"\nmode = \"queue.local\"\nbase = \"local/main\"\n";
const ACL: &std::ffi::CStr = c"system.posix_acl_access";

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

fn c_path(p: &Path) -> CString {
    CString::new(p.as_os_str().as_bytes()).unwrap()
}

/// `u::rw-, u:<self>:r--, g::---, m::r--, o::---`, which shows as mode 0640.
fn named_user_acl() -> Vec<u8> {
    let none = u32::MAX;
    // SAFETY: getuid cannot fail.
    let own = unsafe { libc::getuid() };
    let mut v = 2u32.to_le_bytes().to_vec();
    for (tag, perm, id) in [
        (0x01u16, 6u16, none),
        // Own uid: a sandbox's user namespace maps no other.
        (0x02, 4, own),
        (0x04, 0, none),
        (0x10, 4, none),
        (0x20, 0, none),
    ] {
        v.extend(tag.to_le_bytes());
        v.extend(perm.to_le_bytes());
        v.extend(id.to_le_bytes());
    }
    v
}

/// False when the temp filesystem refuses POSIX ACLs.
fn set_acl(p: &Path, acl: &[u8]) -> bool {
    // SAFETY: NUL-terminated strings and a value of the stated length.
    let rc = unsafe {
        libc::setxattr(
            c_path(p).as_ptr(),
            ACL.as_ptr(),
            acl.as_ptr().cast(),
            acl.len(),
            0,
        )
    };
    rc == 0
}

fn acl_of(p: &Path) -> Option<Vec<u8>> {
    let mut buf = vec![0u8; 1024];
    // SAFETY: NUL-terminated strings and a buffer of the stated length.
    let n = unsafe {
        libc::getxattr(
            c_path(p).as_ptr(),
            ACL.as_ptr(),
            buf.as_mut_ptr().cast(),
            buf.len(),
        )
    };
    buf.truncate(usize::try_from(n).ok()?);
    Some(buf)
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
    let acl = named_user_acl();
    if !set_acl(&target, &acl) {
        eprintln!("NOT CHECKED: this filesystem refuses POSIX ACLs");
        return;
    }

    assert!(set_base(d.path(), &target).status().unwrap().success());

    assert_eq!(acl_of(&target), Some(acl.clone()));
    assert_eq!(mode(&target), 0o640);
    let backup = std::fs::read_dir(d.path())
        .unwrap()
        .map(|e| e.unwrap().path())
        .find(|p| p.to_string_lossy().contains("target.toml.bak."))
        .expect("a backup");
    assert_eq!(acl_of(&backup), Some(acl));
}

#[test_id(tsxnriy)]
#[test]
fn a_file_without_an_acl_does_not_gain_the_directorys_default_one() {
    let d = testkit::TempDir::new("config-access-default-acl");
    let target = fixture(d.path());
    let acl = named_user_acl();
    // SAFETY: NUL-terminated strings and a value of the stated length.
    let rc = unsafe {
        libc::setxattr(
            c_path(d.path()).as_ptr(),
            c"system.posix_acl_default".as_ptr(),
            acl.as_ptr().cast(),
            acl.len(),
            0,
        )
    };
    if rc != 0 {
        eprintln!("NOT CHECKED: this filesystem refuses POSIX ACLs");
        return;
    }

    assert!(set_base(d.path(), &target).status().unwrap().success());

    assert_eq!(acl_of(&target), None);
    assert_eq!(mode(&target), 0o640);
}

#[test_id(tk4tjxr)]
#[test]
fn the_set_verb_refuses_when_the_acl_cannot_be_applied_and_leaves_the_file_alone() {
    let d = testkit::TempDir::new("config-access-refused");
    let target = fixture(d.path());
    if !set_acl(&target, &named_user_acl()) {
        eprintln!("NOT CHECKED: this filesystem refuses POSIX ACLs");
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
