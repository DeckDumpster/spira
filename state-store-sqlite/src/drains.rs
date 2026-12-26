//! The post-commit drains of the main file: what a commit leaves for later, run on the writer
//! connection. Nothing here moves the head or writes the log, so no answer waits on it. On its
//! own thread each drain takes the writer for one step and lets it go; a step is ended once it
//! outlives [`STEP_BUDGET`] or, in a pass that yields, once a commit wants the writer. A later
//! step redoes what the ended statement rolled back.

use super::*;

/// What one pass on the drain thread did.
struct Passed {
    /// Whether the pass could give the writer up to a waiting commit.
    yields: bool,
    gave_up: bool,
    steps: Vec<StepNote>,
}

impl Passed {
    fn out_of_time(&self) -> bool {
        self.steps.iter().any(|s| s.cut == Some(Cut::OutOfTime))
    }

    /// The line a pass whose holds add up to [`SLOW_PASS`] or more is reported with.
    fn slow_line(&self, path: &Path, wall_ms: u64) -> Option<String> {
        let total: u64 = self.steps.iter().map(|s| s.held_ms).sum();
        if u128::from(total) < SLOW_PASS.as_millis() {
            return None;
        }
        let longest = self.steps.iter().map(|s| s.held_ms).max().unwrap_or(0);
        let yields = if self.yields { "yes" } else { "no" };
        let steps: Vec<String> = self
            .steps
            .iter()
            .map(|s| {
                let cut = match s.cut {
                    None => "",
                    Some(Cut::OutOfTime) => " (cut: out of time)",
                    Some(Cut::Wanted) => " (cut: a commit waiting)",
                };
                format!("{} {} ms {} rows{cut}", s.drain.name(), s.held_ms, s.rows)
            })
            .collect();
        Some(format!(
            "{} sqlite-drain: {}: a drain pass held the writer {total} ms, at most {longest} ms at once; could yield: {yields}; {}",
            utc(wall_ms),
            path.display(),
            steps.join(", ")
        ))
    }
}

fn utc(ms: u64) -> String {
    let in_day = ms % dated::DAY_MS;
    let (h, min, sec, milli) = (
        in_day / 3_600_000,
        in_day / 60_000 % 60,
        in_day / 1_000 % 60,
        in_day % 1_000,
    );
    format!(
        "{}T{h:02}:{min:02}:{sec:02}.{milli:03}Z",
        dated::date_of(dated::day_of(ms))
    )
}

struct StepNote {
    drain: Drain,
    held_ms: u64,
    rows: u64,
    cut: Option<Cut>,
}

/// Why a step's running statement was ended.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Cut {
    OutOfTime,
    Wanted,
}

#[derive(Clone, Copy)]
enum Drain {
    Receipts,
    Events,
    Versions,
    Pages,
}

impl Drain {
    const ALL: [Drain; 4] = [
        Drain::Receipts,
        Drain::Events,
        Drain::Versions,
        Drain::Pages,
    ];

    fn name(self) -> &'static str {
        match self {
            Drain::Receipts => "receipts",
            Drain::Events => "events",
            Drain::Versions => "versions",
            Drain::Pages => "pages",
        }
    }

    /// The most rows, or free pages, one step takes.
    fn most(self) -> usize {
        match self {
            Drain::Pages => usize::try_from(VACUUM_PAGES_PER_COMMIT).unwrap_or(1),
            _ => DRAIN_PER_COMMIT,
        }
    }
}

/// What one step did: whether its drain had work, and the rows or pages it took.
#[derive(Default)]
struct Took {
    worked: bool,
    rows: u64,
}

/// How many rows each drain's next step takes: few at first, more while steps are quick, fewer
/// once one runs long. The time cut cannot end a commit or a blocked page read, so a slow disk is
/// met by asking it for less.
struct Pace([usize; 4]);

impl Default for Pace {
    fn default() -> Self {
        Pace([FIRST_BATCH; 4])
    }
}

impl Pace {
    fn learn(&mut self, drain: Drain, held_ms: u64, worked: bool, cut: Option<Cut>) {
        let batch = &mut self.0[drain as usize];
        let budget = STEP_BUDGET.as_millis() as u64;
        if cut == Some(Cut::OutOfTime) || held_ms > budget {
            *batch = (*batch / 4).max(1);
        } else if worked && cut.is_none() && held_ms < budget / 4 {
            *batch = (*batch * 2).min(drain.most());
        }
    }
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
    pub(crate) report: DrainReport,
    /// The clock a step's time budget runs on.
    pub(crate) clock: Arc<dyn Clock>,
    pub(crate) commits_waiting: AtomicUsize,
    /// Commits that have been given the writer.
    pub(crate) commits_admitted: AtomicU64,
    /// [`ADMIT_LOOKS`], unless a test lifts it.
    pub(crate) admit_looks: AtomicU32,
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

/// Passes in a row that may give the writer up. The next one drains even with a commit waiting,
/// so commits that never stop arriving cannot keep the drains from ever finishing.
const MAX_YIELDS_IN_A_ROW: u32 = 8;

/// The longest one step means to hold the writer: well inside the deadline a queued commit is
/// cut at. A step of one row is never ended for time, so every drain advances on any disk.
const STEP_BUDGET: Duration = Duration::from_millis(100);

/// What a drain's first step takes, before anything is known of the disk.
const FIRST_BATCH: usize = 16;

/// A pass whose holds add up to this says which drain the time went to.
const SLOW_PASS: Duration = Duration::from_millis(500);

/// VM steps between the looks a running drain statement takes: a row or two, since one step can
/// read a page from disk.
const PROGRESS_STEPS_PER_LOOK: i32 = 20;

/// The most one-millisecond waits a no-yield pass spends, between two steps, for a waiting
/// commit to take the writer: the mutex would otherwise let the pass take it straight back.
pub(crate) const ADMIT_LOOKS: u32 = 50;

impl Drains {
    /// Every drain once, inside the commit that owes them, with the writer it already holds.
    /// Whether any had work.
    pub(crate) fn drain_inline(&self, w: &mut Writer, now: u64) -> bool {
        if let Some(probe) = &self.probe {
            probe();
        }
        Drain::ALL.into_iter().fold(false, |worked, drain| {
            self.run_drain(drain, w, now, drain.most()).worked | worked
        })
    }

    /// One step of every drain, the writer taken and let go for each. With `yields`, the running
    /// statement is ended, and the rest are left, once a commit waits for the writer.
    fn pass(
        self: &Arc<Self>,
        writer: &WriterLock,
        wall: &dyn Clock,
        yields: bool,
        pace: &mut Pace,
    ) -> Passed {
        let mut passed = Passed {
            yields,
            gave_up: false,
            steps: Vec::new(),
        };
        for (i, drain) in Drain::ALL.into_iter().enumerate() {
            let mut w = writer.lock();
            let began = self.clock.now_ms();
            if i == 0 {
                if let Some(probe) = &self.probe {
                    probe();
                }
            }
            if yields && self.wanted() {
                passed.gave_up = true;
                break;
            }
            let batch = pace.0[drain as usize];
            let (took, cut) = self.step(drain, &mut w, wall.now_ms(), batch, began, yields);
            let held_ms = self.clock.now_ms().saturating_sub(began);
            let admitted = self.commits_admitted.load(Ordering::SeqCst);
            drop(w);
            pace.learn(drain, held_ms, took.worked, cut);
            passed.steps.push(StepNote {
                drain,
                held_ms,
                rows: took.rows,
                cut,
            });
            if cut == Some(Cut::Wanted) {
                passed.gave_up = true;
                break;
            }
            self.admit(admitted);
        }
        passed
    }

    /// One drain of at most `batch`, its statements ended as [`Cut`] says.
    fn step(
        self: &Arc<Self>,
        drain: Drain,
        w: &mut Writer,
        now: u64,
        batch: usize,
        began: u64,
        yields: bool,
    ) -> (Took, Option<Cut>) {
        let me = self.clone();
        let ended = Arc::new(Mutex::new(None));
        let why = ended.clone();
        w.conn.progress_handler(
            PROGRESS_STEPS_PER_LOOK,
            Some(move || {
                if let Some(probe) = &me.probe {
                    probe();
                }
                let cut = if yields && me.wanted() {
                    Some(Cut::Wanted)
                } else if batch > 1
                    && me.clock.now_ms().saturating_sub(began) >= STEP_BUDGET.as_millis() as u64
                {
                    Some(Cut::OutOfTime)
                } else {
                    None
                };
                if cut.is_some() {
                    *lock(&why) = cut;
                }
                cut.is_some()
            }),
        );
        let took = self.run_drain(drain, w, now, batch);
        w.conn.progress_handler(0, None::<fn() -> bool>);
        let cut = *lock(&ended);
        (took, cut)
    }

    fn run_drain(&self, drain: Drain, w: &mut Writer, now: u64, batch: usize) -> Took {
        match drain {
            Drain::Receipts => self.drain_receipts(w, now, batch),
            Drain::Events => self.drain_events(w, now, batch),
            Drain::Versions => self.drain_versions(w, batch),
            Drain::Pages => self.reclaim_pages(w, batch),
        }
    }

    /// Waits, briefly, until a commit waiting for the writer has been given it.
    fn admit(&self, admitted: u64) {
        for _ in 0..self.admit_looks.load(Ordering::SeqCst) {
            if !self.wanted() || self.commits_admitted.load(Ordering::SeqCst) != admitted {
                return;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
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
        let (s, _) = self
            .wake_passed
            .wait_timeout_while(lock(&self.state), cap, |s| s.passes <= after)
            .unwrap_or_else(|p| p.into_inner());
        (s.passes > after).then_some(s.passes)
    }

    pub(crate) fn stop(&self) {
        lock(&self.state).stop = true;
        self.wake.notify_one();
    }

    /// Runs on the drain thread until [`Drains::stop`]: one pass for the commits since the last.
    pub(crate) fn run(
        self: Arc<Self>,
        writer: Arc<WriterLock>,
        wall: Arc<dyn Clock>,
        path: PathBuf,
    ) {
        let mut in_a_row = 0;
        let mut pace = Pace::default();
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
            let passed = self.pass(&writer, &*wall, in_a_row < MAX_YIELDS_IN_A_ROW, &mut pace);
            if passed.gave_up {
                in_a_row += 1;
                self.yielded.fetch_add(1, Ordering::SeqCst);
            } else if passed.yields || !passed.out_of_time() {
                // A no-yield pass that ran out of time keeps its turn: it has yet to drain.
                in_a_row = 0;
            }
            lock(&self.state).passes += 1;
            self.wake_passed.notify_all();
            if let Some(line) = passed.slow_line(&path, wall.now_ms()) {
                (self.report)(&line);
            }
        }
    }

    /// Deletes up to `batch` receipts from the main file once all of them are a
    /// day old: a key-range delete that writes no log entry and does not move the head. A
    /// failure is retried by the next commit.
    fn drain_receipts(&self, w: &mut Writer, now: u64, batch: usize) -> Took {
        let due = self
            .receipts_from_at
            .saturating_add(state_store::REQUEST_TTL_SECS * 1_000);
        if !self.day_receipts || now < due || self.receipts_drained.load(Ordering::SeqCst) {
            return Took::default();
        }
        let lo = state_store::REQUESTS_PREFIX.as_bytes();
        let hi = successor(lo);
        let drained = (|| {
            let tx = w
                .conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(db)?;
            let n = i64::try_from(batch).unwrap_or(i64::MAX);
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
            Ok::<(bool, usize), Error>((latest < batch && versions < batch, latest + versions))
        })();
        if matches!(drained, Ok((true, _))) {
            self.receipts_drained.store(true, Ordering::SeqCst);
        }
        Took {
            worked: true,
            rows: drained.map_or(0, |(_, rows)| rows as u64),
        }
    }

    /// Deletes up to `batch` rows of the legacy `versions` table, which nothing
    /// reads: no log entry, the head unmoved. A failure is retried by the next commit.
    fn drain_versions(&self, w: &mut Writer, batch: usize) -> Took {
        if !self.day_receipts || self.versions_drained.load(Ordering::SeqCst) {
            return Took::default();
        }
        let drained = (|| {
            let tx = w
                .conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(db)?;
            let n = i64::try_from(batch).unwrap_or(i64::MAX);
            let gone = exec(
                &tx,
                "DELETE FROM versions WHERE rowid IN (SELECT rowid FROM versions LIMIT ?1)",
                params![n],
            )?;
            tx.commit().map_err(db)?;
            Ok::<(bool, usize), Error>((gone < batch, gone))
        })();
        if matches!(drained, Ok((true, _))) {
            self.versions_drained.store(true, Ordering::SeqCst);
        }
        Took {
            worked: true,
            rows: drained.map_or(0, |(_, rows)| rows as u64),
        }
    }

    /// Returns up to `batch` free pages to the filesystem; a no-op on a file
    /// created without `auto_vacuum=INCREMENTAL`. A failure is retried by the next commit.
    fn reclaim_pages(&self, w: &mut Writer, batch: usize) -> Took {
        if !self.day_receipts || !self.incremental {
            return Took::default();
        }
        let mut took = Took::default();
        let _ = (|| {
            let free_pages = |conn: &Connection| {
                conn.pragma_query_value(None, "freelist_count", |r| r.get::<_, i64>(0))
            };
            let free = free_pages(&w.conn)?;
            if free == 0 {
                return Ok(());
            }
            took.worked = true;
            let mut stmt = w
                .conn
                .prepare(&format!("PRAGMA incremental_vacuum({batch})"))?;
            let mut rows = stmt.query([])?;
            while rows.next()?.is_some() {}
            took.rows = u64::try_from(free - free_pages(&w.conn)?).unwrap_or(0);
            Ok::<(), rusqlite::Error>(())
        })();
        took
    }

    /// Deletes up to `batch` events from the main file, oldest first, while they are
    /// older than the retention window: no log entry, the head unmoved. A failure is retried by
    /// the next commit.
    fn drain_events(&self, w: &mut Writer, now: u64, batch: usize) -> Took {
        if !self.day_receipts
            || self.events_drained.load(Ordering::SeqCst)
            || now < self.events_due.load(Ordering::SeqCst)
        {
            return Took::default();
        }
        let rows_before = self.rows.load(Ordering::Relaxed);
        let mut deleted = 0;
        let cutoff = now.saturating_sub(state_store::gc::EVENT_WINDOW_MS);
        let lo = EVENTS.prefix.as_bytes();
        let Some(hi) = successor(lo) else {
            return Took::default();
        };
        let outcome = (|| {
            let tx = w
                .conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(db)?;
            let page = event_page(&tx, lo, &hi, batch)?;
            self.rows.fetch_add(page.len() as u64, Ordering::Relaxed);
            if page.is_empty() {
                return Ok::<Events, Error>(Events::Empty);
            }
            let unstamped_age = match page.iter().find_map(|(_, v)| recorded_at(v)) {
                Some(at) => Some(at),
                None if page.len() < batch => None,
                None if lock(&self.events_stamped)
                    .as_ref()
                    .is_some_and(|(k, _)| page[page.len() - 1].0 < *k) =>
                {
                    lock(&self.events_stamped).as_ref().map(|(_, at)| *at)
                }
                None => {
                    let resume = lock(&self.events_scan_from).clone().unwrap_or_else(|| {
                        let mut c = page[page.len() - 1].0.clone();
                        c.push(0);
                        c
                    });
                    match first_stamped_from(&tx, resume, &hi, batch, &self.rows)? {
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
                            return Ok(Events::More);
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
                deleted += exec(
                    &tx,
                    "DELETE FROM latest WHERE key >= ?1 AND key <= ?2",
                    params![lo, last],
                )?;
                // A key may hold many legacy versions; what is left here `drain_versions` takes.
                deleted += exec(
                    &tx,
                    "DELETE FROM versions WHERE rowid IN (SELECT rowid FROM versions WHERE key >= ?1 AND key <= ?2 LIMIT ?3)",
                    params![lo, last, i64::try_from(batch).unwrap_or(i64::MAX)],
                )?;
            }
            if let Some(due) = blocked_at {
                set_meta(&tx, EVENTS_DUE, due.max(now.saturating_add(1)))?;
            }
            tx.commit().map_err(db)?;
            if had_cursor {
                *lock(&self.events_scan_from) = None;
            }
            Ok(match blocked_at {
                Some(due) => Events::Waiting(due),
                None => Events::More,
            })
        })();
        let outcome_ok = outcome.is_ok();
        match outcome {
            Ok(Events::Empty) => self.events_drained.store(true, Ordering::SeqCst),
            Ok(Events::Waiting(due)) => self
                .events_due
                .store(due.max(now.saturating_add(1)), Ordering::SeqCst),
            Ok(Events::More) | Err(_) => {}
        }
        let worked = self.rows.load(Ordering::Relaxed) > rows_before;
        Took {
            worked,
            rows: if outcome_ok { deleted as u64 } else { 0 },
        }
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
        open_served_on(path, probe, Arc::new(state_store::MonotonicClock::new()))
    }

    fn open_served_on(path: &Path, probe: DrainProbe, clock: Arc<dyn Clock>) -> SqliteBackend {
        let opts = Options {
            clock,
            max_read_ms: testkit::LOADED_HOST_MAX_READ_MS,
            drain_on_own_thread: true,
            drain_probe: Some(probe),
            ..Options::default()
        };
        SqliteBackend::open(path, opts).unwrap()
    }

    /// A store holding as many legacy `versions` rows as one first step deletes.
    fn store_owing_a_drain(path: &Path) {
        store_owing_legacy_rows(path, FIRST_BATCH);
    }

    /// Raw SQL: no store verb writes that table.
    #[allow(clippy::disallowed_methods)]
    fn store_owing_legacy_rows(path: &Path, rows: usize) {
        drop(SqliteBackend::open(path, Options::default()).unwrap());
        let conn = Connection::open(path).unwrap();
        conn.execute(
            "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < ?1)
             INSERT INTO versions (key, main, sub, value, version) SELECT CAST('old/' || i AS BLOB), 1, i, x'31', 1 FROM n",
            [rows],
        )
        .unwrap();
    }

    #[allow(clippy::disallowed_methods)]
    fn legacy_rows(path: &Path) -> i64 {
        Connection::open(path)
            .unwrap()
            .query_row("SELECT count(*) FROM versions", [], |r| r.get(0))
            .unwrap()
    }

    fn committing(b: &SqliteBackend, key: &'static str) -> mpsc::Receiver<Result<u64>> {
        let (done, answered) = mpsc::channel();
        let b = b.clone();
        std::thread::spawn(move || {
            let out = loop {
                let head = b.head().unwrap();
                let write = Write::Put {
                    key: key.into(),
                    value: b"1".to_vec(),
                    create_rev: Rev::new(head + 1, 0),
                    prev: None,
                };
                match b.commit(head, &[write]) {
                    Err(Error::Stale { .. }) => continue,
                    out => break out,
                }
            };
            let _ = done.send(out);
        });
        answered
    }

    #[test_id(tc1htj3)]
    #[cfg_attr(not(target_os = "linux"), ignore = "thread names are read from /proc")]
    #[test]
    fn a_store_opened_to_drain_on_its_own_thread_lists_that_thread_when_open_returns() {
        let dir = testkit::TempDir::new("sqlite-drain-named");
        let b = SqliteBackend::open(
            &dir.path().join("s.db"),
            Options {
                drain_on_own_thread: true,
                ..Options::default()
            },
        )
        .unwrap();
        let names: Vec<String> = std::fs::read_dir(format!("{}/task", system_paths::PROC_SELF))
            .unwrap()
            .filter_map(|e| std::fs::read_to_string(e.unwrap().path().join("comm")).ok())
            .map(|n| n.trim().to_string())
            .collect();
        assert!(
            names.iter().any(|n| n == "sqlite-drain"),
            "threads: {names:?}"
        );
        drop(b);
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
        out.expect("the commit answered with its drain still stalled")
            .unwrap();
    }

    #[test_id(t7nt54f)]
    #[test]
    fn a_drain_statement_gives_the_writer_up_to_a_waiting_commit() {
        let dir = testkit::TempDir::new("sqlite-drain-yields");
        let path = dir.path().join("s.db");
        store_owing_a_drain(&path);
        // The first call is the pass starting; the second comes from inside a drain statement.
        let (probe, stalled, release) = stalling_at(2);
        // A frozen clock: the stall must not count as a slow step and shrink the next batch.
        let b = open_served_on(&path, probe, Arc::new(runtime::ports::VirtualClock::new(0)));
        let first = committing(&b, "live/1");
        stalled
            .recv_timeout(CAP)
            .expect("a drain statement is running");
        let second = committing(&b, "live/2");
        while b.commits_waiting() == 0 {
            assert!(
                second.try_recv().is_err(),
                "the second commit got past a drain that holds the writer"
            );
            std::thread::yield_now();
        }
        release.send(()).unwrap();
        first.recv_timeout(CAP).unwrap().unwrap();
        second.recv_timeout(CAP).unwrap().unwrap();
        // The commit can answer before the drain thread counts the pass it gave up.
        b.0.drains
            .await_pass(0, CAP)
            .expect("the yielding pass ends");
        assert_eq!(
            b.drains_yielded(),
            1,
            "the running statement was ended for the commit"
        );
        b.0.drains
            .await_pass(1, CAP)
            .expect("the second commit owes a pass");
        assert_eq!(
            legacy_rows(&path),
            0,
            "a later pass redoes what the ended statement rolled back"
        );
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
            committing(&b, "live/yielding")
                .recv_timeout(CAP)
                .unwrap()
                .unwrap();
            b.0.drains.await_pass(pass, CAP).unwrap();
        }
        assert_eq!(
            (legacy_rows(&path), b.drains_yielded()),
            (FIRST_BATCH as i64, u64::from(MAX_YIELDS_IN_A_ROW))
        );
        committing(&b, "live/kept")
            .recv_timeout(CAP)
            .unwrap()
            .unwrap();
        b.0.drains
            .await_pass(u64::from(MAX_YIELDS_IN_A_ROW), CAP)
            .unwrap();
        assert_eq!(legacy_rows(&path), 0);
    }

    #[test_id(t1nb2k6)]
    #[test]
    fn a_slow_pass_line_names_its_time_each_drains_time_and_rows_and_whether_it_could_yield() {
        let step = |drain, held_ms, rows, cut| StepNote {
            drain,
            held_ms,
            rows,
            cut,
        };
        let passed = Passed {
            yields: false,
            gave_up: false,
            steps: vec![
                step(Drain::Receipts, 12, 500, None),
                step(Drain::Events, 480, 0, Some(Cut::OutOfTime)),
                step(Drain::Versions, 8, 31, None),
            ],
        };
        assert_eq!(
            passed.slow_line(Path::new("s.db"), 1_700_000_000_042).as_deref(),
            Some("2023-11-14T22:13:20.042Z sqlite-drain: s.db: a drain pass held the writer 500 ms, at most 480 ms at once; could yield: no; receipts 12 ms 500 rows, events 480 ms 0 rows (cut: out of time), versions 8 ms 31 rows")
        );
        let quick = Passed {
            yields: true,
            gave_up: false,
            steps: vec![step(Drain::Receipts, 499, 1, None)],
        };
        assert_eq!(quick.slow_line(Path::new("s.db"), 0), None);
    }

    #[test_id(t710dlj)]
    #[test]
    fn a_drain_asks_for_less_once_a_step_runs_long_and_for_more_once_steps_are_quick() {
        assert_eq!(Pace::default().0, [FIRST_BATCH; 4]);
        let mut pace = Pace(Drain::ALL.map(Drain::most));
        let mut after = |held_ms, cut| {
            pace.learn(Drain::Versions, held_ms, true, cut);
            pace.0[Drain::Versions as usize]
        };
        let slow = [
            after(100, Some(Cut::OutOfTime)),
            after(101, None),
            after(5, Some(Cut::Wanted)),
            after(60, None),
        ];
        assert_eq!(slow, [125, 31, 31, 31]);
        assert_eq!(
            [
                after(5, None),
                after(5, None),
                after(5, None),
                after(5, None),
                after(5, None)
            ],
            [62, 124, 248, 496, 500]
        );
    }

    /// A look's cost where one row is deleted from every index: ten or more looks to the row.
    const INDEXED_LOOK_MS: u64 = 60;

    /// A wall time at which everything the stores below hold is past its retention.
    fn long_after() -> runtime::ports::VirtualClock {
        runtime::ports::VirtualClock::new(runtime::ports::WallClock.now_ms() + 100 * dated::DAY_MS)
    }

    /// 64 receipts, 4 unstamped then 60 old events, 64 legacy rows and some free pages: work for
    /// every drain. Raw SQL: no store verb writes the main file's receipts, events or versions.
    #[allow(clippy::disallowed_methods)]
    fn store_owing_every_drain(path: &Path) {
        drop(SqliteBackend::open(path, Options::default()).unwrap());
        let conn = Connection::open(path).unwrap();
        let (receipts, events) = (state_store::REQUESTS_PREFIX, EVENTS.prefix);
        conn.execute_batch(&format!(
            "CREATE TABLE junk (b BLOB);
             WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 64)
             INSERT INTO junk SELECT zeroblob(8000) FROM n;
             DROP TABLE junk;
             WITH RECURSIVE n(i) AS (SELECT 0 UNION ALL SELECT i + 1 FROM n WHERE i < 63)
             INSERT INTO latest (key, main, sub, value, create_main, create_sub, version)
             SELECT CAST(printf('{receipts}old%03d', i) AS BLOB), 1, 0, CAST('{{}}' AS BLOB), 1, 0, 1 FROM n;
             WITH RECURSIVE n(i) AS (SELECT 0 UNION ALL SELECT i + 1 FROM n WHERE i < 63)
             INSERT INTO latest (key, main, sub, value, create_main, create_sub, version)
             SELECT CAST(printf('{events}old%03d', i) AS BLOB), 1, 0,
                    CAST(CASE WHEN i < 4 THEN '{{}}' ELSE '{{\"data\":{{\"at\":1}}}}' END AS BLOB), 1, 0, 1 FROM n;
             WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 64)
             INSERT INTO versions (key, main, sub, value, version) SELECT CAST('old/' || i AS BLOB), 1, i, x'31', 1 FROM n"
        ))
        .unwrap();
    }

    /// What each drain has left to do, in [`Drain::ALL`]'s order.
    #[allow(clippy::disallowed_methods)]
    fn owed_work(path: &Path) -> [i64; 4] {
        let conn = Connection::open(path).unwrap();
        let count = |sql: String| conn.query_row(&sql, [], |r| r.get::<_, i64>(0)).unwrap();
        let under = |prefix: &str| {
            count(format!(
                "SELECT count(*) FROM latest WHERE CAST(key AS TEXT) LIKE '{prefix}%'"
            ))
        };
        [
            under(state_store::REQUESTS_PREFIX),
            under(EVENTS.prefix),
            count("SELECT count(*) FROM versions".into()),
            count("PRAGMA freelist_count".into()),
        ]
    }

    #[test_id(twfwowo)]
    #[test]
    fn every_drain_advances_on_a_slow_disk_in_holds_short_of_the_deadline_and_says_what_each_step_did(
    ) {
        let dir = testkit::TempDir::new("sqlite-drain-every-slow");
        let path = dir.path().join("s.db");
        store_owing_every_drain(&path);
        let before = owed_work(&path);
        assert!(
            before.iter().all(|n| *n > 0),
            "every drain has work: {before:?}"
        );
        let clock = runtime::ports::VirtualClock::new(0);
        let disk = clock.clone();
        let opts = Options {
            max_read_ms: testkit::LOADED_HOST_MAX_READ_MS,
            drain_probe: Some(Arc::new(move || {
                disk.advance(INDEXED_LOOK_MS);
            })),
            clock: Arc::new(clock),
            checkpoint_every: u64::MAX,
            wal_line_bytes: u64::MAX,
            ..Options::default()
        };
        let b = SqliteBackend::open(&path, opts).unwrap();
        let (wall, mut pace) = (long_after(), Pace::default());
        let passes: Vec<Passed> = (0..24)
            .map(|_| b.0.drains.pass(&b.0.writer, &wall, false, &mut pace))
            .collect();
        drop(b);
        let held: Vec<u64> = passes
            .iter()
            .flat_map(|p| p.steps.iter().map(|s| s.held_ms))
            .collect();
        assert!(
            held.iter()
                .all(|ms| u128::from(*ms) < REQUEST_DEADLINE.as_millis()),
            "{held:?}"
        );
        let left = owed_work(&path);
        for (drain, (before, left)) in Drain::ALL.into_iter().zip(before.into_iter().zip(left)) {
            assert!(left < before, "{}: {left} of {before} left", drain.name());
            let reported: u64 = passes
                .iter()
                .flat_map(|p| &p.steps)
                .filter(|s| s.drain as usize == drain as usize)
                .map(|s| s.rows)
                .sum();
            assert!(reported > 0, "{}: no row was reported", drain.name());
        }
        let first = &passes[0].steps[0];
        assert_eq!(
            (first.cut, first.rows),
            (Some(Cut::OutOfTime), 0),
            "a step that rolled back took nothing"
        );
        assert!(
            u128::from(first.held_ms) >= STEP_BUDGET.as_millis(),
            "{}",
            first.held_ms
        );
        let lines: Vec<String> = passes
            .iter()
            .filter_map(|p| p.slow_line(&path, 0))
            .collect();
        assert!(
            lines.iter().any(|l| l.contains("could yield: no")
                && l.contains("receipts")
                && l.contains(" 1 rows")),
            "{lines:?}"
        );
    }

    /// An empty events range with many rows keyed after it. Raw SQL: as above.
    #[allow(clippy::disallowed_methods)]
    fn store_with_rows_after_the_events_range(path: &Path) {
        drop(SqliteBackend::open(path, Options::default()).unwrap());
        let conn = Connection::open(path).unwrap();
        conn.execute(
            "WITH RECURSIVE n(i) AS (SELECT 0 UNION ALL SELECT i + 1 FROM n WHERE i < 1999)
             INSERT INTO latest (key, main, sub, value, create_main, create_sub, version)
             SELECT CAST(printf('later/%04d', i) AS BLOB), 1, 0, CAST('{}' AS BLOB), 1, 0, 1 FROM n",
            [],
        )
        .unwrap();
    }

    #[test_id(tg9xo8i)]
    #[test]
    fn an_events_step_reads_nothing_past_its_range_so_a_slow_disk_never_makes_it_hold_the_writer() {
        let dir = testkit::TempDir::new("sqlite-drain-events-bounded");
        let path = dir.path().join("s.db");
        store_with_rows_after_the_events_range(&path);
        let clock = runtime::ports::VirtualClock::new(0);
        let disk = clock.clone();
        let opts = Options {
            max_read_ms: testkit::LOADED_HOST_MAX_READ_MS,
            drain_probe: Some(Arc::new(move || {
                disk.advance(INDEXED_LOOK_MS);
            })),
            clock: Arc::new(clock),
            checkpoint_every: u64::MAX,
            wal_line_bytes: u64::MAX,
            ..Options::default()
        };
        let b = SqliteBackend::open(&path, opts).unwrap();
        let mut pace = Pace::default();
        // Enough passes for a step that keeps running long to shrink to one row, which no time cut ends.
        let wall = runtime::ports::WallClock;
        let passes: Vec<Passed> = (0..4)
            .map(|_| b.0.drains.pass(&b.0.writer, &wall, false, &mut pace))
            .collect();
        let events: Vec<(u64, Option<Cut>)> = passes
            .iter()
            .flat_map(|p| &p.steps)
            .filter(|s| s.drain as usize == Drain::Events as usize)
            .map(|s| (s.held_ms, s.cut))
            .collect();
        assert!(
            events
                .iter()
                .all(|(ms, cut)| u128::from(*ms) < STEP_BUDGET.as_millis() && cut.is_none()),
            "{events:?}"
        );
        assert!(
            b.0.drains.events_drained.load(Ordering::SeqCst),
            "the empty range was not found empty"
        );
    }

    #[test_id(tdnwagm)]
    #[test]
    fn a_commit_queued_during_a_no_yield_pass_gets_the_writer_before_the_next_step() {
        let dir = testkit::TempDir::new("sqlite-drain-admits");
        let path = dir.path().join("s.db");
        store_owing_every_drain(&path);
        let before = owed_work(&path);
        let (stall, stalled, release) = stalling_at(1);
        let (seen_tx, seen) = mpsc::channel();
        let seen_tx = Mutex::new(seen_tx);
        let at = path.clone();
        let opts = Options {
            max_read_ms: testkit::LOADED_HOST_MAX_READ_MS,
            // The commit's own inline drain probes too; only the pass's looks may stall.
            drain_probe: Some(Arc::new(move || {
                if std::thread::current().name() == Some("test-drain") {
                    stall();
                }
            })),
            commit_probe: Some(Arc::new(move || {
                let _ = lock(&seen_tx).send(owed_work(&at));
                Ok(())
            })),
            checkpoint_every: u64::MAX,
            wal_line_bytes: u64::MAX,
            ..Options::default()
        };
        let b = SqliteBackend::open(&path, opts).unwrap();
        // Fifty real milliseconds is a bound a loaded host can miss before the commit thread runs.
        b.0.drains.admit_looks.store(u32::MAX, Ordering::SeqCst);
        let pass = {
            let b = b.clone();
            std::thread::Builder::new()
                .name("test-drain".into())
                .spawn(move || {
                    drop(
                        b.0.drains
                            .pass(&b.0.writer, &long_after(), false, &mut Pace::default()),
                    )
                })
                .unwrap()
        };
        stalled
            .recv_timeout(CAP)
            .expect("the first step is running");
        let answered = committing(&b, "live/queued");
        while b.commits_waiting() == 0 {
            std::thread::yield_now();
        }
        release.send(()).unwrap();
        answered.recv_timeout(CAP).unwrap().unwrap();
        pass.join().unwrap();
        let at_commit = seen.try_recv().expect("the commit ran");
        assert_eq!(
            at_commit[1..],
            before[1..],
            "a step after the first ran before the queued commit got the writer"
        );
    }

    #[test_id(tztjatu)]
    #[test]
    fn an_events_step_removes_no_more_legacy_versions_than_its_batch_and_leaves_the_rest() {
        let dir = testkit::TempDir::new("sqlite-drain-event-versions");
        let path = dir.path().join("s.db");
        store_owing_every_drain(&path);
        #[allow(clippy::disallowed_methods)]
        Connection::open(&path)
            .unwrap()
            .execute_batch(&format!(
                "DELETE FROM versions;
                 WITH RECURSIVE n(i) AS (SELECT 0 UNION ALL SELECT i + 1 FROM n WHERE i < 39)
                 INSERT INTO versions (key, main, sub, value, version)
                 SELECT CAST(printf('{}old%03d', 4 + i % 4) AS BLOB), 1 + i, 0, x'31', 1 FROM n",
                EVENTS.prefix
            ))
            .unwrap();
        let b = SqliteBackend::open(
            &path,
            Options {
                max_read_ms: testkit::LOADED_HOST_MAX_READ_MS,
                ..Options::default()
            },
        )
        .unwrap();
        let now = long_after().now_ms();
        let step = |drain, batch| {
            b.0.drains
                .run_drain(drain, &mut b.0.writer.lock(), now, batch)
                .rows
        };
        assert_eq!(
            step(Drain::Events, 8),
            8 + 8,
            "8 events and 8 of their 40 versions"
        );
        assert_eq!(owed_work(&path)[2], 32);
        assert_eq!(step(Drain::Versions, 100), 32);
        assert_eq!(owed_work(&path)[2], 0);
    }

    #[test_id(t5abkht)]
    #[test]
    fn a_step_that_ran_long_with_nothing_cut_still_makes_the_next_one_smaller() {
        let dir = testkit::TempDir::new("sqlite-drain-uncut-slow");
        let path = dir.path().join("s.db");
        let clock = runtime::ports::VirtualClock::new(0);
        let disk = clock.clone();
        // The pass's first look comes before any statement runs: time passes, nothing is ended.
        let opts = Options {
            drain_probe: Some(Arc::new(move || {
                disk.advance(SLOW_LOOK_MS);
            })),
            clock: Arc::new(clock),
            ..Options::default()
        };
        let b = SqliteBackend::open(&path, opts).unwrap();
        let mut pace = Pace::default();
        let passed =
            b.0.drains
                .pass(&b.0.writer, &runtime::ports::WallClock, false, &mut pace);
        assert_eq!(
            (passed.steps[0].cut, passed.steps[0].held_ms),
            (None, SLOW_LOOK_MS)
        );
        assert!(
            pace.0[Drain::Receipts as usize] < FIRST_BATCH,
            "{:?}",
            pace.0
        );
    }

    #[test_id(t00cpda)]
    #[test]
    fn the_drain_thread_reports_a_slow_pass_stamped_with_the_wall_time() {
        let dir = testkit::TempDir::new("sqlite-drain-reports");
        let path = dir.path().join("s.db");
        store_owing_legacy_rows(&path, 400);
        let clock = runtime::ports::VirtualClock::new(0);
        let disk = clock.clone();
        let (line_tx, lines) = mpsc::channel();
        let line_tx = Mutex::new(line_tx);
        let opts = Options {
            max_read_ms: testkit::LOADED_HOST_MAX_READ_MS,
            drain_on_own_thread: true,
            drain_probe: Some(Arc::new(move || {
                disk.advance(SLOW_PASS.as_millis() as u64);
            })),
            drain_report: Arc::new(move |line| drop(lock(&line_tx).send(line.to_string()))),
            clock: Arc::new(clock),
            wall: Arc::new(runtime::ports::VirtualClock::new(1_700_000_000_042)),
            checkpoint_every: u64::MAX,
            wal_line_bytes: u64::MAX,
            ..Options::default()
        };
        let b = SqliteBackend::open(&path, opts).unwrap();
        committing(&b, "live/1").recv_timeout(CAP).unwrap().unwrap();
        let line = lines.recv_timeout(CAP).expect("the slow pass was reported");
        assert!(
            line.starts_with("2023-11-14T22:13:20.042Z sqlite-drain: "),
            "{line}"
        );
        assert!(
            line.contains("could yield: yes")
                && line.contains("receipts ")
                && line.contains("versions "),
            "{line}"
        );
    }

    /// What one look at a running drain costs on the slow disk these tests simulate.
    const SLOW_LOOK_MS: u64 = 200;
    /// lc-serve's request deadline: a commit queued behind a longer hold is cut.
    const REQUEST_DEADLINE: Duration = Duration::from_millis(1000);

    /// Every hold the drain thread took across `passes` passes of a store on a slow disk, with
    /// the legacy rows left. With `commit_always_waiting`, only the no-yield passes drain.
    fn drain_holds_on_a_slow_disk(
        name: &str,
        commit_always_waiting: bool,
        passes: u64,
    ) -> (Vec<Duration>, i64) {
        let _turn = crate::writer::stamping_tests();
        let dir = testkit::TempDir::new(name);
        let path = dir.path().join("s.db");
        store_owing_legacy_rows(&path, 400);
        let clock = runtime::ports::VirtualClock::new(0);
        let disk = clock.clone();
        let (held_tx, held) = mpsc::channel();
        let held_tx = Mutex::new(held_tx);
        let holds = WriterHoldReport {
            over: Duration::ZERO,
            report: Arc::new(move |h| {
                if h.verb == "sqlite-drain" {
                    let _ = lock(&held_tx).send(h.held);
                }
            }),
        };
        let opts = Options {
            max_read_ms: testkit::LOADED_HOST_MAX_READ_MS,
            drain_on_own_thread: true,
            drain_probe: Some(Arc::new(move || {
                disk.advance(SLOW_LOOK_MS);
            })),
            writer_holds: Some(holds),
            clock: Arc::new(clock),
            checkpoint_every: u64::MAX,
            wal_line_bytes: u64::MAX,
            ..Options::default()
        };
        let b = SqliteBackend::open(&path, opts).unwrap();
        if commit_always_waiting {
            b.0.drains.commits_waiting.fetch_add(1, Ordering::SeqCst);
        }
        for pass in 0..passes {
            committing(&b, "live/slow")
                .recv_timeout(CAP)
                .unwrap()
                .unwrap();
            b.0.drains
                .await_pass(pass, CAP)
                .expect("the commit owes a pass");
        }
        let left = legacy_rows(&path);
        drop(b);
        (held.try_iter().collect(), left)
    }

    #[test_id(tqzv72a)]
    #[test]
    fn no_drain_hold_on_a_slow_disk_reaches_the_request_deadline_and_the_drain_still_advances() {
        let (holds, left) = drain_holds_on_a_slow_disk("sqlite-drain-slow-disk", false, 12);
        assert!(holds.iter().all(|h| *h < REQUEST_DEADLINE), "{holds:?}");
        assert!(left < 400, "no row was drained: {holds:?}");
    }

    #[test_id(tkcecli)]
    #[test]
    fn the_no_yield_pass_on_a_slow_disk_is_bounded_too() {
        let passes = u64::from(MAX_YIELDS_IN_A_ROW) + 4;
        let (holds, left) = drain_holds_on_a_slow_disk("sqlite-drain-slow-floor", true, passes);
        assert!(holds.iter().all(|h| *h < REQUEST_DEADLINE), "{holds:?}");
        assert!(left < 400, "no row was drained: {holds:?}");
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
        let holds = WriterHoldReport {
            over: Duration::ZERO,
            report: Arc::new(move |h| drop(lock(&ended_tx).send(h.verb.clone()))),
        };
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
            let verb = ended
                .recv_timeout(CAP)
                .unwrap_or_else(|_| panic!("no hold ended under {missing:?}"));
            missing.retain(|m| *m != verb);
        }
    }

    #[test_id(tc5t6pq)]
    #[test]
    fn a_wal_restart_queued_behind_a_held_writer_leaves_reads_answering_and_then_restarts() {
        let dir = testkit::TempDir::new("sqlite-restart-writer-held");
        let b = SqliteBackend::open(
            &dir.path().join("s.db"),
            Options {
                max_read_ms: testkit::LOADED_HOST_MAX_READ_MS,
                ..Options::default()
            },
        )
        .unwrap();
        committing(&b, "live/1").recv_timeout(CAP).unwrap().unwrap();
        let writer = b.0.writer.lock();
        let other = b.clone();
        let restart = std::thread::spawn(move || other.restart_wal_now(WAL_LINE_BYTES));
        while b.0.checkpointer.queued.load(Ordering::SeqCst) == 0 {
            assert!(
                !restart.is_finished(),
                "the restart ended without ever queueing for the writer"
            );
            std::thread::yield_now();
        }
        let (done, answered) = mpsc::channel();
        let reader = b.clone();
        std::thread::spawn(move || {
            done.send(
                reader
                    .get("live/1", reader.head().unwrap())
                    .map(|v| v.is_some()),
            )
        });
        let read = answered.recv_timeout(CAP);
        drop(writer);
        let (pass, _) = restart.join().unwrap().unwrap();
        assert!(read
            .expect("a read answers while the restart waits for the writer")
            .unwrap());
        assert!(
            !pass.busy,
            "the restart ran once the writer was free: {pass:?}"
        );
    }
}
