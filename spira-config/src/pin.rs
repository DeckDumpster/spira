//! A process that runs from a release holds a shared `flock` on `<release>/.pinned` for its
//! whole life; `release prune` keeps a release whose pin it cannot take exclusively. The kernel
//! drops the lock when the process dies, so there is no record to go stale.

use std::fs::{File, OpenOptions};
use std::io;
use std::os::fd::AsRawFd;
use std::path::Path;
use std::sync::Mutex;

pub const PIN_FILE: &str = ".pinned";

/// A shared lock on a release's pin file, held until dropped.
#[derive(Debug)]
pub struct Pin {
    file: File,
}

/// Opens the pin file read-only, which `flock` accepts: an installed release is a read-only tree.
/// A release built before the pin existed has none and cannot get one; that is `NotFound`.
fn open(release_dir: &Path) -> io::Result<File> {
    File::open(release_dir.join(PIN_FILE))
}

/// Makes the pin file a release carries; the build calls it before the tree is made read-only.
pub fn create(release_dir: &Path) -> io::Result<()> {
    OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .open(release_dir.join(PIN_FILE))
        .map(drop)
}

fn lock(file: &File, op: i32) -> io::Result<()> {
    if unsafe { libc::flock(file.as_raw_fd(), op) } == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

/// Takes a shared lock on `<release_dir>/.pinned`, creating the file when the directory is
/// writable; close-on-exec.
pub fn pin(release_dir: &Path) -> io::Result<Pin> {
    let file = match open(release_dir) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            create(release_dir).and_then(|()| open(release_dir))?
        }
        other => other?,
    };
    lock(&file, libc::LOCK_SH)?;
    Ok(Pin { file })
}

impl Pin {
    /// Lets the lock survive an `exec` of this process: the session it starts keeps the pin.
    pub fn inherit_on_exec(&self) -> io::Result<()> {
        let flags = unsafe { libc::fcntl(self.file.as_raw_fd(), libc::F_GETFD) };
        if flags < 0
            || unsafe {
                libc::fcntl(
                    self.file.as_raw_fd(),
                    libc::F_SETFD,
                    flags & !libc::FD_CLOEXEC,
                )
            } < 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }
}

/// True when some process holds a pin on `release_dir`: an exclusive non-blocking lock is refused.
/// An unreadable pin file is an error, never "unpinned".
pub fn pinned(release_dir: &Path) -> io::Result<bool> {
    let file = match open(release_dir) {
        Ok(f) => f,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e),
    };
    match lock(&file, libc::LOCK_EX | libc::LOCK_NB) {
        Ok(()) => Ok(false),
        Err(e) if e.raw_os_error() == Some(libc::EWOULDBLOCK) => Ok(true),
        Err(e) => Err(e),
    }
}

/// Pins `release_dir`, then replaces this process with `argv`, which keeps the pin for its life.
/// Returns only the error that stopped it.
pub fn exec_pinned(release_dir: &Path, argv: &[String]) -> io::Error {
    use std::os::unix::process::CommandExt;
    let Some((prog, args)) = argv.split_first() else {
        return io::Error::new(io::ErrorKind::InvalidInput, "no command to run");
    };
    let pin = match pin(release_dir).and_then(|p| p.inherit_on_exec().map(|()| p)) {
        Ok(p) => p,
        Err(e) => return e,
    };
    // batch-job: exec replaces this process; nothing waits on it
    let err = std::process::Command::new(prog).args(args).exec();
    drop(pin);
    err
}

static HELD: Mutex<Vec<(std::path::PathBuf, Pin)>> = Mutex::new(Vec::new());

/// Pins `release_dir` for the rest of this process's life; a second call on one directory is a no-op.
pub fn hold(release_dir: &Path) -> io::Result<()> {
    let mut held = HELD.lock().unwrap_or_else(|e| e.into_inner());
    if held.iter().any(|(d, _)| d == release_dir) {
        return Ok(());
    }
    held.push((release_dir.to_path_buf(), pin(release_dir)?));
    Ok(())
}

/// [`hold`], reporting a pin that cannot be taken (a release built before pins existed has no
/// pin file) instead of refusing: the process runs, and `release prune` may remove its release.
pub fn hold_or_warn(release_dir: &Path) {
    if let Err(e) = hold(release_dir) {
        eprintln!("spira: cannot pin release {}: {e}; `release prune` may remove it while this process runs", release_dir.display());
    }
}

/// [`hold_or_warn`] on `$SPIRA_RELEASE` when it is set.
pub fn hold_process_release() {
    if let Some(r) = std::env::var(crate::RELEASE_ENV)
        .ok()
        .filter(|v| !v.trim().is_empty())
    {
        hold_or_warn(Path::new(r.trim_end_matches('/')));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(tc4rjcr)]
    #[test]
    fn a_release_is_pinned_while_the_guard_lives_and_free_once_it_drops() {
        let t = testkit::TempDir::new("pin-guard");
        assert!(!pinned(t.path()).unwrap());
        let g = pin(t.path()).unwrap();
        assert!(pinned(t.path()).unwrap());
        drop(g);
        assert!(!pinned(t.path()).unwrap());
    }

    #[test_id(t8plus5)]
    #[test]
    fn two_pins_share_the_lock_and_the_release_stays_pinned_until_both_drop() {
        let t = testkit::TempDir::new("pin-two");
        let (a, b) = (pin(t.path()).unwrap(), pin(t.path()).unwrap());
        drop(a);
        assert!(pinned(t.path()).unwrap());
        drop(b);
        assert!(!pinned(t.path()).unwrap());
    }

    #[test_id(tnlw3j8)]
    #[test]
    fn a_process_that_inherits_the_pin_across_exec_keeps_the_release_pinned_while_it_runs() {
        use std::os::unix::process::CommandExt;
        use std::process::{Command, Stdio};
        let t = testkit::TempDir::new("pin-exec");
        let dir = t.path().to_path_buf();
        let mut cmd = Command::new("sh");
        cmd.args(["-c", "read line"]).stdin(Stdio::piped());
        let d = dir.clone();
        unsafe {
            cmd.pre_exec(move || {
                let p = pin(&d)?;
                p.inherit_on_exec()?;
                std::mem::forget(p);
                Ok(())
            });
        }
        let mut child = cmd.spawn().unwrap();
        assert!(pinned(&dir).unwrap());
        drop(child.stdin.take());
        child.wait().unwrap();
        assert!(!pinned(&dir).unwrap());
    }

    #[test_id(tp859xk)]
    #[test]
    fn a_process_started_with_a_release_in_its_environment_pins_it_for_its_life() {
        let t = testkit::TempDir::new("pin-process");
        create(t.path()).unwrap();
        let _env = testkit::env(&[(crate::RELEASE_ENV, t.path().to_str())]);
        assert!(!pinned(t.path()).unwrap());
        hold_process_release();
        hold_process_release();
        assert!(pinned(t.path()).unwrap());
    }
}
