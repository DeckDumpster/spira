//! The shared `Clock`, `Proc`, `Rng`, `Fs` and `Net` ports (law-new-subsystems-are-simulation-ready).

#[cfg(test)]
#[macro_use]
extern crate spira_test_id;

pub mod fs;
pub mod net;

pub use fs::{Fs, Meta, RealFs, SimFs, SimFaults};
pub use net::{Dial, Listener, Net, Peer, SimClient, SimDial, SimNet, Stream};

use std::io::{ErrorKind, Read, Write};
use std::os::unix::process::CommandExt;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// Milliseconds on one timeline: wall (since the epoch) or virtual (since zero).
pub trait Clock: Send + Sync {
    fn now_ms(&self) -> u64;
}

pub struct WallClock;

impl Clock for WallClock {
    fn now_ms(&self) -> u64 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_millis() as u64)
    }
}

#[derive(Clone, Default)]
pub struct VirtualClock(Arc<AtomicU64>);

impl VirtualClock {
    pub fn new(start_ms: u64) -> Self {
        VirtualClock(Arc::new(AtomicU64::new(start_ms)))
    }

    pub fn advance_to(&self, ms: u64) {
        self.0.fetch_max(ms, Ordering::SeqCst);
    }

    pub fn advance(&self, by_ms: u64) {
        self.0.fetch_add(by_ms, Ordering::SeqCst);
    }
}

impl Clock for VirtualClock {
    fn now_ms(&self) -> u64 {
        self.0.load(Ordering::SeqCst)
    }
}

pub trait Rng: Send {
    fn next_u64(&mut self) -> u64;
}

/// SplitMix64: the generator the simulator already uses, so a seed means the same stream.
#[derive(Clone, Debug)]
pub struct SeededRng(u64);

impl SeededRng {
    pub fn new(seed: u64) -> Self {
        SeededRng(seed)
    }
}

impl Rng for SeededRng {
    fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProcSpec {
    pub prog: String,
    pub args: Vec<String>,
    pub stdin: Vec<u8>,
    pub deadline: Duration,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProcOutput {
    pub code: Option<i32>,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
}

/// Running a program. `Err` is a failure to run it (spawn failed, deadline passed with the
/// program still running); a program that exited, whatever its code, is an `Ok` with that code.
pub trait Proc: Send + Sync {
    fn run(&self, spec: &ProcSpec) -> Result<ProcOutput, String>;
}

/// Runs the program as the leader of a new process group, and owns that group:
///
/// - a deadline that passes with the program still running kills the group, and is an `Err`;
/// - when the program exits, what is left of the group is killed, so nothing it started
///   outlives the call;
/// - an exited program is never an `Err`.
///
/// Only a process that left the group (`setsid`) survives. If one still holds stdout or stderr
/// at the deadline, the call returns the output read so far, and the thread draining that pipe
/// lingers, discarding what it reads, until the holder closes it.
pub struct SysProc;

/// After the group is killed, how long the drains get to reach EOF even past the deadline, so a
/// program that exits at the deadline does not lose output already in its pipes.
const DRAIN_GRACE: Duration = Duration::from_millis(100);

type Captured = Arc<Mutex<Option<Vec<u8>>>>;

/// Reads `pipe` to EOF into a buffer the caller may take before then; `None` means taken.
fn drain(mut pipe: impl Read + Send + 'static) -> (Captured, JoinHandle<()>) {
    let captured: Captured = Arc::new(Mutex::new(Some(Vec::new())));
    let into = captured.clone();
    let reader = std::thread::spawn(move || {
        let mut chunk = [0; 8192];
        loop {
            match pipe.read(&mut chunk) {
                Ok(0) => break,
                Ok(n) => {
                    if let Some(buf) = into.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
                        buf.extend_from_slice(&chunk[..n]);
                    }
                }
                Err(e) if e.kind() == ErrorKind::Interrupted => {}
                Err(_) => break,
            }
        }
    });
    (captured, reader)
}

fn take(captured: &Captured) -> Vec<u8> {
    captured.lock().unwrap_or_else(|e| e.into_inner()).take().unwrap_or_default()
}

/// Whether the child has exited, leaving it unreaped: until it is reaped its pid, which is its
/// group's id, cannot be reused.
fn exited(child: &Child) -> std::io::Result<bool> {
    // SAFETY: `siginfo_t` is plain data, valid zeroed, and `waitid` writes only into it.
    let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
    let flags = libc::WEXITED | libc::WNOHANG | libc::WNOWAIT;
    if unsafe { libc::waitid(libc::P_PID, child.id(), &mut info, flags) } == 0 {
        // SAFETY: `si_pid` is set for a waited child and stays zero when none has exited.
        return Ok(unsafe { info.si_pid() } != 0);
    }
    let e = std::io::Error::last_os_error();
    if e.kind() == ErrorKind::Interrupted {
        Ok(false)
    } else {
        Err(e)
    }
}

/// SIGKILLs the child's group and reaps the child; only valid while the child is unreaped.
fn kill_group_and_reap(child: &mut Child) -> std::io::Result<ExitStatus> {
    // SAFETY: no memory is involved.
    unsafe { libc::kill(-(child.id() as libc::pid_t), libc::SIGKILL) };
    child.wait()
}

impl Proc for SysProc {
    fn run(&self, spec: &ProcSpec) -> Result<ProcOutput, String> {
        let mut child = Command::new(&spec.prog)
            .args(&spec.args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .process_group(0)
            .spawn()
            .map_err(|e| format!("spawn {}: {e}", spec.prog))?;
        let mut stdin = child.stdin.take().ok_or("no stdin pipe")?;
        let input = spec.stdin.clone();
        std::thread::spawn(move || {
            let _ = stdin.write_all(&input);
        });
        // Drained while the child runs: a child writing past the pipe buffer blocks until read,
        // and a wait that reads only after exit reports that stall as a missed deadline.
        let (out, out_reader) = drain(child.stdout.take().ok_or("no stdout pipe")?);
        let (err, err_reader) = drain(child.stderr.take().ok_or("no stderr pipe")?);
        let started = Instant::now();
        loop {
            match exited(&child) {
                Ok(true) => break,
                Ok(false) if started.elapsed() < spec.deadline => std::thread::sleep(Duration::from_millis(2)),
                Ok(false) => {
                    let _ = kill_group_and_reap(&mut child);
                    return Err(format!("{} exceeded its {:?} deadline", spec.prog, spec.deadline));
                }
                Err(e) => {
                    let _ = kill_group_and_reap(&mut child);
                    return Err(format!("wait for {}: {e}", spec.prog));
                }
            }
        }
        let status = kill_group_and_reap(&mut child).map_err(|e| format!("wait for {}: {e}", spec.prog))?;
        let reaped = Instant::now();
        while !(out_reader.is_finished() && err_reader.is_finished())
            && (started.elapsed() < spec.deadline || reaped.elapsed() < DRAIN_GRACE)
        {
            std::thread::sleep(Duration::from_millis(2));
        }
        Ok(ProcOutput { code: status.code(), stdout: take(&out), stderr: take(&err) })
    }
}

/// A `Proc` that counts every program it is asked to run, then refuses it or hands it on.
/// A simulation that must spawn nothing reads `spawned()` as zero.
pub struct CountingProc {
    inner: Option<Arc<dyn Proc>>,
    spawned: AtomicU64,
    seen: Mutex<Vec<String>>,
}

impl CountingProc {
    pub fn refusing() -> Arc<Self> {
        Arc::new(CountingProc { inner: None, spawned: AtomicU64::new(0), seen: Default::default() })
    }

    pub fn over(inner: Arc<dyn Proc>) -> Arc<Self> {
        Arc::new(CountingProc { inner: Some(inner), spawned: AtomicU64::new(0), seen: Default::default() })
    }

    pub fn spawned(&self) -> u64 {
        self.spawned.load(Ordering::SeqCst)
    }

    /// The programs asked for, in order.
    pub fn programs(&self) -> Vec<String> {
        self.seen.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
}

impl Proc for CountingProc {
    fn run(&self, spec: &ProcSpec) -> Result<ProcOutput, String> {
        self.spawned.fetch_add(1, Ordering::SeqCst);
        self.seen.lock().unwrap_or_else(|e| e.into_inner()).push(spec.prog.clone());
        match &self.inner {
            Some(p) => p.run(spec),
            None => Err(format!("{}: no process may be spawned here", spec.prog)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(t97oo5u)]
    #[test]
    fn counting_proc_counts_what_it_refuses_and_what_it_passes_on() {
        struct Echo;
        impl Proc for Echo {
            fn run(&self, _: &ProcSpec) -> Result<ProcOutput, String> {
                Ok(ProcOutput { code: Some(0), stdout: b"hi".to_vec(), stderr: vec![] })
            }
        }
        let spec = ProcSpec { prog: "git".into(), args: vec![], stdin: vec![], deadline: Duration::from_secs(1) };
        let refusing = CountingProc::refusing();
        assert!(refusing.run(&spec).is_err());
        assert_eq!((refusing.spawned(), refusing.programs()), (1, vec!["git".to_string()]));
        let over = CountingProc::over(Arc::new(Echo));
        assert_eq!(over.run(&spec).unwrap().stdout, b"hi");
        assert_eq!(over.spawned(), 1);
    }

    #[test_id(t3roh3w)]
    #[test]
    fn virtual_clock_only_moves_forward() {
        let c = VirtualClock::new(10);
        c.advance_to(5);
        assert_eq!(c.now_ms(), 10);
        c.advance(7);
        assert_eq!(c.now_ms(), 17);
    }

    #[test_id(tm0w4vq)]
    #[test]
    fn same_seed_same_stream_and_seeds_differ() {
        let (mut a, mut b, mut c) = (SeededRng::new(7), SeededRng::new(7), SeededRng::new(8));
        let (x, y) = (a.next_u64(), b.next_u64());
        assert_eq!(x, y);
        assert_ne!(x, c.next_u64());
    }
}
