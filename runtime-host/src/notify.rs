//! sd_notify, sent only from the dispatch loop's own thread: a loop that hangs stops
//! kicking, which is how systemd's watchdog sees a hang and not only a death. A send never blocks.

use std::os::linux::net::SocketAddrExt;
use std::os::unix::net::{SocketAddr, UnixDatagram};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use store_view::Clock;

const READY: &str = "READY=1";
const WATCHDOG: &str = "WATCHDOG=1";

fn destination(socket: Option<&str>) -> std::io::Result<Option<SocketAddr>> {
    match socket.filter(|s| !s.is_empty()) {
        Some(s) => Ok(Some(match s.strip_prefix('@') {
            Some(name) => SocketAddr::from_abstract_name(name.as_bytes())?,
            None => SocketAddr::from_pathname(s)?,
        })),
        None => Ok(None),
    }
}

fn loop_period(watchdog_usec: Option<u64>) -> Option<Duration> {
    watchdog_usec
        .filter(|u| *u > 0)
        .map(|u| Duration::from_micros(u / 3))
}

/// Nanoseconds since the notifier began, plus one so that zero means no kick yet.
fn stamp(since_base: Duration) -> u64 {
    since_base.as_nanos() as u64 + 1
}

fn kick_due(every: Duration, last: u64, now: u64) -> bool {
    last == 0 || now - last >= (every / 2).as_nanos() as u64
}

pub struct Notifier {
    dest: Option<SocketAddr>,
    sock: UnixDatagram,
    every: Option<Duration>,
    period: Option<Duration>,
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
        let dest = destination(socket)?;
        let every = loop_period(watchdog_usec);
        let sock = UnixDatagram::unbound()?;
        sock.set_nonblocking(true)?;
        Ok(Notifier {
            dest,
            sock,
            every,
            period: watchdog_usec.filter(|u| *u > 0).map(Duration::from_micros),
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

    /// The watchdog period systemd gave the unit.
    pub fn watchdog_period(&self) -> Option<Duration> {
        self.period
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
        self.send(READY);
    }

    /// `WATCHDOG=1`, at most once per `max_sleep`; cheap enough to call after every event.
    pub fn kick(&self) {
        let Some(every) = self.every else { return };
        let now = stamp((self.clock)().saturating_duration_since(self.base));
        let last = self.last.load(Ordering::Relaxed);
        if kick_due(every, last, now) {
            self.last.store(now, Ordering::Relaxed);
            self.send(WATCHDOG);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    const SIX_SECONDS_US: u64 = 6_000_000;

    #[test_id(tqve4is)]
    #[test]
    fn the_loop_may_sleep_a_third_of_the_watchdog_period() {
        assert_eq!(
            loop_period(Some(SIX_SECONDS_US)),
            Some(Duration::from_secs(2))
        );
    }

    #[test_id(t44hsq8)]
    #[test]
    fn the_notifier_reports_the_whole_watchdog_period_and_none_without_one() {
        let n = Notifier::new(None, Some(SIX_SECONDS_US)).unwrap();
        assert_eq!(n.watchdog_period(), Some(Duration::from_secs(6)));
        assert_eq!(
            Notifier::new(None, Some(0)).unwrap().watchdog_period(),
            None
        );
        assert_eq!(Notifier::new(None, None).unwrap().watchdog_period(), None);
    }

    #[test_id(takokuk)]
    #[test]
    fn no_or_zero_watchdog_period_means_no_kicks() {
        assert_eq!(loop_period(None), None);
        assert_eq!(loop_period(Some(0)), None);
    }

    #[test_id(tt3bgc9)]
    #[test]
    fn the_first_kick_is_due_at_once_even_at_the_notifiers_first_instant() {
        let every = loop_period(Some(SIX_SECONDS_US)).unwrap();
        assert!(kick_due(every, 0, stamp(Duration::ZERO)));
    }

    #[test_id(tkzacd2)]
    #[test]
    fn a_kick_repeats_only_once_half_the_loop_period_has_passed() {
        let every = loop_period(Some(SIX_SECONDS_US)).unwrap();
        let first = stamp(Duration::ZERO);
        assert!(!kick_due(every, first, stamp(Duration::from_millis(999))));
        assert!(kick_due(every, first, stamp(Duration::from_millis(1_000))));
    }

    #[test_id(tbu7l3g)]
    #[test]
    fn a_path_destination_is_a_pathname_address() {
        let a = destination(Some("run/notify.sock")).unwrap().unwrap();
        assert_eq!(a.as_pathname(), Some(Path::new("run/notify.sock")));
    }

    #[test_id(td1lfpc)]
    #[test]
    fn an_at_prefixed_destination_is_an_abstract_address() {
        let a = destination(Some("@notify")).unwrap().unwrap();
        assert_eq!(a.as_abstract_name(), Some(&b"notify"[..]));
    }

    #[test_id(tlg3xsm)]
    #[test]
    fn no_or_empty_socket_has_no_destination() {
        assert!(destination(None).unwrap().is_none());
        assert!(destination(Some("")).unwrap().is_none());
    }
}
