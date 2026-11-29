//! The post-commit drains of the main file: what a commit leaves for later, run on the writer
//! connection. Nothing here moves the head or writes the log, so no answer waits on it: on its
//! own thread a pass gives the writer up to a commit that wants it, and a later pass redoes
//! what the ended statement rolled back.

use super::*;

/// What one pass did: whether any drain had work, and whether it gave the writer up.
pub(crate) struct Passed {
    pub(crate) drained: bool,
    gave_up: bool,
}

pub(crate) struct Drains {
    pub(crate) day_receipts: bool,
    /// The file was created `auto_vacuum=INCREMENTAL`, so freed pages can be given back.
    pub(crate) incremental: bool,
    /// When the store first opened with receipts in day files (wall ms).
    pub(crate) receipts_from_at: u64,
    /// The main file holds no receipt left to drain.
    pub(crate) receipts_drained: AtomicBool,
    pub(crate) events_drained: AtomicBool,
    /// The legacy `versions` table holds no row left to drain.
    pub(crate) versions_drained: AtomicBool,
    pub(crate) events_due: AtomicU64,
    pub(crate) events_scan_from: Mutex<Option<Vec<u8>>>,
    pub(crate) events_stamped: Mutex<Option<(Vec<u8>, u64)>>,
    /// Rows the drains have examined since [`SqliteBackend::take_drain_rows`].
    pub(crate) rows: AtomicU64,
    pub(crate) probe: Option<DrainProbe>,
    pub(crate) commits_waiting: AtomicUsize,
    pub(crate) yielded: AtomicU64,
    pub(crate) state: Mutex<DrainState>,
    pub(crate) wake: Condvar,
    pub(crate) wake_passed: Condvar,
}

#[derive(Default)]
pub(crate) struct DrainState {
    owed: bool,
    stop: bool,
    passes: u64,
}

/// Passes in a row that may give the writer up. The next one keeps it to the end, so commits
/// that never stop arriving cannot keep the drains from ever finishing.
const MAX_YIELDS_IN_A_ROW: u32 = 8;

/// A pass that holds the writer longer than this says which drain the time went to.
const SLOW_PASS: Duration = Duration::from_millis(500);

/// VM steps between the looks a running drain statement takes.
const PROGRESS_STEPS_PER_LOOK: i32 = 100;

impl Drains {
    /// Every drain once, in turn. With `yields`, the running statement is ended, and the rest
    /// are left, once a commit waits for the writer.
    pub(crate) fn pass(self: &Arc<Self>, w: &mut Writer, now: u64, yields: bool) -> Passed {
        if let Some(probe) = &self.probe {
            probe();
        }
        let me = self.clone();
        let gave_up = Arc::new(AtomicBool::new(false));
        let ended = gave_up.clone();
        w.conn.progress_handler(
            PROGRESS_STEPS_PER_LOOK,
            Some(move || {
                if let Some(probe) = &me.probe {
                    probe();
                }
                let end = yields && me.wanted();
                if end {
                    ended.store(true, Ordering::SeqCst);
                }
                end
            }),
        );
        let drains: [&dyn Fn(&mut Writer) -> bool; 4] = [&|w| self.drain_receipts(w, now), &|w| self.drain_events(w, now), &|w| self.drain_versions(w), &|w| self.reclaim_pages(w)];
        let mut drained = false;
        for drain in drains {
            if yields && self.wanted() {
                gave_up.store(true, Ordering::SeqCst);
                break;
            }
            drained |= drain(w);
        }
        w.conn.progress_handler(0, None::<fn() -> bool>);
        Passed { drained, gave_up: gave_up.load(Ordering::SeqCst) }
    }

    fn wanted(&self) -> bool {
        self.commits_waiting.load(Ordering::SeqCst) > 0
    }

    /// A commit's hand-off to the drain thread: a flag and a wake-up, no I/O.
    pub(crate) fn owe(&self) {
        lock(&self.state).owed = true;
        self.wake.notify_one();
    }

    /// Waits until the drain thread has finished more than `after` passes; the count then, or
    /// `None` once `cap` passes without one.
    #[cfg(test)]
    fn await_pass(&self, after: u64, cap: Duration) -> Option<u64> {
        let (s, _) = self.wake_passed.wait_timeout_while(lock(&self.state), cap, |s| s.passes <= after).unwrap_or_else(|p| p.into_inner());
        (s.passes > after).then_some(s.passes)
    }

    pub(crate) fn stop(&self) {
        lock(&self.state).stop = true;
        self.wake.notify_one();
    }

    /// Runs on the drain thread until [`Drains::stop`]: one pass for the commits since the last.
    pub(crate) fn run(self: Arc<Self>, writer: Arc<WriterLock>, wall: Arc<dyn Clock>, path: PathBuf) {
        let mut in_a_row = 0;
        loop {
            {
                let mut s = lock(&self.state);
                while !s.owed && !s.stop {
                    s = self.wake.wait(s).unwrap_or_else(|p| p.into_inner());
                }
                if s.stop {
                    return;
                }
                s.owed = false;
            }
            let mut w = writer.lock();
            let began = std::time::Instant::now();
            if self.pass(&mut w, wall.now_ms(), in_a_row < MAX_YIELDS_IN_A_ROW).gave_up {
                in_a_row += 1;
                self.yielded.fetch_add(1, Ordering::SeqCst);
            } else {
                in_a_row = 0;
            }
            drop(w);
            lock(&self.state).passes += 1;
            self.wake_passed.notify_all();
            let held = began.elapsed();
            if held >= SLOW_PASS {
                eprintln!("sqlite-drain: {}: a drain pass held the writer {} ms", path.display(), held.as_millis());
            }
        }
    }

    /// Deletes up to [`DRAIN_PER_COMMIT`] receipts from the main file once all of them are a
    /// day old: a key-range delete that writes no log entry and does not move the head. A
    /// failure is retried by the next commit.
    fn drain_receipts(&self, w: &mut Writer, now: u64) -> bool {
        let due = self.receipts_from_at.saturating_add(state_store::REQUEST_TTL_SECS * 1_000);
        if !self.day_receipts || now < due || self.receipts_drained.load(Ordering::SeqCst) {
            return false;
        }
        let lo = state_store::REQUESTS_PREFIX.as_bytes();
        let hi = successor(lo);
        let drained = (|| {
            let tx = w.conn.transaction_with_behavior(TransactionBehavior::Immediate).map_err(db)?;
            let n = i64::try_from(DRAIN_PER_COMMIT).unwrap_or(i64::MAX);
            let latest = exec(
                &tx,
                "DELETE FROM latest WHERE key IN (SELECT key FROM latest WHERE key >= ?1 AND key < ?2 LIMIT ?3)",
                params![lo, hi, n],
            )?;
            let versions = exec(
                &tx,
                "DELETE FROM versions WHERE rowid IN
                 (SELECT rowid FROM versions WHERE key >= ?1 AND key < ?2 LIMIT ?3)",
                params![lo, hi, n],
            )?;
            tx.commit().map_err(db)?;
            Ok::<bool, Error>(latest < DRAIN_PER_COMMIT && versions < DRAIN_PER_COMMIT)
        })();
        if drained == Ok(true) {
            self.receipts_drained.store(true, Ordering::SeqCst);
        }
        true
    }

    /// Deletes up to [`DRAIN_PER_COMMIT`] rows of the legacy `versions` table, which nothing
    /// reads: no log entry, the head unmoved. A failure is retried by the next commit.
    fn drain_versions(&self, w: &mut Writer) -> bool {
        if !self.day_receipts || self.versions_drained.load(Ordering::SeqCst) {
            return false;
        }
        let drained = (|| {
            let tx = w.conn.transaction_with_behavior(TransactionBehavior::Immediate).map_err(db)?;
            let n = i64::try_from(DRAIN_PER_COMMIT).unwrap_or(i64::MAX);
            let gone = exec(&tx, "DELETE FROM versions WHERE rowid IN (SELECT rowid FROM versions LIMIT ?1)", params![n])?;
            tx.commit().map_err(db)?;
            Ok::<bool, Error>(gone < DRAIN_PER_COMMIT)
        })();
        if drained == Ok(true) {
            self.versions_drained.store(true, Ordering::SeqCst);
        }
        true
    }

    /// Returns up to [`VACUUM_PAGES_PER_COMMIT`] free pages to the filesystem; a no-op on a file
    /// created without `auto_vacuum=INCREMENTAL`. A failure is retried by the next commit.
    fn reclaim_pages(&self, w: &mut Writer) -> bool {
        if !self.day_receipts || !self.incremental {
            return false;
        }
        let mut reclaimed = false;
        let _ = (|| {
            let free: i64 = w.conn.pragma_query_value(None, "freelist_count", |r| r.get(0))?;
            if free == 0 {
                return Ok(());
            }
            reclaimed = true;
            let mut stmt = w.conn.prepare(&format!("PRAGMA incremental_vacuum({VACUUM_PAGES_PER_COMMIT})"))?;
            let mut rows = stmt.query([])?;
            while rows.next()?.is_some() {}
            Ok::<(), rusqlite::Error>(())
        })();
        reclaimed
    }

    /// Deletes up to [`DRAIN_PER_COMMIT`] events from the main file, oldest first, while they are
    /// older than the retention window: no log entry, the head unmoved. A failure is retried by
    /// the next commit.
    fn drain_events(&self, w: &mut Writer, now: u64) -> bool {
        if !self.day_receipts || self.events_drained.load(Ordering::SeqCst) || now < self.events_due.load(Ordering::SeqCst) {
            return false;
        }
        let rows_before = self.rows.load(Ordering::Relaxed);
        let cutoff = now.saturating_sub(state_store::gc::EVENT_WINDOW_MS);
        let lo = EVENTS.prefix.as_bytes();
        let hi = successor(lo);
        let outcome = (|| {
            let tx = w.conn.transaction_with_behavior(TransactionBehavior::Immediate).map_err(db)?;
            let page = event_page(&tx, lo, hi.as_deref(), DRAIN_PER_COMMIT)?;
            self.rows.fetch_add(page.len() as u64, Ordering::Relaxed);
            if page.is_empty() {
                return Ok::<Drain, Error>(Drain::Empty);
            }
            let unstamped_age = match page.iter().find_map(|(_, v)| recorded_at(v)) {
                Some(at) => Some(at),
                None if page.len() < DRAIN_PER_COMMIT => None,
                None if lock(&self.events_stamped).as_ref().is_some_and(|(k, _)| page[page.len() - 1].0 < *k) => {
                    lock(&self.events_stamped).as_ref().map(|(_, at)| *at)
                }
                None => {
                    let resume = lock(&self.events_scan_from).clone().unwrap_or_else(|| {
                        let mut c = page[page.len() - 1].0.clone();
                        c.push(0);
                        c
                    });
                    match first_stamped_from(&tx, resume, hi.as_deref(), DRAIN_PER_COMMIT, &self.rows)? {
                        Scan::Found(k, at) => {
                            set_stamped_found(&tx, &k, at)?;
                            *lock(&self.events_stamped) = Some((k, at));
                            Some(at)
                        }
                        Scan::NoneLeft => None,
                        Scan::Spent(cursor) => {
                            set_scan_from(&tx, Some(&cursor))?;
                            tx.commit().map_err(db)?;
                            *lock(&self.events_scan_from) = Some(cursor);
                            return Ok(Drain::More);
                        }
                    }
                }
            };
            let had_cursor = lock(&self.events_scan_from).is_some();
            if had_cursor {
                set_scan_from(&tx, None)?;
            }
            let mut last = None;
            let mut blocked_at = None;
            for (k, v) in &page {
                let Some(at) = recorded_at(v).or(unstamped_age) else {
                    blocked_at = Some(now.saturating_add(dated::DAY_MS));
                    break;
                };
                if at >= cutoff {
                    blocked_at = Some(at.saturating_add(state_store::gc::EVENT_WINDOW_MS));
                    break;
                }
                last = Some(k);
            }
            if let Some(last) = last {
                exec(&tx, "DELETE FROM latest WHERE key >= ?1 AND key <= ?2", params![lo, last])?;
                exec(&tx, "DELETE FROM versions WHERE key >= ?1 AND key <= ?2", params![lo, last])?;
            }
            if let Some(due) = blocked_at {
                set_meta(&tx, EVENTS_DUE, due.max(now.saturating_add(1)))?;
            }
            tx.commit().map_err(db)?;
            if had_cursor {
                *lock(&self.events_scan_from) = None;
            }
            Ok(match blocked_at {
                Some(due) => Drain::Waiting(due),
                None => Drain::More,
            })
        })();
        match outcome {
            Ok(Drain::Empty) => self.events_drained.store(true, Ordering::SeqCst),
            Ok(Drain::Waiting(due)) => self.events_due.store(due.max(now.saturating_add(1)), Ordering::SeqCst),
            Ok(Drain::More) | Err(_) => {}
        }
        self.rows.load(Ordering::Relaxed) > rows_before
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use spira_test_id::test_id;
    use std::sync::mpsc;

    /// A cap on a wait for the store's own signal.
    const CAP: Duration = Duration::from_secs(5);

    /// A probe that reports its `nth` call and holds it until released; every other call passes.
    fn stalling_at(nth: u64) -> (DrainProbe, mpsc::Receiver<()>, mpsc::Sender<()>) {
        let (stalled_tx, stalled) = mpsc::channel();
        let (release, released) = mpsc::channel::<()>();
        let (calls, released) = (AtomicU64::new(0), Mutex::new(released));
        let probe: DrainProbe = Arc::new(move || {
            if calls.fetch_add(1, Ordering::SeqCst) + 1 == nth {
                let _ = stalled_tx.send(());
                let _ = lock(&released).recv();
            }
        });
        (probe, stalled, release)
    }

    fn open_served(path: &Path, probe: DrainProbe) -> SqliteBackend {
        let opts = Options { max_read_ms: testkit::LOADED_HOST_MAX_READ_MS, drain_on_own_thread: true, drain_probe: Some(probe), ..Options::default() };
        SqliteBackend::open(path, opts).unwrap()
    }

    /// A store holding legacy `versions` rows, which the first commit's drain deletes.
    /// Raw SQL: no store verb writes that table.
    #[allow(clippy::disallowed_methods)]
    fn store_owing_a_drain(path: &Path) {
        drop(SqliteBackend::open(path, Options::default()).unwrap());
        let conn = Connection::open(path).unwrap();
        conn.execute(
            "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 400)
             INSERT INTO versions (key, main, sub, value, version) SELECT CAST('old/' || i AS BLOB), 1, i, x'31', 1 FROM n",
            [],
        )
        .unwrap();
    }

    #[allow(clippy::disallowed_methods)]
    fn legacy_rows(path: &Path) -> i64 {
        Connection::open(path).unwrap().query_row("SELECT count(*) FROM versions", [], |r| r.get(0)).unwrap()
    }

    fn committing(b: &SqliteBackend, key: &'static str) -> mpsc::Receiver<Result<u64>> {
        let (done, answered) = mpsc::channel();
        let b = b.clone();
        std::thread::spawn(move || {
            let out = loop {
                let head = b.head().unwrap();
                let write = Write::Put { key: key.into(), value: b"1".to_vec(), create_rev: Rev::new(head + 1, 0), prev: None };
                match b.commit(head, &[write]) {
                    Err(Error::Stale { .. }) => continue,
                    out => break out,
                }
            };
            let _ = done.send(out);
        });
        answered
    }

    #[test_id(tb8mm4f)]
    #[test]
    fn a_commit_after_a_restart_answers_while_its_drain_is_stalled() {
        let dir = testkit::TempDir::new("sqlite-drain-stalled");
        let path = dir.path().join("s.db");
        store_owing_a_drain(&path);
        let (probe, stalled, release) = stalling_at(1);
        let b = open_served(&path, probe);
        let answered = committing(&b, "live/1");
        stalled.recv_timeout(CAP).expect("the drain started");
        let out = answered.recv_timeout(CAP);
        release.send(()).unwrap();
        out.expect("the commit answered with its drain still stalled").unwrap();
    }

    #[test_id(t7nt54f)]
    #[test]
    fn a_drain_statement_gives_the_writer_up_to_a_waiting_commit() {
        let dir = testkit::TempDir::new("sqlite-drain-yields");
        let path = dir.path().join("s.db");
        store_owing_a_drain(&path);
        // The first call is the pass starting; the second comes from inside a drain statement.
        let (probe, stalled, release) = stalling_at(2);
        let b = open_served(&path, probe);
        let first = committing(&b, "live/1");
        stalled.recv_timeout(CAP).expect("a drain statement is running");
        let second = committing(&b, "live/2");
        while b.commits_waiting() == 0 {
            assert!(second.try_recv().is_err(), "the second commit got past a drain that holds the writer");
            std::thread::yield_now();
        }
        release.send(()).unwrap();
        first.recv_timeout(CAP).unwrap().unwrap();
        second.recv_timeout(CAP).unwrap().unwrap();
        assert_eq!(b.drains_yielded(), 1, "the running statement was ended for the commit");
        b.0.drains.await_pass(1, CAP).expect("the second commit owes a pass");
        assert_eq!(legacy_rows(&path), 0, "a later pass redoes what the ended statement rolled back");
    }

    #[test_id(ti418hm)]
    #[test]
    fn commits_that_never_stop_waiting_cannot_keep_the_drain_from_finishing() {
        let dir = testkit::TempDir::new("sqlite-drain-floor");
        let path = dir.path().join("s.db");
        store_owing_a_drain(&path);
        let b = open_served(&path, Arc::new(|| {}));
        b.0.drains.commits_waiting.fetch_add(1, Ordering::SeqCst);
        for pass in 0..u64::from(MAX_YIELDS_IN_A_ROW) {
            committing(&b, "live/yielding").recv_timeout(CAP).unwrap().unwrap();
            b.0.drains.await_pass(pass, CAP).unwrap();
        }
        assert_eq!((legacy_rows(&path), b.drains_yielded()), (400, u64::from(MAX_YIELDS_IN_A_ROW)));
        committing(&b, "live/kept").recv_timeout(CAP).unwrap().unwrap();
        b.0.drains.await_pass(u64::from(MAX_YIELDS_IN_A_ROW), CAP).unwrap();
        assert_eq!(legacy_rows(&path), 0);
    }

    #[test_id(tu5mu3y)]
    #[test]
    fn the_stores_own_threads_hold_the_writer_under_their_own_names() {
        let _turn = crate::writer::stamping_tests();
        let dir = testkit::TempDir::new("sqlite-own-thread-labels");
        let path = dir.path().join("s.db");
        store_owing_a_drain(&path);
        let (seen_tx, seen) = mpsc::channel();
        let seen_tx = Mutex::new(seen_tx);
        let (ended_tx, ended) = mpsc::channel();
        let ended_tx = Mutex::new(ended_tx);
        let (stall, stalled, release) = stalling_at(1);
        let probe: DrainProbe = Arc::new(move || {
            let _ = lock(&seen_tx).send(phases::writer_holder().map(|h| h.verb));
            stall();
        });
        let holds = WriterHoldReport { over: Duration::ZERO, report: Arc::new(move |h| drop(lock(&ended_tx).send(h.verb.clone()))) };
        let opts = Options {
            max_read_ms: testkit::LOADED_HOST_MAX_READ_MS,
            drain_on_own_thread: true,
            drain_probe: Some(probe),
            writer_holds: Some(holds),
            checkpoint_every: 1,
            ..Options::default()
        };
        let b = SqliteBackend::open(&path, opts).unwrap();
        let answered = committing(&b, "live/1");
        stalled.recv_timeout(CAP).expect("the drain started");
        let during = seen.recv_timeout(CAP);
        release.send(()).unwrap();
        assert_eq!(during.unwrap().as_deref(), Some("sqlite-drain"));
        answered.recv_timeout(CAP).unwrap().unwrap();
        let mut missing = vec!["sqlite-drain", "sqlite-checkpoint"];
        while !missing.is_empty() {
            let verb = ended.recv_timeout(CAP).unwrap_or_else(|_| panic!("no hold ended under {missing:?}"));
            missing.retain(|m| *m != verb);
        }
    }

    #[test_id(tc5t6pq)]
    #[test]
    fn a_wal_restart_queued_behind_a_held_writer_leaves_reads_answering_and_then_restarts() {
        let dir = testkit::TempDir::new("sqlite-restart-writer-held");
        let b = SqliteBackend::open(&dir.path().join("s.db"), Options { max_read_ms: testkit::LOADED_HOST_MAX_READ_MS, ..Options::default() }).unwrap();
        committing(&b, "live/1").recv_timeout(CAP).unwrap().unwrap();
        let writer = b.0.writer.lock();
        let other = b.clone();
        let restart = std::thread::spawn(move || other.restart_wal_now(WAL_LINE_BYTES));
        while b.0.checkpointer.queued.load(Ordering::SeqCst) == 0 {
            assert!(!restart.is_finished(), "the restart ended without ever queueing for the writer");
            std::thread::yield_now();
        }
        let (done, answered) = mpsc::channel();
        let reader = b.clone();
        std::thread::spawn(move || done.send(reader.get("live/1", reader.head().unwrap()).map(|v| v.is_some())));
        let read = answered.recv_timeout(CAP);
        drop(writer);
        let (pass, _) = restart.join().unwrap().unwrap();
        assert!(read.expect("a read answers while the restart waits for the writer").unwrap());
        assert!(!pass.busy, "the restart ran once the writer was free: {pass:?}");
    }
}
