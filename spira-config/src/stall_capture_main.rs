//! `stall-capture <test command…>`: nextest's wrapper for every test. The test runs as the
//! child, in its own process group, so nextest's group-wide SIGTERM at the slow timeout reaches
//! this process alone. Before the test is killed, the one child pid is read and printed.
//!
//! A capture never decides a verdict: whatever cannot be read becomes one `stall-capture:` line
//! saying why, the kill follows within [`BACKTRACE_WAIT`] either way, and the exit is the child's.

use std::io::{Read, Write};
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::PathBuf;
use std::process::{Command, ExitCode, Stdio};
use std::time::{Duration, Instant};

const TAG: &str = "stall-capture:";
const BACKTRACE_WAIT: Duration = Duration::from_secs(2);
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

/// `eu-stack -p <pid>`'s output, or why there is none; bounded by [`BACKTRACE_WAIT`].
fn backtrace(pid: u32, path: Option<std::ffi::OsString>) -> Result<Vec<String>, String> {
    let program = program_on_path(BACKTRACE_PROGRAM, path)
        .ok_or_else(|| format!("{BACKTRACE_PROGRAM} is not on PATH"))?;
    let mut child = Command::new(&program)
        .args(["-p", &pid.to_string()])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("cannot run {BACKTRACE_PROGRAM}: {}", why(&e)))?;
    let (mut stdout, mut stderr) = (child.stdout.take(), child.stderr.take());
    let readers: Vec<_> = [
        (stdout.take().map(|s| Box::new(s) as Box<dyn Read + Send>)),
        stderr.take().map(|s| Box::new(s) as Box<dyn Read + Send>),
    ]
    .into_iter()
    .flatten()
    .map(|mut r| {
        std::thread::spawn(move || {
            let mut t = String::new();
            let _ = r.read_to_string(&mut t);
            t
        })
    })
    .collect();
    let deadline = Instant::now() + BACKTRACE_WAIT;
    let status = loop {
        match child.try_wait() {
            Ok(Some(s)) => break s,
            Ok(None) if Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!(
                    "{BACKTRACE_PROGRAM} did not finish in {}s",
                    BACKTRACE_WAIT.as_secs()
                ));
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(10)),
            Err(e) => return Err(format!("waiting for {BACKTRACE_PROGRAM}: {}", why(&e))),
        }
    };
    let mut texts = readers.into_iter().map(|h| h.join().unwrap_or_default());
    let (text, err) = (
        texts.next().unwrap_or_default(),
        texts.next().unwrap_or_default(),
    );
    if !status.success() || text.trim().is_empty() {
        let reason = err.trim().replace('\n', "; ");
        return Err(format!(
            "{BACKTRACE_PROGRAM} exited {}: {}",
            status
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

fn capture(out: &mut impl Write, pid: u32, path: Option<std::ffi::OsString>) {
    say(
        out,
        &format!("test process {pid} is being ended at its slow timeout; what it was blocked on:"),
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
    let Some((program, rest)) = args.split_first() else {
        eprintln!("{TAG} usage: stall-capture <test command…>");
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
    std::thread::spawn(move || {
        let mut sig: libc::c_int = 0;
        // SAFETY: `set` is a valid sigset and `sig` a valid out pointer.
        if unsafe { libc::sigwait(&set, &mut sig) } == 0 {
            capture(&mut std::io::stderr().lock(), pid, std::env::var_os("PATH"));
            // SAFETY: a negative pid names the child's own process group.
            unsafe { libc::kill(-(pid as libc::pid_t), libc::SIGKILL) };
        }
    });
    let status = match child.wait() {
        Ok(s) => s,
        Err(e) => {
            eprintln!("{TAG} waiting for the test: {}", why(&e));
            return ExitCode::from(127);
        }
    };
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
