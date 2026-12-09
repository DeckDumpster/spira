//! Per-probe deadlines. A probe that waits on bd/dolt under host load must cost the pass
//! one `?` field, never the pass itself: systemd kills a pass that outruns its start timeout
//! and the detector is gone exactly when the box is loaded.

use ports::Keep;
use spira_config::bounded::Counted as _;
use std::io;
use std::os::unix::process::CommandExt;
use std::process::{Command, Output, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant};

struct State {
    probe: Duration,
    pass_end: Option<Instant>,
    slow: Vec<String>,
}

static STATE: Mutex<State> = Mutex::new(State {
    probe: Duration::from_secs(30),
    pass_end: None,
    slow: Vec::new(),
});

/// `pass` is the whole-pass budget: no probe is allowed past it, so the sum of slow probes
/// cannot reach the unit's start timeout.
pub fn init(probe: Duration, pass: Duration) {
    let mut s = STATE.lock().unwrap();
    s.probe = probe;
    s.pass_end = Some(Instant::now() + pass);
    s.slow.clear();
}

/// Labels of the probes that hit their deadline this pass, in order.
pub fn slow_probes() -> Vec<String> {
    STATE.lock().unwrap().slow.clone()
}

fn limit() -> Duration {
    let s = STATE.lock().unwrap();
    let left = s
        .pass_end
        .map(|e| e.saturating_duration_since(Instant::now()))
        .unwrap_or(s.probe);
    s.probe.min(left).max(Duration::from_secs(1))
}

/// `Command::output` bounded by the probe deadline. On expiry the child's whole process
/// group is killed, the probe is recorded as slow, and the caller gets `TimedOut` — which
/// every caller already renders as `?`.
/// SIGKILL to the probe's own process group (it was spawned as the group's leader).
fn kill_group(leader: u32) {
    // SAFETY: kill(2) on a negative pid signals that process group; no memory is touched.
    unsafe {
        libc::kill(-(leader as i32), libc::SIGKILL);
    }
}

pub fn output(label: &str, cmd: &mut Command) -> io::Result<Output> {
    output_within(label, cmd, limit())
}

/// [`output`]'s bound for a probe answered in process. Past it the probe is recorded as slow
/// and the caller gets `None`; the thread left behind ends with its own calls' deadlines.
pub fn call<T: Send + 'static>(
    label: &str,
    probe: impl FnOnce() -> T + Send + 'static,
) -> Option<T> {
    call_within(label, limit(), probe)
}

fn call_within<T: Send + 'static>(
    label: &str,
    within: Duration,
    probe: impl FnOnce() -> T + Send + 'static,
) -> Option<T> {
    let (answer, answered) = std::sync::mpsc::channel();
    let tally = spira_config::bounded::tally();
    std::thread::Builder::new()
        .name("watchtower-probe".into())
        .spawn(move || answer.send(spira_config::bounded::in_tally(tally, probe)))
        .ok()?;
    match answered.recv_timeout(within) {
        Ok(v) => Some(v),
        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
            record_slow(label, within);
            None
        }
        Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => None,
    }
}

fn record_slow(label: &str, within: Duration) {
    STATE
        .lock()
        .unwrap()
        .slow
        .push(format!("{label} (>{}s)", within.as_secs()));
}

pub fn output_within(label: &str, cmd: &mut Command, within: Duration) -> io::Result<Output> {
    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0)
        .counted()
        .spawn()?;
    let out = child.stdout.take().unwrap();
    let err = child.stderr.take().unwrap();
    let drains = ports::drain("watchtower-stdout", out, Keep::All)
        .and_then(|o| Ok((o, ports::drain("watchtower-stderr", err, Keep::All)?)));
    let (t_out, t_err) = match drains {
        Ok(d) => d,
        Err(e) => {
            kill_group(child.id());
            let _ = child.kill();
            let _ = child.wait();
            return Err(e);
        }
    };
    let end = Instant::now() + within;
    let status = loop {
        if let Some(st) = child.try_wait()? {
            break Some(st);
        }
        if Instant::now() >= end {
            break None;
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    match status {
        Some(status) => Ok(Output {
            status,
            stdout: t_out.join(),
            stderr: t_err.join(),
        }),
        None => {
            kill_group(child.id());
            let _ = child.kill();
            let _ = child.wait();
            drop((t_out, t_err));
            record_slow(label, within);
            Err(io::Error::new(
                io::ErrorKind::TimedOut,
                format!("{label} exceeded its deadline"),
            ))
        }
    }
}
