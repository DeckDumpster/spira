//! `dwarf --bound-run <ms> <command>`, the session's shell prefix: it runs a shell-tool command as
//! a child subreaper, so whatever the command detaches stays below it, and ends all of that when
//! the client ends the command at its time limit or when the command has been still too long.

use std::io::{Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt as _;
use std::os::unix::net::UnixStream;
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use spira_config::bounded::Counted as _;
use spira_config::compile_clock;

use crate::session::{descendants, local_age_secs, sleeping, tree_moved, Proc};

pub const FLAG: &str = "--bound-run";

/// A directory holding the fifos `tick` and `done`: a window ends when a byte is read from `tick`
/// and not when the silence bound elapses, and each scan is answered with a byte on `done`.
pub const TICKS_ENV: &str = "DWARF_BOUND_TICKS";

struct Ticks {
    tick: std::fs::File,
    done: std::fs::File,
}

impl Ticks {
    fn from_env() -> Option<Ticks> {
        let dir = PathBuf::from(std::env::var_os(TICKS_ENV)?);
        let open = |name: &str| {
            std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .custom_flags(libc::O_NONBLOCK)
                .open(dir.join(name))
                .ok()
        };
        Some(Ticks {
            tick: open("tick")?,
            done: open("done")?,
        })
    }

    fn take(&mut self) {
        let _ = self.tick.read(&mut [0u8; 1]);
    }

    fn answer(&mut self) {
        let _ = self.done.write(b"x");
    }
}

/// The client ends every shell-tool command line with this; hooks and MCP servers, which the
/// prefix also wraps, do not carry it and run as they would have.
const SHELL_TOOL_MARK: &str = "pwd -P >| ";

/// Exit code of a command ended at the silence bound (`timeout`'s).
const SILENT_EXIT: i32 = 124;

/// How long the client's own signal is awaited after it took the shell first.
const SIGNAL_GRACE: Duration = Duration::from_millis(200);

/// A killed process that will not die (another user's) is left after this.
const REAP_LIMIT: Duration = Duration::from_secs(5);

/// The threshold a `still_secs` that is no positive number stands for: the shipped one.
const SHIPPED_STILL_SECS: u64 = 900;

/// The silence bound in force for the heimdall threshold `still_secs`. A command is ended once a
/// whole window of this length passes with nothing moving, so at most two of them after its last
/// movement: two fifths keeps that before the alarm.
pub fn silence_bound(still_secs: &str) -> Duration {
    let still = still_secs
        .trim()
        .parse::<u64>()
        .ok()
        .filter(|s| *s > 0)
        .unwrap_or(SHIPPED_STILL_SECS);
    Duration::from_millis(still.saturating_mul(400))
}

fn is_compiler(program: &str) -> bool {
    matches!(
        Path::new(program).file_name().and_then(|n| n.to_str()),
        Some("rustc" | "rustdoc" | "clippy-driver")
    )
}

/// Whether `p` is a compile in progress: a compiler that used CPU since the last window (`busy`),
/// or an `sccache` client of one, which idles while the shared server does the work.
fn compiles(p: &Proc, busy: &dyn Fn(&Proc) -> bool) -> bool {
    let mut words = p.argv.split(' ');
    let program = words.next().unwrap_or_default();
    if Path::new(program)
        .file_name()
        .is_some_and(|n| n == "sccache")
    {
        return words.next().is_some_and(is_compiler);
    }
    is_compiler(program) && busy(p)
}

/// Whether the command moved during a window, or is in a wait that does not count as still.
/// The age reading truncates both ends, so it can be a whole second high: hence the slack.
fn stirred(
    before: &[Proc],
    now: &[Proc],
    age_secs: &dyn Fn(&Proc) -> Option<i64>,
    busy: &dyn Fn(&Proc) -> bool,
    marked_compile: bool,
) -> bool {
    marked_compile
        || tree_moved(before, now)
        || now.iter().any(|p| compiles(p, busy))
        || sleeping(now, age_secs, 1)
}

/// Whether `pid` has begun to exit. Its `io` is unreadable from then on, so a window reads it as
/// still; the pidfd says so only once it has finished.
fn exiting(pid: u32) -> bool {
    spira_config::proc_table::info(pid).is_some_and(|i| i.exiting)
}

/// The CPU ticks each compiler in `tree` has used.
fn compiler_cpu(tree: &[Proc]) -> Vec<(u32, u64)> {
    tree.iter()
        .filter(|p| is_compiler(p.argv.split(' ').next().unwrap_or_default()))
        .filter_map(|p| Some((p.pid, spira_config::proc_table::cpu_ticks(p.pid)?)))
        .collect()
}

fn shell() -> String {
    ["CLAUDE_CODE_SHELL", "SHELL"]
        .iter()
        .filter_map(|k| std::env::var(k).ok())
        .find(|s| {
            matches!(
                Path::new(s).file_name().and_then(|n| n.to_str()),
                Some("bash" | "zsh")
            )
        })
        .unwrap_or_else(|| "bash".to_string())
}

/// The compile marks this command's toolchain writes: the session's, or a directory of its own
/// when the session has none.
struct Marks {
    dir: PathBuf,
    own: bool,
}

impl Marks {
    fn new() -> Self {
        if let Some(dir) = std::env::var_os(compile_clock::DIR_ENV) {
            return Marks {
                dir: dir.into(),
                own: false,
            };
        }
        let dir = std::env::temp_dir().join(format!("dwarf-bound-{}", std::process::id()));
        let own = std::fs::create_dir_all(&dir).is_ok();
        Marks { dir, own }
    }

    fn compiling(&self, tree: &[Proc]) -> bool {
        compile_clock::any_running(&self.dir, &|pid| {
            tree.iter().find(|p| p.pid == pid).map(|p| p.start)
        })
    }
}

impl Drop for Marks {
    fn drop(&mut self) {
        if self.own {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }
}

/// A pipe that becomes readable when one of `signals` arrives.
fn signal_pipe(signals: &[libc::c_int]) -> std::io::Result<UnixStream> {
    let (read, write) = UnixStream::pair()?;
    read.set_nonblocking(true)?;
    for &s in signals {
        signal_hook::low_level::pipe::register(s, write.try_clone()?)?;
    }
    Ok(read)
}

/// Waits for any of `fds` to be readable, until `deadline`; which of them are.
fn wait_readable<const N: usize>(fds: [i32; N], deadline: Instant) -> [bool; N] {
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        let ms = left.as_micros().div_ceil(1000).min(i32::MAX as u128) as i32;
        let mut polled = fds.map(|fd| libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        });
        // SAFETY: the array is ours and its length is passed with it.
        let n = unsafe { libc::poll(polled.as_mut_ptr(), N as libc::nfds_t, ms) };
        if n > 0 || (n == 0 && Instant::now() >= deadline) {
            return polled.map(|p| p.revents != 0);
        }
    }
}

fn drain(mut pipe: &UnixStream) {
    let mut buf = [0u8; 64];
    while matches!(pipe.read(&mut buf), Ok(n) if n > 0) {}
}

fn signal(pid: u32, sig: libc::c_int) {
    if let Ok(pid @ 2..) = libc::pid_t::try_from(pid) {
        // SAFETY: kill takes two integers and touches no memory of ours.
        unsafe { libc::kill(pid, sig) };
    }
}

/// Every process `me` started, and all that those did. A subreaper's orphans are its children.
#[cfg(target_os = "linux")]
fn started_by(me: i32) -> Vec<Proc> {
    descendants(me)
}

/// Every process `me` started, and all that those did. launchd takes a Mac's orphans, which
/// still have whom they answer to.
#[cfg(target_os = "macos")]
fn started_by(me: i32) -> Vec<Proc> {
    use spira_provider_sdk::{answerable::answers_for, process};
    let mut out = descendants(me);
    let mut orphans: Vec<(u32, u32)> = process::all()
        .into_iter()
        .filter_map(|p| Some((p, answers_for(p)?)))
        .collect();
    loop {
        let known = |pid: u32, out: &[Proc]| pid == me as u32 || out.iter().any(|p| p.pid == pid);
        orphans.retain(|(p, _)| !known(*p, &out));
        let Some(at) = orphans.iter().position(|(_, by)| known(*by, &out)) else {
            return out;
        };
        let (pid, _) = orphans.swap_remove(at);
        out.extend(crate::session::read_proc(pid));
        out.extend(descendants(pid as i32));
    }
}

/// Ends every process below this one. All are stopped before any is killed, so none can start
/// another behind the walk; orphans come to us, the subreaper, to be reaped.
fn end_tree(children: &UnixStream) {
    let me = std::process::id() as i32;
    let limit = Instant::now() + REAP_LIMIT;
    loop {
        let mut stopped: Vec<u32> = Vec::new();
        loop {
            let new: Vec<u32> = started_by(me)
                .iter()
                .map(|p| p.pid)
                .filter(|p| !stopped.contains(p))
                .collect();
            if new.is_empty() {
                break;
            }
            new.iter().for_each(|&p| signal(p, libc::SIGSTOP));
            stopped.extend(new);
        }
        stopped.iter().for_each(|&p| signal(p, libc::SIGKILL));
        drain(children);
        loop {
            // SAFETY: a null status pointer is allowed.
            match unsafe { libc::waitpid(-1, std::ptr::null_mut(), libc::WNOHANG) } {
                0 => break,
                n if n > 0 => {}
                _ => return,
            }
        }
        if Instant::now() >= limit {
            eprintln!("dwarf: a process of this command did not die");
            return;
        }
        wait_readable([children.as_raw_fd()], limit);
    }
}

/// Runs `command` as the client's shell would, bounded; the exit code to leave with.
pub fn run(silence: Duration, command: &str) -> i32 {
    let mut cmd = Command::new(shell());
    cmd.arg("-c").arg(command);
    if !command.contains(SHELL_TOOL_MARK) {
        let e = cmd.exec();
        eprintln!("dwarf: cannot start the shell: {e}");
        return 127;
    }
    match contained(silence, cmd) {
        Ok(code) => code,
        Err(e) => {
            eprintln!("dwarf: cannot run the command under its bounds: {e}");
            127
        }
    }
}

fn contained(silence: Duration, mut cmd: Command) -> std::io::Result<i32> {
    // SAFETY: prctl with integer arguments.
    #[cfg(target_os = "linux")]
    if unsafe { libc::prctl(libc::PR_SET_CHILD_SUBREAPER, 1) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    #[cfg(target_os = "macos")]
    spira_provider_sdk::answerable::answer_for_self()?;
    let ended = signal_pipe(&[libc::SIGTERM, libc::SIGINT, libc::SIGHUP])?;
    let children = signal_pipe(&[libc::SIGCHLD])?;
    let marks = Marks::new();
    cmd.env(compile_clock::DIR_ENV, &marks.dir);
    let start = Instant::now();
    let mut child = cmd.counted().spawn()?;
    let pidfd = match spira_provider_sdk::host::exit_fd(child.id()) {
        Ok(fd) => fd,
        Err(e) => {
            end_tree(&children);
            return Err(e);
        }
    };

    // Nothing is printed: the client has already taken the output, and says "timed out" itself.
    let at_limit = || {
        end_tree(&children);
        128 + libc::SIGTERM
    };
    let mut seen: Vec<Proc> = Vec::new();
    let mut seen_cpu: Vec<(u32, u64)> = Vec::new();
    let mut ticks = Ticks::from_env();
    let mut deadline = start + silence;
    loop {
        let [exited, told] = match &ticks {
            None => wait_readable([pidfd.as_raw_fd(), ended.as_raw_fd()], deadline),
            Some(t) => {
                let never = Instant::now() + Duration::from_secs(86_400 * 365);
                let [exited, told, _] = wait_readable(
                    [pidfd.as_raw_fd(), ended.as_raw_fd(), t.tick.as_raw_fd()],
                    never,
                );
                [exited, told]
            }
        };
        if told {
            return Ok(at_limit());
        }
        if exited {
            let status = child.wait()?;
            // The client signals the whole tree: the shell can die before our own signal lands.
            // A shell that died of a signal of its own ended within its bounds.
            if status.signal().is_some()
                && wait_readable([ended.as_raw_fd()], Instant::now() + SIGNAL_GRACE)[0]
            {
                return Ok(at_limit());
            }
            return Ok(crate::util::exit_code(status));
        }
        if let Some(t) = &mut ticks {
            t.take();
        }
        let now = started_by(std::process::id() as i32);
        let age = |p: &Proc| local_age_secs(p);
        let cpu = compiler_cpu(&now);
        // A compiler first seen is new movement already.
        let busy = |p: &Proc| {
            let ticks = |v: &[(u32, u64)]| v.iter().find(|c| c.0 == p.pid).map(|c| c.1);
            ticks(&cpu) > ticks(&seen_cpu)
        };
        // Asked after the scan: a shell the scan could not read is exiting by now.
        if !stirred(&seen, &now, &age, &busy, marks.compiling(&now)) && !exiting(child.id()) {
            end_tree(&children);
            eprintln!(
                "dwarf: timed out: this command reached the silence bound after {}s (nothing started and nothing written for {:.1}s); every process it started was ended",
                start.elapsed().as_secs(),
                silence.as_secs_f64()
            );
            return Ok(SILENT_EXIT);
        }
        seen = now;
        seen_cpu = cpu;
        deadline = Instant::now() + silence;
        if let Some(t) = &mut ticks {
            t.answer();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn proc(pid: u32, wchar: u64, argv: &str) -> Proc {
        Proc {
            pid,
            start: u64::from(pid),
            wchar: Some(wchar),
            argv: argv.to_string(),
        }
    }

    #[test_id(txlde6u)]
    #[test]
    fn the_silence_bound_leaves_two_windows_before_the_heimdall_threshold() {
        for still in [1u64, 2, 120, 900, 86_400] {
            let b = silence_bound(&still.to_string());
            assert!(b * 2 < Duration::from_secs(still), "{still}: {b:?}");
        }
        for unusable in ["", "0", "15m"] {
            assert_eq!(
                silence_bound(unusable),
                silence_bound("900"),
                "{unusable:?}"
            );
        }
    }

    #[test_id(t32peaa)]
    #[test]
    fn a_shell_that_has_exited_and_is_not_yet_reaped_is_exiting() {
        assert!(!exiting(std::process::id()));
        let mut child = Command::new("true").spawn().unwrap();
        // SAFETY: the struct is ours; WNOWAIT leaves the child to be reaped.
        let waited = unsafe {
            let mut info: libc::siginfo_t = std::mem::zeroed();
            let flags = libc::WEXITED | libc::WNOWAIT;
            libc::waitid(libc::P_PID, child.id(), &mut info, flags)
        };
        assert_eq!(waited, 0);
        assert!(exiting(child.id()));
        child.wait().unwrap();
    }

    #[test_id(t48nqpn)]
    #[test]
    fn a_window_is_still_only_when_nothing_moved_and_no_wait_is_declared_or_compiling() {
        let before = [proc(1, 5, "cat")];
        let young = |_: &Proc| Some(3);
        let idle = |_: &Proc| false;
        let still = |now: &[Proc]| !stirred(&before, now, &young, &idle, false);
        assert!(still(&[proc(1, 5, "cat")]));
        assert!(!still(&[proc(1, 6, "cat")]), "it wrote");
        assert!(!still(&[proc(1, 5, "cat"), proc(2, 0, "sh")]), "it started");
        assert!(
            stirred(&before, &before, &young, &idle, true),
            "a marked compile"
        );
        let working = |_: &Proc| true;
        let one = |argv: &str, busy: &dyn Fn(&Proc) -> bool| {
            let p = [proc(1, 5, argv)];
            stirred(&p, &p, &young, busy, false)
        };
        assert!(one("nix/bin/rustc --crate-name a", &working));
        assert!(!one("rustc --crate-name a", &idle), "a hung compiler");
        assert!(one("sccache t/rustc -", &idle), "its server does the work");
        assert!(!one("sccache", &working), "an idle server of its own");
        assert!(one("sleep 9", &idle));
        assert!(!one("sleep 2", &idle), "a sleep past its seconds is still");
    }
}
