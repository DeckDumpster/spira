//! `source-submission`: serves the scheduler on the socket it was started with (its standard input)
//! and exits when the scheduler closes it.

use std::os::fd::{FromRawFd, OwnedFd};
use std::sync::Arc;

fn serve() -> Result<(), String> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| format!("tokio runtime: {e}"))?;
    runtime.block_on(async {
        // SAFETY: the scheduler starts this program with its end of the socket as descriptor 0.
        let socket = std::os::unix::net::UnixStream::from(unsafe { OwnedFd::from_raw_fd(0) });
        socket.set_nonblocking(true).map_err(|e| e.to_string())?;
        let socket = tokio::net::UnixStream::from_std(socket).map_err(|e| e.to_string())?;
        source_submission::serve(
            socket,
            source_submission::Ports {
                read: Arc::new(source_submission::read_round),
                config_files: spira_config::process::spec()
                    .map(|s| spira_config::repo_admin::layers(s.as_ref()))
                    .unwrap_or_default(),
                host: Arc::new(source_submission::wake::Kernel),
            },
            source_submission::Timing::default(),
        )
        .await
        .map_err(|e| e.to_string())
    })
}

fn main() {
    let run = spira_otel::metrics::Run::begin(
        spira_config::process::cfg("SPIRA_METRICS_ENDPOINT")
            .ok()
            .as_deref(),
        source_submission::NAME,
        "serve",
    );
    let served = serve();
    if let Err(e) = &served {
        eprintln!("source-submission: {e}"); // loop-safe: the program ends here
    }
    std::process::exit(run.finish(i32::from(served.is_err()))); // loop-safe: the program ends here
}
