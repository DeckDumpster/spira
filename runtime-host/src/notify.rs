//! sd_notify, sent only from the dispatch loop's own thread: a loop that hangs stops
//! kicking, which is how systemd's watchdog sees a hang and not only a death. A send never blocks.

use std::os::linux::net::SocketAddrExt;
use std::os::unix::net::{SocketAddr, UnixDatagram};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use store_view::Clock;

pub struct Notifier {
    dest: Option<SocketAddr>,
    sock: UnixDatagram,
    every: Option<Duration>,
    clock: Clock,
    base: Instant,
    last: AtomicU64,
    dropped: AtomicU64,
}

impl Notifier {
    /// `socket` is `$NOTIFY_SOCKET`, `watchdog_usec` is `$WATCHDOG_USEC`; both are set by systemd.
    pub fn new(socket: Option<&str>, watchdog_usec: Option<u64>) -> std::io::Result<Notifier> {
        Notifier::with_clock(socket, watchdog_usec, Arc::new(Instant::now))
    }

    pub fn with_clock(
        socket: Option<&str>,
        watchdog_usec: Option<u64>,
        clock: Clock,
    ) -> std::io::Result<Notifier> {
        let dest = match socket.filter(|s| !s.is_empty()) {
            Some(s) => Some(match s.strip_prefix('@') {
                Some(name) => SocketAddr::from_abstract_name(name.as_bytes())?,
                None => SocketAddr::from_pathname(s)?,
            }),
            None => None,
        };
        let every = watchdog_usec
            .filter(|u| *u > 0)
            .map(|u| Duration::from_micros(u / 3));
        let sock = UnixDatagram::unbound()?;
        sock.set_nonblocking(true)?;
        Ok(Notifier {
            dest,
            sock,
            every,
            base: clock(),
            clock,
            last: AtomicU64::new(0),
            dropped: AtomicU64::new(0),
        })
    }

    pub fn from_env() -> std::io::Result<Notifier> {
        Notifier::new(
            std::env::var("NOTIFY_SOCKET").ok().as_deref(),
            std::env::var("WATCHDOG_USEC")
                .ok()
                .and_then(|v| v.parse().ok()),
        )
    }

    /// Longest the loop may go without a turn: a third of the watchdog period.
    pub fn max_sleep(&self) -> Option<Duration> {
        self.every
    }

    fn send(&self, msg: &str) {
        if let Some(d) = &self.dest {
            if self
                .sock
                .send_to_addr(msg.as_bytes(), d)
                .is_err_and(|e| e.kind() == std::io::ErrorKind::WouldBlock)
            {
                self.dropped.fetch_add(1, Ordering::Relaxed);
            }
        }
    }

    /// Sends that found the socket full and were dropped.
    pub fn kicks_dropped(&self) -> u64 {
        self.dropped.load(Ordering::Relaxed)
    }

    pub fn ready(&self) {
        self.send("READY=1");
    }

    /// `WATCHDOG=1`, at most once per `max_sleep`; cheap enough to call after every event.
    pub fn kick(&self) {
        let Some(every) = self.every else { return };
        let now = (self.clock)()
            .saturating_duration_since(self.base)
            .as_nanos() as u64
            + 1;
        let last = self.last.load(Ordering::Relaxed);
        if last == 0 || now - last >= (every / 2).as_nanos() as u64 {
            self.last.store(now, Ordering::Relaxed);
            self.send("WATCHDOG=1");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicU64;

    fn receiver() -> (testkit::TempDir, UnixDatagram, String) {
        let dir = testkit::TempDir::new("notify");
        let path = dir.join("notify.sock");
        let rx = UnixDatagram::bind(&path).unwrap();
        rx.set_nonblocking(true).unwrap();
        let path = path.to_str().unwrap().to_string();
        (dir, rx, path)
    }

    fn drained(rx: &UnixDatagram) -> Vec<String> {
        let mut out = vec![];
        let mut buf = [0u8; 64];
        while let Ok(n) = rx.recv(&mut buf) {
            out.push(String::from_utf8_lossy(&buf[..n]).into_owned());
        }
        out
    }

    #[test_id(t5xu9d5)]
    #[test]
    fn a_kick_is_sent_once_per_half_the_loop_period_however_often_it_is_called() {
        let (_dir, rx, path) = receiver();
        let start = Instant::now();
        let elapsed_ms = Arc::new(AtomicU64::new(0));
        let clock_ms = elapsed_ms.clone();
        let clock: Clock =
            Arc::new(move || start + Duration::from_millis(clock_ms.load(Ordering::Relaxed)));
        // The watchdog period is 6s, so the loop's period is 2s and a kick repeats after 1s.
        let n = Notifier::with_clock(Some(&path), Some(6_000_000), clock).unwrap();
        assert_eq!(n.max_sleep(), Some(Duration::from_secs(2)));

        n.kick();
        n.kick();
        elapsed_ms.store(900, Ordering::Relaxed);
        n.kick();
        assert_eq!(drained(&rx), ["WATCHDOG=1"]);

        elapsed_ms.store(1_000, Ordering::Relaxed);
        n.kick();
        assert_eq!(drained(&rx), ["WATCHDOG=1"]);
    }

    #[test_id(tkahva6)]
    #[test]
    fn without_a_watchdog_period_nothing_kicks_and_ready_still_says_so() {
        let (_dir, rx, path) = receiver();
        let n = Notifier::new(Some(&path), None).unwrap();
        assert_eq!(n.max_sleep(), None);
        n.kick();
        n.ready();
        assert_eq!(drained(&rx), ["READY=1"]);
    }

    #[test_id(tnwf3i9)]
    #[test]
    fn with_no_socket_every_send_is_a_no_op() {
        let n = Notifier::new(None, Some(6_000_000)).unwrap();
        n.ready();
        n.kick();
        assert_eq!(n.kicks_dropped(), 0);
    }
}
