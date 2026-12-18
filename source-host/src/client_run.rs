//! One container client run, ended at its bound whatever still holds its output: the client and
//! everything under it are killed, and the pipes are closed, so a process that had already
//! detached from it costs no thread and no descriptor.

use std::io::Read;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::net::UnixStream;
use std::process::Stdio;
use std::time::{Duration, Instant};

use crate::read::Failed;

fn pidfd(pid: u32) -> std::io::Result<OwnedFd> {
    // SAFETY: pidfd_open takes a pid and flags and returns a descriptor or -1.
    let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid as libc::pid_t, 0) };
    if fd < 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: the descriptor was just opened and nothing else owns it.
    Ok(unsafe { OwnedFd::from_raw_fd(fd as RawFd) })
}

/// Reads what `pipe` has, and closes it at its end.
fn drain(pipe: &mut Option<impl Read>, ready: bool, into: &mut Vec<u8>) {
    if !ready {
        return;
    }
    let mut chunk = [0u8; 4096];
    match pipe.as_mut().map(|p| p.read(&mut chunk)) {
        Some(Ok(n)) if n > 0 => into.extend_from_slice(&chunk[..n]),
        Some(Err(e)) if e.kind() == std::io::ErrorKind::Interrupted => {}
        _ => *pipe = None,
    }
}

/// What `program` printed when it exited zero, or how it failed. It is cut off at `bound` when it
/// is still running then, or exited zero and something still holds its output. A byte arriving on
/// `cut_by` ends one run the same way, and the cut then reports `bound` as its length.
pub fn run(
    program: &str,
    args: &[&str],
    scrub: &[&str],
    bound: Duration,
    cut_by: Option<&UnixStream>,
) -> Result<String, Failed> {
    let began = Instant::now();
    let unrun = |e: std::io::Error| Failed::Said(format!("{program}: {e}"));
    let mut cmd = spira_config::bounded::bounded_for(program, "0"); // the bound is kept here
    for k in scrub {
        cmd.env_remove(k);
    }
    let mut child = cmd
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(unrun)?;
    let (mut out, mut err) = (child.stdout.take(), child.stderr.take());
    let (mut said, mut complained) = (vec![], vec![]);
    let mut exit = match pidfd(child.id()) {
        Ok(fd) => Some(fd),
        Err(e) => {
            child.kill_tree();
            let _ = child.wait();
            return Err(unrun(e));
        }
    };
    let mut cut = false;
    let mut released = false;
    while exit.is_some() || out.is_some() || err.is_some() {
        let left = bound.saturating_sub(began.elapsed());
        if left.is_zero() {
            cut = true;
            break;
        }
        let watched = |fd: Option<RawFd>| libc::pollfd {
            fd: fd.unwrap_or(-1),
            events: libc::POLLIN,
            revents: 0,
        };
        let mut fds = [
            watched(exit.as_ref().map(AsRawFd::as_raw_fd)),
            watched(out.as_ref().map(AsRawFd::as_raw_fd)),
            watched(err.as_ref().map(AsRawFd::as_raw_fd)),
            watched(cut_by.map(AsRawFd::as_raw_fd)),
        ];
        let ms = left.as_millis().saturating_add(1).min(i32::MAX as u128) as i32;
        // SAFETY: `fds` is an array of the length given; a negative descriptor is ignored.
        let n = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, ms) };
        if n < 0 {
            let e = std::io::Error::last_os_error();
            if e.kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            child.kill_tree();
            drop((out, err));
            let _ = child.wait();
            return Err(unrun(e));
        }
        if fds[3].revents != 0 {
            let mut byte = [0u8; 1];
            if cut_by.is_some_and(|mut c| matches!(c.read(&mut byte), Ok(1))) {
                cut = true;
                released = true;
                break;
            }
        }
        if fds[0].revents != 0 {
            exit = None;
        }
        drain(&mut out, fds[1].revents != 0, &mut said);
        drain(&mut err, fds[2].revents != 0, &mut complained);
    }
    // A client that had already exited of itself is judged by its status, held pipe or not.
    let running = cut && exit.is_some();
    if cut {
        // Before the reap, while the pid is still the client's.
        child.kill_tree();
    }
    // Before the wait: a client SIGKILL cannot end holds this thread, but no pipe.
    drop((out, err));
    let status = child.wait().map_err(unrun)?;
    if running || (cut && status.success()) {
        let ran = if released { bound } else { began.elapsed() };
        return Err(Failed::Cut {
            ms: ran.as_millis() as u64,
        });
    }
    if !status.success() {
        return Err(Failed::Said(format!(
            "{program} {} exited {status}: {}",
            args.join(" "),
            String::from_utf8_lossy(&complained).trim()
        )));
    }
    String::from_utf8(said).map_err(|e| Failed::Said(format!("{program}: {e}")))
}
