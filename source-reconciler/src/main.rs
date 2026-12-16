//! `source-reconciler`: serves the scheduler on the socket it was started with (its standard input) and
//! exits when the scheduler closes it.

use std::io::BufReader;
use std::os::fd::{FromRawFd, OwnedFd};
use std::os::unix::net::UnixStream;

use ports::Clock;

fn main() {
    let run = spira_otel::metrics::Run::begin(
        spira_config::process::cfg("SPIRA_METRICS_ENDPOINT")
            .ok()
            .as_deref(),
        source_reconciler::NAME,
        "serve",
    );
    // SAFETY: the scheduler starts this program with its end of the socket as descriptor 0.
    let socket = UnixStream::from(unsafe { OwnedFd::from_raw_fd(0) });
    let to = match socket.try_clone() {
        Ok(to) => to,
        Err(e) => {
            eprintln!("source-reconciler: the socket cannot be cloned: {e}"); // loop-safe: no event loop here
            std::process::exit(run.finish(1)); // loop-safe: same
        }
    };
    let real = source_reconciler::Real::default();
    source_reconciler::announce(&real, source_reconciler::ProgramClock.now_ms() / 1000);
    let served = source_reconciler::serve(
        BufReader::new(socket),
        to,
        &source_reconciler::ProgramClock,
        &real,
    );
    if let Err(e) = &served {
        eprintln!("source-reconciler: {e}"); // loop-safe: no event loop here
    }
    std::process::exit(run.finish(i32::from(served.is_err()))); // loop-safe: no event loop here
}
