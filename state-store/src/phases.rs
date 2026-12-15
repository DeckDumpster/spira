//! Where one request's time went inside the store. [`track`] installs a [`Recorder`] for the
//! current thread; [`time`] and [`begin`] record into it and do nothing when none is installed,
//! so the gc, the shipper and the sweep, which are never tracked, pay one thread-local read.

use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use runtime::ports::Clock;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    DeadlinesWait,
    WriterWait,
    Commit,
    ReaderWait,
    GateWait,
    Read,
    Drain,
    ContentWait,
    ContentQuery,
    Child,
    SectionRead,
    RunRows,
    /// Inside `RunRows`, which family is being read, and inside that, which step.
    RunRowsLand,
    RunRowsLoopStop,
    RunRowsCertPass,
    RunRowsRoundAttribution,
    RunRowsOpen,
    RunRowsLockWait,
    RunRowsRead,
    RunRowsParse,
    LoopTransitions,
    RecordsPage,
    SectionPublish,
    ShipPublished,
    ContentGuard,
    PolicyLoad,
    LifecycleCall,
    ContentMutate,
    ContentAfter,
    /// A write's wait for the request-id ledger: its mutex, or an earlier send of the same id.
    LedgerLockWait,
    /// The ledger's own filesystem calls.
    LedgerIo,
}

const PHASES: usize = 31;

impl Phase {
    pub fn name(self) -> &'static str {
        match self {
            Phase::DeadlinesWait => "deadlines_wait",
            Phase::WriterWait => "writer_wait",
            Phase::Commit => "commit",
            Phase::ReaderWait => "reader_wait",
            Phase::GateWait => "gate_wait",
            Phase::Read => "read",
            Phase::Drain => "drain",
            Phase::ContentWait => "content_wait",
            Phase::ContentQuery => "content_query",
            Phase::Child => "child",
            Phase::SectionRead => "section_read",
            Phase::RunRows => "run_rows",
            Phase::RunRowsLand => "run_rows_land",
            Phase::RunRowsLoopStop => "run_rows_loop_stop",
            Phase::RunRowsCertPass => "run_rows_cert_pass",
            Phase::RunRowsRoundAttribution => "run_rows_round_attribution",
            Phase::RunRowsOpen => "run_rows_open",
            Phase::RunRowsLockWait => "run_rows_lock_wait",
            Phase::RunRowsRead => "run_rows_read",
            Phase::RunRowsParse => "run_rows_parse",
            Phase::LoopTransitions => "loop_transitions",
            Phase::RecordsPage => "records_page",
            Phase::SectionPublish => "section_publish",
            Phase::ShipPublished => "ship_published",
            Phase::ContentGuard => "content_guard",
            Phase::PolicyLoad => "policy_load",
            Phase::LifecycleCall => "lifecycle_call",
            Phase::ContentMutate => "content_mutate",
            Phase::ContentAfter => "content_after",
            Phase::LedgerLockWait => "ledger_lock_wait",
            Phase::LedgerIo => "ledger_io",
        }
    }

    const ALL: [Phase; PHASES] = [
        Phase::DeadlinesWait,
        Phase::WriterWait,
        Phase::Commit,
        Phase::ReaderWait,
        Phase::GateWait,
        Phase::Read,
        Phase::Drain,
        Phase::ContentWait,
        Phase::ContentQuery,
        Phase::Child,
        Phase::SectionRead,
        Phase::RunRows,
        Phase::RunRowsLand,
        Phase::RunRowsLoopStop,
        Phase::RunRowsCertPass,
        Phase::RunRowsRoundAttribution,
        Phase::RunRowsOpen,
        Phase::RunRowsLockWait,
        Phase::RunRowsRead,
        Phase::RunRowsParse,
        Phase::LoopTransitions,
        Phase::RecordsPage,
        Phase::SectionPublish,
        Phase::ShipPublished,
        Phase::ContentGuard,
        Phase::PolicyLoad,
        Phase::LifecycleCall,
        Phase::ContentMutate,
        Phase::ContentAfter,
        Phase::LedgerLockWait,
        Phase::LedgerIo,
    ];
}

#[derive(Default)]
struct Inner {
    sum: [Duration; PHASES],
    count: [u64; PHASES],
    commits: Vec<Duration>,
    programs: Vec<String>,
    open: Vec<(Phase, Instant)>,
    read_max: Duration,
    reads_ended: u64,
    reads_overran: u64,
    reads_ended_by_reset: u64,
    reads_reset_ended: u64,
    content_max: Duration,
    content_max_shape: String,
    read_prefixes: std::collections::BTreeSet<String>,
    content_unreachable: bool,
    content_refused: bool,
    content_sent: bool,
    step: Option<&'static str>,
}

/// Told the name of each step a request enters.
pub type Observer = Box<dyn Fn(&'static str) + Send + Sync>;

/// What a request recorded; shared between the worker thread and the one that answers.
#[derive(Default)]
pub struct Recorder(Mutex<Inner>, Option<Observer>);

/// A [`Recorder`] read at one moment.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Snapshot {
    /// Microseconds summed per phase that was recorded at least once.
    pub phases: Vec<(&'static str, u64)>,
    /// The duration of each commit, in order.
    pub commits_us: Vec<u64>,
    /// SQLite read transactions.
    pub reads: u64,
    /// The longest single read transaction, in microseconds.
    pub read_max_us: u64,
    /// Reads stopped while running for outliving `max_read_ms`.
    pub reads_ended: u64,
    /// Reads that returned past `max_read_ms` without being stopped in time; expected 0.
    pub reads_overran: u64,
    /// Reads a WAL restart's hold of the read gate used the whole limit of, so they were ended on release.
    pub reads_ended_by_reset: u64,
    /// Reads ended or overrun at their limit while a WAL restart past the line was waiting on them.
    pub reads_reset_ended: u64,
    /// The innermost phase still running.
    pub open: Option<&'static str>,
    /// The step last entered: where the request is when no phase is open.
    pub step: Option<&'static str>,
    /// Every phase still running, outermost first, with the microseconds it has run so far.
    pub open_for: Vec<(&'static str, u64)>,
    /// Dolt SQL statements run.
    pub content_queries: u64,
    /// The longest single Dolt statement, in microseconds, and its shape.
    pub content_query_max_us: u64,
    pub content_query_max_shape: String,
    /// Child processes run.
    pub children: u64,
    /// Basename of each child's program, in order.
    pub programs: Vec<String>,
}

impl Recorder {
    fn inner(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.0.lock().unwrap_or_else(|p| p.into_inner())
    }

    pub fn observed(observer: Observer) -> Self {
        Recorder(Mutex::default(), Some(observer))
    }

    pub fn set_step(&self, step: &'static str) {
        self.inner().step = Some(step);
    }

    pub fn observe(&self, step: &'static str) {
        if let Some(observer) = &self.1 {
            observer(step);
        }
    }

    fn add(&self, phase: Phase, took: Duration) {
        let mut g = self.inner();
        g.sum[phase as usize] += took;
        g.count[phase as usize] += 1;
        if phase == Phase::Commit {
            g.commits.push(took);
        }
    }

    /// The prefix of each key the request read, by [`key_prefix`], each once.
    pub fn read_prefixes(&self) -> Vec<String> {
        self.inner().read_prefixes.iter().cloned().collect()
    }

    /// The request's content work ran while the content store could not be reached.
    pub fn note_content_unreachable(&self) {
        self.inner().content_unreachable = true;
    }

    pub fn content_unreachable(&self) -> bool {
        self.inner().content_unreachable
    }

    /// A connection of this request was refused by the content store.
    pub fn note_content_refused(&self) {
        self.inner().content_refused = true;
    }

    /// A statement of this request was put on a connection to the content store.
    pub fn note_content_sent(&self) {
        self.inner().content_sent = true;
    }

    /// The statement last sent never reached a live server: its connection was already dead.
    pub fn note_content_unsent(&self) {
        self.inner().content_sent = false;
    }

    /// The content store refused this request a connection and was sent nothing of it.
    pub fn refused_unsent(&self) -> bool {
        let g = self.inner();
        g.content_refused && !g.content_sent
    }

    pub fn snapshot(&self) -> Snapshot {
        let g = self.inner();
        Snapshot {
            phases: Phase::ALL
                .iter()
                .filter(|p| g.count[**p as usize] > 0)
                .map(|p| (p.name(), g.sum[*p as usize].as_micros() as u64))
                .collect(),
            commits_us: g.commits.iter().map(|d| d.as_micros() as u64).collect(),
            reads: g.count[Phase::Read as usize],
            read_max_us: g.read_max.as_micros() as u64,
            reads_ended: g.reads_ended,
            reads_overran: g.reads_overran,
            reads_ended_by_reset: g.reads_ended_by_reset,
            reads_reset_ended: g.reads_reset_ended,
            open: g.open.last().map(|(p, _)| p.name()),
            step: g.step,
            open_for: g
                .open
                .iter()
                .map(|(p, at)| (p.name(), at.elapsed().as_micros() as u64))
                .collect(),
            content_queries: g.count[Phase::ContentQuery as usize],
            content_query_max_us: g.content_max.as_micros() as u64,
            content_query_max_shape: g.content_max_shape.clone(),
            children: g.count[Phase::Child as usize],
            programs: g.programs.clone(),
        }
    }
}

thread_local! {
    static CURRENT: RefCell<Option<Arc<Recorder>>> = const { RefCell::new(None) };
}

/// Records this thread's phases into `recorder` until [`untrack`].
pub fn track(recorder: Arc<Recorder>) {
    CURRENT.with(|c| *c.borrow_mut() = Some(recorder));
}

/// The prefixes the request tracked on this thread has read so far; empty when none is tracked.
pub fn tracked_read_prefixes() -> Vec<String> {
    CURRENT.with(|c| {
        c.borrow()
            .as_ref()
            .map(|r| r.read_prefixes())
            .unwrap_or_default()
    })
}

/// Removes the recorder when dropped, so a panicking request leaves none installed.
pub struct Tracking;

impl Drop for Tracking {
    fn drop(&mut self) {
        untrack();
    }
}

pub fn track_scoped(recorder: Arc<Recorder>) -> Tracking {
    track(recorder);
    Tracking
}

pub fn untrack() {
    CURRENT.with(|c| *c.borrow_mut() = None);
}

thread_local! {
    static DEADLINE: std::cell::Cell<Option<Instant>> = const { std::cell::Cell::new(None) };
}

/// Clears the thread's request deadline when dropped.
pub struct DeadlineScope;

impl Drop for DeadlineScope {
    fn drop(&mut self) {
        DEADLINE.with(|d| d.set(None));
    }
}

/// A write on this thread that reaches its commit after `at` is refused unstarted.
pub fn deadline_scoped(at: Instant) -> DeadlineScope {
    DEADLINE.with(|d| d.set(Some(at)));
    DeadlineScope
}

pub fn deadline() -> Option<Instant> {
    DEADLINE.with(|d| d.get())
}

pub fn deadline_passed() -> bool {
    DEADLINE
        .with(|d| d.get())
        .is_some_and(|at| Instant::now() >= at) // clock-safe: the deadline is a monotonic instant the server sets
}

thread_local! {
    static HOLDER: RefCell<Option<(String, String)>> = const { RefCell::new(None) };
}

/// Puts back the thread's earlier holder label when dropped.
pub struct HolderScope(Option<(String, String)>);

impl Drop for HolderScope {
    fn drop(&mut self) {
        let earlier = self.0.take();
        HOLDER.with(|h| *h.borrow_mut() = earlier);
    }
}

/// Names this thread, to whoever reports a lock it holds, as `verb` called by `caller`.
pub fn holder_scoped(verb: &str, caller: &str) -> HolderScope {
    HolderScope(HOLDER.with(|h| {
        h.borrow_mut()
            .replace((verb.to_string(), caller.to_string()))
    }))
}

/// The thread's `(verb, caller)`; `unlabelled` when nothing named it.
pub fn holder() -> (String, String) {
    HOLDER
        .with(|h| h.borrow().clone())
        .unwrap_or_else(|| ("unlabelled".into(), String::new()))
}

/// The recorder tracked on this thread, to hand to another one.
pub fn current() -> Option<Arc<Recorder>> {
    CURRENT.with(|c| c.borrow().clone())
}

/// Names the part of the request this thread has reached, for a cut that finds no phase open;
/// nothing when no recorder is installed.
pub fn step(name: &'static str) {
    if let Some(rec) = current() {
        rec.set_step(name);
        rec.observe(name);
    }
}

/// A phase that ends, recording its duration, when dropped.
pub struct Open(
    Option<(Arc<Recorder>, Phase, Instant)>,
    bool,
    Option<Duration>,
);

impl Drop for Open {
    fn drop(&mut self) {
        let (record, took) = (self.1, self.2);
        if let Some((rec, phase, at)) = self.0.take() {
            let mut g = rec.inner();
            if let Some(i) = g.open.iter().rposition(|(p, _)| *p == phase) {
                g.open.remove(i);
            }
            drop(g);
            if record {
                rec.add(phase, took.unwrap_or_else(|| at.elapsed()));
            }
        }
    }
}

impl Open {
    /// Ends the phase and records it; an `Open` from [`begin_unconfirmed`] dropped otherwise records nothing.
    pub fn confirm(mut self) {
        self.1 = true;
    }

    /// Ends the phase recording `took`, measured by the caller's own clock, not this one.
    pub fn confirm_after(mut self, took: Duration) {
        self.1 = true;
        self.2 = Some(took);
    }
}

pub fn begin(phase: Phase) -> Open {
    open(phase, true)
}

/// Like [`begin`], but the phase is recorded only if [`Open::confirm`]ed: a commit that errors out is no commit.
pub fn begin_unconfirmed(phase: Phase) -> Open {
    open(phase, false)
}

fn open(phase: Phase, record: bool) -> Open {
    Open(
        current().map(|rec| {
            let at = Instant::now();
            rec.inner().open.push((phase, at));
            (rec, phase, at)
        }),
        record,
        None,
    )
}

pub fn time<T>(phase: Phase, f: impl FnOnce() -> T) -> T {
    let _open = begin(phase);
    f()
}

/// How a read transaction finished against `max_read_ms`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReadEnd {
    Finished,
    /// Stopped while running.
    Ended,
    /// Returned past the limit and was ended by the final check.
    Overran,
    /// The read gate was held past the read's limit before it began.
    EndedByReset,
}

static FORCING: AtomicUsize = AtomicUsize::new(0);
static FORCED_BEGUN: AtomicUsize = AtomicUsize::new(0);
static WAL_OVER_LINE: AtomicBool = AtomicBool::new(false);

/// Per process, not per store: the serving process owns one control store.
/// Whether a WAL restart past the line is, right now, holding the read gate for reads in flight.
pub fn wal_forcing() -> bool {
    FORCING.load(Ordering::SeqCst) > 0
}

/// Marks a forced WAL restart as running until dropped.
pub struct ForcedReset;

impl Drop for ForcedReset {
    fn drop(&mut self) {
        FORCING.fetch_sub(1, Ordering::SeqCst);
    }
}

/// What a read notes when it starts, to tell whether a forced restart waited on it.
#[derive(Clone, Copy)]
pub struct ForcedStamp(usize, bool);

pub fn forced_stamp() -> ForcedStamp {
    ForcedStamp(FORCED_BEGUN.load(Ordering::SeqCst), wal_forcing())
}

/// Counts a read the limit cut as ended by the reset when a forced restart began, or was
/// already running, while it ran. The restart finishes the moment the read releases, so the
/// read cannot ask whether one is still running.
pub fn record_reset_ended(since: ForcedStamp, end: ReadEnd) {
    if end == ReadEnd::Finished || !(since.1 || FORCED_BEGUN.load(Ordering::SeqCst) != since.0) {
        return;
    }
    if let Some(rec) = current() {
        rec.inner().reads_reset_ended += 1;
    }
}

pub fn forced_reset_scoped() -> ForcedReset {
    FORCED_BEGUN.fetch_add(1, Ordering::SeqCst);
    FORCING.fetch_add(1, Ordering::SeqCst);
    ForcedReset
}

/// The checkpointer's latest reading of the WAL against its line.
pub fn set_wal_over_line(over: bool) {
    WAL_OVER_LINE.store(over, Ordering::SeqCst);
}

pub fn wal_over_line() -> bool {
    WAL_OVER_LINE.load(Ordering::SeqCst)
}

/// Who holds, or held, the store's single writer, and for how long.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WriterHold {
    pub verb: String,
    pub caller: String,
    pub held: Duration,
}

/// One taking of the writer, as [`writer_taken`] stamped it.
#[derive(Clone)]
pub struct WriterStamp {
    taking: u64,
    verb: String,
    caller: String,
    clock: Arc<dyn Clock>,
    since_ms: u64,
}

impl WriterStamp {
    fn hold(&self) -> WriterHold {
        let held = Duration::from_millis(self.clock.now_ms().saturating_sub(self.since_ms));
        WriterHold {
            verb: self.verb.clone(),
            caller: self.caller.clone(),
            held,
        }
    }
}

static WRITER_TAKINGS: AtomicU64 = AtomicU64::new(0);
static WRITER_HELD: Mutex<Option<WriterStamp>> = Mutex::new(None);

fn writer_held() -> std::sync::MutexGuard<'static, Option<WriterStamp>> {
    WRITER_HELD.lock().unwrap_or_else(|p| p.into_inner())
}

/// Records this thread, by [`holder`], as the writer's holder from now on `clock`. Per process:
/// only the store the process serves from may stamp.
pub fn writer_taken(clock: Arc<dyn Clock>) -> WriterStamp {
    let (verb, caller) = holder();
    let since_ms = clock.now_ms();
    let stamp = WriterStamp {
        taking: WRITER_TAKINGS.fetch_add(1, Ordering::SeqCst),
        verb,
        caller,
        clock,
        since_ms,
    };
    *writer_held() = Some(stamp.clone());
    stamp
}

/// Ends `stamp`'s hold and returns it. A later taker's stamp is left in place.
pub fn writer_released(stamp: &WriterStamp) -> WriterHold {
    let mut slot = writer_held();
    if slot.as_ref().is_some_and(|s| s.taking == stamp.taking) {
        *slot = None;
    }
    stamp.hold()
}

/// The writer's holder now, `held` as of this call.
pub fn writer_holder() -> Option<WriterHold> {
    writer_held().as_ref().map(WriterStamp::hold)
}

/// A key's first two `/`-terminated segments (one for the per-id families `requests/`, `events/`, `history/`): `lifecycle/sp-1` is `lifecycle/`, `telemetry/sections/x` is
/// `telemetry/sections/`; a key with no `/` is its own prefix.
pub fn key_prefix(key: &str) -> &str {
    for family in [
        crate::REQUESTS_PREFIX,
        crate::EVENTS_PREFIX,
        crate::HISTORY_PREFIX,
    ] {
        if key.starts_with(family) {
            return family;
        }
    }
    let mut end = 0;
    for _ in 0..2 {
        match key[end..].find('/') {
            Some(i) => end += i + 1,
            None => break,
        }
    }
    if end == 0 {
        key
    } else {
        &key[..end]
    }
}

/// Notes that the request on this thread read `key` (or a range under it); nothing when no recorder is installed.
pub fn note_read(key: &str) {
    if let Some(rec) = current() {
        let prefix = key_prefix(key);
        let mut g = rec.inner();
        if !g.read_prefixes.contains(prefix) {
            g.read_prefixes.insert(prefix.to_string());
        }
    }
}

/// Records one read transaction's own duration and how it ended; nothing when no recorder is installed.
pub fn record_read(took: Duration, end: ReadEnd) {
    if let Some(rec) = current() {
        let mut g = rec.inner();
        g.read_max = g.read_max.max(took);
        match end {
            ReadEnd::Finished => {}
            ReadEnd::Ended => g.reads_ended += 1,
            ReadEnd::Overran => g.reads_overran += 1,
            ReadEnd::EndedByReset => g.reads_ended_by_reset += 1,
        }
    }
}

/// Notes one Dolt statement's duration; `shape` is called only when it is the longest so far.
pub fn record_content_statement(took: Duration, shape: impl FnOnce() -> String) {
    if let Some(rec) = current() {
        let mut g = rec.inner();
        if took > g.content_max || g.content_max_shape.is_empty() {
            g.content_max = took;
            g.content_max_shape = shape();
        }
    }
}

/// Times `f`, a child process of `program`, as one `child` and records the program's basename.
pub fn child<T>(program: &str, f: impl FnOnce() -> T) -> T {
    let out = time(Phase::Child, f);
    if let Some(rec) = current() {
        let base = program.rsplit('/').next().unwrap_or(program);
        rec.inner().programs.push(base.to_string());
    }
    out
}

/// How many commits the installed recorder holds; 0 when none is installed.
fn commits() -> usize {
    current().map_or(0, |r| r.inner().commits.len())
}

/// Runs a backend commit, recording it as one `commit` unless the backend recorded its own; a refused commit is none.
pub fn commit<T, E>(f: impl FnOnce() -> Result<T, E>) -> Result<T, E> {
    let Some(rec) = current() else { return f() };
    let before = commits();
    let at = Instant::now();
    let out = f();
    if out.is_ok() && commits() == before {
        rec.add(Phase::Commit, at.elapsed());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tracked() -> Arc<Recorder> {
        let rec = Arc::new(Recorder::default());
        track(rec.clone());
        rec
    }

    #[test_id(tl4o56u)]
    #[test]
    fn with_no_recorder_installed_time_records_nothing() {
        untrack();
        let rec = Recorder::default();
        time(Phase::Commit, || ());
        drop(begin(Phase::Read));
        assert_eq!(rec.snapshot(), Snapshot::default());
        assert_eq!(time(Phase::Read, || 7), 7);
    }

    #[test_id(tp15uyo)]
    #[test]
    fn an_unconfirmed_phase_dropped_records_nothing_and_closes() {
        let rec = tracked();
        drop(begin_unconfirmed(Phase::Commit));
        begin_unconfirmed(Phase::Commit).confirm();
        untrack();
        let s = rec.snapshot();
        assert_eq!(s.commits_us.len(), 1);
        assert_eq!(s.open, None);
    }

    #[test_id(tcb1lhi)]
    #[test]
    fn two_timed_commits_are_two_entries_in_order() {
        let rec = tracked();
        time(Phase::Commit, || ());
        time(Phase::Commit, || ());
        untrack();
        let s = rec.snapshot();
        assert_eq!(s.commits_us.len(), 2);
        assert_eq!(s.phases.iter().map(|p| p.0).collect::<Vec<_>>(), ["commit"]);
        assert_eq!(s.open, None);
    }

    #[test_id(ttzzzjv)]
    #[test]
    fn a_begin_that_is_never_ended_is_the_open_phase() {
        let rec = tracked();
        std::mem::forget(begin(Phase::WriterWait));
        untrack();
        assert_eq!(rec.snapshot().open, Some("writer_wait"));
    }

    #[test_id(taptz66)]
    #[test]
    fn a_commit_the_backend_recorded_is_not_recorded_twice() {
        let rec = tracked();
        let _ = commit(|| time(Phase::Commit, || Ok::<(), ()>(())));
        let _ = commit(|| Ok::<(), ()>(()));
        untrack();
        assert_eq!(rec.snapshot().commits_us.len(), 2);
    }

    #[test_id(t81uj1i)]
    #[test]
    fn a_child_is_counted_and_named_by_its_basename() {
        let rec = tracked();
        child("tools/bd", || ());
        child("git", || ());
        untrack();
        let s = rec.snapshot();
        assert_eq!(
            (s.children, s.programs),
            (2, vec!["bd".to_string(), "git".to_string()])
        );
    }

    #[test_id(tuckkfy)]
    #[test]
    fn a_read_is_counted() {
        let rec = tracked();
        time(Phase::Read, || ());
        untrack();
        assert_eq!(rec.snapshot().reads, 1);
    }

    #[test_id(t9aokrj)]
    #[test]
    fn a_refused_commit_is_not_recorded_as_a_commit() {
        let rec = tracked();
        let out: Result<(), ()> = commit(|| Err(()));
        untrack();
        assert!(out.is_err());
        assert_eq!(rec.snapshot().commits_us.len(), 0);
    }

    #[test_id(tnkgbqx)]
    #[test]
    fn the_longest_single_read_is_kept_beside_the_sum() {
        let rec = Arc::new(Recorder::default());
        let _t = track_scoped(rec.clone());
        for us in [30, 70] {
            let d = Duration::from_micros(us);
            rec.add(Phase::Read, d);
            record_read(d, ReadEnd::Finished);
        }
        record_read(Duration::from_micros(5), ReadEnd::Ended);
        record_read(Duration::from_micros(5), ReadEnd::Overran);
        let s = rec.snapshot();
        assert_eq!(s.read_max_us, 70);
        assert_eq!(s.phases, vec![("read", 100)]);
        assert_eq!((s.reads_ended, s.reads_overran), (1, 1));
    }

    #[test_id(tzuu5qi)]
    #[test]
    fn the_longest_content_statement_wins_and_its_shape_is_built_only_then() {
        let rec = tracked();
        let built = std::cell::Cell::new(0);
        for (us, shape) in [(40, "a"), (900, "b"), (10, "c")] {
            record_content_statement(Duration::from_micros(us), || {
                built.set(built.get() + 1);
                shape.to_string()
            });
        }
        untrack();
        let s = rec.snapshot();
        assert_eq!(
            (
                s.content_query_max_us,
                s.content_query_max_shape.as_str(),
                built.get()
            ),
            (900, "b", 2)
        );
        record_content_statement(Duration::from_micros(1), || {
            unreachable!("no recorder installed")
        });
    }

    #[test_id(taoh0c1)]
    #[test]
    fn a_nested_holder_label_gives_the_thread_back_the_outer_one() {
        let _outer = holder_scoped("sweep", "lc-serve");
        {
            let _inner = holder_scoped("stay-tally", "");
            assert_eq!(holder().0, "stay-tally");
        }
        assert_eq!(holder(), ("sweep".to_string(), "lc-serve".to_string()));
    }

    #[test_id(t0pt99i)]
    #[test]
    fn recording_a_read_with_no_recorder_installed_does_nothing() {
        record_read(Duration::from_micros(1), ReadEnd::Overran);
    }
}

#[cfg(test)]
mod prefix_tests {
    use super::*;

    #[test_id(tx7jd3c)]
    #[test]
    fn a_key_is_noted_by_its_first_two_segments_and_only_while_a_request_is_tracked() {
        assert_eq!(key_prefix("lifecycle/sp-1"), "lifecycle/");
        assert_eq!(key_prefix("telemetry/sections/x"), "telemetry/sections/");
        assert_eq!(key_prefix("telemetry/sections/"), "telemetry/sections/");
        assert_eq!(key_prefix("runtime/state/t/k"), "runtime/state/");
        assert_eq!(key_prefix("requests/call:1-2-3/x"), "requests/");
        assert_eq!(key_prefix("events/00000000000000000001"), "events/");
        assert_eq!(key_prefix("history/a/b"), "history/");
        assert_eq!(key_prefix("work-requests-seq"), "work-requests-seq");
        note_read("lifecycle/untracked");
        let rec = Arc::new(Recorder::default());
        let _t = track_scoped(rec.clone());
        note_read("lifecycle/sp-1");
        note_read("lifecycle/sp-2");
        note_read("asks/x");
        assert_eq!(rec.read_prefixes(), ["asks/", "lifecycle/"]);
    }
}
