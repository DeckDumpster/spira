//! `stall-capture [<secs> <periods>] <test command…>`: nextest's wrapper for every test. The test
//! runs as the child, in its own process group, so nextest's group-wide SIGTERM reaches this
//! process alone. Before the test is killed, the one child pid is read and printed.
//!
//! The deadline is `secs * periods` of the test's own time: its wall time less what its threads
//! spent ready to run, waiting for a CPU, or blocked waiting on block IO. nextest counts wall time and labels every test it
//! terminates `TIMEOUT`, so its timer is only a backstop past this one: a test past its own
//! deadline is captured and killed here, then this process stays until nextest ends it.
//!
//! Without the two numbers the test has only nextest's wall-clock timer.
//!
//! A capture never decides a verdict: whatever cannot be read becomes one `stall-capture:` line
//! saying why, the kill follows within [`BACKTRACE_WAIT`] plus [`REAP_GRACE`] either way, and the
//! exit is the child's.

use spira_config::bounded::{bounded_for, EXIT_DEADLINE};
use std::collections::{BTreeMap, HashMap};
use std::io::Write;
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::PathBuf;
use std::process::{Command, ExitCode};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const TAG: &str = "stall-capture:";
const BACKTRACE_WAIT: Duration = Duration::from_secs(2);
const REAP_GRACE: Duration = Duration::from_millis(500);
const POLL: Duration = Duration::from_millis(100);
const MAX_THREADS: usize = 64;
const MAX_BACKTRACE_LINES: usize = 80;
/// The wait channels of a thread blocked on block IO; any other uninterruptible sleep is its own.
const BLOCK_IO_WCHANS: [&str; 13] = [
    "__folio_lock",
    "__iomap_dio_rw",
    "__lock_buffer",
    "__wait_on_buffer",
    "balance_dirty_pages",
    "blk_io_schedule",
    "blk_mq_get_tag",
    "folio_wait_bit",
    "folio_wait_bit_common",
    "folio_wait_writeback",
    "jbd2_log_wait_commit",
    "rq_qos_wait",
    "submit_bio_wait",
];
const BACKTRACE_PROGRAM: &str = "eu-stack";
// prctl(PR_SET_PTRACER, PR_SET_PTRACER_ANY): Yama otherwise refuses eu-stack a non-descendant tracee
#[cfg(target_os = "linux")]
const PR_SET_PTRACER: libc::c_int = 0x5961_6d61;
#[cfg(target_os = "linux")]
const PR_SET_PTRACER_ANY: libc::c_ulong = -1i64 as libc::c_ulong;
const SIGNALS: [libc::c_int; 3] = [libc::SIGTERM, libc::SIGINT, libc::SIGHUP];

fn say(out: &mut impl Write, line: &str) {
    let _ = writeln!(out, "{TAG} {line}");
}

fn why(e: &std::io::Error) -> String {
    let text = e.to_string();
    text.split(" (os error").next().unwrap_or(&text).to_string()
}

fn say_file(out: &mut impl Write, path: &str, label: &str) {
    match std::fs::read_to_string(path).map(|t| t.trim_end().to_string()) {
        Err(e) => say(out, &format!("{label}: unreadable: {}", why(&e))),
        Ok(t) if t.is_empty() => say(out, &format!("{label}: empty")),
        Ok(t) => t.lines().for_each(|l| say(out, &format!("{label}: {l}"))),
    }
}

/// What each thread is doing: a Mac names no wait channel.
#[cfg(target_os = "macos")]
fn say_threads(out: &mut impl Write, pid: u32) {
    let threads = match spira_provider_sdk::thread::of(pid) {
        Ok(t) => t,
        Err(e) => return say(out, &format!("threads: unreadable: {}", why(&e))),
    };
    for (id, name, doing) in threads.iter().take(MAX_THREADS) {
        let name = if name.is_empty() { "?" } else { name };
        say(out, &format!("threads: thread {id} {name}: {doing}"));
    }
    if let Some(more @ 1..) = threads.len().checked_sub(MAX_THREADS) {
        say(out, &format!("threads: {more} more not listed"));
    }
}

#[cfg(target_os = "linux")]
fn say_threads(out: &mut impl Write, pid: u32) {
    let tids = match std::fs::read_dir(format!("{}/{pid}/task", system_paths::PROC)) {
        Ok(d) => {
            let mut t: Vec<u32> = d
                .flatten()
                .filter_map(|e| e.file_name().to_str()?.parse().ok())
                .collect();
            t.sort_unstable();
            t
        }
        Err(e) => {
            return say(
                out,
                &format!(
                    "wchan: unreadable: cannot list {}/{pid}/task: {}",
                    system_paths::PROC,
                    why(&e)
                ),
            )
        }
    };
    for tid in tids.iter().take(MAX_THREADS) {
        let task = |f: &str| {
            std::fs::read_to_string(format!("{}/{pid}/task/{tid}/{f}", system_paths::PROC))
                .map(|t| t.trim_end().to_string())
        };
        let comm = task("comm").unwrap_or_else(|_| "?".into());
        match task("wchan") {
            Ok(w) if w.is_empty() || w == "0" => say(
                out,
                &format!("wchan: thread {tid} {comm}: running (no wait channel)"),
            ),
            Ok(w) => say(out, &format!("wchan: thread {tid} {comm}: {w}")),
            Err(e) => say(
                out,
                &format!("wchan: thread {tid} {comm}: unreadable: {}", why(&e)),
            ),
        }
    }
    if tids.len() > MAX_THREADS {
        say(
            out,
            &format!(
                "wchan: {} more threads not listed",
                tids.len() - MAX_THREADS
            ),
        );
    }
}

fn program_on_path(name: &str, path: Option<std::ffi::OsString>) -> Option<PathBuf> {
    std::env::split_paths(&path?)
        .map(|d| d.join(name))
        .find(|p| p.is_file())
}

/// `eu-stack -p <pid>`'s output, or why there is none; bounded by [`BACKTRACE_WAIT`].
fn backtrace(pid: u32, path: Option<std::ffi::OsString>) -> Result<Vec<String>, String> {
    let program = program_on_path(BACKTRACE_PROGRAM, path)
        .ok_or_else(|| format!("{BACKTRACE_PROGRAM} is not on PATH"))?;
    let unfinished = || {
        format!(
            "{BACKTRACE_PROGRAM} did not finish in {}s",
            BACKTRACE_WAIT.as_secs()
        )
    };
    let (done, seen) = std::sync::mpsc::channel();
    // `bounded` kills a program that overruns, but spawn, reap and pipe reads can each block
    // past that (uninterruptible sleep, a descendant holding the pipe), so none runs here.
    std::thread::spawn(move || {
        let output = bounded_for(&program, &BACKTRACE_WAIT.as_secs().to_string())
            .args(["-p", &pid.to_string()])
            .output();
        let _ = done.send(output);
    });
    let output = seen
        .recv_timeout(BACKTRACE_WAIT + REAP_GRACE)
        .map_err(|_| unfinished())?
        .map_err(|e| format!("cannot run {BACKTRACE_PROGRAM}: {}", why(&e)))?;
    if output.status.code() == Some(EXIT_DEADLINE) {
        return Err(unfinished());
    }
    let text = String::from_utf8_lossy(&output.stdout);
    if !output.status.success() || text.trim().is_empty() {
        let err = String::from_utf8_lossy(&output.stderr);
        let reason = err.trim().replace('\n', "; ");
        return Err(format!(
            "{BACKTRACE_PROGRAM} exited {}: {}",
            output
                .status
                .code()
                .map_or_else(|| "by signal".to_string(), |c| c.to_string()),
            if reason.is_empty() {
                "no output"
            } else {
                &reason
            }
        ));
    }
    Ok(text.trim_end().lines().map(str::to_string).collect())
}

fn say_backtrace(out: &mut impl Write, pid: u32, path: Option<std::ffi::OsString>) {
    match backtrace(pid, path) {
        Err(e) => say(out, &format!("backtrace: unavailable: {e}")),
        Ok(lines) => {
            lines
                .iter()
                .take(MAX_BACKTRACE_LINES)
                .for_each(|l| say(out, &format!("backtrace: {l}")));
            if lines.len() > MAX_BACKTRACE_LINES {
                say(
                    out,
                    &format!(
                        "backtrace: {} more lines not shown",
                        lines.len() - MAX_BACKTRACE_LINES
                    ),
                );
            }
        }
    }
}

/// The time the threads of a process tree spent ready to run, waiting for a CPU, from each
/// thread's `schedstat`. A thread that has exited keeps the last value read of it. macOS counts it
/// for a whole process, so there a process does.
#[derive(Default)]
struct CpuWait {
    last_ns: HashMap<u32, u64>,
    unreadable: Option<String>,
}

impl CpuWait {
    #[cfg(target_os = "macos")]
    fn poll(&mut self, proc: &str, root: u32) -> Duration {
        use spira_provider_sdk::process::cpu_wait;
        if proc != system_paths::PROC {
            return self.poll_in(proc, root);
        }
        let mut pids = vec![root];
        while let Some(pid) = pids.pop() {
            if let Some(waited) = cpu_wait(pid) {
                let seen = self.last_ns.entry(pid).or_default();
                *seen = (*seen).max(waited.as_nanos() as u64);
            }
            pids.extend(spira_config::bounded::children(pid));
        }
        Duration::from_nanos(self.last_ns.values().sum())
    }

    #[cfg(not(target_os = "macos"))]
    fn poll(&mut self, proc: &str, root: u32) -> Duration {
        self.poll_in(proc, root)
    }

    fn poll_in(&mut self, proc: &str, root: u32) -> Duration {
        each_thread(proc, root, |thread| {
            let Ok((tid, dir)) = thread else { return };
            match std::fs::read_to_string(format!("{dir}/schedstat")) {
                Ok(t) => {
                    if let Some(ns) = t.split_whitespace().nth(1).and_then(|w| w.parse().ok()) {
                        let seen = self.last_ns.entry(tid).or_default();
                        *seen = (*seen).max(ns);
                    }
                }
                Err(e) => self.unreadable = Some(why(&e)),
            }
        });
        Duration::from_nanos(self.last_ns.values().sum())
    }
}

/// The time the threads of a process tree spent blocked waiting on block IO. A thread that has
/// exited keeps the last value read of it.
///
/// `stat`'s `delayacct_blkio_ticks` reads 0 unless kernel delay accounting is on, which it is not
/// by default, so each poll also samples: a thread found in uninterruptible sleep on a block-IO
/// wait channel is charged the time since the poll before. The larger of the two is its wait.
#[derive(Default)]
struct IoWait {
    threads: BTreeMap<u32, ThreadIo>,
    polled_at: Duration,
    unreadable: Option<String>,
    /// Why a thread in uninterruptible sleep could not be told blocked on block IO or not.
    unjudged: Option<String>,
}

#[derive(Default)]
struct ThreadIo {
    sampled: Duration,
    accounted: Duration,
}

impl IoWait {
    /// `wall` is the test's age at this poll.
    fn poll_in(&mut self, proc: &str, root: u32, wall: Duration) -> Duration {
        let interval = wall.saturating_sub(self.polled_at);
        self.polled_at = wall;
        each_thread(proc, root, |thread| {
            let read = thread.and_then(|(tid, dir)| Ok((tid, sample_io(&dir)?)));
            match read {
                Ok((tid, sample)) => {
                    let seen = self.threads.entry(tid).or_default();
                    seen.accounted = seen.accounted.max(sample.accounted);
                    match sample.blocked {
                        Ok(true) => seen.sampled += interval,
                        Ok(false) => {}
                        Err(e) => self.unjudged = Some(format!("wchan: {}", why(&e))),
                    }
                }
                Err(e) => self.unreadable = Some(why(&e)),
            }
        });
        self.threads
            .values()
            .map(|t| t.sampled.max(t.accounted))
            .sum()
    }
}

struct Sample {
    /// Whether the thread is blocked on block IO now.
    blocked: std::io::Result<bool>,
    /// The block-IO wait the kernel has accounted to it.
    accounted: Duration,
}

fn sample_io(task: &str) -> std::io::Result<Sample> {
    let read = |f: &str| std::fs::read_to_string(format!("{task}/{f}"));
    let stat = read("stat")?;
    // fields from 3 (state) on follow the command name, which may itself hold spaces and ')'
    let mut fields = stat
        .rsplit_once(')')
        .map_or("", |(_, rest)| rest)
        .split_whitespace();
    let state = fields.next();
    let ticks: u64 = fields.nth(38).and_then(|f| f.parse().ok()).unwrap_or(0);
    let blocked = if state == Some("D") {
        // a compiler-split function is named `<function>.<suffix>`
        read("wchan")
            .map(|w| BLOCK_IO_WCHANS.contains(&w.trim_end().split('.').next().unwrap_or_default()))
    } else {
        Ok(false)
    };
    Ok(Sample {
        blocked,
        accounted: Duration::from_secs(ticks) / ticks_per_second() as u32,
    })
}

fn ticks_per_second() -> libc::c_long {
    // SAFETY: sysconf only reads a system constant.
    unsafe { libc::sysconf(libc::_SC_CLK_TCK) }.max(1)
}

/// Visits every thread of `root`'s process tree as `(tid, task directory)`. Only a `root` that
/// cannot be listed is an error: any other process has simply exited.
fn each_thread(proc: &str, root: u32, mut visit: impl FnMut(std::io::Result<(u32, String)>)) {
    let mut pids = vec![root];
    while let Some(pid) = pids.pop() {
        let dir = format!("{proc}/{pid}/task");
        let tasks = match std::fs::read_dir(&dir) {
            Ok(t) => t,
            Err(e) => {
                if pid == root {
                    visit(Err(e));
                }
                continue;
            }
        };
        for tid in tasks
            .flatten()
            .filter_map(|e| e.file_name().to_str()?.parse::<u32>().ok())
        {
            let task = format!("{dir}/{tid}");
            if let Ok(kids) = std::fs::read_to_string(format!("{task}/children")) {
                pids.extend(
                    kids.split_whitespace()
                        .filter_map(|w| w.parse::<u32>().ok()),
                );
            }
            visit(Ok((tid, task)));
        }
    }
}

/// Everything subtracted from a test's wall time.
#[derive(Default)]
struct Waits {
    cpu: CpuWait,
    io: IoWait,
}

impl Waits {
    /// Polls the tree and says whether the test is past `deadline` on its own time at `wall`.
    fn past_deadline(&mut self, proc: &str, root: u32, wall: Duration, deadline: Duration) -> bool {
        let cpu = self.cpu.poll(proc, root);
        let io = self.io.poll_in(proc, root, wall);
        past_own_deadline(wall, cpu + io, deadline)
    }
}

fn past_own_deadline(wall: Duration, waited: Duration, deadline: Duration) -> bool {
    wall.saturating_sub(waited) >= deadline
}

struct Watch {
    started: Instant,
    wait: Mutex<Waits>,
    ended_at_deadline: AtomicBool,
    capturing: Mutex<()>,
}

fn wait_for_capture(watch: &Watch) {
    drop(watch.capturing.lock().unwrap_or_else(|e| e.into_inner()));
}

fn say_wait(
    out: &mut impl Write,
    label: &str,
    on: &str,
    read: Result<Duration, &str>,
    wall: Duration,
) {
    match read {
        Err(e) => say(out, &format!("{label}: unreadable: {e}")),
        Ok(waited) => say(
            out,
            &format!(
                "{label}: {:.2}s of its {:.2}s wall time was spent waiting {on}",
                waited.as_secs_f64(),
                wall.as_secs_f64()
            ),
        ),
    }
}

fn say_waits(out: &mut impl Write, proc: &str, pid: u32, wall: Duration, waits: &mut Waits) {
    let cpu = waits.cpu.poll(proc, pid);
    let io = waits.io.poll_in(proc, pid, wall);
    let cpu = match &waits.cpu.unreadable {
        Some(e) if waits.cpu.last_ns.is_empty() => Err(e.as_str()),
        _ => Ok(cpu),
    };
    say_wait(out, "cpu-wait", "for a CPU", cpu, wall);
    let io = match &waits.io.unreadable {
        Some(e) if waits.io.threads.is_empty() => Err(e.as_str()),
        _ => Ok(io),
    };
    say_wait(out, "io-wait", "on block IO", io, wall);
    if let Some(e) = &waits.io.unjudged {
        say(out, &format!("io-wait: unreadable: {e}"));
    }
}

fn capture(out: &mut impl Write, pid: u32, path: Option<std::ffi::OsString>, watch: &Watch) {
    say(
        out,
        &format!("test process {pid} is being ended at its slow timeout; what it was blocked on:"),
    );
    say_waits(
        out,
        system_paths::PROC,
        pid,
        watch.started.elapsed(),
        &mut watch.wait.lock().unwrap_or_else(|e| e.into_inner()),
    );
    say_threads(out, pid);
    say_file(
        out,
        &format!("{}/{pid}/stack", system_paths::PROC),
        "kernel stack",
    );
    say_file(out, &format!("{}/{pid}/io", system_paths::PROC), "io");
    for kind in ["io", "cpu"] {
        say_file(
            out,
            &format!("{}/{kind}", system_paths::PROC_PRESSURE),
            &format!("pressure {kind}"),
        );
    }
    say_backtrace(out, pid, path);
    let _ = out.flush();
}

fn signal_set() -> libc::sigset_t {
    // SAFETY: sigemptyset/sigaddset only write the set they are handed.
    unsafe {
        let mut set: libc::sigset_t = std::mem::zeroed();
        libc::sigemptyset(&mut set);
        SIGNALS.iter().for_each(|s| {
            libc::sigaddset(&mut set, *s);
        });
        set
    }
}

fn main() -> ExitCode {
    let args: Vec<std::ffi::OsString> = std::env::args_os().skip(1).collect();
    let number = |i: usize| {
        args.get(i)?
            .to_str()?
            .parse::<u64>()
            .ok()
            .filter(|n| *n > 0)
    };
    let (own_deadline, command) = match (number(0), number(1)) {
        (Some(secs), Some(periods)) => (
            Some(Duration::from_secs(secs.saturating_mul(periods))),
            &args[2..],
        ),
        _ => (None, &args[..]),
    };
    let Some((program, rest)) = command.split_first() else {
        eprintln!("{TAG} usage: stall-capture [<secs> <periods>] <test command…>");
        return ExitCode::from(2);
    };
    let set = signal_set();
    // SAFETY: blocks the signals in this thread before any thread or child exists, so each is
    // taken by the watcher's sigwait and by nothing else; the child's pre_exec unblocks them.
    unsafe { libc::pthread_sigmask(libc::SIG_BLOCK, &set, std::ptr::null_mut()) };
    // batch-job: the test is the call, and nextest bounds it
    let mut command = Command::new(program);
    command.args(rest);
    // SAFETY: only async-signal-safe calls run between fork and exec.
    unsafe {
        command.pre_exec(move || {
            libc::setpgid(0, 0);
            spira_provider_sdk::host::die_with_parent();
            #[cfg(target_os = "linux")]
            libc::prctl(PR_SET_PTRACER, PR_SET_PTRACER_ANY, 0, 0, 0);
            libc::pthread_sigmask(libc::SIG_UNBLOCK, &set, std::ptr::null_mut());
            Ok(())
        });
    }
    let mut child = match command.spawn() {
        Ok(c) => c,
        Err(e) => {
            eprintln!(
                "{TAG} cannot run {}: {}",
                program.to_string_lossy(),
                why(&e)
            );
            return ExitCode::from(127);
        }
    };
    let pid = child.id();
    let watch = Arc::new(Watch {
        started: Instant::now(),
        wait: Mutex::default(),
        ended_at_deadline: AtomicBool::new(false),
        capturing: Mutex::default(),
    });
    let kill_group = move || {
        let _ = spira_provider_sdk::process::kill_group(pid as libc::pid_t);
    };
    let signalled = Arc::clone(&watch);
    std::thread::spawn(move || {
        let mut sig: libc::c_int = 0;
        // SAFETY: `set` is a valid sigset and `sig` a valid out pointer.
        if unsafe { libc::sigwait(&set, &mut sig) } == 0 {
            if signalled.ended_at_deadline.load(Ordering::SeqCst) {
                wait_for_capture(&signalled);
                std::process::exit(1);
            }
            capture(
                &mut std::io::stderr().lock(),
                pid,
                std::env::var_os("PATH"),
                &signalled,
            );
            kill_group();
        }
    });
    let monitored = Arc::clone(&watch);
    // IO wait is sampled, so the tree is polled even with no deadline to judge: a capture at
    // nextest's signal would otherwise charge the whole run to one sample.
    std::thread::spawn(move || loop {
        std::thread::sleep(POLL);
        let past = monitored
            .wait
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .past_deadline(
                system_paths::PROC,
                pid,
                monitored.started.elapsed(),
                own_deadline.unwrap_or(Duration::MAX),
            );
        if past {
            let _capturing = monitored
                .capturing
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            monitored.ended_at_deadline.store(true, Ordering::SeqCst);
            capture(
                &mut std::io::stderr().lock(),
                pid,
                std::env::var_os("PATH"),
                &monitored,
            );
            kill_group();
            return;
        }
    });
    let status = match child.wait() {
        Ok(s) => s,
        Err(e) => {
            eprintln!("{TAG} waiting for the test: {}", why(&e));
            return ExitCode::from(127);
        }
    };
    if watch.ended_at_deadline.load(Ordering::SeqCst) {
        loop {
            std::thread::park();
        }
    }
    match status.signal() {
        Some(sig) => {
            // SAFETY: restores the default action and re-raises, so nextest sees the test's own signal.
            unsafe {
                libc::signal(sig, libc::SIG_DFL);
                libc::pthread_sigmask(libc::SIG_UNBLOCK, &signal_set(), std::ptr::null_mut());
                libc::raise(sig);
            }
            ExitCode::from(128u8.wrapping_add(sig as u8))
        }
        None => ExitCode::from(status.code().unwrap_or(1) as u8),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use spira_test_id::test_id;

    fn thread(proc: &testkit::TempDir, pid: u32, tid: u32, waited_ns: u64, children: &str) {
        let dir = proc.path().join(format!("{pid}/task/{tid}"));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("schedstat"), format!("999 {waited_ns} 3\n")).unwrap();
        std::fs::write(dir.join("children"), children).unwrap();
    }

    #[test_id(t3wjkfd)]
    #[test]
    fn a_signal_after_the_deadline_waits_for_the_capture_to_finish() {
        let watch = Arc::new(Watch {
            started: Instant::now(),
            wait: Mutex::default(),
            ended_at_deadline: AtomicBool::new(true),
            capturing: Mutex::default(),
        });
        let guard = watch.capturing.lock().unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        let waiter = Arc::clone(&watch);
        let t = std::thread::spawn(move || {
            wait_for_capture(&waiter);
            tx.send(()).unwrap();
        });
        assert!(rx.try_recv().is_err());
        drop(guard);
        rx.recv().unwrap();
        t.join().unwrap();
    }

    #[test_id(tw5cahe)]
    #[test]
    fn time_waiting_for_a_cpu_is_summed_over_every_thread_of_the_process_tree() {
        let proc = testkit::TempDir::new("cpu-wait-tree");
        thread(&proc, 10, 10, 1_000_000_000, "11");
        thread(&proc, 10, 12, 250_000_000, "");
        thread(&proc, 11, 11, 2_000_000_000, "");
        let waited = CpuWait::default().poll_in(proc.path().to_str().unwrap(), 10);
        assert_eq!(waited, Duration::from_millis(3250));
    }

    #[test_id(t6imfgm)]
    #[test]
    fn a_thread_that_exited_keeps_the_wait_last_read_of_it() {
        let proc = testkit::TempDir::new("cpu-wait-exited");
        thread(&proc, 10, 10, 4_000_000_000, "");
        let root = proc.path().to_str().unwrap();
        let mut wait = CpuWait::default();
        wait.poll_in(root, 10);
        std::fs::remove_dir_all(proc.path().join("10")).unwrap();
        assert_eq!(wait.poll_in(root, 10), Duration::from_secs(4));
    }

    /// A thread as a host with delay accounting off presents it: field 42 of `stat` reads 0.
    fn task(proc: &testkit::TempDir, pid: u32, tid: u32, state: &str, wchan: &str) {
        task_accounted(proc, pid, tid, state, wchan, 0);
    }

    fn task_accounted(
        proc: &testkit::TempDir,
        pid: u32,
        tid: u32,
        state: &str,
        wchan: &str,
        blkio_ticks: u64,
    ) {
        let dir = proc.path().join(format!("{pid}/task/{tid}"));
        std::fs::create_dir_all(&dir).unwrap();
        let before_ticks = vec!["0"; 38].join(" ");
        std::fs::write(
            dir.join("stat"),
            format!("{tid} (a ) name) {state} {before_ticks} {blkio_ticks} 0\n"),
        )
        .unwrap();
        std::fs::write(dir.join("wchan"), wchan).unwrap();
        std::fs::write(dir.join("schedstat"), "999 0 3\n").unwrap();
    }

    #[test_id(t8odgno)]
    #[test]
    fn time_blocked_on_block_io_is_not_the_tests_own_time() {
        let s = Duration::from_secs;
        let past_at = |wall| {
            let proc = testkit::TempDir::new("io-wait-deadline");
            let root = proc.path().to_str().unwrap();
            let mut waits = Waits::default();
            task(&proc, 10, 10, "S", "pipe_read");
            waits.past_deadline(root, 10, s(8), s(10));
            task(&proc, 10, 10, "D", "folio_wait_bit_common");
            waits.past_deadline(root, 10, s(12), s(10));
            task(&proc, 10, 10, "R", "0");
            waits.past_deadline(root, 10, wall, s(10))
        };
        assert!(!past_at(s(12)));
        assert!(past_at(s(15)));
    }

    #[test_id(tt059u9)]
    #[test]
    fn io_wait_is_summed_over_the_process_tree_and_kept_for_a_thread_that_exited() {
        let s = Duration::from_secs;
        let proc = testkit::TempDir::new("io-wait-tree");
        let root = proc.path().to_str().unwrap();
        task(&proc, 10, 10, "D", "folio_wait_bit_common");
        std::fs::write(proc.path().join("10/task/10/children"), "11").unwrap();
        task(&proc, 10, 12, "D", "folio_wait_bit_common.isra.0");
        task(&proc, 11, 11, "D", "__wait_on_buffer");
        let mut io = IoWait::default();
        assert_eq!(io.poll_in(root, 10, s(2)), s(6));
        std::fs::remove_dir_all(proc.path().join("10/task/12")).unwrap();
        std::fs::remove_dir_all(proc.path().join("11")).unwrap();
        task(&proc, 10, 10, "S", "pipe_read");
        assert_eq!(io.poll_in(root, 10, s(5)), s(6));
    }

    #[test_id(tq3ivbv)]
    #[test]
    fn io_wait_the_kernel_accounted_is_read_where_it_exceeds_what_was_sampled() {
        let s = Duration::from_secs;
        let proc = testkit::TempDir::new("io-wait-accounted");
        let ticks = 4 * ticks_per_second() as u64;
        task_accounted(&proc, 10, 10, "D", "folio_wait_bit_common", ticks);
        let waited = IoWait::default().poll_in(proc.path().to_str().unwrap(), 10, s(1));
        assert_eq!(waited, s(4));
    }

    #[test_id(tz9o3y9)]
    #[test]
    fn a_wait_channel_that_cannot_be_read_is_said_and_keeps_the_accounted_wait() {
        let proc = testkit::TempDir::new("io-wait-no-wchan");
        let ticks = 4 * ticks_per_second() as u64;
        task_accounted(&proc, 10, 10, "D", "", ticks);
        std::fs::remove_file(proc.path().join("10/task/10/wchan")).unwrap();
        let mut out = Vec::new();
        let root = proc.path().to_str().unwrap();
        let s = Duration::from_secs;
        say_waits(&mut out, root, 10, s(12), &mut Waits::default());
        let out = String::from_utf8(out).unwrap();
        assert!(out.contains("io-wait: 4.00s of its 12.00s"), "{out}");
        let line = "stall-capture: io-wait: unreadable: wchan: No such file or directory\n";
        assert!(out.contains(line), "{out}");
    }

    #[test_id(tw56lbp)]
    #[test]
    fn a_stuck_test_is_past_its_deadline_whatever_else_it_sleeps_on() {
        let s = Duration::from_secs;
        let proc = testkit::TempDir::new("io-wait-stuck");
        let root = proc.path().to_str().unwrap();
        task(&proc, 10, 10, "D", "rwsem_down_write_slowpath");
        task(&proc, 10, 11, "S", "futex_wait_queue");
        let mut waits = Waits::default();
        assert!(!waits.past_deadline(root, 10, s(9), s(10)));
        assert!(waits.past_deadline(root, 10, s(10), s(10)));
    }

    #[test_id(t707xxm)]
    #[test]
    fn a_capture_says_how_much_io_wait_it_subtracted_or_why_it_cannot() {
        let s = Duration::from_secs;
        let said = |proc: &testkit::TempDir| {
            let root = proc.path().to_str().unwrap();
            let mut out = Vec::new();
            say_waits(&mut out, root, 10, s(12), &mut Waits::default());
            String::from_utf8(out).unwrap()
        };
        let blocked = testkit::TempDir::new("io-wait-said");
        task(&blocked, 10, 10, "D", "folio_wait_bit_common");
        task(&blocked, 10, 11, "D", "folio_wait_bit_common");
        let line = "stall-capture: io-wait: 24.00s of its 12.00s wall time was spent waiting on block IO\n";
        assert!(said(&blocked).contains(line), "{}", said(&blocked));
        let gone = testkit::TempDir::new("io-wait-unreadable");
        let line = "stall-capture: io-wait: unreadable: No such file or directory\n";
        assert!(said(&gone).contains(line), "{}", said(&gone));
    }

    #[test_id(tppsdh9)]
    #[test]
    fn a_test_is_past_its_deadline_on_its_own_time_not_the_time_it_waited_for_a_cpu() {
        let s = Duration::from_secs;
        assert!(!past_own_deadline(s(6), s(5), s(2)));
        assert!(past_own_deadline(s(7), s(5), s(2)));
        assert!(!past_own_deadline(s(1), s(3), s(2)));
    }
}
