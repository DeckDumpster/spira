//! `store-await --wait-ms N`: holds until the content store accepts a connection. What wakes it
//! is the creation of the store unit's unix socket, which dolt binds after its TCP port, so a
//! caller whose request was refused waits here rather than asking again on an interval.

use std::net::{TcpStream, ToSocketAddrs};
use std::os::fd::{AsRawFd, BorrowedFd};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use spira_pub::SocketWatch;
use spira_store::lc_call::{
    RESTART_CUT_MESSAGE, STILL_REFUSING_MESSAGE, STORE_AWAIT_VERB, WATCH_HOLD_MS,
};
use store_persist::ready::watched_socket;

use crate::{flag, CANNOT_TELL};

/// The config the store unit serves dolt with, which names the socket it binds; in the run directory.
pub const SERVED_CONFIG: &str = "dolt-beads.yaml";

const CONNECT_LIMIT: Duration = Duration::from_secs(1);

#[derive(Debug, PartialEq, Eq)]
pub enum Waited {
    Up,
    StillRefusing,
    Stopping,
}

/// Returns once `connect` succeeds, `hold` passes or `stop` turns readable. `connect` is tried
/// after the watch is armed and again on each creation of the socket the served config names,
/// so a store that came back before either is not missed.
pub fn await_store(
    served: &Path,
    mut connect: impl FnMut() -> std::io::Result<()>,
    stop: BorrowedFd<'_>,
    hold: Duration,
) -> Result<Waited, String> {
    let until = Instant::now() + hold; // clock-safe: a monotonic bound on a poll
    let mut watch = watched_socket(served).map(|socket| SocketWatch::new(&socket));
    let armed = watch.as_mut().map_err(|e| e.clone()).and_then(|w| w.arm());
    if connect().is_ok() {
        return Ok(Waited::Up);
    }
    armed?;
    let mut watch = watch?;
    loop {
        let left = until.saturating_duration_since(Instant::now()); // clock-safe: the same monotonic bound
        if left.is_zero() {
            return Ok(Waited::StillRefusing);
        }
        let [events, stopping] =
            spira_pub::link::poll_readable([watch.fd(), Some(stop.as_raw_fd())], Some(left))
                .map_err(|e| format!("poll: {e}"))?;
        if stopping {
            return Ok(Waited::Stopping);
        }
        if events && watch.drain() && connect().is_ok() {
            return Ok(Waited::Up);
        }
    }
}

/// Readable from [`end_all`] on, and for every waiter, because nothing reads it.
fn ending() -> std::io::Result<&'static (UnixStream, UnixStream)> {
    static ENDING: OnceLock<(UnixStream, UnixStream)> = OnceLock::new();
    match ENDING.get() {
        Some(pair) => Ok(pair),
        None => {
            let pair = UnixStream::pair()?;
            Ok(ENDING.get_or_init(|| pair))
        }
    }
}

/// Ends every held wait, so a stopping service does not drain for the length of one.
pub fn end_all() {
    if let Ok((_, waker)) = ending() {
        let _ = std::io::Write::write_all(&mut &*waker, &[1]);
    }
}

fn connect_to_store() -> Result<impl FnMut() -> std::io::Result<()>, String> {
    let get = spira_config::process::cfg;
    let (host, port) = (get("SPIRA_BEADS_SQL_HOST")?, get("SPIRA_BEADS_SQL_PORT")?);
    let port: u16 = port
        .trim()
        .parse()
        .map_err(|e| format!("SPIRA_BEADS_SQL_PORT {port:?}: {e}"))?;
    let addr = (host.as_str(), port)
        .to_socket_addrs()
        .map_err(|e| format!("resolving {host}:{port}: {e}"))?
        .next()
        .ok_or_else(|| format!("{host}:{port} resolves to nothing"))?;
    Ok(move || TcpStream::connect_timeout(&addr, CONNECT_LIMIT).map(drop))
}

/// Holds up to `hold` for the content store to accept a connection.
pub fn until_up(hold: Duration) -> Result<Waited, String> {
    let served = crate::lifecycle_run_dir()?.join(SERVED_CONFIG);
    let (wake, _) = ending().map_err(|e| format!("the stop signal: {e}"))?;
    await_store(
        &served,
        connect_to_store()?,
        std::os::fd::AsFd::as_fd(wake),
        hold.min(Duration::from_millis(WATCH_HOLD_MS)),
    )
}

fn waited(args: &[String]) -> Result<Waited, String> {
    let hold = match flag(args, "--wait-ms") {
        Some(v) => v.parse().map_err(|e| format!("--wait-ms {v:?}: {e}"))?,
        None => WATCH_HOLD_MS,
    };
    until_up(Duration::from_millis(hold))
}

pub fn run(args: &[String]) -> (i32, String) {
    match waited(args) {
        Ok(Waited::Up) => (0, String::new()),
        Ok(Waited::StillRefusing) => (
            CANNOT_TELL,
            format!("cannot tell: {STORE_AWAIT_VERB}: {STILL_REFUSING_MESSAGE}"),
        ),
        Ok(Waited::Stopping) => (CANNOT_TELL, format!("cannot tell: {RESTART_CUT_MESSAGE}")),
        Err(e) => (
            CANNOT_TELL,
            format!("cannot tell: store-await: cannot wait for the content store: {e}"),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Error, ErrorKind};
    use std::os::fd::AsFd;
    use std::os::unix::net::UnixListener;

    const NEVER: Duration = Duration::from_secs(600);

    fn served(dir: &testkit::TempDir) -> (std::path::PathBuf, std::path::PathBuf) {
        let (config, socket) = (dir.join(SERVED_CONFIG), dir.join("store.sock"));
        std::fs::write(
            &config,
            format!("listener:\n  socket: {}\n", socket.display()),
        )
        .unwrap();
        (config, socket)
    }

    fn refused() -> std::io::Result<()> {
        Err(Error::from(ErrorKind::ConnectionRefused))
    }

    #[test_id(t6sza7o)]
    #[test]
    fn the_sockets_creation_wakes_the_wait() {
        let dir = testkit::TempDir::new("store-await-bound");
        let (config, socket) = served(&dir);
        let stop = UnixStream::pair().unwrap();
        let mut listener = None;
        let mut tries = 0;
        let got = await_store(
            &config,
            || {
                tries += 1;
                if tries == 1 {
                    listener = Some(UnixListener::bind(&socket).unwrap());
                    return refused();
                }
                Ok(())
            },
            stop.0.as_fd(),
            NEVER,
        );
        assert_eq!((got, tries), (Ok(Waited::Up), 2));
    }

    #[test_id(tsxtu30)]
    #[test]
    fn a_stopping_service_ends_the_wait() {
        let dir = testkit::TempDir::new("store-await-stop");
        let (config, _) = served(&dir);
        let (wake, waker) = UnixStream::pair().unwrap();
        std::io::Write::write_all(&mut &waker, &[1]).unwrap();
        let got = await_store(&config, refused, wake.as_fd(), NEVER);
        assert_eq!(got, Ok(Waited::Stopping));
    }

    #[test_id(t5gipj5)]
    #[test]
    fn a_hold_that_passes_says_the_store_still_refuses() {
        let dir = testkit::TempDir::new("store-await-hold");
        let (config, _) = served(&dir);
        let stop = UnixStream::pair().unwrap();
        let got = await_store(&config, refused, stop.0.as_fd(), Duration::ZERO);
        assert_eq!(got, Ok(Waited::StillRefusing));
    }

    #[test_id(tznpowe)]
    #[test]
    fn a_store_with_no_served_config_cannot_be_waited_for_but_an_answering_one_needs_no_wait() {
        let dir = testkit::TempDir::new("store-await-none");
        let missing = dir.join(SERVED_CONFIG);
        let stop = UnixStream::pair().unwrap();
        let got = await_store(&missing, refused, stop.0.as_fd(), NEVER);
        assert!(got.unwrap_err().contains(SERVED_CONFIG));
        let got = await_store(&missing, || Ok(()), stop.0.as_fd(), NEVER);
        assert_eq!(got, Ok(Waited::Up));
    }

    /// The path waited on is the one the store's unit writes and dolt is served with.
    #[test_id(t065f7j)]
    #[test]
    fn the_served_config_is_the_one_the_store_unit_writes() {
        let unit = testkit::manifest_dir().join("../systemd/dolt-beads.service");
        let unit = std::fs::read_to_string(unit).unwrap();
        assert!(unit.contains(&format!("await-socket @SPIRA_RUN@/{SERVED_CONFIG}")));
    }
}
