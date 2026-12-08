//! The store's one writer. Its mutex is private to this module, so every taking goes through
//! [`WriterGuard`] and none can go unnamed.

use std::sync::{Arc, Mutex, MutexGuard, TryLockError};
use std::time::Duration;

use runtime::ports::Clock;
use state_store::phases::{self, WriterHold, WriterStamp};

use crate::Writer;

/// What a store reports its writer's holds to. A store opened with one stamps
/// [`phases::writer_holder`] while it holds the writer.
#[derive(Clone)]
pub struct WriterHoldReport {
    /// A hold at least this long is reported when it ends.
    pub over: Duration,
    /// Runs on the holding thread, after the writer is free again.
    pub report: Arc<dyn Fn(&WriterHold) + Send + Sync>,
}

pub(crate) struct WriterLock {
    writer: Mutex<Writer>,
    clock: Arc<dyn Clock>,
    holds: Option<WriterHoldReport>,
}

impl WriterLock {
    pub(crate) fn new(
        writer: Writer,
        clock: Arc<dyn Clock>,
        holds: Option<WriterHoldReport>,
    ) -> Self {
        WriterLock {
            writer: Mutex::new(writer),
            clock,
            holds,
        }
    }

    pub(crate) fn lock(&self) -> WriterGuard<'_> {
        self.guard(self.writer.lock().unwrap_or_else(|p| p.into_inner()))
    }

    /// `None` while another holds the writer.
    pub(crate) fn try_lock(&self) -> Option<WriterGuard<'_>> {
        match self.writer.try_lock() {
            Ok(w) => Some(self.guard(w)),
            Err(TryLockError::Poisoned(p)) => Some(self.guard(p.into_inner())),
            Err(TryLockError::WouldBlock) => None,
        }
    }

    fn guard<'a>(&'a self, writer: MutexGuard<'a, Writer>) -> WriterGuard<'a> {
        let release = self.holds.as_ref().map(|to| Release {
            stamp: phases::writer_taken(self.clock.clone()),
            to,
        });
        WriterGuard {
            writer,
            _release: release,
        }
    }
}

pub(crate) struct WriterGuard<'a> {
    writer: MutexGuard<'a, Writer>,
    // Declared after `writer`, so the report runs with the writer already free.
    _release: Option<Release<'a>>,
}

impl std::ops::Deref for WriterGuard<'_> {
    type Target = Writer;
    fn deref(&self) -> &Writer {
        &self.writer
    }
}

impl std::ops::DerefMut for WriterGuard<'_> {
    fn deref_mut(&mut self) -> &mut Writer {
        &mut self.writer
    }
}

struct Release<'a> {
    stamp: WriterStamp,
    to: &'a WriterHoldReport,
}

impl Drop for Release<'_> {
    fn drop(&mut self) {
        let hold = phases::writer_released(&self.stamp);
        if hold.held >= self.to.over {
            (self.to.report)(&hold);
        }
    }
}

/// The holder slot is one per process, so tests that stamp it take turns.
#[cfg(test)]
pub(crate) fn stamping_tests() -> MutexGuard<'static, ()> {
    static TURN: Mutex<()> = Mutex::new(());
    TURN.lock().unwrap_or_else(|p| p.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Options, SqliteBackend};
    use runtime::ports::VirtualClock;
    use spira_test_id::test_id;
    use std::sync::mpsc;

    /// A cap on a wait for another thread's signal.
    const CAP: Duration = Duration::from_secs(5);

    fn held_for(b: &SqliteBackend, clock: &VirtualClock, ms: u64) -> Option<WriterHold> {
        let (taken_tx, taken) = mpsc::channel();
        let (release, released) = mpsc::channel::<()>();
        let b = b.clone();
        let holder = std::thread::spawn(move || {
            let _label = phases::holder_scoped("hold-probe", "who");
            let _writer = b.0.writer.lock();
            taken_tx.send(()).unwrap();
            let _ = released.recv();
        });
        taken.recv_timeout(CAP).expect("the writer was taken");
        clock.advance(ms);
        let seen = phases::writer_holder();
        release.send(()).unwrap();
        holder.join().unwrap();
        seen
    }

    fn open(
        dir: &testkit::TempDir,
        clock: &VirtualClock,
        holds: Option<WriterHoldReport>,
    ) -> SqliteBackend {
        let opts = Options {
            clock: Arc::new(clock.clone()),
            writer_holds: holds,
            ..Options::default()
        };
        SqliteBackend::open(&dir.path().join("s.db"), opts).unwrap()
    }

    fn probe_hold(ms: u64) -> WriterHold {
        WriterHold {
            verb: "hold-probe".into(),
            caller: "who".into(),
            held: Duration::from_millis(ms),
        }
    }

    #[test_id(t295v4z)]
    #[test]
    fn a_held_writer_names_its_holder_and_a_hold_past_the_threshold_is_reported_once() {
        let _turn = stamping_tests();
        let dir = testkit::TempDir::new("sqlite-writer-hold");
        let clock = VirtualClock::new(0);
        let (reported_tx, reported) = mpsc::channel();
        let reported_tx = Mutex::new(reported_tx);
        let holds = WriterHoldReport {
            over: Duration::from_millis(1000),
            report: Arc::new(move |h| reported_tx.lock().unwrap().send(h.clone()).unwrap()),
        };
        let b = open(&dir, &clock, Some(holds));

        assert_eq!(held_for(&b, &clock, 1500), Some(probe_hold(1500)));
        assert_eq!(reported.try_iter().collect::<Vec<_>>(), [probe_hold(1500)]);
        assert_eq!(
            phases::writer_holder(),
            None,
            "a released writer has no holder"
        );

        assert_eq!(held_for(&b, &clock, 500), Some(probe_hold(500)));
        assert_eq!(reported.try_iter().collect::<Vec<_>>(), []);
    }

    #[test_id(tnwkiz0)]
    #[test]
    fn a_store_opened_with_no_hold_report_stamps_nothing() {
        let _turn = stamping_tests();
        let dir = testkit::TempDir::new("sqlite-writer-unreported");
        let clock = VirtualClock::new(0);
        let b = open(&dir, &clock, None);
        assert_eq!(held_for(&b, &clock, 1500), None);
    }
}
