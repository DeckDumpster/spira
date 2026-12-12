//! `stall-capture [<secs> <periods>] <test command…>`: nextest's wrapper for every test. The test
//! runs as the child, in its own process group, so nextest's group-wide SIGTERM reaches this
//! process alone. Before the test is killed, the one child pid is read and printed.
//!
//! The deadline is `secs * periods` of the test's own time: its wall time less what its threads
//! spent ready to run, waiting for a CPU. nextest counts wall time and labels every test it
//! terminates `TIMEOUT`, so its timer is only a backstop past this one: a test past its own
//! deadline is captured and killed here, then this process stays until nextest ends it.
//!
//! Without the two numbers the test has only nextest's wall-clock timer.
//!
//! A capture never decides a verdict: whatever cannot be read becomes one `stall-capture:` line
//! saying why, the kill follows within [`BACKTRACE_WAIT`] either way, and the exit is the child's.

use std::collections::HashMap;
use std::io::Write;
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::PathBuf;
use std::process::{Command, ExitCode, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const TAG: &str = "stall-capture:";
const BACKTRACE_WAIT: Duration = Duration::from_secs(2);
const POLL: Duration = Duration::from_millis(100);
const MAX_THREADS: usize = 64;
const MAX_BACKTRACE_LINES: usize = 80;
const BACKTRACE_PROGRAM: &str = "eu-stack";
// prctl(PR_SET_PTRACER, PR_SET_PTRACER_ANY): Yama otherwise refuses eu-stack a non-descendant tracee
const PR_SET_PTRACER: libc::c_int = 0x5961_6d61;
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

enum Step {
    Started(u32),
    Done(std::io::Result<std::process::Output>),
}

/// `eu-stack -p <pid>`'s output, or why there is none; bounded by [`BACKTRACE_WAIT`].
fn backtrace(pid: u32, path: Option<std::ffi::OsString>) -> Result<Vec<String>, String> {
    let program = program_on_path(BACKTRACE_PROGRAM, path)
        .ok_or_else(|| format!("{BACKTRACE_PROGRAM} is not on PATH"))?;
    let (steps, seen) = std::sync::mpsc::channel();
    // Spawn, reap and pipe reads can each block past the bound (a process in uninterruptible
    // sleep, a descendant holding the pipe), so none of them runs on the capturing thread.
    std::thread::spawn(move || {
        let child = Command::new(&program)
            .args(["-p", &pid.to_string()])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn();
        let output = child.and_then(|c| {
            let _ = steps.send(Step::Started(c.id()));
            c.wait_with_output()
        });
        let _ = steps.send(Step::Done(output));
    });
    let deadline = Instant::now() + BACKTRACE_WAIT;
    let mut started = None;
    let output = loop {
        match seen.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
            Ok(Step::Started(child)) => started = Some(child),
            Ok(Step::Done(output)) => {
                break output.map_err(|e| format!("cannot run {BACKTRACE_PROGRAM}: {}", why(&e)))?
            }
            Err(_) => {
                if let Some(child) = started {
                    // SAFETY: names the backtrace child, which has not been reported reaped.
                    unsafe { libc::kill(child as libc::pid_t, libc::SIGKILL) };
                }
                return Err(format!(
                    "{BACKTRACE_PROGRAM} did not finish in {}s",
                    BACKTRACE_WAIT.as_secs()
                ));
            }
        }
    };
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
/// thread's `schedstat`. A thread that has exited keeps the last value read of it.
#[derive(Default)]
struct CpuWait {
    last_ns: HashMap<u32, u64>,
    unreadable: Option<String>,
}

impl CpuWait {
    fn poll(&mut self, root: u32) -> Duration {
        self.poll_in(system_paths::PROC, root)
    }

    fn poll_in(&mut self, proc: &str, root: u32) -> Duration {
        let mut pids = vec![root];
        while let Some(pid) = pids.pop() {
            let dir = format!("{proc}/{pid}/task");
            let Ok(tasks) = std::fs::read_dir(&dir) else {
                continue;
            };
            for tid in tasks
                .flatten()
                .filter_map(|e| e.file_name().to_str()?.parse::<u32>().ok())
            {
                let read = |f: &str| std::fs::read_to_string(format!("{dir}/{tid}/{f}"));
                match read("schedstat") {
                    Ok(t) => {
                        if let Some(ns) = t.split_whitespace().nth(1).and_then(|w| w.parse().ok()) {
                            let seen = self.last_ns.entry(tid).or_default();
                            *seen = (*seen).max(ns);
                        }
                    }
                    Err(e) => self.unreadable = Some(why(&e)),
                }
                if let Ok(kids) = read("children") {
                    pids.extend(
                        kids.split_whitespace()
                            .filter_map(|w| w.parse::<u32>().ok()),
                    );
                }
            }
        }
        Duration::from_nanos(self.last_ns.values().sum())
    }
}

fn past_own_deadline(wall: Duration, waited: Duration, deadline: Duration) -> bool {
    wall.saturating_sub(waited) >= deadline
}

struct Watch {
    started: Instant,
    wait: Mutex<CpuWait>,
    ended_at_deadline: AtomicBool,
    capturing: Mutex<()>,
}

fn wait_for_capture(watch: &Watch) {
    drop(watch.capturing.lock().unwrap_or_else(|e| e.into_inner()));
}

fn say_cpu_wait(out: &mut impl Write, pid: u32, watch: &Watch) {
    let mut wait = watch.wait.lock().unwrap_or_else(|e| e.into_inner());
    let waited = wait.poll(pid);
    let wall = watch.started.elapsed();
    match (&wait.unreadable, wait.last_ns.is_empty()) {
        (Some(e), true) => say(out, &format!("cpu-wait: unreadable: {e}")),
        _ => say(
            out,
            &format!(
                "cpu-wait: {:.2}s of its {:.2}s wall time was spent waiting for a CPU",
                waited.as_secs_f64(),
                wall.as_secs_f64()
            ),
        ),
    }
}

fn capture(out: &mut impl Write, pid: u32, path: Option<std::ffi::OsString>, watch: &Watch) {
    say(
        out,
        &format!("test process {pid} is being ended at its slow timeout; what it was blocked on:"),
    );
    say_cpu_wait(out, pid, watch);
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
            libc::prctl(
                libc::PR_SET_PDEATHSIG,
                libc::SIGKILL as libc::c_ulong,
                0,
                0,
                0,
            );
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
        // SAFETY: a negative pid names the child's own process group.
        unsafe { libc::kill(-(pid as libc::pid_t), libc::SIGKILL) };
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
    if own_deadline.is_some() {
        std::thread::spawn(move || loop {
            std::thread::sleep(POLL);
            let wall = monitored.started.elapsed();
            let waited = monitored
                .wait
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .poll(pid);
            if own_deadline.is_some_and(|d| past_own_deadline(wall, waited, d)) {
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
    }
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

    #[test_id(tppsdh9)]
    #[test]
    fn a_test_is_past_its_deadline_on_its_own_time_not_the_time_it_waited_for_a_cpu() {
        let s = Duration::from_secs;
        assert!(!past_own_deadline(s(6), s(5), s(2)));
        assert!(past_own_deadline(s(7), s(5), s(2)));
        assert!(!past_own_deadline(s(1), s(3), s(2)));
    }
}
