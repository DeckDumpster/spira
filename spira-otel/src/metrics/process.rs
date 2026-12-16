//! The one [`Run`] of a command-line process, for code that reports from anywhere in it: `begin`
//! at the top of `main`, `finish` or `exit` at every way out.

use std::io::Write;
use std::process::ExitCode;
use std::sync::Mutex;
use std::time::Duration;

use super::{code_of, error_class, outcome_of, MetricsSink, Run};

/// What the push may add to the command's own wall time; a slower endpoint loses the sample.
pub const DEADLINE: Duration = Duration::from_millis(250);
/// Overrides [`DEADLINE`] in milliseconds, `0` pushing nothing, for a caller that waits for the
/// sample. Not the OpenTelemetry exporter's variable, which a host may set for its own exporter.
pub const DEADLINE_ENV: &str = "OTLP_EXIT_PUSH_DEADLINE_MS";

/// [`DEADLINE`] unless [`DEADLINE_ENV`] holds a whole number of milliseconds.
pub fn deadline() -> Duration {
    deadline_from(std::env::var(DEADLINE_ENV).ok().as_deref())
}

fn deadline_from(set: Option<&str>) -> Duration {
    set.and_then(|v| v.trim().parse().ok())
        .map_or(DEADLINE, Duration::from_millis)
}

static CURRENT: Mutex<Option<Run>> = Mutex::new(None);
/// Tests that use [`CURRENT`] hold this: it is one slot for the whole test binary.
#[cfg(test)]
pub(crate) static SLOT_TESTS: Mutex<()> = Mutex::new(());

fn with(f: impl FnOnce(&mut Run)) {
    if let Ok(mut g) = CURRENT.lock() {
        if let Some(r) = g.as_mut() {
            f(r);
        }
    }
}

extern "C" {
    fn atexit(callback: extern "C" fn()) -> i32;
}

fn take() -> Option<Run> {
    CURRENT.lock().ok().and_then(|mut g| g.take())
}

fn close(run: Run, outcome: &str, class: &str) {
    run.push(outcome, class, &[]);
}

/// A process that leaves through a deep `process::exit` never reaches its `finish`; this pushes
/// that run as an error of class `exit_unrecorded`.
extern "C" fn at_exit() {
    if let Some(r) = take() {
        close(r, "error", "exit_unrecorded");
    }
}

/// Starts this process's run for a `component` that is also its OTLP service name; `None` or
/// an empty `endpoint` disables the push.
pub fn begin(endpoint: Option<&str>, component: &str, operation: &str) {
    start(component, component, || endpoint.map(str::to_string));
    self::operation(operation);
}

/// A run of operation `run`, under the service name `spira-<component>`, for a caller that
/// resolves the endpoint itself: `endpoint` runs after `main`'s entry is stamped, so the time
/// it takes is the `config` phase.
pub fn begin_with(component: &str, endpoint: impl FnOnce() -> Option<String>) {
    start(&format!("spira-{component}"), component, endpoint);
}

fn start(service: &str, component: &str, endpoint: impl FnOnce() -> Option<String>) {
    static ARMED: std::sync::Once = std::sync::Once::new();
    ARMED.call_once(|| {
        unsafe { atexit(at_exit) };
    });
    let endpoint = endpoint();
    let sink = MetricsSink::new(endpoint.as_deref(), service, deadline());
    if let Ok(mut g) = CURRENT.lock() {
        *g = Some(Run::on(sink, component, "run"));
    }
}

/// Names the operation once it is known (the subcommand is parsed after `begin`).
pub fn operation(operation: &str) {
    with(|r| r.set_operation(operation));
}

pub fn event(kind: &str, labels: &[(&str, &str)]) {
    with(|r| r.event(kind, labels));
}

pub fn count(name: &str, value: u64, labels: &[(&str, &str)]) {
    with(|r| r.count(name, value, labels));
}

pub fn gauge(name: &str, value: f64, labels: &[(&str, &str)]) {
    with(|r| r.gauge(name, value, labels));
}

pub fn seconds(name: &str, value: f64, labels: &[(&str, &str)]) {
    with(|r| r.seconds(name, value, labels));
}

/// Ends this run without pushing anything: a read on a critical path that pays no network call
/// when it succeeds. A failing run is still `finish`ed.
pub fn discard() {
    take();
}

/// Pushes the run's standard metrics; a second call, or one with no `begin`, pushes nothing.
pub fn finish(code: i32) {
    if let Some(r) = take() {
        close(r, outcome_of(code), &error_class(code));
    }
}

/// [`finish`] for a `main` returning `ExitCode`.
pub fn finish_exit(code: ExitCode) -> ExitCode {
    finish(code_of(code));
    code
}

/// [`finish`], flush the std streams, then exit the process with `code` (the one exit boundary for binaries whose helpers exit mid-run).
pub fn finish_and_exit(code: i32) -> ! {
    finish(code);
    let _ = std::io::stdout().flush();
    let _ = std::io::stderr().flush();
    // SAFETY: _exit only terminates the process; both std streams are flushed above.
    unsafe { libc::_exit(code) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    #[test_id(tjg3133)]
    #[test]
    fn an_unfinished_run_is_pushed_as_an_unrecorded_exit() {
        let ((), got) = crate::metrics::fixture::capture(|s| {
            close(Run::on(s.clone(), "x", "run"), "error", "exit_unrecorded")
        });
        assert!(
            got.iter()
                .any(|s| s.label("error_class") == Some("exit_unrecorded")
                    && s.label("outcome") == Some("error")),
            "{got:?}"
        );
    }

    #[test_id(tm4s0k8)]
    #[test]
    fn the_exit_time_push_deadline_is_within_the_hot_read_budget() {
        assert!(DEADLINE <= Duration::from_millis(250));
    }

    #[test_id(twq18jf)]
    #[test]
    fn the_push_deadline_is_the_override_when_it_names_milliseconds_else_the_default() {
        assert_eq!(deadline_from(Some("30000")), Duration::from_secs(30));
        assert_eq!(deadline_from(Some("0")), Duration::ZERO);
        assert_eq!(deadline_from(Some("soon")), DEADLINE);
        assert_eq!(deadline_from(None), DEADLINE);
    }

    #[test_id(t3cmerb)]
    #[test]
    fn a_discarded_run_pushes_nothing_not_even_as_an_unrecorded_exit() {
        let _slot = SLOT_TESTS.lock().unwrap_or_else(|e| e.into_inner());
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        l.set_nonblocking(true).unwrap();
        begin(Some(&l.local_addr().unwrap().to_string()), "x", "run");
        discard();
        finish(0);
        at_exit();
        assert!(
            l.accept().is_err(),
            "no connection was made to the metrics endpoint"
        );
    }

    #[test_id(tzyo20q)]
    #[test]
    fn finish_without_a_begin_pushes_nothing_and_does_not_panic() {
        let _slot = SLOT_TESTS.lock().unwrap_or_else(|e| e.into_inner());
        finish(0);
    }
}
