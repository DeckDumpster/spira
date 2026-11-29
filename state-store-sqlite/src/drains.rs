//! The post-commit drains of the main file: what a commit leaves for later, run on the writer
//! connection. Nothing here moves the head or writes the log, so no answer waits on it: on its
//! own thread a pass gives the writer up to a commit that wants it, and a later pass redoes
//! what the ended statement rolled back.

use super::*;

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
}

#[derive(Default)]
pub(crate) struct DrainState {
    owed: bool,
    stop: bool,
}

/// A pass that holds the writer longer than this says which drain the time went to.
const SLOW_PASS: Duration = Duration::from_millis(500);

/// VM steps between the looks a running drain statement takes.
const PROGRESS_STEPS_PER_LOOK: i32 = 100;

impl Drains {
    /// Every drain once, in turn; true when any of them had work. With `yields`, the running
    /// statement is ended, and the rest are left, once a commit waits for the writer.
    pub(crate) fn pass(self: &Arc<Self>, w: &mut Writer, now: u64, yields: bool) -> bool {
        if let Some(probe) = &self.probe {
            probe();
        }
        let me = self.clone();
        w.conn.progress_handler(
            PROGRESS_STEPS_PER_LOOK,
            Some(move || {
                if let Some(probe) = &me.probe {
                    probe();
                }
                yields && me.wanted()
            }),
        );
        let drains: [&dyn Fn(&mut Writer) -> bool; 4] = [&|w| self.drain_receipts(w, now), &|w| self.drain_events(w, now), &|w| self.drain_versions(w), &|w| self.reclaim_pages(w)];
        let mut drained = false;
        for drain in drains {
            if yields && self.wanted() {
                break;
            }
            drained |= drain(w);
        }
        w.conn.progress_handler(0, None::<fn() -> bool>);
        drained
    }

    fn wanted(&self) -> bool {
        self.commits_waiting.load(Ordering::SeqCst) > 0
    }

    /// A commit's hand-off to the drain thread: a flag and a wake-up, no I/O.
    pub(crate) fn owe(&self) {
        lock(&self.state).owed = true;
        self.wake.notify_one();
    }

    pub(crate) fn stop(&self) {
        lock(&self.state).stop = true;
        self.wake.notify_one();
    }

    /// Runs on the drain thread until [`Drains::stop`]: one pass for the commits since the last.
    pub(crate) fn run(self: Arc<Self>, writer: Arc<Mutex<Writer>>, wall: Arc<dyn Clock>, path: PathBuf) {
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
            let mut w = lock(&writer);
            let began = std::time::Instant::now();
            self.pass(&mut w, wall.now_ms(), true);
            if self.wanted() {
                self.yielded.fetch_add(1, Ordering::SeqCst);
            }
            drop(w);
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
    fn store_owing_a_drain(path: &Path) {
        drop(SqliteBackend::open(path, Options::default()).unwrap());
        let conn = Connection::open(path).unwrap();
        conn.execute_batch(
            "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 400)
             INSERT INTO versions (key, main, sub, value, version) SELECT CAST('old/' || i AS BLOB), 1, i, x'31', 1 FROM n",
        )
        .unwrap();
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
        let began = std::time::Instant::now();
        while b.commits_waiting() == 0 && began.elapsed() < CAP {
            std::thread::yield_now();
        }
        release.send(()).unwrap();
        first.recv_timeout(CAP).unwrap().unwrap();
        second.recv_timeout(CAP).unwrap().unwrap();
        assert_eq!(b.drains_yielded(), 1, "the running statement was ended for the commit");
    }

    #[test_id(t538jiy)]
    #[test]
    fn a_wal_restart_that_cannot_take_the_writer_gives_up_and_leaves_reads_answering() {
        let dir = testkit::TempDir::new("sqlite-restart-writer-held");
        let b = SqliteBackend::open(&dir.path().join("s.db"), Options { max_read_ms: testkit::LOADED_HOST_MAX_READ_MS, ..Options::default() }).unwrap();
        committing(&b, "live/1").recv_timeout(CAP).unwrap().unwrap();
        let writer = lock(&b.0.writer);
        let (done, restarted) = mpsc::channel();
        let other = b.clone();
        let thread = std::thread::spawn(move || done.send(other.restart_wal_now(WAL_LINE_BYTES)));
        let out = restarted.recv_timeout(CAP);
        if out.is_ok() {
            assert!(b.get("live/1", b.head().unwrap()).unwrap().is_some(), "a read answers with the writer still held");
        }
        drop(writer);
        thread.join().unwrap().unwrap();
        let (pass, _) = out.expect("the restart gave up while the writer was held").unwrap();
        assert!(pass.busy, "{pass:?}");
    }
}
