//! `worker-housekeeping`: serves the scheduler on the socket it was started with (its standard
//! input) and exits when the scheduler closes it. Its config is pinned once, here.

use std::io::BufReader;
use std::os::fd::{FromRawFd, OwnedFd};
use std::os::unix::net::UnixStream;
use std::sync::Arc;

fn fail(run: spira_otel::metrics::Run, why: &str) -> ! {
    eprintln!("worker-housekeeping: {why}"); // loop-safe: no event loop here
    std::process::exit(run.finish(1)) // loop-safe: same
}

fn main() {
    let run = spira_otel::metrics::Run::begin(
        spira_config::process::cfg("SPIRA_METRICS_ENDPOINT")
            .ok()
            .as_deref(),
        worker_housekeeping::NAME,
        "serve",
    );
    if let Err(e) = spira_config::process::config() {
        fail(run, &e);
    }
    let clock: Arc<dyn runtime::ports::Clock> = Arc::new(runtime::ports::WallClock);
    let units = spira_config::process::cfg(runtime::units::UNITS_KEY)
        .and_then(|v| {
            runtime::units::from_value_for_start(clock, Some(&v)).map_err(|e| e.to_string())
        })
        .map(|b| b.units());
    let env = match worker_housekeeping::Env::pinned(units.ok()) {
        Ok(env) => env,
        Err(e) => fail(run, &e),
    };
    // SAFETY: the scheduler starts this program with its end of the socket as descriptor 0.
    let socket = UnixStream::from(unsafe { OwnedFd::from_raw_fd(0) });
    let to = match socket.try_clone() {
        Ok(to) => to,
        Err(e) => fail(run, &format!("the socket cannot be cloned: {e}")),
    };
    let served = worker_housekeeping::serve(
        BufReader::new(socket),
        to,
        &worker_housekeeping::ProgramClock,
        &env,
    );
    if let Err(e) = &served {
        eprintln!("worker-housekeeping: {e}"); // loop-safe: no event loop here
    }
    std::process::exit(run.finish(i32::from(served.is_err()))); // loop-safe: no event loop here
}
