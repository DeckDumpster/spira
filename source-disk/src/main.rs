//! `source-disk`: serves the scheduler on the socket it was started with (its standard input) and
//! exits when the scheduler closes it.

use std::io::BufReader;
use std::os::fd::{FromRawFd, OwnedFd};
use std::os::unix::net::UnixStream;

fn main() {
    let run = spira_otel::metrics::Run::begin(
        spira_config::process::cfg("SPIRA_METRICS_ENDPOINT")
            .ok()
            .as_deref(),
        source_disk::NAME,
        "serve",
    );
    // SAFETY: the scheduler starts this program with its end of the socket as descriptor 0.
    let socket = UnixStream::from(unsafe { OwnedFd::from_raw_fd(0) });
    let to = match socket.try_clone() {
        Ok(to) => to,
        Err(e) => {
            eprintln!("source-disk: the socket cannot be cloned: {e}"); // loop-safe: no event loop here
            std::process::exit(run.finish(1)); // loop-safe: same
        }
    };
    let served = source_disk::serve(
        BufReader::new(socket),
        to,
        &source_disk::ProgramClock,
        &source_disk::Env {
            cfg: &spira_config::process::cfg,
            getenv: &watchtower::process::getenv,
            repos: &source_disk::Real,
            git: &source_disk::Real,
        },
    );
    if let Err(e) = &served {
        eprintln!("source-disk: {e}"); // loop-safe: no event loop here
    }
    std::process::exit(run.finish(i32::from(served.is_err()))); // loop-safe: no event loop here
}
