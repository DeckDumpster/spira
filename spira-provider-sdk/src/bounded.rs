//! A subprocess that must answer within `CALL_TIMEOUT_SECS`: the program is the caller's direct
//! child and the deadline is enforced in the calling process, by a pidfd watchdog that kills the
//! child's whole process group. Exit codes are `timeout`'s: 124 deadline, 128+N signal, 127
//! missing program, 126 not executable, 125 unparseable deadline.
//! A real batch job is marked `// batch-job: <why>` at its call instead.

use std::ffi::OsStr;
use std::io;
use std::os::fd::{AsRawFd, OwnedFd};
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::Path;
use std::process::{
    Child, ChildStderr, ChildStdin, ChildStdout, Command, ExitStatus, Output, Stdio,
};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// One tally serves this spawn path and every other counted one.
pub use crate::tally::{
    count_start, counting, in_tally, started, take_untallied, tally, Counted, Tally, Untallied,
};

pub const CALL_TIMEOUT_SECS: &str = "5";

pub const EXIT_DEADLINE: i32 = 124;
const EXIT_BAD_DEADLINE: i32 = 125;
pub const EXIT_NOT_EXECUTABLE: i32 = 126;
pub const EXIT_NOT_FOUND: i32 = 127;

/// `timeout`, found on this process's own `PATH`: a command is otherwise looked up on the `PATH`
/// it is given, and not every host has one outside the pinned tools.
pub fn timeout() -> Command {
    use std::os::unix::process::CommandExt;
    const NAME: &str = "timeout";
    let path = std::env::var_os("PATH").unwrap_or_default();
    let mut found = std::env::split_paths(&path).map(|d| d.join(NAME));
    let mut c = Command::new(found.find(|p| p.is_file()).unwrap_or_else(|| NAME.into()));
    c.arg0(NAME);
    c
}

pub fn bounded(program: impl AsRef<OsStr>) -> Bounded {
    bounded_for(program, CALL_TIMEOUT_SECS)
}

/// [`bounded`] with a deadline of the caller's own, in `timeout`'s grammar: a decimal number with
/// an optional `s`, `m`, `h` or `d`; `0` is no deadline.
pub fn bounded_for(program: impl AsRef<OsStr>, secs: &str) -> Bounded {
    Bounded {
        cmd: Command::new(program),
        deadline: parse_deadline(secs),
        stdin: None,
        stdout: None,
        stderr: None,
        kill_tree: false,
        join_group: false,
        expire_when: None,
    }
}

fn parse_deadline(s: &str) -> Result<Option<Duration>, ()> {
    let (num, unit) = match s.char_indices().last() {
        Some((i, c @ ('s' | 'm' | 'h' | 'd'))) => (
            &s[..i],
            match c {
                's' => 1.0,
                'm' => 60.0,
                'h' => 3600.0,
                _ => 86400.0,
            },
        ),
        _ => (s, 1.0),
    };
    if num.is_empty() || !num.bytes().all(|b| b.is_ascii_digit() || b == b'.') {
        return Err(());
    }
    let secs: f64 = num.parse().map_err(|_| ())?;
    let d = Duration::try_from_secs_f64(secs * unit).map_err(|_| ())?;
    Ok((!d.is_zero()).then_some(d))
}

/// What a helper needs to run either a [`Bounded`] or a plain `Command` it was handed.
pub trait Runnable {
    fn output(&mut self) -> io::Result<Output>;
    fn status(&mut self) -> io::Result<ExitStatus>;
}

impl Runnable for Command {
    fn output(&mut self) -> io::Result<Output> {
        self.counted().output()
    }
    fn status(&mut self) -> io::Result<ExitStatus> {
        self.counted().status()
    }
}

impl Runnable for Bounded {
    fn output(&mut self) -> io::Result<Output> {
        Bounded::output(self)
    }
    fn status(&mut self) -> io::Result<ExitStatus> {
        Bounded::status(self)
    }
}

pub struct Bounded {
    cmd: Command,
    deadline: Result<Option<Duration>, ()>,
    stdin: Option<Stdio>,
    stdout: Option<Stdio>,
    stderr: Option<Stdio>,
    kill_tree: bool,
    join_group: bool,
    expire_when: Option<OwnedFd>,
}

impl Bounded {
    /// The deadline also falls as soon as `event` is readable. Without a deadline it is ignored.
    pub fn expire_when(&mut self, event: OwnedFd) -> &mut Self {
        self.expire_when = Some(event);
        self
    }

    /// At the deadline, SIGKILL every descendant of the child too, including those that left its
    /// process group; the group kill alone cannot reach them.
    pub fn kill_tree(&mut self) -> &mut Self {
        self.kill_tree = true;
        self
    }

    /// Leave the child in this process's group, so a signal to the group (a caller's deadline,
    /// Ctrl-C) and a terminal prompt reach it; the deadline then kills its descendant tree.
    pub fn join_group(&mut self) -> &mut Self {
        self.join_group = true;
        self.kill_tree = true;
        self
    }

    /// Replaces the deadline given at construction.
    pub fn deadline(&mut self, limit: Duration) -> &mut Self {
        self.deadline = Ok(Some(limit));
        self
    }

    pub fn arg(&mut self, arg: impl AsRef<OsStr>) -> &mut Self {
        self.cmd.arg(arg);
        self
    }

    pub fn args<I, S>(&mut self, args: I) -> &mut Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        self.cmd.args(args);
        self
    }

    pub fn env(&mut self, key: impl AsRef<OsStr>, val: impl AsRef<OsStr>) -> &mut Self {
        self.cmd.env(key, val);
        self
    }

    pub fn envs<I, K, V>(&mut self, vars: I) -> &mut Self
    where
        I: IntoIterator<Item = (K, V)>,
        K: AsRef<OsStr>,
        V: AsRef<OsStr>,
    {
        self.cmd.envs(vars);
        self
    }

    pub fn env_remove(&mut self, key: impl AsRef<OsStr>) -> &mut Self {
        self.cmd.env_remove(key);
        self
    }

    pub fn env_clear(&mut self) -> &mut Self {
        self.cmd.env_clear();
        self
    }

    pub fn current_dir(&mut self, dir: impl AsRef<Path>) -> &mut Self {
        self.cmd.current_dir(dir);
        self
    }

    pub fn stdin(&mut self, cfg: impl Into<Stdio>) -> &mut Self {
        self.stdin = Some(cfg.into());
        self
    }

    pub fn stdout(&mut self, cfg: impl Into<Stdio>) -> &mut Self {
        self.stdout = Some(cfg.into());
        self
    }

    pub fn stderr(&mut self, cfg: impl Into<Stdio>) -> &mut Self {
        self.stderr = Some(cfg.into());
        self
    }

    /// # Safety
    /// As [`CommandExt::pre_exec`].
    pub unsafe fn pre_exec<F>(&mut self, f: F) -> &mut Self
    where
        F: FnMut() -> io::Result<()> + Send + Sync + 'static,
    {
        unsafe { self.cmd.pre_exec(f) };
        self
    }

    pub fn get_program(&self) -> &OsStr {
        self.cmd.get_program()
    }

    pub fn get_args(&self) -> std::process::CommandArgs<'_> {
        self.cmd.get_args()
    }

    pub fn get_envs(&self) -> std::process::CommandEnvs<'_> {
        self.cmd.get_envs()
    }

    pub fn spawn(&mut self) -> io::Result<BoundedChild> {
        self.start(false)
    }

    pub fn output(&mut self) -> io::Result<Output> {
        match self.start(true) {
            Ok(child) => child.wait_with_output(),
            Err(e) => match refusal(&e, self.deadline.is_err()) {
                Some(status) => Ok(Output {
                    status,
                    stdout: Vec::new(),
                    stderr: Vec::new(),
                }),
                None => Err(e),
            },
        }
    }

    pub fn status(&mut self) -> io::Result<ExitStatus> {
        match self.start(false) {
            Ok(mut child) => child.wait(),
            Err(e) => refusal(&e, self.deadline.is_err()).ok_or(e),
        }
    }

    fn start(&mut self, capture: bool) -> io::Result<BoundedChild> {
        let deadline = self
            .deadline
            .map_err(|()| io::Error::new(io::ErrorKind::InvalidInput, "unparseable deadline"))?;
        let default = |cfg: Option<Stdio>, d: fn() -> Stdio| cfg.or_else(|| capture.then(d));
        if let Some(s) = default(self.stdin.take(), Stdio::null) {
            self.cmd.stdin(s);
        }
        if let Some(s) = default(self.stdout.take(), Stdio::piped) {
            self.cmd.stdout(s);
        }
        if let Some(s) = default(self.stderr.take(), Stdio::piped) {
            self.cmd.stderr(s);
        }
        if !self.join_group {
            self.cmd.process_group(0);
        }
        count_start(self.cmd.get_program());
        #[allow(
            clippy::disallowed_methods,
            reason = "bounded counts the start itself, above"
        )]
        let mut child = self.cmd.spawn()?;
        let expired = Arc::new(AtomicBool::new(false));
        if let Some(limit) = deadline {
            let how = (self.kill_tree, !self.join_group);
            let early = self.expire_when.take();
            if let Err(e) = watch(&child, limit, early, expired.clone(), how) {
                let _ = child.kill();
                let _ = child.wait();
                return Err(e);
            }
        }
        Ok(BoundedChild {
            stdin: child.stdin.take(),
            stdout: child.stdout.take(),
            stderr: child.stderr.take(),
            child,
            expired,
            own_group: !self.join_group,
        })
    }
}

/// The exit status `timeout` gave for a refusal to start, if this error is one.
fn refusal(e: &io::Error, bad_deadline: bool) -> Option<ExitStatus> {
    let code = if bad_deadline {
        EXIT_BAD_DEADLINE
    } else {
        match e.kind() {
            io::ErrorKind::NotFound => EXIT_NOT_FOUND,
            io::ErrorKind::PermissionDenied => EXIT_NOT_EXECUTABLE,
            _ => return None,
        }
    };
    Some(ExitStatus::from_raw(code << 8))
}

/// One watchdog thread per child: sleeps in `poll` on the child's exit, so it costs nothing
/// until the deadline, and kills the group if the child is still running then.
fn watch(
    child: &Child,
    limit: Duration,
    early: Option<OwnedFd>,
    expired: Arc<AtomicBool>,
    (tree, group): (bool, bool),
) -> io::Result<()> {
    let pid = child.id() as libc::pid_t;
    let ended = crate::exit_fd::exit_fd(child.id())?;
    let end = Instant::now() + limit;
    std::thread::Builder::new()
        .name("bounded-watchdog".into())
        .spawn(move || loop {
            let left = end.saturating_duration_since(Instant::now());
            let ms = left
                .as_millis()
                .saturating_add(u128::from(left.subsec_nanos() % 1_000_000 != 0));
            // A negative descriptor is one `poll` passes over.
            let early = early.as_ref().map_or(-1, |f| f.as_raw_fd());
            let mut p = [ended.as_raw_fd(), early].map(|fd| libc::pollfd {
                fd,
                events: libc::POLLIN,
                revents: 0,
            });
            let n = unsafe { libc::poll(p.as_mut_ptr(), 2, ms.min(i32::MAX as u128) as i32) };
            if p[0].revents != 0 {
                return;
            }
            if n < 0 && io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
                continue;
            }
            // Past the exit check, anything readable is `early`.
            if n != 0 || Instant::now() >= end {
                expired.store(true, Ordering::SeqCst);
                expire(pid, tree, group);
                return;
            }
        })?;
    Ok(())
}

// Descendants first: they are found through their parent, which the group kill takes away.
fn expire(pid: libc::pid_t, tree: bool, group: bool) {
    if tree {
        kill_descendants(pid as u32);
    }
    end(pid, group);
}

/// The child's group when it leads one; itself when it shares the caller's.
fn end(pid: libc::pid_t, group: bool) {
    if group {
        let _ = crate::process::kill_group(pid);
    } else {
        // SAFETY: a signal to one process.
        unsafe { libc::kill(pid, libc::SIGKILL) };
    }
}

#[cfg(target_os = "linux")]
pub fn children(pid: u32) -> Vec<u32> {
    children_in(Path::new(crate::paths::PROC), pid)
}

#[cfg(target_os = "macos")]
pub fn children(pid: u32) -> Vec<u32> {
    const PROC_PPID_ONLY: u32 = 6;
    const WIDTH: usize = std::mem::size_of::<libc::pid_t>();
    let mut pids: Vec<libc::pid_t> = vec![0; 256];
    loop {
        crate::process::asking();
        // SAFETY: the pointer and byte length are those of `pids`.
        let bytes = unsafe {
            libc::proc_listpids(
                PROC_PPID_ONLY,
                pid,
                pids.as_mut_ptr().cast(),
                (pids.len() * WIDTH) as libc::c_int,
            )
        };
        let n = usize::try_from(bytes).unwrap_or(0) / WIDTH;
        if n < pids.len() {
            pids.truncate(n);
            break;
        }
        // A full buffer may have left some out.
        pids.resize(pids.len() * 2, 0);
    }
    let mut out: Vec<u32> = pids
        .into_iter()
        .filter_map(|p| u32::try_from(p).ok().filter(|p| *p > 0))
        .collect();
    out.sort_unstable();
    out.dedup();
    out
}

#[cfg(any(target_os = "linux", test))]
fn children_in(proc: &Path, pid: u32) -> Vec<u32> {
    let Ok(tasks) = std::fs::read_dir(proc.join(pid.to_string()).join("task")) else {
        return Vec::new();
    };
    let mut out: Vec<u32> = tasks
        .flatten()
        .filter_map(|t| std::fs::read_to_string(t.path().join("children")).ok())
        .flat_map(|s| {
            s.split_whitespace()
                .filter_map(|v| v.parse::<u32>().ok())
                .collect::<Vec<_>>()
        })
        .collect();
    out.sort_unstable();
    out.dedup();
    out
}

fn kill_descendants(pid: u32) {
    for c in children(pid) {
        kill_descendants(c);
        unsafe { libc::kill(c as libc::pid_t, libc::SIGKILL) };
    }
}

pub struct BoundedChild {
    pub stdin: Option<ChildStdin>,
    pub stdout: Option<ChildStdout>,
    pub stderr: Option<ChildStderr>,
    child: Child,
    expired: Arc<AtomicBool>,
    own_group: bool,
}

impl BoundedChild {
    pub fn id(&self) -> u32 {
        self.child.id()
    }

    /// Whether the deadline has fallen, and so this child's group been killed.
    pub fn expired(&self) -> bool {
        self.expired.load(Ordering::SeqCst)
    }

    pub fn kill(&mut self) -> io::Result<()> {
        match self.own_group {
            true => crate::process::kill_group(self.child.id() as libc::pid_t),
            false => self.child.kill(),
        }
    }

    /// SIGKILL every descendant, then the process group: what [`Bounded::kill_tree`] does at a
    /// deadline, for a caller that ends one itself. Call it before `wait`, while the pid is ours.
    pub fn kill_tree(&mut self) {
        expire(self.child.id() as libc::pid_t, true, self.own_group);
    }

    pub fn wait(&mut self) -> io::Result<ExitStatus> {
        drop(self.stdin.take());
        self.child.wait().map(|s| self.map(s))
    }

    pub fn try_wait(&mut self) -> io::Result<Option<ExitStatus>> {
        Ok(self.child.try_wait()?.map(|s| self.map(s)))
    }

    pub fn wait_with_output(mut self) -> io::Result<Output> {
        self.child.stdin = self.stdin.take();
        self.child.stdout = self.stdout.take();
        self.child.stderr = self.stderr.take();
        let expired = self.expired.clone();
        let mut out = self.child.wait_with_output()?;
        out.status = map_status(out.status, &expired);
        Ok(out)
    }

    fn map(&self, s: ExitStatus) -> ExitStatus {
        map_status(s, &self.expired)
    }
}

fn map_status(s: ExitStatus, expired: &AtomicBool) -> ExitStatus {
    if expired.load(Ordering::SeqCst) {
        ExitStatus::from_raw(EXIT_DEADLINE << 8)
    } else if let Some(n) = s.signal() {
        ExitStatus::from_raw((128 + n) << 8)
    } else {
        s
    }
}

// Exception to law-a-unit-test-calls-no-binary: spawning a process is the code under test, so
// each test spawns only `/bin/sh` or `sleep`.
#[cfg(test)]
mod tests;
