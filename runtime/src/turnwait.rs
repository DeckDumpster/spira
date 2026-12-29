//! What the turn thread is waiting on, read from the kernel's own per-thread counters, and the
//! rule that lets the watchdog kick continue while that wait is a page fault on disk.
//!
//! macOS says that a thread waits for the disk and not whether a system call or a fault put it
//! there, so either is taken for the fault: [`judge`] excuses it for one period at most.

use std::fs::File;
use std::os::unix::fs::FileExt;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::offload::Pool;

/// The first token of a thread's `syscall` file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Syscall {
    Running,
    /// Blocked outside any system call: a fault.
    Outside,
    Number(u64),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Wait {
    Fault,
    Syscall(u64),
    Cpu,
    Unread,
}

impl Wait {
    pub fn name(self) -> &'static str {
        match self {
            Wait::Fault => "fault",
            Wait::Syscall(_) => "syscall",
            Wait::Cpu => "cpu",
            Wait::Unread => "unread",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Sample {
    pub thread: u64,
    pub state: char,
    /// Of the thread; on macOS, which counts them no closer, of the process.
    pub major_faults: u64,
    /// `utime + stime`, in clock ticks.
    pub cpu_ticks: u64,
    pub syscall: Syscall,
}

impl Sample {
    pub fn wait(&self) -> Wait {
        match self.syscall {
            Syscall::Running => Wait::Cpu,
            Syscall::Number(n) => Wait::Syscall(n),
            Syscall::Outside if self.state == 'D' => Wait::Fault,
            Syscall::Outside => Wait::Unread,
        }
    }
}

/// Where samples of the turn thread come from. Both calls run off the loop thread.
pub trait TurnProbe: Send + Sync {
    /// Called on the turn thread as a turn starts.
    fn turn_started(&self);
    fn sample(&self) -> Option<Sample>;
    /// The turn thread's kernel id once a turn has started on it.
    fn thread(&self) -> Option<u64> {
        None
    }
}

/// A probe and the pool its samples are taken on.
#[derive(Clone)]
pub struct Sampler {
    pub probe: Arc<dyn TurnProbe>,
    pub pool: Arc<Pool>,
}

impl Sampler {
    pub fn new(probe: Arc<dyn TurnProbe>) -> Self {
        Sampler {
            probe,
            pool: Pool::new(1, 1),
        }
    }
}

/// What one wake does with the kick of a turn held past `max_sleep`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Judged {
    pub kick: bool,
    pub excused_ms: u64,
    /// The excuse ran out at this wake.
    pub deadline: bool,
}

/// A turn held past `max_sleep` keeps its kick while the thread is in a fault and has not run
/// since the previous sample, until one watchdog period after it passed `max_sleep`.
pub fn judge(
    prev: Option<&Sample>,
    now: Option<&Sample>,
    held: Duration,
    max_sleep: Duration,
    period: Duration,
) -> Judged {
    let late = held.saturating_sub(max_sleep);
    if late > period {
        return Judged {
            deadline: true,
            ..Judged::default()
        };
    }
    let faulting = matches!((prev, now), (Some(p), Some(n))
        if n.wait() == Wait::Fault && n.cpu_ticks == p.cpu_ticks);
    if !faulting {
        return Judged::default();
    }
    Judged {
        kick: true,
        excused_ms: late.as_millis() as u64,
        deadline: false,
    }
}

const BUF: usize = 4096;

/// A thread's `stat` and `syscall` files, opened once and re-read from offset 0.
pub struct ThreadFiles {
    tid: u64,
    stat: File,
    syscall: File,
    stat_buf: Vec<u8>,
    syscall_buf: Vec<u8>,
}

impl ThreadFiles {
    pub fn open(stat: &Path, syscall: &Path, tid: u64) -> std::io::Result<Self> {
        Ok(ThreadFiles {
            tid,
            stat: File::open(stat)?,
            syscall: File::open(syscall)?,
            stat_buf: vec![0; BUF],
            syscall_buf: vec![0; BUF],
        })
    }

    pub fn tid(&self) -> u64 {
        self.tid
    }

    pub fn read(&mut self) -> Option<Sample> {
        let n = self.stat.read_at(&mut self.stat_buf, 0).ok()?; // loop-safe: runs on the sampler pool, procfs answers from memory
        let (state, major_faults, cpu_ticks) =
            parse_stat(std::str::from_utf8(&self.stat_buf[..n]).ok()?)?;
        let n = self.syscall.read_at(&mut self.syscall_buf, 0).ok()?; // loop-safe: runs on the sampler pool, procfs answers from memory
        let syscall = parse_syscall(std::str::from_utf8(&self.syscall_buf[..n]).ok()?)?;
        Some(Sample {
            thread: self.tid,
            state,
            major_faults,
            cpu_ticks,
            syscall,
        })
    }
}

/// State (field 3), `majflt` (field 12) and `utime + stime` (fields 14 and 15). The command name
/// is field 2 and may hold spaces and parentheses, so fields are counted after the last `)`.
pub fn parse_stat(line: &str) -> Option<(char, u64, u64)> {
    let rest = &line[line.rfind(')')? + 1..];
    let mut f = rest.split_whitespace();
    let state = f.next()?.chars().next()?;
    let mut f = f.skip(8);
    let major_faults = f.next()?.parse().ok()?;
    let mut f = f.skip(1);
    let utime: u64 = f.next()?.parse().ok()?;
    let stime: u64 = f.next()?.parse().ok()?;
    Some((state, major_faults, utime + stime))
}

pub fn parse_syscall(line: &str) -> Option<Syscall> {
    match line.split_whitespace().next()? {
        "running" => Some(Syscall::Running),
        "-1" => Some(Syscall::Outside),
        n => n.parse().ok().map(Syscall::Number),
    }
}

/// A thread of this process as its counters are read.
#[cfg(target_os = "linux")]
type OwnThread = ThreadFiles;

#[cfg(target_os = "linux")]
fn own_thread(tid: u64) -> Option<OwnThread> {
    let dir = Path::new(system_paths::PROC)
        .join("self/task")
        .join(tid.to_string());
    ThreadFiles::open(&dir.join("stat"), &dir.join("syscall"), tid).ok()
}

/// A thread of this process as its counters are read.
#[cfg(target_os = "macos")]
struct OwnThread {
    tid: u64,
}

#[cfg(target_os = "macos")]
fn own_thread(tid: u64) -> Option<OwnThread> {
    Some(OwnThread { tid })
}

#[cfg(target_os = "macos")]
impl OwnThread {
    fn tid(&self) -> u64 {
        self.tid
    }

    fn read(&mut self) -> Option<Sample> {
        let s = crate::ports::thread::status(self.tid)?;
        let (state, syscall) = match (s.running, s.uninterruptible) {
            (true, _) => ('R', Syscall::Running),
            (_, true) => ('D', Syscall::Outside),
            _ => ('S', Syscall::Outside),
        };
        Some(Sample {
            thread: self.tid,
            state,
            major_faults: spira_config::proc_table::page_ins(std::process::id())?,
            cpu_ticks: s.cpu_ticks,
            syscall,
        })
    }
}

/// The live probe: the kernel's own counters of the turn thread.
pub struct ProcProbe {
    files: Mutex<Option<OwnThread>>,
    base: AtomicU64,
    tid: AtomicU64,
}

impl ProcProbe {
    pub fn new() -> Self {
        ProcProbe {
            files: Mutex::new(None),
            base: AtomicU64::new(0),
            tid: AtomicU64::new(0),
        }
    }

    fn files(&self) -> std::sync::MutexGuard<'_, Option<OwnThread>> {
        self.files.lock().unwrap_or_else(|e| e.into_inner()) // loop-safe: held for one procfs read
    }
}

impl Default for ProcProbe {
    fn default() -> Self {
        Self::new()
    }
}

impl TurnProbe for ProcProbe {
    fn turn_started(&self) {
        let Some(tid) = crate::ports::thread::own_id() else {
            return;
        };
        self.tid.store(tid, Ordering::Relaxed);
        let mut files = self.files();
        if files.as_ref().is_none_or(|f| f.tid() != tid) {
            *files = own_thread(tid);
        }
        if let Some(s) = files.as_mut().and_then(|f| f.read()) {
            self.base.store(s.major_faults, Ordering::Relaxed);
        }
    }

    fn thread(&self) -> Option<u64> {
        Some(self.tid.load(Ordering::Relaxed)).filter(|t| *t != 0)
    }

    fn sample(&self) -> Option<Sample> {
        let mut s = self.files().as_mut()?.read()?;
        s.major_faults = s
            .major_faults
            .saturating_sub(self.base.load(Ordering::Relaxed));
        Some(s)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MAX: Duration = Duration::from_secs(10);
    const PERIOD: Duration = Duration::from_secs(30);

    fn fault(cpu: u64) -> Sample {
        Sample {
            thread: 7,
            state: 'D',
            major_faults: 1,
            cpu_ticks: cpu,
            syscall: Syscall::Outside,
        }
    }

    fn judged(prev: &Sample, now: &Sample, held_s: u64) -> Judged {
        judge(
            Some(prev),
            Some(now),
            Duration::from_secs(held_s),
            MAX,
            PERIOD,
        )
    }

    #[test_id(t6rtzy9)]
    #[test]
    fn a_fault_with_no_cpu_since_the_last_sample_is_excused_and_says_for_how_long() {
        let j = judged(&fault(5), &fault(5), 12);
        assert_eq!((j.kick, j.excused_ms, j.deadline), (true, 2_000, false));
    }

    #[test_id(tx9bcsb)]
    #[test]
    fn a_fault_after_cpu_one_tick_higher_is_not_excused() {
        assert_eq!(judged(&fault(5), &fault(6), 12), Judged::default());
    }

    #[test_id(tcr8u13)]
    #[test]
    fn running_a_system_call_and_no_sample_are_not_excused() {
        let on_cpu = Sample {
            state: 'R',
            syscall: Syscall::Running,
            ..fault(5)
        };
        let in_call = Sample {
            state: 'S',
            syscall: Syscall::Number(0),
            ..fault(5)
        };
        assert_eq!(judged(&fault(5), &on_cpu, 12), Judged::default());
        assert_eq!(judged(&fault(5), &in_call, 12), Judged::default());
        assert_eq!(
            judge(Some(&fault(5)), None, Duration::from_secs(12), MAX, PERIOD),
            Judged::default()
        );
        assert_eq!(
            judge(None, Some(&fault(5)), Duration::from_secs(12), MAX, PERIOD),
            Judged::default()
        );
    }

    #[test_id(t5k8qvz)]
    #[test]
    fn the_excuse_ends_after_one_watchdog_period_past_max_sleep() {
        assert!(judged(&fault(5), &fault(5), 40).kick);
        let j = judged(&fault(5), &fault(5), 41);
        assert_eq!((j.kick, j.deadline), (false, true));
    }

    #[test_id(touotml)]
    #[test]
    fn the_stat_fields_are_counted_after_a_command_name_holding_spaces_and_parens() {
        let line = "42 (a) b (c) D 1 2 3 4 5 6 7 8 99 10 11 12 13 14";
        assert_eq!(parse_stat(line), Some(('D', 99, 23)));
    }

    #[test_id(thw459j)]
    #[test]
    fn a_stand_in_for_a_thread_blocked_in_a_fault_reads_as_a_fault() {
        let d = testkit::TempDir::new("turnwait-fault");
        let (stat, syscall) = (d.path().join("stat"), d.path().join("syscall"));
        std::fs::write(
            &stat,
            "9 (spira-runtime) D 1 1 1 0 -1 4194560 100 0 3 0 4 5 0 0 20 0 1 0 1 1 1\n",
        )
        .unwrap();
        std::fs::write(&syscall, "-1 0x7ffc00000000 0x55d000001000\n").unwrap();
        let mut files = ThreadFiles::open(&stat, &syscall, 9).unwrap();
        let s = files.read().unwrap();
        assert_eq!(s.wait(), Wait::Fault);
        assert_eq!((s.major_faults, s.cpu_ticks, s.thread), (3, 9, 9));
    }

    #[test_id(tt00zng)]
    #[test]
    fn live_threads_read_cpu_while_spinning_and_the_read_syscall_while_blocked_on_a_pipe() {
        use std::io::Read;
        use std::sync::atomic::AtomicBool;
        use std::sync::mpsc;

        let stop = Arc::new(AtomicBool::new(false));
        let (tid_tx, tid_rx) = mpsc::channel();
        let spin = {
            let (stop, tid_tx) = (stop.clone(), tid_tx.clone());
            std::thread::spawn(move || {
                tid_tx
                    .send((true, crate::ports::thread::own_id().unwrap()))
                    .unwrap();
                while !stop.load(Ordering::Relaxed) {
                    std::hint::spin_loop();
                }
            })
        };
        let (pipe_r, pipe_w) = std::io::pipe().unwrap();
        let block = std::thread::spawn(move || {
            tid_tx
                .send((false, crate::ports::thread::own_id().unwrap()))
                .unwrap();
            let mut r = pipe_r;
            let _ = r.read(&mut [0u8; 1]);
        });
        let mut tids = [tid_rx.recv().unwrap(), tid_rx.recv().unwrap()];
        tids.sort();
        let tids = [tids[1].1, tids[0].1];
        let (mut a, mut b) = (own_thread(tids[0]).unwrap(), own_thread(tids[1]).unwrap());
        // macOS says that a thread waits, not in which call.
        #[cfg(target_os = "linux")]
        let in_read = Wait::Syscall(libc::SYS_read as u64);
        #[cfg(target_os = "macos")]
        let in_read = Wait::Unread;
        let want_cpu = |f: &mut OwnThread| f.read().is_some_and(|s| s.wait() == Wait::Cpu);
        let want_read = |f: &mut OwnThread| {
            f.read()
                .is_some_and(|s| s.wait() == in_read && s.state == 'S')
        };
        // clock-safe: the threads are made runnable or blocked by the kernel; the loop ends on the state itself
        let cpu = (0..20_000).any(|_| want_cpu(&mut a));
        let blocked = (0..20_000).any(|_| want_read(&mut b));
        let ok = cpu && blocked;
        stop.store(true, Ordering::Relaxed);
        drop(pipe_w);
        spin.join().unwrap();
        block.join().unwrap();
        assert!(
            ok,
            "the spinning thread reads cpu and the pipe reader reads the read syscall"
        );
    }

    #[test_id(t7kvjyf)]
    #[test]
    fn the_live_probe_has_no_sample_before_a_turn_and_reads_the_turn_thread_after_it() {
        std::thread::spawn(|| {
            let probe = ProcProbe::new();
            assert_eq!((probe.thread(), probe.sample()), (None, None));
            probe.turn_started();
            let tid = crate::ports::thread::own_id().unwrap();
            assert_eq!(probe.thread(), Some(tid));
            let s = probe.sample().unwrap();
            assert_eq!(s.thread, tid);
            let raw = own_thread(tid).unwrap().read().unwrap();
            assert!(s.major_faults <= raw.major_faults);
        })
        .join()
        .unwrap();
    }
}
