//! Test helpers a provider's tests share with Spira's own. Contract: README.md.

mod events;
mod wait;
/// What testkit builds on; not part of the package's interface.
#[doc(hidden)]
pub mod shared {
    pub use crate::git_with;
    pub use crate::wait::{pidfd, readable};
}
pub use wait::{await_file, Deadline, Signal};

use std::ffi::OsStr;
use std::ops::Deref;
use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

/// A fresh scratch directory under the system temp dir, removed with everything under it
/// when dropped, including when a failing test unwinds.
#[derive(Debug)]
pub struct TempDir(PathBuf);

impl TempDir {
    /// `<temp_dir>/<tag>-<pid>-<n>-<nanos>`, created empty, its path canonical. The directory is
    /// claimed with a non-recursive `mkdir` and a taken name is skipped, so two processes that
    /// share a `/tmp` (containers each have their own pids) never share a directory or delete
    /// each other's on drop.
    pub fn new(tag: &str) -> TempDir {
        TempDir::new_in(&std::env::temp_dir(), tag)
    }

    /// [`TempDir::new`] under `root`, for a test that needs a particular filesystem.
    pub fn new_in(root: &Path, tag: &str) -> TempDir {
        static N: AtomicUsize = AtomicUsize::new(0);
        loop {
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.subsec_nanos());
            let d = root.join(format!(
                "{tag}-{}-{}-{nanos}",
                std::process::id(),
                N.fetch_add(1, Ordering::Relaxed)
            ));
            match std::fs::create_dir(&d) {
                Ok(()) => return TempDir(d.canonicalize().unwrap_or(d)),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => panic!("mkdir {}: {e}", d.display()),
            }
        }
    }

    /// The directory. It lives exactly as long as this value.
    pub fn path(&self) -> &Path {
        &self.0
    }

    /// The directory `rel` under this one, and every directory above it, created.
    pub fn mkdir(&self, rel: &str) -> PathBuf {
        let dir = self.0.join(rel);
        std::fs::create_dir_all(&dir).unwrap_or_else(|e| panic!("mkdir {}: {e}", dir.display()));
        dir
    }
}

impl Deref for TempDir {
    type Target = Path;
    fn deref(&self) -> &Path {
        &self.0
    }
}

impl AsRef<Path> for TempDir {
    fn as_ref(&self) -> &Path {
        &self.0
    }
}

impl AsRef<OsStr> for TempDir {
    fn as_ref(&self) -> &OsStr {
        self.0.as_os_str()
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Runs `git -C dir args` with a fixed identity; panics on failure. Returns trimmed stdout.
pub fn git(dir: &Path, args: &[&str]) -> String {
    git_with(dir, args, &[])
}

#[allow(
    clippy::disallowed_methods,
    reason = "test scaffolding: no scheduler task starts it"
)]
#[doc(hidden)]
pub fn git_with(dir: &Path, args: &[&str], envs: &[(&str, String)]) -> String {
    let o = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.name=t", "-c", "user.email=t@t"])
        .args(args)
        .envs(envs.iter().map(|(k, v)| (k, v)))
        .output()
        .expect("spawn git");
    assert!(
        o.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&o.stderr)
    );
    String::from_utf8_lossy(&o.stdout).trim().to_string()
}

/// A spawned test fixture process, killed when this value is dropped, including when a failing
/// test unwinds. The child leads its own process group and `Drop` kills the whole group, so a
/// fixture that backgrounds a grandchild leaves nothing behind. Killing is idempotent: after the
/// child has exited it is a no-op, never a signal to a reused pid.
#[derive(Debug)]
pub struct ChildGuard(std::process::Child);

impl ChildGuard {
    /// Spawn `cmd` as the leader of a fresh process group and hold it in a guard.
    /// Panics if the spawn itself fails — this is test scaffolding, and a fixture that
    /// cannot start must fail the test that needed it, the same contract `write_exe` keeps.
    pub fn spawn(cmd: &mut Command) -> ChildGuard {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
        #[allow(
            clippy::disallowed_methods,
            reason = "test scaffolding: no scheduler task starts it"
        )]
        let child = cmd.spawn().unwrap_or_else(|e| panic!("spawn {cmd:?}: {e}"));
        ChildGuard(child)
    }

    /// The piped stdout and stderr, for a test that reads them while the child runs.
    pub fn pipes(
        &mut self,
    ) -> (
        Option<std::process::ChildStdout>,
        Option<std::process::ChildStderr>,
    ) {
        (self.0.stdout.take(), self.0.stderr.take())
    }

    /// The child's pid (also its process group id, since it leads its own group).
    pub fn id(&self) -> u32 {
        self.0.id()
    }

    /// Waits for the child to exit on its own.
    pub fn wait(&mut self) -> std::process::ExitStatus {
        self.0.wait().expect("wait on the child")
    }

    /// Kill the process group and wait for the leader to exit. Safe to call more than
    /// once — `Drop` calls it again as a backstop — and safe to call after the child has
    /// already exited on its own.
    pub fn kill(&mut self) {
        if matches!(self.0.try_wait(), Ok(Some(_))) {
            return;
        }
        // SAFETY: a plain signal(2) by pid. The negative pid form targets every process in
        // the group this child leads (it was spawned with process_group(0)), not just it.
        let kill = || unsafe { libc::kill(-(self.0.id() as i32), libc::SIGKILL) } == 0;
        // A Mac signals the members one after another and misses one being forked meanwhile.
        let mut again = if cfg!(target_os = "macos") { 200 } else { 0 };
        while kill() && again > 0 {
            again -= 1;
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        let _ = self.0.wait();
    }
}

impl Drop for ChildGuard {
    fn drop(&mut self) {
        self.kill();
    }
}

/// This thread's `errno`, for a forked child, which may not allocate.
unsafe fn errno() -> libc::c_int {
    #[cfg(target_os = "linux")]
    return *libc::__errno_location();
    #[cfg(not(target_os = "linux"))]
    *libc::__error()
}

/// Write `body` to `path` as an executable (mode 0755) that a test will then exec, without this
/// process ever holding a write descriptor on it. A forked child opens and writes the file, so no
/// fork by another test thread can carry a copy of the descriptor into an exec'd child.
pub fn write_exe(path: impl AsRef<Path>, body: &str) {
    use std::os::unix::ffi::OsStrExt;
    let path = path.as_ref();
    let c_path = std::ffi::CString::new(path.as_os_str().as_bytes())
        .unwrap_or_else(|_| panic!("a path without NUL: {}", path.display()));
    let body = body.as_bytes();
    // SAFETY: the child calls only open, write, close and _exit, which are async-signal-safe, on
    // buffers that were built before the fork.
    let pid = unsafe { libc::fork() };
    assert!(pid >= 0, "fork: {}", std::io::Error::last_os_error());
    if pid == 0 {
        // SAFETY: as above.
        unsafe {
            let fd = libc::open(
                c_path.as_ptr(),
                libc::O_WRONLY | libc::O_CREAT | libc::O_TRUNC | libc::O_CLOEXEC,
                0o755 as libc::c_uint,
            );
            let mut done = 0;
            while fd >= 0 && done < body.len() {
                let n = libc::write(fd, body[done..].as_ptr().cast(), body.len() - done);
                if n <= 0 && errno() != libc::EINTR {
                    break;
                }
                if n > 0 {
                    done += n as usize;
                }
            }
            let ok = fd >= 0 && done == body.len() && libc::fchmod(fd, 0o755) == 0;
            if fd >= 0 {
                libc::close(fd);
            }
            libc::_exit(if ok { 0 } else { 1 });
        }
    }
    let mut status = 0;
    // SAFETY: waits for the child forked above.
    while unsafe { libc::waitpid(pid, &mut status, 0) } < 0 {
        let e = std::io::Error::last_os_error();
        assert_eq!(e.kind(), std::io::ErrorKind::Interrupted, "waitpid: {e}");
    }
    assert!(
        libc::WIFEXITED(status) && libc::WEXITSTATUS(status) == 0,
        "could not write {}",
        path.display()
    );
    std::fs::set_permissions(path, std::os::unix::fs::PermissionsExt::from_mode(0o755))
        .unwrap_or_else(|e| panic!("chmod 755 {}: {e}", path.display()));
}

/// [`write_exe`] for a script the code under test gives a few seconds to answer. A Mac inspects a
/// new program before it first runs, one at a time for the whole machine, so among other tests' new
/// programs a first run can start after the limit has passed. There the script is run once here,
/// where it does nothing but leave.
pub fn write_exe_answering(path: impl AsRef<Path>, body: &str) {
    let path = path.as_ref();
    let (interpreter, rest) = body.split_once('\n').expect("a script of several lines");
    assert!(
        interpreter.starts_with("#!") && interpreter.ends_with("sh"),
        "a shell script: {interpreter}"
    );
    write_exe(
        path,
        &format!("{interpreter}\n[ -z \"${{INSPECTED_ONLY:-}}\" ] || exit 0\n{rest}"),
    );
    if cfg!(target_os = "macos") {
        // This crate names no workspace crate, so it cannot count the start.
        #[allow(clippy::disallowed_methods)]
        let ran = std::process::Command::new(path)
            .env("INSPECTED_ONLY", "1")
            .status()
            .unwrap_or_else(|e| panic!("run {}: {e}", path.display()));
        assert!(ran.success(), "{}: {ran}", path.display());
    }
}

static ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

thread_local! {
    static ENV_HELD: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static ENV_READ_HELD: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Process environment edits for one test, serialized across every test thread in the
/// binary and undone on drop, including when the test panics.
#[must_use]
pub struct EnvGuard {
    _lock: std::sync::MutexGuard<'static, ()>,
    saved: Vec<(String, Option<std::ffi::OsString>)>,
}

/// Hold the environment lock, then set (`Some`) or unset (`None`) each key.
pub fn env(edits: &[(&str, Option<&str>)]) -> EnvGuard {
    let lock = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    ENV_HELD.with(|h| h.set(true));
    let mut saved = Vec::new();
    for (k, v) in edits {
        saved.push((k.to_string(), std::env::var_os(k)));
        match v {
            Some(v) => std::env::set_var(k, v),
            None => std::env::remove_var(k),
        }
    }
    EnvGuard { _lock: lock, saved }
}

impl Drop for EnvGuard {
    fn drop(&mut self) {
        for (k, v) in self.saved.drain(..).rev() {
            match v {
                Some(v) => std::env::set_var(&k, v),
                None => std::env::remove_var(&k),
            }
        }
        ENV_HELD.with(|h| h.set(false));
    }
}

/// Held by a test that READS the environment without editing it, so no [`env`] edit lands
/// under it. Reentrant: a no-op on a thread already holding an [`EnvGuard`] or an
/// [`EnvReadGuard`].
pub fn env_read() -> EnvReadGuard {
    if ENV_HELD.with(|h| h.get()) || ENV_READ_HELD.with(|h| h.get()) {
        return EnvReadGuard(None);
    }
    let lock = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    ENV_READ_HELD.with(|h| h.set(true));
    EnvReadGuard(Some(lock))
}

/// What [`env_read`] returns. Only the outermost one on a thread holds the lock, so it must
/// outlive the ones nested in it.
#[must_use]
pub struct EnvReadGuard(Option<std::sync::MutexGuard<'static, ()>>);

impl Drop for EnvReadGuard {
    fn drop(&mut self) {
        if self.0.is_some() {
            ENV_READ_HELD.with(|h| h.set(false));
        }
    }
}

fn run_time_var(var: &str) -> PathBuf {
    match std::env::var_os(var) {
        Some(v) if !v.is_empty() => PathBuf::from(v),
        _ => panic!("{var} is not set: this test reads its crate's tree at run time — run it under cargo test or cargo nextest"),
    }
}

/// The directory of the crate under test, read from `CARGO_MANIFEST_DIR` at run time —
/// never `env!`, which bakes the compiling tree's path into the test binary.
pub fn manifest_dir() -> PathBuf {
    run_time_var("CARGO_MANIFEST_DIR")
}

/// Whether `pid` is a process that has not died. A zombie has.
pub fn alive(pid: u32) -> bool {
    wait::pidfd(pid).is_some_and(|fd| !wait::readable([fd.as_raw_fd()], Duration::ZERO)[0])
}

/// Waits for `pid`, a child of this process or not, to die; false if it outlives 30 s.
pub fn gone(pid: u32) -> bool {
    gone_in(pid, Duration::from_secs(30))
}

/// [`gone`] with its own deadline.
pub fn gone_in(pid: u32, within: Duration) -> bool {
    wait::pidfd(pid).is_none_or(|fd| wait::readable([fd.as_raw_fd()], within)[0])
}
