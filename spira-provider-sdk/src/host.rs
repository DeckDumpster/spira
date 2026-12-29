//! The kernel calls that differ between the platforms Spira runs on, each behind one name.

use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::path::Path;

pub use crate::exit_fd::exit_fd;

/// Marks every descriptor above stderr close-on-exec. Async-signal-safe: for a `pre_exec` hook.
pub fn cloexec_above_stderr() {
    #[cfg(target_os = "linux")]
    {
        const CLOSE_RANGE_CLOEXEC: libc::c_uint = 1 << 2;
        let (first, last) = (3 as libc::c_uint, libc::c_uint::MAX);
        // SAFETY: close_range takes integers and touches only this process's descriptor table.
        let r = unsafe { libc::syscall(libc::SYS_close_range, first, last, CLOSE_RANGE_CLOEXEC) };
        if r == 0 {
            return;
        }
    }
    for fd in 3..4096 {
        // SAFETY: fcntl takes integers and touches only this process's descriptor table.
        unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) };
    }
}

/// Has this process killed when its parent ends: by the kernel on Linux, and elsewhere by a small
/// process of its own that waits for either to end. Async-signal-safe: for a `pre_exec` hook.
pub fn die_with_parent() {
    #[cfg(target_os = "linux")]
    // SAFETY: prctl with integer arguments.
    unsafe {
        libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL)
    };
    #[cfg(target_os = "macos")]
    // SAFETY: only system calls, on this process and on ones forked here.
    unsafe {
        let (parent, own) = (libc::getppid(), libc::getpid());
        let between = libc::fork();
        if between == 0 {
            // The one between ends at once, so the program run here never has a child it did not
            // start.
            if libc::fork() == 0 {
                kill_when_ended(parent, own);
            }
            libc::_exit(0);
        }
        while between > 0
            && libc::waitpid(between, std::ptr::null_mut(), 0) < 0
            && *libc::__error() == libc::EINTR
        {}
    }
}

/// Kills `own` once `parent` has ended, or leaves once `own` has.
#[cfg(target_os = "macos")]
unsafe fn kill_when_ended(parent: libc::pid_t, own: libc::pid_t) -> ! {
    // Of its own group, so a signal to the program's does not end the watch, and holding nothing
    // open that a reader waits to see closed.
    libc::setpgid(0, 0);
    for fd in 0..libc::getdtablesize().min(65_536) {
        libc::close(fd);
    }
    let queue = libc::kqueue();
    for pid in [own, parent] {
        let mut change: libc::kevent = std::mem::zeroed();
        change.ident = pid as libc::uintptr_t;
        change.filter = libc::EVFILT_PROC;
        change.flags = libc::EV_ADD;
        change.fflags = libc::NOTE_EXIT;
        let none = std::ptr::null_mut();
        if libc::kevent(queue, &change, 1, none, 0, std::ptr::null()) < 0 {
            // It has ended already.
            if pid == parent {
                libc::kill(own, libc::SIGKILL);
            }
            libc::_exit(0);
        }
    }
    let mut ended: libc::kevent = std::mem::zeroed();
    while libc::kevent(queue, std::ptr::null(), 0, &mut ended, 1, std::ptr::null()) < 0
        && *libc::__error() == libc::EINTR
    {}
    if ended.ident == parent as libc::uintptr_t {
        libc::kill(own, libc::SIGKILL);
    }
    libc::_exit(0)
}

/// The kernel's name for this machine; `None` when it has none.
pub fn name() -> Option<String> {
    let mut buf = [0u8; 256];
    // SAFETY: the pointer and length are those of `buf`.
    if unsafe { libc::gethostname(buf.as_mut_ptr().cast(), buf.len()) } != 0 {
        return None;
    }
    let end = buf.iter().position(|b| *b == 0).unwrap_or(buf.len());
    let name = String::from_utf8_lossy(&buf[..end]).trim().to_string();
    (!name.is_empty()).then_some(name)
}

/// Swaps two paths in one step.
pub fn exchange(a: &Path, b: &Path) -> io::Result<()> {
    let c = |p: &Path| std::ffi::CString::new(p.as_os_str().as_encoded_bytes());
    let (a, b) = (c(a)?, c(b)?);
    #[cfg(target_os = "linux")]
    // SAFETY: both arguments are NUL-terminated strings that outlive the call.
    let rc = unsafe {
        libc::syscall(
            libc::SYS_renameat2,
            libc::AT_FDCWD,
            a.as_ptr(),
            libc::AT_FDCWD,
            b.as_ptr(),
            libc::RENAME_EXCHANGE,
        )
    };
    #[cfg(target_os = "macos")]
    // SAFETY: as above.
    let rc = unsafe { libc::renamex_np(a.as_ptr(), b.as_ptr(), libc::RENAME_SWAP) };
    match rc {
        0 => Ok(()),
        _ => Err(io::Error::last_os_error()),
    }
}

/// A flag one thread raises and any other waits on with `poll`: readable from then on.
pub struct Raised(OwnedFd);

impl Raised {
    #[cfg(target_os = "linux")]
    pub fn new() -> io::Result<Raised> {
        // SAFETY: eventfd returns a fresh descriptor or -1.
        Ok(Raised(owned(unsafe {
            libc::eventfd(0, libc::EFD_CLOEXEC)
        })?))
    }

    #[cfg(target_os = "macos")]
    pub fn new() -> io::Result<Raised> {
        let raised = Raised(queue()?);
        raised.user(libc::EV_ADD, 0)?;
        Ok(raised)
    }

    #[cfg(target_os = "linux")]
    pub fn raise(&self) {
        let one = 1u64;
        // SAFETY: writes eight bytes from a local to an eventfd.
        unsafe { libc::write(self.0.as_raw_fd(), (&one as *const u64).cast(), 8) };
    }

    #[cfg(target_os = "macos")]
    pub fn raise(&self) {
        let _ = self.user(0, libc::NOTE_TRIGGER);
    }

    #[cfg(target_os = "macos")]
    fn user(&self, flags: u16, fflags: u32) -> io::Result<()> {
        change(&self.0, 1, libc::EVFILT_USER, flags, fflags)
    }
}

impl AsRawFd for Raised {
    fn as_raw_fd(&self) -> std::os::fd::RawFd {
        self.0.as_raw_fd()
    }
}

/// A descriptor `poll` reports readable once this process is sent `signal`, which then no longer
/// ends it.
#[cfg(target_os = "linux")]
pub fn on_signal(signal: libc::c_int) -> io::Result<OwnedFd> {
    // SAFETY: the set is initialised by sigemptyset before use; signalfd returns a fresh
    // descriptor or -1.
    unsafe {
        let mut set: libc::sigset_t = std::mem::zeroed();
        libc::sigemptyset(&mut set);
        libc::sigaddset(&mut set, signal);
        if libc::sigprocmask(libc::SIG_BLOCK, &set, std::ptr::null_mut()) != 0 {
            return Err(io::Error::last_os_error());
        }
        owned(libc::signalfd(-1, &set, libc::SFD_CLOEXEC))
    }
}

/// A descriptor `poll` reports readable once this process is sent `signal`, which then no longer
/// ends it.
#[cfg(target_os = "macos")]
pub fn on_signal(signal: libc::c_int) -> io::Result<OwnedFd> {
    let queue = queue()?;
    change(
        &queue,
        signal as usize,
        libc::EVFILT_SIGNAL,
        libc::EV_ADD,
        0,
    )?;
    // kqueue counts a signal that is ignored.
    // SAFETY: installs no handler of ours.
    if unsafe { libc::signal(signal, libc::SIG_IGN) } == libc::SIG_ERR {
        return Err(io::Error::last_os_error());
    }
    Ok(queue)
}

/// A file with no name, gone with its last descriptor. `name` is for whoever lists it.
#[cfg(target_os = "linux")]
pub fn unnamed_file(name: &std::ffi::CStr) -> io::Result<OwnedFd> {
    // SAFETY: a NUL-terminated name and flags; returns a new descriptor or -1.
    owned(unsafe { libc::memfd_create(name.as_ptr(), libc::MFD_CLOEXEC) })
}

/// A file with no name, gone with its last descriptor. `name` is for whoever lists it.
#[cfg(target_os = "macos")]
pub fn unnamed_file(name: &std::ffi::CStr) -> io::Result<OwnedFd> {
    let mut template = std::env::temp_dir().into_os_string().into_encoded_bytes();
    template.push(b'/');
    template.extend_from_slice(name.to_bytes());
    template.extend_from_slice(b".XXXXXX\0");
    // SAFETY: a NUL-terminated buffer mkstemp fills in place, unlinked under the name it made.
    unsafe {
        let fd = owned(libc::mkstemp(template.as_mut_ptr().cast()))?;
        let unlinked = libc::unlink(template.as_ptr().cast()) == 0;
        if unlinked && libc::fcntl(fd.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC) == 0 {
            return Ok(fd);
        }
        Err(io::Error::last_os_error())
    }
}

/// The process and user at the other end of a unix socket, as the kernel reports them.
#[cfg(target_os = "linux")]
pub fn peer(stream: &impl AsRawFd) -> (Option<i32>, Option<u32>) {
    // SAFETY: `ucred` is plain data, valid zeroed.
    let mut cred: libc::ucred = unsafe { std::mem::zeroed() };
    let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    // SAFETY: the pointer and length are those of `cred`.
    let known = unsafe {
        libc::getsockopt(
            stream.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            (&mut cred as *mut libc::ucred).cast(),
            &mut len,
        )
    } == 0;
    (known.then_some(cred.pid), known.then_some(cred.uid))
}

/// The process and user at the other end of a unix socket, as the kernel reports them.
#[cfg(target_os = "macos")]
pub fn peer(stream: &impl AsRawFd) -> (Option<i32>, Option<u32>) {
    let mut pid: libc::pid_t = 0;
    let mut len = std::mem::size_of::<libc::pid_t>() as libc::socklen_t;
    // SAFETY: the pointer and length are those of `pid`.
    let known = unsafe {
        libc::getsockopt(
            stream.as_raw_fd(),
            libc::SOL_LOCAL,
            libc::LOCAL_PEERPID,
            (&mut pid as *mut libc::pid_t).cast(),
            &mut len,
        )
    } == 0;
    let (mut uid, mut gid) = (0, 0);
    // SAFETY: writes two integers this frame owns.
    let named = unsafe { libc::getpeereid(stream.as_raw_fd(), &mut uid, &mut gid) } == 0;
    (known.then_some(pid), named.then_some(uid))
}

/// Where a user's services keep their sockets, whatever this process's environment says of it:
/// every caller of one operator must land on the one folder. macOS has none of its own.
pub fn runtime_dir(uid: u32) -> std::path::PathBuf {
    #[cfg(not(target_os = "macos"))]
    let dir = std::path::Path::new(crate::paths::RUN_USER).join(uid.to_string());
    #[cfg(target_os = "macos")]
    let dir = {
        let _ = uid;
        std::env::home_dir().unwrap_or_default().join(".local/run")
    };
    dir
}

/// The address `$NOTIFY_SOCKET` names. A leading `@` is Linux's abstract namespace, refused
/// where there is none.
pub fn notify_address(socket: &str) -> io::Result<std::os::unix::net::SocketAddr> {
    use std::os::unix::net::SocketAddr;
    match socket.strip_prefix('@') {
        #[cfg(target_os = "linux")]
        Some(name) => {
            use std::os::linux::net::SocketAddrExt;
            SocketAddr::from_abstract_name(name.as_bytes())
        }
        #[cfg(not(target_os = "linux"))]
        Some(_) => Err(io::ErrorKind::Unsupported.into()),
        None => SocketAddr::from_pathname(socket),
    }
}

/// A socket that neither blocks nor passes to a child.
pub fn quiet_socket(
    domain: libc::c_int,
    kind: libc::c_int,
    protocol: libc::c_int,
) -> io::Result<OwnedFd> {
    #[cfg(target_os = "linux")]
    let kind = kind | libc::SOCK_NONBLOCK | libc::SOCK_CLOEXEC;
    // SAFETY: socket returns a new descriptor or -1.
    let socket = owned(unsafe { libc::socket(domain, kind, protocol) })?;
    #[cfg(target_os = "macos")]
    // SAFETY: sets flags on a descriptor this frame owns.
    unsafe {
        let fd = socket.as_raw_fd();
        if libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) < 0
            || libc::fcntl(fd, libc::F_SETFL, libc::O_NONBLOCK) < 0
        {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(socket)
}

/// A socket that reads once, without blocking, for each change of an address or a route.
#[cfg(target_os = "macos")]
pub fn address_changes() -> io::Result<OwnedFd> {
    quiet_socket(libc::PF_ROUTE, libc::SOCK_RAW, 0)
}

fn owned(fd: libc::c_int) -> io::Result<OwnedFd> {
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: a fresh descriptor that nothing else owns.
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

#[cfg(target_os = "macos")]
fn queue() -> io::Result<OwnedFd> {
    // SAFETY: kqueue takes nothing.
    let queue = owned(unsafe { libc::kqueue() })?;
    // SAFETY: sets a flag on a descriptor this frame owns.
    match unsafe { libc::fcntl(queue.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC) } {
        -1 => Err(io::Error::last_os_error()),
        _ => Ok(queue),
    }
}

#[cfg(target_os = "macos")]
fn change(kq: &OwnedFd, ident: usize, filter: i16, flags: u16, fflags: u32) -> io::Result<()> {
    // SAFETY: an all-zero kevent is valid; the fields kqueue reads are set below.
    let mut ev: libc::kevent = unsafe { std::mem::zeroed() };
    ev.ident = ident;
    ev.filter = filter;
    ev.flags = flags;
    ev.fflags = fflags;
    let none = std::ptr::null_mut();
    // SAFETY: one valid change and no event list.
    match unsafe { libc::kevent(kq.as_raw_fd(), &ev, 1, none, 0, std::ptr::null()) } {
        -1 => Err(io::Error::last_os_error()),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Seek, Write};

    fn readable(fd: &impl AsRawFd) -> bool {
        let mut p = libc::pollfd {
            fd: fd.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: one pollfd for the length of the call.
        unsafe { libc::poll(&mut p, 1, 50) > 0 }
    }

    #[test_id(txvn6u2)]
    #[test]
    fn a_flag_is_quiet_until_raised_and_stays_raised() {
        let flag = Raised::new().unwrap();
        assert!(!readable(&flag));
        flag.raise();
        assert!(readable(&flag) && readable(&flag));
    }

    #[test_id(ten4h10)]
    #[test]
    fn a_signal_is_heard_and_does_not_end_the_process() {
        let heard = on_signal(libc::SIGWINCH).unwrap();
        assert!(!readable(&heard));
        // A signalfd hears its own thread, and the test harness's others would take the signal; a
        // kqueue hears only what is sent to the process.
        // SAFETY: sends a signal this thread, or on a Mac this process, now holds.
        #[cfg(target_os = "linux")]
        unsafe {
            libc::raise(libc::SIGWINCH)
        };
        #[cfg(target_os = "macos")]
        unsafe {
            libc::kill(libc::getpid(), libc::SIGWINCH)
        };
        assert!(readable(&heard));
    }

    #[test_id(tzg44jc)]
    #[test]
    fn the_peer_of_a_socket_is_named() {
        let (a, _b) = std::os::unix::net::UnixStream::pair().unwrap();
        // SAFETY: getuid takes nothing.
        let me = (std::process::id() as i32, unsafe { libc::getuid() });
        assert_eq!(peer(&a), (Some(me.0), Some(me.1)));
    }

    #[test_id(tl92n3r)]
    #[test]
    fn an_unnamed_file_keeps_what_is_written() {
        let mut f = std::fs::File::from(unnamed_file(c"host-test").unwrap());
        f.write_all(b"kept").unwrap();
        f.rewind().unwrap();
        let mut back = String::new();
        f.read_to_string(&mut back).unwrap();
        assert_eq!(back, "kept");
    }

    #[test_id(twu8fhl)]
    #[test]
    fn two_directories_trade_places() {
        let d = testkit::TempDir::new("host-exchange");
        for (name, holds) in [("a", "one"), ("b", "two")] {
            std::fs::create_dir_all(d.join(name)).unwrap();
            std::fs::write(d.join(name).join("f"), holds).unwrap();
        }
        exchange(&d.join("a"), &d.join("b")).unwrap();
        let now = std::fs::read_to_string(d.join("a/f")).unwrap();
        assert_eq!(now, "two");
    }
}
