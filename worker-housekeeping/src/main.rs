//! `worker-housekeeping`: serves the scheduler on the socket it was started with (its standard
//! input) and exits when the scheduler closes it. Its config is pinned once, here.

use std::io::BufReader;
use std::os::fd::{FromRawFd, OwnedFd};
use std::os::unix::net::UnixStream;
use std::sync::Arc;

fn serve() -> Result<(), String> {
    spira_config::process::config()?;
    let clock: Arc<dyn runtime::ports::AlarmClock> = Arc::new(runtime::ports::WallClock);
    let units = spira_config::process::cfg(runtime::units::UNITS_KEY)
        .and_then(|v| {
            runtime::units::from_value_for_worker(clock, Some(&v)).map_err(|e| e.to_string())
        })
        .map(|b| b.units())
        .ok();
    let env = worker_housekeeping::Env::pinned(units)?;
    // SAFETY: the scheduler starts this program with its end of the socket as descriptor 0.
    let socket = UnixStream::from(unsafe { OwnedFd::from_raw_fd(0) });
    let to = socket
        .try_clone()
        .map_err(|e| format!("the socket cannot be cloned: {e}"))?;
    worker_housekeeping::serve(
        BufReader::new(socket),
        to,
        &worker_housekeeping::ProgramClock,
        &env,
    )
    .map_err(|e| e.to_string())
}

fn main() {
    let run = spira_otel::metrics::Run::begin(
        spira_config::process::cfg("SPIRA_METRICS_ENDPOINT")
            .ok()
            .as_deref(),
        worker_housekeeping::NAME,
        "serve",
    );
    let served = serve();
    if let Err(e) = &served {
        eprintln!("worker-housekeeping: {e}"); // loop-safe: no event loop here
    }
    std::process::exit(run.finish(i32::from(served.is_err()))); // loop-safe: no event loop here
}
