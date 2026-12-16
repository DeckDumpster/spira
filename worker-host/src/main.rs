//! `worker-host`: serves the scheduler on the socket it was started with (its standard input) and
//! exits when the scheduler closes it. Its config is pinned once, here.

use std::io::BufReader;
use std::os::fd::{FromRawFd, OwnedFd};
use std::os::unix::net::UnixStream;
use std::sync::Arc;

fn serve() -> Result<(), String> {
    spira_config::process::config()?;
    let clock: Arc<dyn runtime::ports::AlarmClock> = Arc::new(runtime::ports::WallClock);
    let units = spira_config::process::cfg(runtime::units::UNITS_KEY)
        .and_then(|v| {
            runtime::units::from_value_for_start(clock, Some(&v)).map_err(|e| e.to_string())
        })
        .map(|b| b.units())
        .ok();
    let env = worker_host::Env::pinned(units)?;
    // SAFETY: the scheduler starts this program with its end of the socket as descriptor 0.
    let socket = UnixStream::from(unsafe { OwnedFd::from_raw_fd(0) });
    let to = socket
        .try_clone()
        .map_err(|e| format!("the socket cannot be cloned: {e}"))?;
    worker_host::serve(BufReader::new(socket), to, &worker_host::ProgramClock, &env)
        .map_err(|e| e.to_string())
}

fn reflect() -> i32 {
    let ids = sentinel::reflect::ids_of(std::env::args().skip(2));
    match sentinel::reflect::run(&ids) {
        Ok(log) => {
            print!("{log}");
            0
        }
        Err(e) => {
            eprintln!("worker-host reflect: {e}"); // loop-safe: no event loop here
            1
        }
    }
}

/// A dwarf unit's `ExecStopPost`. It always exits 0: the manager would skip the session reap
/// that follows.
fn record_exit() {
    let Some(path) = std::env::args_os().nth(2) else {
        eprintln!("worker-host record-exit: no record path"); // loop-safe: no event loop here
        return;
    };
    let code = std::env::var("EXIT_CODE").ok();
    let status = std::env::var("EXIT_STATUS").ok();
    if let Err(e) = worker_host::exit_record::record(path.as_ref(), code, status) {
        eprintln!("worker-host record-exit: {e}"); // loop-safe: no event loop here
    }
}

fn main() {
    if std::env::args().nth(1).as_deref() == Some(worker_host::exit_record::VERB) {
        return record_exit();
    }
    if std::env::args().nth(1).as_deref() == Some(sentinel::reflect::VERB) {
        std::process::exit(reflect()); // loop-safe: no event loop here
    }
    let run = spira_otel::metrics::Run::begin(
        spira_config::process::cfg("SPIRA_METRICS_ENDPOINT")
            .ok()
            .as_deref(),
        worker_host::NAME,
        "serve",
    );
    let served = serve();
    if let Err(e) = &served {
        eprintln!("worker-host: {e}"); // loop-safe: no event loop here
    }
    std::process::exit(run.finish(i32::from(served.is_err()))); // loop-safe: no event loop here
}
