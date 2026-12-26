//! The shared `Clock`, `Proc`, `Rng`, `Fs` and `Net` ports (law-new-subsystems-are-simulation-ready).

#[cfg(test)]
#[macro_use]
extern crate spira_test_id;

pub mod asker;
pub mod code_hold;
pub mod cpu_charge;
pub mod fs;
pub mod net;
pub mod state;
pub mod tally;
pub mod task_scope;

pub use fs::{Fs, Meta, RealFs, SimFaults, SimFs};
pub use net::{Dial, Listener, Net, Peer, SimClient, SimDial, SimNet, Stream};
pub use spira_provider_sdk::{host, thread};
pub use tally::{
    count_start, counting, in_tally, read_calls_since, started, take_untallied, thread_cpu_us,
    thread_read_calls, Counted, Counting, Tally, Untallied, SAMPLE_READS,
};

use std::collections::BTreeMap;
use std::future::Future;
use std::io::{ErrorKind, Read, Write};
use std::os::unix::process::CommandExt;
use std::pin::Pin;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::task::{Context, Poll, Waker};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// How much of what a [`Drain`] reads it holds on to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Keep {
    All,
    /// The last this-many bytes.
    Tail(usize),
}

/// A pipe being read to EOF on a thread of its own, whose output may be taken before then.
pub struct Drain {
    /// `None` once taken.
    captured: Arc<Mutex<Option<Vec<u8>>>>,
    closed: Arc<Closed>,
    reader: JoinHandle<()>,
}

/// Set, and its waiters woken, when the reader stops, however it stops.
struct Closed {
    flag: Mutex<bool>,
    woken: Condvar,
}

impl Closed {
    fn is_set(&self) -> bool {
        *self.flag.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn set(&self) {
        *self.flag.lock().unwrap_or_else(|e| e.into_inner()) = true;
        self.woken.notify_all();
    }

    /// Blocks until set or `until`; counts the wakes that were neither.
    fn wait_until(&self, until: Instant, early_wakes: &mut u32) -> bool {
        let mut flag = self.flag.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            if *flag {
                return true;
            }
            let Some(left) = until
                .checked_duration_since(Instant::now())
                .filter(|d| !d.is_zero())
            else {
                return false;
            };
            let (next, timeout) = self
                .woken
                .wait_timeout(flag, left)
                .unwrap_or_else(|e| e.into_inner());
            flag = next;
            if !*flag && !timeout.timed_out() {
                *early_wakes += 1;
            }
        }
    }
}

struct SetOnDrop(Arc<Closed>);

impl Drop for SetOnDrop {
    fn drop(&mut self) {
        self.0.set();
    }
}

/// Waits for every drain to close, or `until`, and says whether all did.
fn wait_all_closed(drains: &[&Drain], until: Instant) -> bool {
    drains.iter().all(|d| d.wait_closed(until))
}

/// Starts reading `pipe` on a thread called `name`.
pub fn drain(
    name: &str,
    mut pipe: impl Read + Send + 'static,
    keep: Keep,
) -> std::io::Result<Drain> {
    let captured = Arc::new(Mutex::new(Some(Vec::new())));
    let closed = Arc::new(Closed {
        flag: Mutex::new(false),
        woken: Condvar::new(),
    });
    let (into, at_eof) = (captured.clone(), SetOnDrop(closed.clone()));
    let reader = std::thread::Builder::new()
        .name(name.into())
        .spawn(move || {
            let mut chunk = [0; 8192];
            loop {
                match pipe.read(&mut chunk) {
                    Ok(0) => break,
                    Ok(n) => {
                        if let Some(buf) = into.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
                            buf.extend_from_slice(&chunk[..n]);
                            if let Keep::Tail(max) = keep {
                                buf.drain(..buf.len().saturating_sub(max));
                            }
                        }
                    }
                    Err(e) if e.kind() == ErrorKind::Interrupted => {}
                    Err(_) => break,
                }
            }
            drop(at_eof);
        })?;
    Ok(Drain {
        captured,
        closed,
        reader,
    })
}

impl Drain {
    /// Whether the reader has stopped, at EOF or on a read error.
    pub fn is_closed(&self) -> bool {
        self.closed.is_set()
    }

    /// What has arrived so far. Anything read after this call is discarded.
    pub fn take(&self) -> Vec<u8> {
        self.captured
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
            .unwrap_or_default()
    }

    /// Waits, with no cap, for the reader to stop, then returns what it captured. A holder of
    /// the write end that never closes it blocks this forever.
    pub fn join(self) -> Vec<u8> {
        let captured = self.captured;
        // A panicked reader still leaves what it had stored.
        let _ = self.reader.join();
        let taken = captured.lock().unwrap_or_else(|e| e.into_inner()).take();
        taken.unwrap_or_default()
    }

    /// Waits for [`Drain::is_closed`] until `until`, and says whether it came.
    pub fn wait_closed(&self, until: Instant) -> bool {
        self.wait_closed_counting(until, &mut 0)
    }

    fn wait_closed_counting(&self, until: Instant, early_wakes: &mut u32) -> bool {
        self.closed.wait_until(until, early_wakes)
    }
}

/// Milliseconds on one timeline: wall (since the epoch) or virtual (since zero).
pub trait Clock: Send + Sync {
    fn now_ms(&self) -> u64;
}

/// Ready once its clock reads the time it was asked for.
pub type Reached = Pin<Box<dyn Future<Output = ()> + Send>>;

/// A clock that also says when it reaches a time, so a waiter need not read it until then.
pub trait AlarmClock: Clock {
    fn reached(&self, at_ms: u64) -> Reached;
}

pub struct WallClock;

impl Clock for WallClock {
    fn now_ms(&self) -> u64 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_millis() as u64)
    }
}

impl AlarmClock for WallClock {
    fn reached(&self, at_ms: u64) -> Reached {
        Box::pin(WallReached {
            at_ms,
            alarm: Arc::default(),
            timer: None,
        })
    }
}

#[derive(Default)]
struct Alarm {
    waker: Option<Waker>,
    running: bool,
    cancelled: bool,
}

fn held<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

struct WallReached {
    at_ms: u64,
    alarm: Arc<Mutex<Alarm>>,
    timer: Option<JoinHandle<()>>,
}

impl Future for WallReached {
    type Output = ();

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<()> {
        let at_ms = self.at_ms;
        let alarm = self.alarm.clone();
        let mut state = held(&alarm);
        if WallClock.now_ms() >= at_ms {
            return Poll::Ready(());
        }
        state.waker = Some(cx.waker().clone());
        if !state.running {
            state.running = true;
            let alarm = alarm.clone();
            self.timer = Some(std::thread::spawn(move || ring(at_ms, &alarm)));
        }
        Poll::Pending
    }
}

/// [`AlarmClock::reached`] for a clock that reads the wall unless `held_ms` pins it. A held time
/// stands still, so a later one is never reached.
pub fn reached_unless_held(held_ms: Option<u64>, at_ms: u64) -> Reached {
    match held_ms {
        None => WallClock.reached(at_ms),
        Some(now) if now >= at_ms => Box::pin(std::future::ready(())),
        Some(_) => Box::pin(std::future::pending()),
    }
}

/// Parks until the wall clock reads `at_ms`, then wakes the waiter. The park is monotonic, so a
/// clock stepped forward (or a suspend) makes this late by the step, as a `RuntimeMaxSec` is.
fn ring(at_ms: u64, alarm: &Mutex<Alarm>) {
    loop {
        let mut state = held(alarm);
        let left = at_ms.saturating_sub(WallClock.now_ms());
        if state.cancelled || left == 0 {
            state.running = false;
            let waker = state.waker.take();
            drop(state);
            if let Some(waker) = waker {
                waker.wake();
            }
            return;
        }
        drop(state);
        std::thread::park_timeout(Duration::from_millis(left));
    }
}

impl WallReached {
    /// Ends the timer thread, handing it back to whoever wants to see it go.
    fn cancel(&mut self) -> Option<JoinHandle<()>> {
        let mut state = held(&self.alarm);
        state.cancelled = true;
        state.waker = None;
        drop(state);
        let timer = self.timer.take()?;
        timer.thread().unpark();
        Some(timer)
    }
}

impl Drop for WallReached {
    fn drop(&mut self) {
        self.cancel();
    }
}

/// A seed from the kernel's random source; there is no clock to fall back on.
pub fn os_seed() -> Result<u64, String> {
    let mut bytes = [0u8; 8];
    loop {
        // SAFETY: the pointer and length are those of `bytes`.
        #[cfg(target_os = "linux")]
        let got = unsafe { libc::getrandom(bytes.as_mut_ptr().cast(), bytes.len(), 0) };
        // SAFETY: as above.
        #[cfg(not(target_os = "linux"))]
        let got = match unsafe { libc::getentropy(bytes.as_mut_ptr().cast(), bytes.len()) } {
            0 => bytes.len() as isize,
            _ => -1,
        };
        if got == bytes.len() as isize {
            return Ok(u64::from_ne_bytes(bytes));
        }
        if got >= 0 {
            return Err(format!("getrandom: only {got} of {} bytes", bytes.len()));
        }
        let e = std::io::Error::last_os_error();
        if e.kind() != ErrorKind::Interrupted {
            return Err(format!("getrandom: {e}"));
        }
    }
}

/// `SPIRA_SEED`'s declared value: a number is the seed, empty asks `os`.
pub fn declared_seed(declared: &str, os: &dyn Fn() -> Result<u64, String>) -> Result<u64, String> {
    match declared.trim() {
        "" => os(),
        n => n
            .parse()
            .map_err(|e| format!("SPIRA_SEED {n:?} is not a number: {e}")),
    }
}

#[derive(Clone, Default)]
pub struct VirtualClock(Arc<Virtual>);

#[derive(Default)]
struct Virtual {
    now: AtomicU64,
    waiting: Mutex<Waiting>,
}

/// Who waits for which time, keyed by (time, waiter).
#[derive(Default)]
struct Waiting {
    last: u64,
    wakers: BTreeMap<(u64, u64), Waker>,
}

impl VirtualClock {
    pub fn new(start_ms: u64) -> Self {
        let clock = VirtualClock::default();
        clock.advance_to(start_ms);
        clock
    }

    pub fn advance_to(&self, ms: u64) {
        self.moved(|now| {
            now.fetch_max(ms, Ordering::SeqCst);
        });
    }

    pub fn advance(&self, by_ms: u64) {
        self.moved(|now| {
            now.fetch_add(by_ms, Ordering::SeqCst);
        });
    }

    /// The time moves under the waiters' lock, so none registers against a time already past.
    fn moved(&self, step: impl FnOnce(&AtomicU64)) {
        let due = {
            let mut waiting = held(&self.0.waiting);
            step(&self.0.now);
            let after = self.now_ms().saturating_add(1);
            let later = waiting.wakers.split_off(&(after, 0));
            std::mem::replace(&mut waiting.wakers, later)
        };
        due.into_values().for_each(Waker::wake);
    }
}

impl Clock for VirtualClock {
    fn now_ms(&self) -> u64 {
        self.0.now.load(Ordering::SeqCst)
    }
}

impl AlarmClock for VirtualClock {
    fn reached(&self, at_ms: u64) -> Reached {
        Box::pin(VirtualReached {
            clock: self.clone(),
            at_ms,
            waiter: None,
        })
    }
}

struct VirtualReached {
    clock: VirtualClock,
    at_ms: u64,
    waiter: Option<u64>,
}

impl Future for VirtualReached {
    type Output = ();

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<()> {
        let clock = self.clock.clone();
        let mut waiting = held(&clock.0.waiting);
        if clock.now_ms() >= self.at_ms {
            return Poll::Ready(());
        }
        let waiter = *self.waiter.get_or_insert_with(|| {
            waiting.last += 1;
            waiting.last
        });
        waiting
            .wakers
            .insert((self.at_ms, waiter), cx.waker().clone());
        Poll::Pending
    }
}

impl Drop for VirtualReached {
    fn drop(&mut self) {
        if let Some(waiter) = self.waiter {
            held(&self.clock.0.waiting)
                .wakers
                .remove(&(self.at_ms, waiter));
        }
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
/// - a deadline that passes with the program still running sends the group SIGTERM, then SIGKILL
///   after `TERM_GRACE`, and is an `Err`;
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

/// How long a group gets to exit on SIGTERM at its deadline before it is SIGKILLed, so `git`
/// removes its own lock files.
const TERM_GRACE: Duration = Duration::from_secs(2);

/// How much of a stopped program's stderr its deadline error carries: the end of it.
const PRINTED_CHARS: usize = 2_000;

fn printed(stderr: &[u8]) -> String {
    let text = String::from_utf8_lossy(stderr);
    let text = text.trim();
    if text.is_empty() {
        return "it printed nothing on stderr".into();
    }
    let skip = text.chars().count().saturating_sub(PRINTED_CHARS);
    format!(
        "it printed: {}",
        text.chars().skip(skip).collect::<String>()
    )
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
    let _ = spira_provider_sdk::process::kill_group(child.id() as libc::pid_t);
    child.wait()
}

impl Proc for SysProc {
    fn run(&self, spec: &ProcSpec) -> Result<ProcOutput, String> {
        run_group(spec, |elapsed| elapsed >= spec.deadline, wait_all_closed)
    }
}

/// [`SysProc::run`], with its two waits on time passed in: whether a program still running after
/// `elapsed` is past its deadline, and the wait for an exited program's pipes to close by `until`.
fn run_group(
    spec: &ProcSpec,
    mut expired: impl FnMut(Duration) -> bool,
    wait_drains: impl FnOnce(&[&Drain], Instant) -> bool,
) -> Result<ProcOutput, String> {
    count_start(spec.prog.as_ref());
    #[allow(
        clippy::disallowed_methods,
        reason = "SysProc counts the start itself, above"
    )]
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
    let stdout = child.stdout.take().ok_or("no stdout pipe")?;
    let stderr = child.stderr.take().ok_or("no stderr pipe")?;
    let drains = drain("proc-stdout", stdout, Keep::All)
        .and_then(|o| Ok((o, drain("proc-stderr", stderr, Keep::All)?)));
    let (out, err) = match drains {
        Ok(d) => d,
        Err(e) => {
            let _ = kill_group_and_reap(&mut child);
            return Err(format!("output reader for {}: {e}", spec.prog));
        }
    };
    let started = Instant::now();
    loop {
        match exited(&child) {
            Ok(true) => break,
            Ok(false) if !expired(started.elapsed()) => {
                std::thread::sleep(Duration::from_millis(2))
            }
            Ok(false) => {
                // SAFETY: no memory is involved.
                unsafe { libc::kill(-(child.id() as libc::pid_t), libc::SIGTERM) };
                let termed = Instant::now();
                while termed.elapsed() < TERM_GRACE && matches!(exited(&child), Ok(false)) {
                    std::thread::sleep(Duration::from_millis(2));
                }
                let _ = kill_group_and_reap(&mut child);
                err.wait_closed(Instant::now() + DRAIN_GRACE);
                return Err(format!(
                    "{} exceeded its {:?} deadline; {}",
                    spec.prog,
                    spec.deadline,
                    printed(&err.take())
                ));
            }
            Err(e) => {
                let _ = kill_group_and_reap(&mut child);
                return Err(format!("wait for {}: {e}", spec.prog));
            }
        }
    }
    let status =
        kill_group_and_reap(&mut child).map_err(|e| format!("wait for {}: {e}", spec.prog))?;
    let reaped = Instant::now();
    wait_drains(
        &[&out, &err],
        (started + spec.deadline).max(reaped + DRAIN_GRACE),
    );
    Ok(ProcOutput {
        code: status.code(),
        stdout: out.take(),
        stderr: err.take(),
    })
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
        Arc::new(CountingProc {
            inner: None,
            spawned: AtomicU64::new(0),
            seen: Default::default(),
        })
    }

    pub fn over(inner: Arc<dyn Proc>) -> Arc<Self> {
        Arc::new(CountingProc {
            inner: Some(inner),
            spawned: AtomicU64::new(0),
            seen: Default::default(),
        })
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
        self.seen
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(spec.prog.clone());
        match &self.inner {
            Some(p) => p.run(spec),
            None => Err(format!("{}: no process may be spawned here", spec.prog)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `started()` is process-wide: a test that reads its delta excludes every other spawner.
    static SPAWNS: Mutex<()> = Mutex::new(());

    #[test_id(t97oo5u)]
    #[test]
    fn counting_proc_counts_what_it_refuses_and_what_it_passes_on() {
        struct Echo;
        impl Proc for Echo {
            fn run(&self, _: &ProcSpec) -> Result<ProcOutput, String> {
                Ok(ProcOutput {
                    code: Some(0),
                    stdout: b"hi".to_vec(),
                    stderr: vec![],
                })
            }
        }
        let spec = ProcSpec {
            prog: "git".into(),
            args: vec![],
            stdin: vec![],
            deadline: Duration::from_secs(1),
        };
        let refusing = CountingProc::refusing();
        assert!(refusing.run(&spec).is_err());
        assert_eq!(
            (refusing.spawned(), refusing.programs()),
            (1, vec!["git".to_string()])
        );
        let over = CountingProc::over(Arc::new(Echo));
        assert_eq!(over.run(&spec).unwrap().stdout, b"hi");
        assert_eq!(over.spawned(), 1);
    }

    // Exception to law-a-unit-test-calls-no-binary: the real spawn path is what it measures.
    #[test_id(tsxz9l1)]
    #[test]
    fn a_program_sysproc_starts_is_counted_by_name_in_the_threads_tally_and_the_process_total() {
        let _spawns = SPAWNS.lock().unwrap_or_else(|e| e.into_inner());
        let spec = ProcSpec {
            prog: "true".into(),
            args: vec![],
            stdin: vec![],
            deadline: Duration::from_secs(30),
        };
        let before = started();
        let (out, got) = counting(|| SysProc.run(&spec));
        assert_eq!(out.unwrap().code, Some(0));
        assert_eq!(
            got,
            std::collections::BTreeMap::from([("true".to_string(), 1)])
        );
        assert_eq!(started() - before, 1);
    }

    // Exception to law-a-unit-test-calls-no-binary: the real spawn path is what it measures.
    #[test_id(tctpivc)]
    #[test]
    fn a_program_started_through_the_sdk_is_in_the_same_process_total_as_one_started_through_ports()
    {
        let _spawns = SPAWNS.lock().unwrap_or_else(|e| e.into_inner());
        let before = started();
        spira_provider_sdk::bounded::bounded("true")
            .status()
            .unwrap();
        assert_eq!(started() - before, 1);
        let spec = ProcSpec {
            prog: "true".into(),
            args: vec![],
            stdin: vec![],
            deadline: Duration::from_secs(30),
        };
        SysProc.run(&spec).unwrap();
        assert_eq!(started() - before, 2);
        assert_eq!(spira_provider_sdk::tally::started(), started());
    }

    struct PanicsOnSignal(std::sync::mpsc::Receiver<()>);

    impl Read for PanicsOnSignal {
        fn read(&mut self, _: &mut [u8]) -> std::io::Result<usize> {
            self.0.recv().unwrap();
            panic!("the reader dies");
        }
    }

    #[test_id(t6e8i6r)]
    #[test]
    fn a_wait_for_a_close_is_woken_by_the_close_with_no_wake_before_it() {
        let (r, w) = std::io::pipe().unwrap();
        let d = Arc::new(drain("t-wake", r, Keep::All).unwrap());
        let waiter = {
            let d = d.clone();
            let (began, began_rx) = std::sync::mpsc::channel();
            let h = std::thread::spawn(move || {
                let mut early = 0;
                began.send(()).unwrap();
                (d.wait_closed_counting(soon(), &mut early), early)
            });
            began_rx.recv().unwrap();
            h
        };
        drop(w);
        assert_eq!(waiter.join().unwrap(), (true, 0));
    }

    #[test_id(t6libz9)]
    #[test]
    fn a_wait_for_a_drain_whose_reader_panics_is_woken_by_the_panic() {
        let (go, signal) = std::sync::mpsc::channel();
        let d = Arc::new(drain("t-panic", PanicsOnSignal(signal), Keep::All).unwrap());
        let waiter = {
            let d = d.clone();
            let (began, began_rx) = std::sync::mpsc::channel();
            let h = std::thread::spawn(move || {
                let mut early = 0;
                began.send(()).unwrap();
                (d.wait_closed_counting(soon(), &mut early), early)
            });
            began_rx.recv().unwrap();
            h
        };
        go.send(()).unwrap();
        assert_eq!(waiter.join().unwrap(), (true, 0));
    }

    #[test_id(tj7idb8)]
    #[test]
    fn a_pipe_never_closed_leaves_the_wait_to_return_false_at_its_cap_with_no_wake_before() {
        let (r, _w) = std::io::pipe().unwrap();
        let d = drain("t-held", r, Keep::All).unwrap();
        let mut early = 0;
        assert!(!d.wait_closed_counting(Instant::now() + Duration::from_millis(50), &mut early));
        assert_eq!(early, 0);
    }

    #[test_id(ticowr6)]
    #[test]
    fn a_drain_already_closed_is_waited_on_without_a_wake() {
        let (r, w) = std::io::pipe().unwrap();
        let d = drain("t-done", r, Keep::All).unwrap();
        drop(w);
        assert!(d.wait_closed(soon()));
        let mut early = 0;
        assert!(d.wait_closed_counting(soon(), &mut early));
        assert_eq!(early, 0);
    }

    #[test_id(tkwmcxe)]
    #[test]
    fn waiting_for_two_drains_returns_true_once_the_second_closes() {
        let (r1, w1) = std::io::pipe().unwrap();
        let (r2, w2) = std::io::pipe().unwrap();
        let (a, b) = (
            drain("t-a", r1, Keep::All).unwrap(),
            drain("t-b", r2, Keep::All).unwrap(),
        );
        drop(w1);
        let h = std::thread::spawn(move || wait_all_closed(&[&a, &b], soon()));
        drop(w2);
        assert!(h.join().unwrap());
    }

    /// A program that exits once a program outside its group, which it waits to see start, holds its
    /// stdout and stderr until `gate` is written to, then prints a second line and closes them.
    fn holder_spec(gate: &std::path::Path, deadline: Duration) -> ProcSpec {
        let script = format!(
            "setsid sh -c 'echo > {r}; read _ < {g}; echo second; exec 1>&- 2>&-' & read _ < {r}; echo first",
            g = gate.display(),
            r = gate.with_extension("ready").display()
        );
        ProcSpec {
            prog: "sh".into(),
            args: vec!["-c".into(), script],
            stdin: vec![],
            deadline,
        }
    }

    fn fifo(dir: &testkit::TempDir) -> std::path::PathBuf {
        let path = dir.path().join("gate");
        let c = std::ffi::CString::new(path.to_str().unwrap()).unwrap();
        // SAFETY: `c` is a valid NUL-terminated path.
        assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
        let ready = std::ffi::CString::new(path.with_extension("ready").to_str().unwrap()).unwrap();
        // SAFETY: `ready` is a valid NUL-terminated path.
        assert_eq!(unsafe { libc::mkfifo(ready.as_ptr(), 0o600) }, 0);
        path
    }

    fn release(gate: &std::path::Path) {
        std::fs::OpenOptions::new()
            .write(true)
            .open(gate)
            .unwrap()
            .write_all(b"go\n")
            .unwrap();
    }

    // Exception to law-a-unit-test-calls-no-binary: the subject is the wait on a real child's pipes.
    #[test_id(tt6htwy)]
    #[test]
    fn a_run_returns_the_full_output_once_a_child_that_outlived_the_program_closes_its_pipes() {
        let _spawns = SPAWNS.lock().unwrap_or_else(|e| e.into_inner());
        let dir = testkit::TempDir::new("holder");
        let gate = fifo(&dir);
        let spec = holder_spec(&gate, Duration::from_secs(60));
        let (done, finished) = std::sync::mpsc::channel();
        let run = std::thread::spawn(move || {
            let out = SysProc.run(&spec);
            done.send(()).unwrap();
            out
        });
        assert!(finished.recv_timeout(Duration::from_millis(300)).is_err());
        release(&gate);
        let out = run.join().unwrap().unwrap();
        assert_eq!(out.stdout, b"first\nsecond\n");
    }

    // Exception to law-a-unit-test-calls-no-binary: the subject is the wait on a real child's pipes.
    #[test_id(t9evxpu)]
    #[test]
    fn a_run_whose_holder_never_closes_returns_at_its_cap_with_what_was_captured() {
        let _spawns = SPAWNS.lock().unwrap_or_else(|e| e.into_inner());
        let dir = testkit::TempDir::new("holder-open");
        let gate = fifo(&dir);
        let deadline = Duration::from_secs(60);
        let before = Instant::now();
        let out = run_group(
            &holder_spec(&gate, deadline),
            |elapsed| elapsed >= deadline,
            |drains, until| {
                assert!(until >= before + deadline, "the cap is the deadline");
                assert!(
                    until <= Instant::now() + deadline,
                    "the cap is the deadline"
                );
                // The cap comes once the output has been read, however late that is.
                let hung = soon();
                while captured(drains[0]) != b"first\n" {
                    assert!(Instant::now() < hung, "read {:?}", captured(drains[0]));
                    std::thread::yield_now();
                }
                let closed = wait_all_closed(drains, Instant::now());
                assert!(!closed, "the holder holds");
                closed
            },
        )
        .unwrap();
        assert_eq!((out.code, out.stdout), (Some(0), b"first\n".to_vec()));
        release(&gate);
    }

    fn captured(drain: &Drain) -> Vec<u8> {
        let held = drain.captured.lock().unwrap_or_else(|e| e.into_inner());
        held.clone().unwrap_or_default()
    }

    /// Runs `script` and ends its deadline once it has created `ready`, however long it takes to.
    fn expire_once_ready(script: String, ready: &std::path::Path) -> String {
        let spec = ProcSpec {
            prog: "sh".into(),
            args: vec!["-c".into(), script],
            stdin: vec![],
            deadline: Duration::from_secs(60),
        };
        run_group(&spec, |_| ready.exists(), wait_all_closed).unwrap_err()
    }

    // Exception to law-a-unit-test-calls-no-binary: the subject is the deadline of a real child.
    #[test_id(triuq4o)]
    #[test]
    fn a_program_still_running_at_its_deadline_is_an_error_naming_it() {
        let _spawns = SPAWNS.lock().unwrap_or_else(|e| e.into_inner());
        let spec = ProcSpec {
            prog: "sleep".into(),
            args: vec!["600".into()],
            stdin: vec![],
            deadline: Duration::from_millis(20),
        };
        let err = SysProc.run(&spec).unwrap_err();
        assert!(err.contains("exceeded its 20ms deadline"), "{err}");
    }

    // Exception to law-a-unit-test-calls-no-binary: the subject is signal delivery to a real child.
    #[test_id(tq33mqq)]
    #[test]
    fn a_program_past_its_deadline_gets_sigterm_before_it_is_killed() {
        let _spawns = SPAWNS.lock().unwrap_or_else(|e| e.into_inner());
        let dir = testkit::TempDir::new("sigterm");
        let (ready, marker) = (dir.path().join("ready"), dir.path().join("termed"));
        let script = format!(
            "trap \": > {}; exit 0\" TERM; : > {}; while :; do sleep 0.05; done",
            marker.display(),
            ready.display()
        );
        let err = expire_once_ready(script, &ready);
        assert!(err.contains("exceeded its"), "{err}");
        assert!(
            marker.exists(),
            "the program was killed without a SIGTERM first"
        );
    }

    // Exception to law-a-unit-test-calls-no-binary: the subject is signal delivery to a real child.
    #[test_id(t4vc04b)]
    #[test]
    fn a_program_that_ignores_sigterm_is_killed_after_the_grace() {
        let _spawns = SPAWNS.lock().unwrap_or_else(|e| e.into_inner());
        let dir = testkit::TempDir::new("sigkill");
        let (pidfile, ready) = (dir.path().join("pid"), dir.path().join("ready"));
        let termed = dir.path().join("termed");
        let script = format!(
            "echo $$ > {}; trap \": > {}\" TERM; : > {}; while :; do sleep 0.05; done",
            pidfile.display(),
            termed.display(),
            ready.display()
        );
        let err = expire_once_ready(script, &ready);
        assert!(err.contains("exceeded its"), "{err}");
        assert!(termed.exists(), "the program was not sent SIGTERM first");
        let pid: u32 = std::fs::read_to_string(&pidfile)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        assert!(
            !testkit::alive(pid),
            "the program that ignores SIGTERM outlived the run"
        );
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

    /// Counts the wakes of a future polled by hand.
    #[derive(Default)]
    struct Woken(AtomicU64);

    impl std::task::Wake for Woken {
        fn wake(self: Arc<Self>) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }

    fn poll(reached: &mut Reached, woken: &Arc<Woken>) -> std::task::Poll<()> {
        let waker = std::task::Waker::from(woken.clone());
        reached
            .as_mut()
            .poll(&mut std::task::Context::from_waker(&waker))
    }

    #[test_id(t8b1y9o)]
    #[test]
    fn a_virtual_clock_wakes_its_waiter_when_advanced_to_the_time_and_not_before() {
        let clock = VirtualClock::new(0);
        let woken = Arc::new(Woken::default());
        let mut reached = clock.reached(500);
        assert!(poll(&mut reached, &woken).is_pending());
        clock.advance_to(499);
        assert_eq!(woken.0.load(Ordering::SeqCst), 0, "woken early");
        assert!(poll(&mut reached, &woken).is_pending());
        clock.advance_to(500);
        assert_eq!(woken.0.load(Ordering::SeqCst), 1);
        assert!(poll(&mut reached, &woken).is_ready());
        assert!(poll(&mut clock.reached(500), &woken).is_ready());
    }

    #[test_id(tb00tuk)]
    #[test]
    fn a_held_time_is_reached_only_when_it_has_already_passed() {
        let woken = Arc::new(Woken::default());
        assert!(poll(&mut reached_unless_held(Some(500), 500), &woken).is_ready());
        assert!(poll(&mut reached_unless_held(Some(500), 501), &woken).is_pending());
        assert!(poll(&mut reached_unless_held(None, 0), &woken).is_ready());
    }

    #[test_id(tlhz61s)]
    #[test]
    fn a_virtual_clock_moved_by_a_step_wakes_every_waiter_that_is_due_and_keeps_the_rest() {
        let clock = VirtualClock::new(10);
        let (early, late) = (Arc::new(Woken::default()), Arc::new(Woken::default()));
        let mut due = [clock.reached(12), clock.reached(15)];
        let mut later = clock.reached(16);
        for r in &mut due {
            assert!(poll(r, &early).is_pending());
        }
        assert!(poll(&mut later, &late).is_pending());
        clock.advance(5);
        assert_eq!(early.0.load(Ordering::SeqCst), 2);
        assert_eq!(late.0.load(Ordering::SeqCst), 0);
        clock.advance(1);
        assert_eq!(late.0.load(Ordering::SeqCst), 1);
    }

    #[test_id(tjpf4ei)]
    #[test]
    fn the_wall_clock_wakes_its_waiter_when_the_time_comes() {
        struct Sends(std::sync::mpsc::Sender<()>);
        impl std::task::Wake for Sends {
            fn wake(self: Arc<Self>) {
                let _ = self.0.send(());
            }
        }
        let (tx, woken) = std::sync::mpsc::channel();
        let waker = std::task::Waker::from(Arc::new(Sends(tx)));
        let mut cx = std::task::Context::from_waker(&waker);
        let at = WallClock.now_ms() + 20;
        let mut reached = WallClock.reached(at);
        assert!(reached.as_mut().poll(&mut cx).is_pending());
        woken
            .recv_timeout(Duration::from_secs(5))
            .expect("the time came and nothing said so");
        assert!(WallClock.now_ms() >= at);
        assert!(reached.as_mut().poll(&mut cx).is_ready());
    }

    #[test_id(t6likx7)]
    #[test]
    fn a_waiter_dropped_before_its_time_is_forgotten_by_its_virtual_clock() {
        let clock = VirtualClock::new(0);
        let woken = Arc::new(Woken::default());
        let mut reached = clock.reached(500);
        assert!(poll(&mut reached, &woken).is_pending());
        drop(reached);
        assert!(held(&clock.0.waiting).wakers.is_empty());
        clock.advance_to(500);
        assert_eq!(woken.0.load(Ordering::SeqCst), 0);
    }

    #[test_id(t1sqhhi)]
    #[test]
    fn cancelling_a_wall_clock_waiter_ends_its_timer_thread_long_before_its_time() {
        let woken = Arc::new(Woken::default());
        let waker = std::task::Waker::from(woken.clone());
        let mut reached = WallReached {
            at_ms: WallClock.now_ms() + 3_600_000,
            alarm: Arc::default(),
            timer: None,
        };
        assert!(Pin::new(&mut reached)
            .poll(&mut Context::from_waker(&waker))
            .is_pending());
        let timer = reached.cancel().expect("a pending waiter has a timer");
        timer.join().unwrap();
        assert_eq!(woken.0.load(Ordering::SeqCst), 0);
    }

    #[test_id(t1ykcwv)]
    #[test]
    fn a_declared_empty_seed_asks_the_os_a_number_does_not_and_anything_else_is_refused() {
        let asked = std::cell::Cell::new(0);
        let os = || {
            asked.set(asked.get() + 1);
            Ok(99)
        };
        assert_eq!(declared_seed("", &os), Ok(99));
        assert_eq!(asked.get(), 1);
        assert_eq!(declared_seed(" 7 ", &os), Ok(7));
        assert_eq!(asked.get(), 1, "a number never asks the os");
        let bad = declared_seed("seven", &os).unwrap_err();
        assert!(bad.contains("SPIRA_SEED") && bad.contains("seven"), "{bad}");
        assert_eq!(asked.get(), 1);
        assert_eq!(
            declared_seed("", &|| Err("no entropy".into())),
            Err("no entropy".into())
        );
    }

    #[test_id(tke5ika)]
    #[test]
    fn two_os_seeds_differ() {
        assert_ne!(os_seed().unwrap(), os_seed().unwrap());
    }

    #[test_id(tm0w4vq)]
    #[test]
    fn same_seed_same_stream_and_seeds_differ() {
        let (mut a, mut b, mut c) = (SeededRng::new(7), SeededRng::new(7), SeededRng::new(8));
        let (x, y) = (a.next_u64(), b.next_u64());
        assert_eq!(x, y);
        assert_ne!(x, c.next_u64());
    }

    /// Signals each time the drain asks for more, which it does only once it has stored what it read before.
    struct Asking(std::io::PipeReader, std::sync::mpsc::Sender<()>);

    impl Read for Asking {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            let _ = self.1.send(());
            self.0.read(buf)
        }
    }

    fn soon() -> Instant {
        Instant::now() + Duration::from_secs(30)
    }

    #[test_id(trafdau)]
    #[test]
    fn a_drain_hands_over_what_has_arrived_while_the_writer_still_holds_the_pipe() {
        let (r, mut w) = std::io::pipe().unwrap();
        let (tx, asked) = std::sync::mpsc::channel();
        let d = drain("t-open", Asking(r, tx), Keep::All).unwrap();
        asked.recv().unwrap();
        w.write_all(b"so far").unwrap();
        asked.recv().unwrap();
        assert!(!d.is_closed());
        assert!(!d.wait_closed(Instant::now()));
        assert_eq!(d.take(), b"so far");
        w.write_all(b"later").unwrap();
        asked.recv().unwrap();
        assert_eq!(d.take(), b"", "what is read after a take is discarded");
    }

    #[test_id(td35iq4)]
    #[test]
    fn a_tail_drain_keeps_only_the_last_bytes_across_reads() {
        let (r, mut w) = std::io::pipe().unwrap();
        let (tx, asked) = std::sync::mpsc::channel();
        let d = drain("t-tail", Asking(r, tx), Keep::Tail(4)).unwrap();
        asked.recv().unwrap();
        for part in [b"abc".as_slice(), b"defgh"] {
            w.write_all(part).unwrap();
            asked.recv().unwrap();
        }
        drop(w);
        assert!(d.wait_closed(soon()));
        assert_eq!(d.take(), b"efgh");
    }

    #[test_id(tasobrd)]
    #[test]
    fn a_drain_is_closed_once_the_write_end_is_dropped() {
        let (r, w) = std::io::pipe().unwrap();
        let d = drain("t-eof", r, Keep::All).unwrap();
        assert!(!d.is_closed());
        drop(w);
        assert!(d.wait_closed(soon()));
        assert!(d.is_closed());
    }

    #[test_id(t8qxvlm)]
    #[test]
    fn joining_a_drain_returns_everything_written_before_the_write_end_closed() {
        let (r, mut w) = std::io::pipe().unwrap();
        let d = drain("t-join", r, Keep::All).unwrap();
        w.write_all(b"every byte").unwrap();
        drop(w);
        assert_eq!(d.join(), b"every byte");
    }
}
