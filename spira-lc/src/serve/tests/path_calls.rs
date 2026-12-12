//! No request waits on a filesystem: the system calls the request threads make are recorded by a
//! seccomp user-notification filter, and any path call is a failure.
//!
//! Exempt, and said here so it is not a hole: procfs, which is kernel memory (a request names
//! its caller from `/proc/<pid>`), and the store's own database files. The shipper's thread and
//! the log-writer pool are not request threads and are started before the filter.

use super::restart::Service;
use super::*;
use std::os::fd::RawFd;

const SYSCALLS: &[i64] = &[
    libc::SYS_open,
    libc::SYS_openat,
    libc::SYS_openat2,
    libc::SYS_creat,
    libc::SYS_mkdir,
    libc::SYS_mkdirat,
    libc::SYS_stat,
    libc::SYS_lstat,
    libc::SYS_newfstatat,
    libc::SYS_statx,
    libc::SYS_rename,
    libc::SYS_renameat,
    libc::SYS_renameat2,
    libc::SYS_unlink,
    libc::SYS_unlinkat,
    libc::SYS_rmdir,
    libc::SYS_getdents64,
    libc::SYS_access,
    libc::SYS_faccessat,
    libc::SYS_faccessat2,
    libc::SYS_readlink,
    libc::SYS_readlinkat,
    libc::SYS_truncate,
];

const NOTIF_RECV: libc::c_ulong = 0xC050_2100;
const NOTIF_SEND: libc::c_ulong = 0xC018_2101;
const CONTINUE: u32 = 1;

#[repr(C)]
#[derive(Default)]
struct Notif {
    id: u64,
    pid: u32,
    flags: u32,
    nr: i32,
    arch: u32,
    ip: u64,
    args: [u64; 6],
}

#[repr(C)]
#[derive(Default)]
struct Resp {
    id: u64,
    val: i64,
    error: i32,
    flags: u32,
}

/// Installs the filter on this thread and the threads it starts, and returns the listener.
fn install() -> RawFd {
    let n = SYSCALLS.len();
    let ins = |code: u16, jt: u8, jf: u8, k: u32| libc::sock_filter { code, jt, jf, k };
    let mut prog = vec![ins(0x20, 0, 0, 0)];
    for (i, nr) in SYSCALLS.iter().enumerate() {
        prog.push(ins(0x15, (n - i) as u8, 0, *nr as u32));
    }
    prog.push(ins(0x06, 0, 0, 0x7fff_0000));
    prog.push(ins(0x06, 0, 0, 0x7fc0_0000));
    let fprog = libc::sock_fprog {
        len: prog.len() as u16,
        filter: prog.as_mut_ptr(),
    };
    // SAFETY: prctl and seccomp take plain values and a pointer to a program that outlives the call.
    unsafe {
        assert_eq!(libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0), 0);
        let fd = libc::syscall(libc::SYS_seccomp, 1, 8, &fprog as *const _);
        assert!(fd >= 0, "seccomp: {}", std::io::Error::last_os_error());
        fd as RawFd
    }
}

fn link(pid: u32, what: &str) -> Option<String> {
    std::fs::read_link(format!("{}/{pid}/{what}", system_paths::PROC))
        .ok()
        .map(|p| p.display().to_string())
}

fn string_at(pid: u32, at: u64) -> Option<String> {
    use std::os::unix::fs::FileExt;
    let mem = std::fs::File::open(format!("{}/{pid}/mem", system_paths::PROC)).ok()?;
    let mut buf = vec![0u8; 4096];
    let n = mem.read_at(&mut buf, at).ok()?;
    let end = buf[..n].iter().position(|b| *b == 0)?;
    Some(String::from_utf8_lossy(&buf[..end]).into_owned())
}

/// The path a call names, made absolute; `None` for a call on a descriptor alone.
fn named(n: &Notif) -> Option<String> {
    let (dirfd, at) = match n.nr as i64 {
        libc::SYS_getdents64 => return link(n.pid, &format!("fd/{}", n.args[0])),
        libc::SYS_open
        | libc::SYS_creat
        | libc::SYS_mkdir
        | libc::SYS_stat
        | libc::SYS_lstat
        | libc::SYS_rename
        | libc::SYS_unlink
        | libc::SYS_rmdir
        | libc::SYS_access
        | libc::SYS_readlink
        | libc::SYS_truncate => (libc::AT_FDCWD as i64, n.args[0]),
        _ => (n.args[0] as i32 as i64, n.args[1]),
    };
    let path = string_at(n.pid, at)?;
    if path.is_empty() {
        return None;
    }
    if path.starts_with('/') {
        return Some(path);
    }
    let base = if dirfd == libc::AT_FDCWD as i64 {
        link(n.pid, "cwd")?
    } else {
        link(n.pid, &format!("fd/{dirfd}"))?
    };
    Some(format!("{base}/{path}"))
}

fn is_database_file(path: &str) -> bool {
    [".db", ".db-wal", ".db-shm"]
        .iter()
        .any(|s| path.ends_with(s))
}

/// Answers each notification, letting the call continue, until the filtered threads are gone.
fn supervise(listener: RawFd, seen: Arc<Mutex<Vec<String>>>) {
    loop {
        let mut n = Notif::default();
        // SAFETY: the ioctl fills a Notif of the size its number names.
        if unsafe { libc::ioctl(listener, NOTIF_RECV, &mut n) } != 0 {
            return;
        }
        if let Some(path) = named(&n) {
            seen.lock().unwrap().push(path);
        }
        let resp = Resp {
            id: n.id,
            flags: CONTINUE,
            ..Default::default()
        };
        // SAFETY: the ioctl reads a Resp of the size its number names.
        unsafe { libc::ioctl(listener, NOTIF_SEND, &resp) };
    }
}

/// The paths `work` touches on threads it starts, other than procfs and database files.
fn path_calls_of(work: impl FnOnce() + Send + 'static) -> Vec<String> {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let (fd_tx, fd_rx) = std::sync::mpsc::channel::<RawFd>();
    let theirs = Arc::clone(&seen);
    std::thread::spawn(move || {
        if let Ok(fd) = fd_rx.recv() {
            supervise(fd, theirs);
        }
    });
    std::thread::spawn(move || {
        fd_tx.send(install()).unwrap();
        work();
    })
    .join()
    .unwrap();
    // The listener ends with the filtered threads; give the supervisor its last notifications.
    let seen = seen.lock().unwrap();
    seen.iter()
        .filter(|p| !p.starts_with(&format!("{}/", system_paths::PROC)) && !is_database_file(p))
        .cloned()
        .collect()
}

#[test_id(tywntc9)]
#[test]
fn the_recorder_lists_a_path_call_a_request_thread_makes() {
    let dir = testkit::TempDir::new("lc-path-calls-control");
    let path = dir.join("planted");
    let planted = path.clone();
    let seen = path_calls_of(move || {
        let _ = std::fs::write(&planted, b"");
        let _ = std::fs::metadata(&planted);
    });
    assert!(seen.iter().any(|p| p == path.to_str().unwrap()), "{seen:?}");
}

#[test_id(t87t114)]
#[test]
fn a_write_and_a_read_are_answered_without_a_path_call_off_the_database() {
    let r = rig(false, three_seconds());
    let dir = testkit::TempDir::new("lc-path-calls");
    let service = Service::new(dir.join("run"));
    std::fs::create_dir_all(&service.run).unwrap();
    let (door, _) = service.started(&r, Some(service.store()), three_seconds());
    let seen = path_calls_of(move || {
        let wrote = send(
            &door,
            &["content", "note", "sp-a", "x", "--writer", "bead.sh"],
            Some("req-1"),
        );
        assert_eq!(wrote.0, 0, "{wrote:?}");
        let again = send(
            &door,
            &["content", "note", "sp-a", "x", "--writer", "bead.sh"],
            Some("req-1"),
        );
        assert_eq!(again.0, 0, "{again:?}");
        let read = send(&door, &["content", "list", "--limit", "0"], None);
        assert_eq!(read.0, 0, "{read:?}");
    });
    assert!(seen.is_empty(), "path calls on the request path: {seen:#?}");
}
