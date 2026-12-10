//! The system service entry point (design §3.6.4): `spira-lc serve` binds the Unix socket
//! that carries the machine's own DB credential (via this process's environment) so that no
//! other process needs to read it, and holds one database connection for its whole
//! lifetime, so a request through it pays no connect or handshake.
//!
//! Every request runs through `crate::dispatch`, the exact function a one-shot CLI
//! invocation calls directly — there is one implementation of show/list/history/event, not
//! a daemon copy and a CLI copy that could drift apart.
//!
//! The wire format: one JSON line in — an argv array, exactly what `env::args().skip(1)`
//! would have produced, or `{"argv": [...], "len": N}` followed by exactly `N` bytes of the
//! stdin the CLI would have read — then one `{"exit_code", "len"[, "err_len"][, "read_ended"]}` line out,
//! followed by the stdout bytes and any stderr bytes. `read_ended: true` marks a non-zero answer
//! whose request had a store read ended at the read limit; an absent field is false. The composed verbs (composed.rs) are
//! answered here too, their bd half included; a verb neither serves is refused, never handed on.

use std::io::{BufRead, BufReader, Write};
use std::os::unix::io::{AsRawFd, RawFd};
use std::os::unix::net::{UnixListener, UnixStream};
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant, SystemTime};

use spira_pub::link::poll_readable;
use state_store::phases::{self, Phase};

use crate::callers::Answer;

/// Revisions of `events/` one sweep tick folds into the stay tally, so a tick stays well under a second.
const STAYS_REVS_PER_TICK: usize = 1_000;
/// Revisions of `events/` one sweep tick folds into the edge tally.
const EDGES_REVS_PER_TICK: usize = 1_000;
const REFUSALS_REVS_PER_TICK: usize = 1_000;
/// Revisions of `events/` one sweep tick folds into the landed list.
const LANDED_REVS_PER_TICK: usize = 1_000;
const SWEEP_EVERY: Duration = Duration::from_secs(5);

static SPANS: std::sync::OnceLock<spira_otel::Sink> = std::sync::OnceLock::new();
static LEDGER: std::sync::OnceLock<Ledger> = std::sync::OnceLock::new();
static DEADLINES: std::sync::OnceLock<Deadlines> = std::sync::OnceLock::new();

const LEDGER_KEY: &str = "SPIRA_LC_REQUEST_LEDGER_SECS";

fn ledger_ttl() -> Result<Duration, String> {
    ledger_ttl_from(spira_config::process::cfg)
}

fn ledger_ttl_from(read: impl FnOnce(&str) -> Result<String, String>) -> Result<Duration, String> {
    let value = read(LEDGER_KEY).map_err(|e| format!("spira.lc_request_ledger_secs: {e}"))?;
    spira_config::process::parse_declared::<u64>(LEDGER_KEY, &value)
        .map(Duration::from_secs)
        .map_err(|e| format!("spira.lc_request_ledger_secs: {e}"))
}

const COLLECTOR_KEY: &str = "SPIRA_OTEL_COLLECTOR_ENDPOINT";

fn collector_endpoint(read: impl FnOnce(&str) -> Result<String, String>) -> Result<String, String> {
    let value = read(COLLECTOR_KEY).map_err(|e| format!("spira.otel_collector_endpoint: {e}"))?;
    if value.trim().is_empty() {
        return Err(
            "spira.otel_collector_endpoint is empty: request spans have nowhere to go".to_string(),
        );
    }
    Ok(value)
}

#[derive(Default)]
struct MetricsPushed {
    counts: std::collections::BTreeMap<crate::slow::Key, crate::slow::Counts>,
    reads: std::collections::BTreeMap<String, crate::slow::ReadCounts>,
    followups: crate::followups::Pushed,
    main_file: crate::store_gauges::MainBytes,
    children: u64,
    overflow: u64,
}

/// One push of everything the metrics thread reports.
fn metrics_pass(metrics: &spira_otel::metrics::MetricsSink, pushed: &mut MetricsPushed) {
    crate::slow::push_counts(metrics, &mut pushed.counts);
    crate::slow::push_reads(metrics, &mut pushed.reads);
    crate::slow::push_gate_waits(metrics);
    crate::slow::push_children_started(metrics, &mut pushed.children);
    crate::slow::push_spans_dropped(metrics);
    crate::disk::push_overflow(metrics, &mut pushed.overflow);
    crate::followups::push(metrics, &mut pushed.followups);
    if let Some(Ok(store)) = crate::control::served::configured() {
        let backend = store.contract().backend();
        match crate::store_gauges::file_series(
            backend,
            &mut pushed.main_file,
            backend.checkpoints_completed(),
            SystemTime::now(),
        ) {
            Ok(series) => crate::slow::hold_gauges(series),
            Err(e) => eprintln!("spira-lc serve: store file gauges: {e}"),
        }
        match store.open_attempts() {
            Ok(open) => {
                let states: Vec<_> = open.iter().map(|a| a.row.state).collect();
                crate::slow::hold_gauges(crate::store_gauges::attempt_series(
                    &states,
                    crate::control::store::STALE_REFUSED.load(std::sync::atomic::Ordering::Relaxed),
                    SystemTime::now(),
                ));
            }
            Err(e) => eprintln!("spira-lc serve: attempt gauges: {e}"),
        }
    }
    crate::slow::push_held(metrics);
    crate::slow::push_rss(metrics);
}

pub(crate) const DEADLINE_KEY: &str = "SPIRA_LC_REQUEST_DEADLINE_MS";
/// The receiver stops 3 s after receiving (law-calls-have-deadlines); no configured deadline may exceed it.
/// `spira/testlib/complete.toml` carries it for every test-started serve; `a_test_started_serve_runs_under_the_ceiling_the_complete_fixture_carries` pins the two together.
pub(crate) const MAX_CONFIGURED_MS: u64 = 3000;

/// The deadlines a store call is served under, pinned at serve start.
#[derive(Clone, Debug)]
pub(crate) struct Deadlines {
    pub(crate) default: Duration,
    /// What a `watch` is given beyond its hold before the request is cut.
    pub(crate) watch_margin: Duration,
}

impl Deadlines {
    pub(crate) fn of(default: Duration) -> Self {
        Deadlines {
            default,
            watch_margin: spira_store::lc_call::WATCH_MARGIN,
        }
    }
}

pub(crate) fn deadlines_from(
    read: impl Fn(&str) -> Result<String, String>,
) -> Result<Deadlines, String> {
    let default = read(DEADLINE_KEY).map_err(|e| format!("spira.lc_request_deadline_ms: {e}"))?;
    let default: u64 = spira_config::process::parse_declared(DEADLINE_KEY, &default)
        .map_err(|e| format!("spira.lc_request_deadline_ms: {e}"))?;
    if default == 0 || default > MAX_CONFIGURED_MS {
        return Err(format!(
            "spira.lc_request_deadline_ms: {default} is outside 1..=3000 ms"
        ));
    }
    Ok(Deadlines::of(Duration::from_millis(default)))
}

/// The deadlines serve pinned at start. A process that runs a composed verb itself pinned none
/// and lives for that one verb, so it reads the declared value.
pub(crate) fn pinned_deadlines() -> Result<Deadlines, String> {
    match DEADLINES.get() {
        Some(d) => Ok(d.clone()),
        None => deadlines_from(spira_config::process::cfg),
    }
}

enum Entry {
    /// Holds the working send's recorder, whose observations a re-send waiting on it shares.
    InFlight(Option<Arc<state_store::phases::Recorder>>),
    Done(Answer, Instant),
}

struct LedgerState {
    ttl: Duration,
    slots: std::sync::Mutex<std::collections::HashMap<String, Entry>>,
    changed: std::sync::Condvar,
    /// Where each answer is also kept, so a write cut by a restart is answered from the
    /// record by the next process instead of being applied again.
    kept: Option<KeptAnswers>,
}

/// The directory of answers kept across a restart, one file per request id.
struct KeptAnswers {
    dir: std::path::PathBuf,
    swept: std::sync::Mutex<Instant>,
}

/// Where a served process keeps its answers, under the run directory.
const KEPT_DIR: &str = "lc-ledger";

impl KeptAnswers {
    fn file(&self, id: &str) -> std::path::PathBuf {
        let name: String = id
            .bytes()
            .map(|b| {
                if b.is_ascii_alphanumeric() {
                    (b as char).to_string()
                } else {
                    format!("_{b:02x}")
                }
            })
            .collect();
        self.dir.join(name)
    }

    fn begun(&self, id: &str) -> std::path::PathBuf {
        self.file(id).with_extension("begun")
    }

    /// Marks `id` as being applied, so a process that dies mid-write leaves a trace the next one finds.
    fn begin(&self, id: &str) {
        if let Err(e) = std::fs::write(self.begun(id), b"") {
            eprintln!("spira-lc serve: request {id} not marked as begun: {e}");
        }
    }

    /// Whether an earlier process began `id` and never kept an answer to it.
    fn began_unanswered(&self, id: &str, ttl: Duration) -> bool {
        std::fs::metadata(self.begun(id))
            .ok()
            .and_then(|m| m.modified().ok())
            .is_some_and(|at| at.elapsed().unwrap_or_default() < ttl)
    }

    fn read(&self, id: &str, ttl: Duration) -> Option<Answer> {
        let path = self.file(id);
        let age = std::fs::metadata(&path)
            .ok()?
            .modified()
            .ok()?
            .elapsed()
            .unwrap_or_default();
        if age >= ttl {
            return None;
        }
        let v: serde_json::Value = serde_json::from_slice(&std::fs::read(&path).ok()?).ok()?;
        Some(Answer {
            code: v["code"].as_i64()? as i32,
            stdout: v["stdout"].as_str()?.to_string(),
            stderr: v["stderr"].as_str()?.to_string(),
            ..Default::default()
        })
    }

    fn write(&self, id: &str, ans: &Answer, ttl: Duration) {
        let path = self.file(id);
        let body =
            serde_json::json!({ "code": ans.code, "stdout": ans.stdout, "stderr": ans.stderr })
                .to_string();
        let tmp = path.with_extension("tmp");
        if let Err(e) = std::fs::write(&tmp, body).and_then(|()| std::fs::rename(&tmp, &path)) {
            eprintln!("spira-lc serve: answer to request {id} not kept for a restart: {e}");
        }
        let _ = std::fs::remove_file(self.begun(id));
        self.sweep(ttl);
    }

    fn sweep(&self, ttl: Duration) {
        {
            let mut at = self.swept.lock().unwrap_or_else(|e| e.into_inner());
            if at.elapsed() < ttl {
                return;
            }
            *at = Instant::now();
        }
        #[cfg(test)]
        run_hold(&SWEEP_HOLD);
        for entry in std::fs::read_dir(&self.dir).into_iter().flatten().flatten() {
            if entry
                .metadata()
                .and_then(|m| m.modified())
                .is_ok_and(|m| m.elapsed().unwrap_or_default() >= ttl)
            {
                let _ = std::fs::remove_file(entry.path());
            }
        }
    }
}

#[cfg(test)]
type Hold = std::thread::LocalKey<std::cell::RefCell<Option<Box<dyn FnOnce()>>>>;

#[cfg(test)]
thread_local! {
    /// Run once on this thread with the slots mutex held, just before it parks on an in-flight id.
    static PARK_HOLD: std::cell::RefCell<Option<Box<dyn FnOnce()>>> = const { std::cell::RefCell::new(None) };
    /// Run once by this thread's next sweep, before it walks the directory.
    static SWEEP_HOLD: std::cell::RefCell<Option<Box<dyn FnOnce()>>> = const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
fn run_hold(hold: &'static Hold) {
    if let Some(f) = hold.with(|h| h.borrow_mut().take()) {
        f();
    }
}

/// The answers to writes that carried a request id, so a second send under one id is answered
/// by the first rather than applied again.
#[derive(Clone)]
pub(crate) struct Ledger(Arc<LedgerState>);

/// Settles the in-flight slot when its worker ends: records the answer, or, if the worker died
/// without one, frees the id so a retry runs.
struct Settle {
    ledger: Ledger,
    id: String,
    recorded: bool,
}

impl Settle {
    fn record(&mut self, ans: &Answer) {
        if let Some(kept) = &self.ledger.0.kept {
            phases::time(Phase::LedgerIo, || {
                if ans.rejudge {
                    let _ = std::fs::remove_file(kept.begun(&self.id));
                } else {
                    kept.write(&self.id, ans, self.ledger.0.ttl);
                }
            });
        }
        self.done(ans);
    }

    /// Records `ans` in memory and wakes the sends waiting on this id.
    fn done(&mut self, ans: &Answer) {
        let mut slots = phases::time(Phase::LedgerLockWait, || self.ledger.slots());
        slots.insert(self.id.clone(), Entry::Done(ans.clone(), Instant::now()));
        self.recorded = true;
        self.ledger.0.changed.notify_all();
    }
}

impl Drop for Settle {
    fn drop(&mut self) {
        if !self.recorded {
            self.ledger.slots().remove(&self.id);
            self.ledger.0.changed.notify_all();
        }
    }
}

/// The answer to a re-send of a write an earlier process began and never answered: it may have
/// been applied, and sending it again would apply it twice.
fn unknown_landing(id: &str) -> Answer {
    Answer::out(2, format!("cannot tell whether the write landed: the server that began request {id} stopped before it answered; it is not applied again"))
}

pub(crate) fn deadline_answer() -> Answer {
    Answer::out(2, spira_store::lc_call::DEADLINE_ANSWER.to_string())
}

impl Ledger {
    pub(crate) fn new(ttl: Duration) -> Ledger {
        Ledger(Arc::new(LedgerState {
            ttl,
            slots: Default::default(),
            changed: Default::default(),
            kept: None,
        }))
    }

    /// A ledger that also keeps its answers in `dir`, and answers from what an earlier process kept there.
    pub(crate) fn keeping(ttl: Duration, dir: std::path::PathBuf) -> Result<Ledger, String> {
        std::fs::create_dir_all(&dir)
            .map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
        let kept = KeptAnswers {
            dir,
            swept: std::sync::Mutex::new(Instant::now() - ttl),
        };
        kept.sweep(ttl);
        Ok(Ledger(Arc::new(LedgerState {
            ttl,
            slots: Default::default(),
            changed: Default::default(),
            kept: Some(kept),
        })))
    }

    #[cfg(test)]
    pub(crate) fn await_done(&self, id: &str, limit: Duration) -> bool {
        let end = Instant::now() + limit;
        let mut slots = self.0.slots.lock().unwrap_or_else(|e| e.into_inner());
        while !matches!(slots.get(id), Some(Entry::Done(..))) {
            let Some(left) = end.checked_duration_since(Instant::now()) else {
                return false;
            };
            slots = self
                .0
                .changed
                .wait_timeout(slots, left)
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
        true
    }

    fn slots(&self) -> std::sync::MutexGuard<'_, std::collections::HashMap<String, Entry>> {
        self.0.slots.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Marks `id` in flight for this send (`None`), or gives the answer an earlier send of it
    /// left, waiting until `end` for one still in flight.
    fn claim(&self, id: &str, end: Instant) -> Result<Option<Answer>, NoAnswer> {
        let _waiting = phases::begin(Phase::LedgerLockWait);
        let mut slots = self.slots();
        loop {
            let ttl = self.0.ttl;
            slots.retain(|_, s| !matches!(s, Entry::Done(_, at) if at.elapsed() >= ttl));
            match slots.get(id) {
                Some(Entry::Done(ans, _)) => {
                    let ans = Answer {
                        owed: Box::new([]),
                        cert_log: None,
                        ..ans.clone()
                    };
                    if ans.rejudge {
                        slots.remove(id);
                    }
                    return Ok(Some(ans));
                }
                Some(Entry::InFlight(first)) => {
                    let left = end.saturating_duration_since(Instant::now());
                    if left.is_zero() {
                        if first.as_ref().is_some_and(|r| r.content_unreachable()) {
                            if let Some(this) = phases::current() {
                                this.note_content_unreachable();
                            }
                        }
                        return Err(NoAnswer::Timeout);
                    }
                    #[cfg(test)]
                    run_hold(&PARK_HOLD);
                    slots = self
                        .0
                        .changed
                        .wait_timeout(slots, left)
                        .unwrap_or_else(|e| e.into_inner())
                        .0;
                }
                None => {
                    slots.insert(id.to_string(), Entry::InFlight(phases::current()));
                    return Ok(None);
                }
            }
        }
    }

    /// The answer to the request `id`: the recorded one, the in-flight one's once it ends, or
    /// `work`'s own, run at most once however many sends arrive. No answer within `wait` is an
    /// `Err` (the caller makes the deadline answer), and a worker still running keeps its slot until it has a real one.
    fn answer_in_time(
        &self,
        id: &str,
        wait: Duration,
        handed_out: &mut bool,
        work: impl FnOnce() -> Answer + Send + 'static,
    ) -> Result<Answer, NoAnswer> {
        if let Some(ans) = self.claim(id, Instant::now() + wait)? {
            return Ok(ans);
        }
        let mut settle = Settle {
            ledger: self.clone(),
            id: id.to_string(),
            recorded: false,
        };
        // The slot is claimed, so the disk is touched without the mutex every other id needs.
        if let Some(kept) = &self.0.kept {
            let earlier = phases::time(Phase::LedgerIo, || {
                let earlier = kept.read(id, self.0.ttl).or_else(|| {
                    kept.began_unanswered(id, self.0.ttl)
                        .then(|| unknown_landing(id))
                });
                if earlier.is_none() {
                    kept.begin(id);
                }
                earlier
            });
            if let Some(ans) = earlier {
                settle.done(&ans);
                return Ok(ans);
            }
        }
        *handed_out = true;
        let recorder = phases::current();
        let answer = within(wait, move || {
            let ans = work();
            let _tracking = recorder.map(phases::track_scoped);
            settle.record(&ans);
            ans
        });
        if answer.as_ref().is_ok_and(|a| a.rejudge) {
            let mut slots = self.slots();
            if matches!(slots.get(id), Some(Entry::Done(a, _)) if a.rejudge) {
                slots.remove(id);
            }
        }
        answer
    }
}

pub(crate) type Work = Arc<dyn Fn(Request) -> Answer + Send + Sync>;

/// What a request is served with: the ledger, the work that answers it and the deadline it keeps.
pub(crate) struct Door {
    pub(crate) ledger: Ledger,
    pub(crate) work: Work,
    pub(crate) deadlines: Deadlines,
    /// Where the prefixes a task's request read go: `(task, prefixes)`.
    pub(crate) task_reads: Option<TaskReadsSink>,
}

pub(crate) type TaskReadsSink = Arc<dyn Fn(&str, &[String]) + Send + Sync>;

/// The sink of the served store: the stored sets hold only what this process recorded.
fn live_task_reads() -> TaskReadsSink {
    static SEEN: std::sync::OnceLock<Arc<crate::task_reads::TaskReads>> =
        std::sync::OnceLock::new();
    let seen = SEEN.get_or_init(Default::default).clone();
    Arc::new(move |task, prefixes| {
        let Some(Ok(store)) = crate::control::served::configured() else {
            return;
        };
        if let Err(e) = seen.note(&store, task, prefixes) {
            eprintln!("spira-lc serve: task reads of {task} not recorded: {e}");
        }
    })
}

fn live_work() -> Work {
    Arc::new(|req| {
        let mut local = Local;
        answer(
            req,
            &mut local,
            &mut crate::bd::LiveBd,
            &crate::composed::LiveContent,
            &crate::lifecycle_run_dir,
        )
    })
}

/// Arenas glibc may give the connection threads between them: a thread per connection otherwise
/// grows an arena of its own, and what it frees stays there.
const MALLOC_ARENAS: libc::c_int = 2;

const TRIM_EVERY_MS: u64 = 1_000;

/// A thread answering a request: a connection's or a worker that outlives its deadline. The
/// memory they freed goes back to the system when the last one ends.
struct Busy;

static BUSY: AtomicUsize = AtomicUsize::new(0);

impl Busy {
    fn enter() -> Busy {
        BUSY.fetch_add(1, Ordering::SeqCst);
        Busy
    }
}

impl Drop for Busy {
    fn drop(&mut self) {
        return_freed_memory(BUSY.fetch_sub(1, Ordering::SeqCst) == 1);
    }
}

/// Gives the system the memory the request threads freed: glibc keeps it in its arenas
/// otherwise. Always when `idle`, and otherwise at most once a second.
fn return_freed_memory(idle: bool) {
    static LAST: AtomicU64 = AtomicU64::new(0);
    let now = wall_ms();
    let last = LAST.load(Ordering::Relaxed);
    if (idle || now.saturating_sub(last) >= TRIM_EVERY_MS)
        && LAST
            .compare_exchange(last, now, Ordering::Relaxed, Ordering::Relaxed)
            .is_ok()
    {
        // SAFETY: malloc_trim only returns free pages to the system.
        unsafe {
            libc::malloc_trim(0);
        }
    }
}

pub fn run(args: &[String]) -> i32 {
    // SAFETY: mallopt only sets a glibc tunable, before any thread exists.
    unsafe {
        libc::mallopt(libc::M_ARENA_MAX, MALLOC_ARENAS);
    }
    // An explicit argv[0] (the launching unit's own ExecStart) wins outright; otherwise the
    // one source of config (per Ryan 2026-10-05): $SPIRA_TOML's declared socket path, never
    // this process's own environment, and no literal fallback.
    let socket_path = match args.first().cloned() {
        Some(p) => p,
        None => match spira_config::process::cfg("SPIRA_LC_SOCKET") {
            Ok(p) => p,
            Err(e) => {
                eprintln!("spira-lc serve: {e}");
                return 2;
            }
        },
    };

    crate::disk::install(crate::disk::LogWriter::new(
        std::sync::Arc::new(ports::RealFs),
        runtime::offload::Pool::global(),
    ));
    let mut startup = Startup::begin();
    match collector_endpoint(spira_config::process::cfg) {
        Ok(endpoint) => {
            let _ = SPANS.set(spira_otel::Sink::buffered(&endpoint, "spira-lc"));
        }
        Err(e) => {
            eprintln!("spira-lc serve: {e}");
            return 2;
        }
    }

    match ledger_ttl() {
        Ok(ttl) => {
            let kept =
                crate::lifecycle_run_dir().and_then(|run| Ledger::keeping(ttl, run.join(KEPT_DIR)));
            let ledger = kept.unwrap_or_else(|e| {
                eprintln!("spira-lc serve: answers are not kept across a restart: {e}");
                Ledger::new(ttl)
            });
            let _ = LEDGER.set(ledger);
        }
        Err(e) => {
            eprintln!("spira-lc serve: {e}");
            return 2;
        }
    }

    match crate::slow::answer_limits_from(spira_config::process::cfg) {
        Ok(limits) => crate::slow::pin_limits(limits),
        Err(e) => {
            eprintln!("spira-lc serve: {e}");
            return 2;
        }
    }

    match deadlines_from(spira_config::process::cfg) {
        Ok(d) => {
            let _ = DEADLINES.set(d);
        }
        Err(e) => {
            eprintln!("spira-lc serve: {e}");
            return 2;
        }
    }

    startup.mark("config");

    // Before the store opens: this process's writes stamp in-process, and its drains run off its commits.
    crate::plan::serve_here();
    // Nobody waits on a queued push, so it outlasts the longest request deadline.
    let endpoint = spira_config::process::cfg("SPIRA_METRICS_ENDPOINT").ok();
    spira_lc::metrics_handoff::install(spira_otel::metrics::MetricsSink::new(
        endpoint.as_deref(),
        "spira-lc",
        Duration::from_secs(5),
    ));

    // This thread opens the store and runs startup's store work: its writer holds are named.
    let _holder = state_store::phases::holder_scoped("serve-main", crate::slow::SERVER_CALLER);

    // With SPIRA_LC_STORE_PATH set the control store is opened here, once, so a store that
    // cannot be opened stops the service instead of failing every request it would serve.
    let control = match crate::control::served::configured() {
        None => None,
        Some(Ok(store)) => Some(store),
        Some(Err(e)) => {
            eprintln!("spira-lc serve: the control store: {e}");
            return 2;
        }
    };

    if let Some(store) = &control {
        let req = state_store::Request::new(
            "serve/forget-unpublished-records",
            "spira-lc",
            "lc.git-fact",
        );
        match store.forget_unpublished_records(&req) {
            Ok(0) => {}
            Ok(n) => {
                eprintln!("spira-lc serve: deleted {n} unpublished record(s), which nothing reads")
            }
            Err(e) => eprintln!("spira-lc serve: the unpublished records stay: {e}"),
        }
    }

    startup.mark("control-store");

    // lc-serve is the store's only opener, so it is the one process that can ship it off-box.
    let shipping = match &control {
        None => None,
        Some(store) => {
            let shipper = crate::lifecycle_run_dir().and_then(|run| {
                match crate::durability::configured(store.contract().backend().clone(), &run) {
                    None => Ok(None),
                    Some(s) => s.map(Some),
                }
            });
            match shipper {
                Ok(None) => {
                    eprintln!("spira-lc serve: SPIRA_LC_BACKUP_URL is empty: the control store is not shipped off-box");
                    if let Err(e) = store.contract().backend().drop_outbox() {
                        eprintln!("spira-lc serve: the control store's outbox: {e}");
                        return 2;
                    }
                    None
                }
                Ok(Some(s)) => Some(s),
                Err(e) => {
                    eprintln!("spira-lc serve: the control store's shipper: {e}");
                    return 2;
                }
            }
        }
    };

    startup.mark("shipper");
    if let Some(store) = &control {
        crate::control::bridge::serve(store);
        crate::control::topic_tap::serve(store);
    }

    let stop = match stop_on_sigterm() {
        Ok(stop) => stop,
        Err(e) => {
            eprintln!("spira-lc serve: cannot make the stop signal: {e}");
            return 2;
        }
    };
    crate::settle::install();
    startup.mark("plan");
    match crate::plan::read_watermark() {
        Ok(w) => crate::plan::install_mirror(w),
        Err(e) => {
            eprintln!("spira-lc serve: planning watermark unread, bd kv is mirrored from the next stamp: {e}");
            crate::plan::install_mirror(0);
        }
    }
    startup.mark("watermark");
    if let Err(e) = crate::content_sql::check_at_startup() {
        eprintln!("spira-lc serve: content reads are refused until this is fixed: {e}");
    }
    startup.mark("content-check");
    crate::admin_writer::record_check();
    startup.mark("writer-grants");
    // A content write's guard gives each load one step of its deadline: a cold one may not fit.
    crate::composed::Content::registry(&crate::composed::LiveContent);
    if let Err(e) = crate::composed::Content::policy(&crate::composed::LiveContent) {
        eprintln!(
            "spira-lc serve: the filing policy is unloaded until a content write loads it: {e}"
        );
    }
    startup.mark("policy");
    // A request may spawn a child (`work blocked` runs `mail`) that calls back into this
    // socket; serving one connection at a time deadlocks on that.
    if crate::control::served::configured().is_none() {
        eprintln!("spira-lc serve: SPIRA_LC_STORE_PATH is unset: every lifecycle verb answers cannot-tell");
    }
    {
        if let Some(shipping) = shipping {
            let snapshotter = shipping.snapshotter.clone();
            let every = shipping.every;
            let shipping = crate::durability::serve_shipping(shipping);
            std::thread::spawn(move || {
                let _holder =
                    state_store::phases::holder_scoped("snapshot", crate::slow::SERVER_CALLER);
                loop {
                    if let Err(e) = snapshotter.step() {
                        eprintln!("spira-lc serve: snapshot: {e}");
                    }
                    std::thread::sleep(every);
                }
            });
            std::thread::spawn(move || {
                let _holder =
                    state_store::phases::holder_scoped("durability", crate::slow::SERVER_CALLER);
                let endpoint = spira_config::process::cfg("SPIRA_METRICS_ENDPOINT").ok();
                let metrics = spira_otel::metrics::MetricsSink::new(
                    endpoint.as_deref(),
                    "spira-lc",
                    Duration::from_millis(250),
                );
                loop {
                    std::thread::sleep(every);
                    crate::durability::tick(
                        &mut shipping.lock().unwrap_or_else(|p| p.into_inner()),
                        &metrics,
                    );
                }
            });
        }
        std::thread::spawn(|| {
            let endpoint = spira_config::process::cfg("SPIRA_METRICS_ENDPOINT").ok();
            let metrics = spira_otel::metrics::MetricsSink::new(
                endpoint.as_deref(),
                "spira-lc",
                Duration::from_millis(250),
            );
            let mut pushed = MetricsPushed::default();
            loop {
                std::thread::sleep(crate::slow::METRICS_EVERY);
                metrics_pass(&metrics, &mut pushed);
            }
        });
        if let Some(store) = control {
            std::thread::spawn(move || {
                let _holder = state_store::phases::holder_scoped("gc", "");
                let gc = state_store::gc::Controller::new(store.contract());
                loop {
                    std::thread::sleep(SWEEP_EVERY);
                    gc_tick(&gc, store.contract());
                }
            });
        }
        crate::slow::spawn_background(crate::slow::threads::PLAN_MIRROR, crate::plan::run_mirror);
        crate::slow::spawn_background(
            crate::slow::threads::CONTENT_COMMITTER,
            crate::content_write::run_committer,
        );
        crate::slow::spawn_background(crate::slow::threads::SETTLE, crate::settle::run);
        crate::slow::spawn_background(crate::slow::threads::SWEEP, move || loop {
            std::thread::sleep(SWEEP_EVERY);
            alarm_tick();
            match crate::control::served::configured() {
                Some(Ok(store)) => {
                    let now = crate::db::now_epoch();
                    sweep_tick(&store, now, crate::control::served::warm_window(now as u64))
                }
                Some(Err(e)) => eprintln!("spira-lc serve: mending sweep: the control store: {e}"),
                None => {}
            }
        });
    }
    let listener = match bind_socket(&socket_path) {
        Ok(l) => l,
        Err(e) => {
            eprintln!("spira-lc serve: cannot bind {socket_path}: {e}");
            return 2;
        }
    };
    startup.mark("bind");
    eprintln!("spira-lc serve: listening on {socket_path}");
    let flights = Arc::new(Flights::default());
    let (done, finished) = std::sync::mpsc::channel::<()>();
    let (running, accepting) = std::sync::mpsc::channel::<()>();
    {
        let flights = flights.clone();
        let spawned = std::thread::Builder::new()
            .name("lc-accept".into())
            .spawn(move || {
                let _ = running.send(());
                accept_then_report(stop, done, || {
                    std::thread::scope(|scope| {
                        accept_until_stopped(&listener, &socket_path, scope, stop, |stream| {
                            flights.serve(stream, |stream| handle(stream, Instant::now()))
                        })
                    });
                });
            });
        if let Err(e) = spawned {
            eprintln!("spira-lc serve: cannot start the accept thread: {e}");
            return 2;
        }
    }
    let _ = accepting.recv();
    // Ready before the ready line: a request sent on seeing the line must not be marked restart=1.
    if let Err(e) = notify_ready(std::env::var("NOTIFY_SOCKET").ok().as_deref()) {
        eprintln!("spira-lc serve: {e}");
    }
    startup.ready(SPANS.get());
    let _serving = publish_serving();
    let mut seen = None;
    let (drained, answered) = drain(&flights, stop, &finished, DRAIN_BOUND, || {
        seen = Some(Instant::now());
        end_watches(crate::control::served::configured());
    });
    let took = seen.map_or(Duration::ZERO, |at| at.elapsed());
    if let Some(spans) = SPANS.get() {
        spans.flush();
    }
    spira_lc::metrics_handoff::flush(Duration::from_secs(1));
    crate::disk::flush();
    eprintln!("{}", stopped_line(drained, took, answered, wall_ms()));
    0
}

/// Says `serve/spira-lc` on this connect and on each later one, so a broker that was down at
/// the bind is still told while the returned publisher is held.
fn publish_serving() -> Option<spira_pub::Publisher> {
    let publisher = spira_pub::Publisher::new("lc-serving")
        .inspect_err(|e| eprintln!("spira-lc serve: the start is not published: {e}"))
        .ok()?;
    // Unreadable is said as null, never withheld: the message is also what says the server restarted.
    let release = spira_config::release_env::release_root_for_process()
        .inspect_err(|e| eprintln!("spira-lc serve: the release is published as unknown: {e}"))
        .ok()
        .map(|r| r.display().to_string());
    let serving = serde_json::json!({ "release": release, "at": crate::db::now_epoch() });
    publisher.resident();
    publisher.on_connect(move |again| {
        let topic = spira_pub::topics::SERVE_LC;
        if let Err(e) = again.publish(spira_pub::Class::State, topic, &serving) {
            eprintln!("spira-lc serve: publish failed ({topic}): {e}");
        }
    });
    // A failure is already logged; the connect is asked for so a later broker is joined.
    let _ = publisher.connect();
    Some(publisher)
}

/// Wall-clock milliseconds since the epoch, for a log line's timestamp.
pub(crate) fn wall_ms() -> u64 {
    SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

pub(crate) fn startup_line(phase: &str, took: Duration, wall_ms: u64) -> String {
    format!(
        "spira-lc serve: {} start-up {phase} {} ms",
        spira_lc::sections::rfc3339(wall_ms),
        took.as_millis()
    )
}

fn log_rss(at: &str) {
    if let Some(line) = crate::slow::rss_anon_line(at) {
        eprintln!("{line}");
    }
}

fn ready_line(phases: &[(&str, Duration)], wall_ms: u64) -> String {
    let total: Duration = phases.iter().map(|(_, took)| *took).sum();
    format!(
        "spira-lc serve: {} ready after {} ms",
        spira_lc::sections::rfc3339(wall_ms),
        total.as_millis()
    )
}

/// One line per phase in order, then `ready after` the sum of them.
#[cfg(test)]
fn startup_lines(phases: &[(&str, Duration)], wall_ms: u64) -> Vec<String> {
    let mut lines: Vec<String> = phases
        .iter()
        .map(|(phase, took)| startup_line(phase, *took, wall_ms))
        .collect();
    lines.push(ready_line(phases, wall_ms));
    lines
}

/// Times each start-up phase as it ends, so the log says where a restart's seconds went.
struct Startup {
    began: SystemTime,
    mark: Instant,
    phases: Vec<(&'static str, Duration)>,
}

impl Startup {
    fn begin() -> Startup {
        crate::slow::server_starting();
        Startup {
            began: SystemTime::now(),
            mark: Instant::now(),
            phases: Vec::new(),
        }
    }

    fn mark(&mut self, phase: &'static str) {
        let took = self.mark.elapsed();
        eprintln!("{}", startup_line(phase, took, wall_ms()));
        log_rss(phase);
        self.phases.push((phase, took));
        self.mark = Instant::now();
    }

    fn ready(&self, spans: Option<&spira_otel::Sink>) {
        eprintln!("{}", ready_line(&self.phases, wall_ms()));
        let endpoint = spira_config::process::cfg("SPIRA_METRICS_ENDPOINT").ok();
        let metrics = spira_otel::metrics::MetricsSink::new(
            endpoint.as_deref(),
            "spira-lc",
            Duration::from_millis(250),
        );
        crate::slow::push_ready(
            &metrics,
            self.phases
                .iter()
                .map(|(_, d)| *d)
                .sum::<Duration>()
                .as_millis() as u64,
        );
        let Some(spans) = spans else { return };
        let us: Vec<(&str, u64)> = self
            .phases
            .iter()
            .map(|(p, d)| (*p, d.as_micros() as u64))
            .collect();
        spans.emit(&spira_otel::Call {
            method: "start-up",
            caller: "-",
            request_size: 0,
            response_size: 0,
            exit_code: 0,
            start: self.began,
            end: SystemTime::now(),
            queue_wait: Duration::ZERO,
            before_work: Duration::ZERO,
            answer_wait: Duration::ZERO,
            after_answer: Duration::ZERO,
            after_steps: &[],
            cut: false,
            answered: None,
            cut_at: None,
            phases: &us,
            commits_us: &[],
            reads: 0,
            read_max_us: 0,
            reads_ended: 0,
            reads_overran: 0,
            open_phase: None,
            content_queries: 0,
            content_query_max_us: 0,
            content_query_max_shape: "",
            task: None,
            children: 0,
            programs: &[],
            subverb: None,
            turn_tasks: None,
        });
    }
}

/// Leaves 30 s of the unit's 90 s `TimeoutStopSec` to write the refusals and exit.
pub const DRAIN_BOUND: Duration = Duration::from_secs(60);

pub(crate) fn stopped_for_restart() -> String {
    format!(
        "cannot tell: {} (drain bound {} s); it may have applied",
        spira_store::lc_call::RESTART_CUT_MESSAGE,
        DRAIN_BOUND.as_secs()
    )
}

/// What the drain needs of a request to log the one it refuses.
struct Asked {
    logged: String,
    caller: String,
    since: Instant,
}

/// One accepted connection: a clone of its stream for the drain's refusal, and whether any reply
/// has gone out. The lock makes the worker's reply and the drain's mutually exclusive.
struct Slot {
    stream: UnixStream,
    answered: std::sync::Mutex<bool>,
    asked: std::sync::Mutex<Option<Asked>>,
}

#[derive(Default)]
struct Flights {
    open: std::sync::Mutex<Vec<(u64, Arc<Slot>)>>,
    next: std::sync::atomic::AtomicU64,
}

thread_local! {
    static CURRENT: std::cell::RefCell<Option<Arc<Slot>>> = const { std::cell::RefCell::new(None) };
}

impl Flights {
    fn serve(&self, stream: UnixStream, f: impl FnOnce(UnixStream)) -> Option<Arc<Slot>> {
        struct Leave<'a>(&'a Flights, u64);
        impl Drop for Leave<'_> {
            fn drop(&mut self) {
                CURRENT.with(|c| *c.borrow_mut() = None);
                self.0.open.lock().unwrap().retain(|(i, _)| *i != self.1);
            }
        }
        let Ok(clone) = stream.try_clone() else {
            eprintln!(
                "spira-lc serve: cannot register a connection for the drain; dropped unanswered"
            );
            return None;
        };
        let slot = Arc::new(Slot {
            stream: clone,
            answered: std::sync::Mutex::new(false),
            asked: std::sync::Mutex::new(None),
        });
        let id = self.next.fetch_add(1, Ordering::SeqCst);
        self.open.lock().unwrap().push((id, slot.clone()));
        CURRENT.with(|c| *c.borrow_mut() = Some(slot.clone()));
        let _leave = Leave(self, id);
        let _busy = Busy::enter();
        f(stream);
        Some(slot)
    }

    fn len(&self) -> usize {
        self.open.lock().unwrap().len()
    }

    fn refuse_unanswered(&self) -> usize {
        let open = self.open.lock().unwrap().clone();
        let mut refused = 0;
        for (_, slot) in open {
            let mut answered = slot.answered.lock().unwrap();
            if !*answered {
                let _ = slot.stream.set_write_timeout(Some(Duration::from_secs(5)));
                let _ = write_raw(&slot.stream, 2, &stopped_for_restart(), "", false);
                *answered = true;
                refused += 1;
                if let Some(a) = &*slot.asked.lock().unwrap() {
                    crate::slow::drain_cut(&a.logged, &a.caller, a.since.elapsed());
                }
            }
        }
        refused
    }
}

pub(crate) fn stopping_line(in_flight: usize, wall_ms: u64) -> String {
    format!(
        "spira-lc serve: {} stopping: {in_flight} in flight",
        spira_lc::sections::rfc3339(wall_ms)
    )
}

pub(crate) fn stopped_line(
    drained: usize,
    took: Duration,
    answered: usize,
    wall_ms: u64,
) -> String {
    format!("spira-lc serve: {} stopped after draining {drained} in {} ms, answered {answered} at the bound", spira_lc::sections::rfc3339(wall_ms), took.as_millis())
}

/// The drain's `on_stop`: a held watch would otherwise keep the drain for its whole wait.
fn end_watches<B: state_store::Backend>(
    store: Option<Result<Arc<crate::control::store::Store<B>>, String>>,
) {
    if let Some(Ok(store)) = store {
        store.contract().close_watches();
    }
}

/// Wait for the accept loop and its connections to finish (`finished`), but for no more than
/// `bound` after the stop was seen, running `on_stop` before that wait; then answer every
/// connection still unanswered. Returns (in flight when the stop was seen, answered at the bound).
fn drain(
    flights: &Flights,
    stop: &Stop,
    finished: &std::sync::mpsc::Receiver<()>,
    bound: Duration,
    on_stop: impl FnOnce(),
) -> (usize, usize) {
    use std::sync::mpsc::RecvTimeoutError::{Disconnected, Timeout};
    while !stop.stopping() {
        // waits-on: SIGTERM or the accept thread's end; no cap, an idle server waits for ever
        if stop.wait(Idle::Drain, None, None).woken {
            break;
        }
    }
    // Woken without a stop: the accept thread ended on its own.
    if !stop.stopping() {
        return (0, 0);
    }
    crate::slow::server_stopping();
    let drained = flights.len();
    eprintln!("{}", stopping_line(drained, wall_ms()));
    on_stop();
    match finished.recv_timeout(bound) {
        Ok(()) | Err(Disconnected) => (drained, 0),
        Err(Timeout) => (drained, flights.refuse_unanswered()),
    }
}

static STOPPING: AtomicBool = AtomicBool::new(false);
static SIGTERM_STOP: std::sync::OnceLock<Stop<'static>> = std::sync::OnceLock::new();
/// `SIGTERM_STOP`'s waker as a bare descriptor, which is all the signal handler may touch.
static SIGTERM_WAKER: AtomicI32 = AtomicI32::new(-1);
const SIGTERM: i32 = 15;

/// Which idle wait is recorded for a test.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Idle {
    Accept,
    Drain,
}

/// Where a test is sent each idle wait and the timeout it is given.
#[cfg(test)]
type Waits = std::sync::Mutex<Option<mpsc::Sender<(Idle, Option<Duration>)>>>;

/// A stop a thread can block on: `flag` says whether to stop, and `wake` turns readable once a
/// byte is written to `waker` and stays so for every waiter, because nothing reads it.
struct Stop<'a> {
    flag: &'a AtomicBool,
    wake: UnixStream,
    waker: UnixStream,
    #[cfg(test)]
    waits: Waits,
}

impl<'a> Stop<'a> {
    fn new(flag: &'a AtomicBool) -> std::io::Result<Self> {
        let (wake, waker) = UnixStream::pair()?;
        // A signal handler must never block on a full buffer.
        waker.set_nonblocking(true)?;
        Ok(Stop {
            flag,
            wake,
            waker,
            #[cfg(test)]
            waits: Default::default(),
        })
    }

    fn stopping(&self) -> bool {
        self.flag.load(Ordering::SeqCst)
    }

    /// What SIGTERM does, in the same order: a waiter that is woken must find the flag set.
    #[cfg(test)]
    fn signal(&self) {
        self.flag.store(true, Ordering::SeqCst);
        wake(self.waker.as_raw_fd());
    }

    /// Blocks until the waker has been written or `also` turns readable, for at most `timeout`
    /// (`None`: no limit). A wait a signal interrupts returns with neither.
    fn wait(&self, _idle: Idle, also: Option<RawFd>, timeout: Option<Duration>) -> Ready {
        #[cfg(test)]
        if let Some(seen) = &*self.waits.lock().unwrap() {
            let _ = seen.send((_idle, timeout));
        }
        let [woken, also] = poll_readable([Some(self.wake.as_raw_fd()), also], timeout)
            .expect("spira-lc serve: poll");
        Ready { woken, also }
    }
}

struct Ready {
    woken: bool,
    also: bool,
}

/// The accept thread's body. However `accept` ends, a thread blocked on the stop is woken.
fn accept_then_report(stop: &Stop, done: mpsc::Sender<()>, accept: impl FnOnce()) {
    struct WakeAtEnd<'s, 'a>(&'s Stop<'a>);
    impl Drop for WakeAtEnd<'_, '_> {
        fn drop(&mut self) {
            wake(self.0.waker.as_raw_fd());
        }
    }
    let _end = WakeAtEnd(stop);
    accept();
    let _ = done.send(());
}

fn wake(waker: RawFd) {
    // SAFETY: write(2) of one byte from a live buffer; it is async-signal-safe.
    unsafe { libc::write(waker, [1u8].as_ptr().cast(), 1) };
}

extern "C" {
    fn signal(signum: i32, handler: extern "C" fn(i32)) -> usize;
}

extern "C" fn on_sigterm(_: i32) {
    STOPPING.store(true, Ordering::SeqCst);
    wake(SIGTERM_WAKER.load(Ordering::SeqCst));
}

/// SIGTERM stops accepting and drains instead of killing the requests this process has taken.
fn stop_on_sigterm() -> std::io::Result<&'static Stop<'static>> {
    let made = Stop::new(&STOPPING)?;
    let stop = SIGTERM_STOP.get_or_init(|| made);
    SIGTERM_WAKER.store(stop.waker.as_raw_fd(), Ordering::SeqCst);
    // SAFETY: the handler only touches atomics and calls write(2), both async-signal-safe.
    unsafe { signal(SIGTERM, on_sigterm) };
    Ok(stop)
}

/// Hands each connection to an idle worker, and starts a worker only when none is idle, so a
/// request that calls back into the socket always finds a thread to serve the callback.
struct Workers<'scope, 'env, F, R> {
    scope: &'scope std::thread::Scope<'scope, 'env>,
    serve: F,
    queue: std::sync::mpsc::Sender<UnixStream>,
    inbox: Arc<std::sync::Mutex<std::sync::mpsc::Receiver<UnixStream>>>,
    idle: Arc<AtomicUsize>,
    started: usize,
    kept: std::marker::PhantomData<fn() -> R>,
}

impl<'scope, 'env, F, R> Workers<'scope, 'env, F, R>
where
    F: Fn(UnixStream) -> R + Send + Sync + Clone + 'scope,
{
    fn new(
        scope: &'scope std::thread::Scope<'scope, 'env>,
        serve: F,
        idle: Arc<AtomicUsize>,
    ) -> Self {
        let (queue, inbox) = std::sync::mpsc::channel();
        Workers {
            scope,
            serve,
            queue,
            inbox: Arc::new(std::sync::Mutex::new(inbox)),
            idle,
            started: 0,
            kept: std::marker::PhantomData,
        }
    }

    fn dispatch(&mut self, stream: UnixStream) {
        let claimed = self
            .idle
            .try_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1))
            .is_ok();
        if claimed {
            let _ = self.queue.send(stream);
            return;
        }
        self.started += 1;
        let (serve, inbox, idle) = (self.serve.clone(), self.inbox.clone(), self.idle.clone());
        let spawned = std::thread::Builder::new()
            .name("lc-conn".into())
            .spawn_scoped(self.scope, move || {
                let mut next = stream;
                loop {
                    let held = serve(next);
                    idle.fetch_add(1, Ordering::SeqCst);
                    drop(held);
                    match inbox.lock().unwrap().recv() {
                        Ok(stream) => next = stream,
                        Err(_) => return,
                    }
                }
            });
        spawned.expect("spawn lc-conn thread");
    }
}

/// Accept on `listener` until `stopping`, serving connections on reused worker threads and
/// returning how many threads that took. On the stop the path is removed first, so a new
/// connect is refused at once; connections already queued are then accepted and served, and
/// only afterwards does the listener drop and the workers end.
fn accept_until_stopped<'scope, 'env, F, R>(
    listener: &UnixListener,
    socket_path: &str,
    scope: &'scope std::thread::Scope<'scope, 'env>,
    stop: &Stop,
    serve: F,
) -> usize
where
    F: Fn(UnixStream) -> R + Send + Sync + Clone + 'scope,
{
    accept_counting_idle(listener, socket_path, scope, stop, serve, Arc::default())
}

/// `accept_until_stopped` with the idle-worker count shared with the caller, which a test reads
/// to know a worker has finished its reply's aftermath.
fn accept_counting_idle<'scope, 'env, F, R>(
    listener: &UnixListener,
    socket_path: &str,
    scope: &'scope std::thread::Scope<'scope, 'env>,
    stop: &Stop,
    serve: F,
    idle: Arc<AtomicUsize>,
) -> usize
where
    F: Fn(UnixStream) -> R + Send + Sync + Clone + 'scope,
{
    let mut workers = Workers::new(scope, serve, idle);
    while !stop.stopping() {
        // waits-on: a connection or the stop; no cap, an idle server waits for ever
        if !stop
            .wait(Idle::Accept, Some(listener.as_raw_fd()), None)
            .also
        {
            continue;
        }
        match listener.accept() {
            Ok((stream, _)) => workers.dispatch(stream),
            Err(e) => eprintln!("spira-lc serve: accept error: {e}"),
        }
    }
    // Before the queue is taken: a connection served from here on was made to a stopping service.
    crate::slow::server_stopping();
    if let Err(e) = std::fs::remove_file(socket_path) {
        eprintln!("spira-lc serve: cannot remove {socket_path}: {e}");
    }
    if let Err(e) = listener.set_nonblocking(true) {
        eprintln!("spira-lc serve: cannot drain the queue: {e}");
        return workers.started;
    }
    loop {
        match listener.accept() {
            Ok((stream, _)) => {
                let _ = stream.set_nonblocking(false);
                workers.dispatch(stream);
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e) => {
                if e.kind() != std::io::ErrorKind::WouldBlock {
                    eprintln!("spira-lc serve: accept error: {e}");
                }
                break;
            }
        }
    }
    workers.started
}

/// One pass of the control store's GC controller; each failed step is logged under its name,
/// and a pass that finished a scan or collected anything says what it did.
fn gc_tick<B: state_store::Backend>(
    gc: &state_store::gc::Controller<B>,
    contract: &state_store::Contract<B>,
) {
    let wall_ms = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64);
    for line in gc_lines(&gc.pass(contract.now_ms()), wall_ms) {
        eprintln!("{line}");
    }
}

fn gc_lines(tick: &state_store::gc::Tick, wall_ms: u64) -> Vec<String> {
    let at = spira_lc::sections::rfc3339(wall_ms);
    let mut lines: Vec<String> = tick
        .failed
        .iter()
        .map(|f| format!("spira-lc serve: {at} control-store gc {f}"))
        .collect();
    if tick.orphans.len() + tick.expired.len() > 0 {
        lines.push(format!(
            "spira-lc serve: {at} control-store gc: {} orphans, {} expired",
            tick.orphans.len(),
            tick.expired.len()
        ));
    }
    lines
}

/// One turn of the SWEEP thread over an open store.
fn sweep_tick<B: state_store::Backend>(
    store: &crate::control::store::Store<B>,
    now: i64,
    dwell_window: Result<u64, String>,
) {
    {
        let _holder = state_store::phases::holder_scoped("mending-sweep", "");
        match store_sweep(store, now) {
            Ok(n) if n > 0 => eprintln!("spira-lc serve: {n} overdue mending rows expired"),
            Ok(_) => {}
            Err(e) => eprintln!("spira-lc serve: mending sweep: {e}"),
        }
    }
    {
        let _holder = state_store::phases::holder_scoped("dwell-warm", "");
        if let Err(e) = dwell_window.and_then(|w| warm_tick(store, now, w)) {
            eprintln!("spira-lc serve: dwell warm: {e}");
        }
    }
    let _holder = state_store::phases::holder_scoped("stay-tally", "");
    if let Err(e) = store.fold_stays(now, STAYS_REVS_PER_TICK) {
        eprintln!("spira-lc serve: stay tally: {e}");
    }
    let _holder = state_store::phases::holder_scoped("edge-tally", "");
    if let Err(e) = store.fold_edges(now, EDGES_REVS_PER_TICK) {
        eprintln!("spira-lc serve: edge tally: {e}");
    }
    let _holder = state_store::phases::holder_scoped("refusal-tally", "");
    if let Err(e) = store.fold_refusals(now, REFUSALS_REVS_PER_TICK) {
        eprintln!("spira-lc serve: refusal tally: {e}");
    }
    let _holder = state_store::phases::holder_scoped("landed-list", "");
    if let Err(e) = store.fold_landed(now, LANDED_REVS_PER_TICK) {
        eprintln!("spira-lc serve: landed list: {e}");
    }
}

/// On the store the sweep is `Expire` on overdue MENDING rows; the dolt ticks read tables
/// the store does not have, and epics are reconciled by the `reconcile-content` verb.
fn store_sweep<B: state_store::Backend>(
    store: &crate::control::store::Store<B>,
    now: i64,
) -> Result<usize, String> {
    if !store.mending_overdue(now).map_err(|e| e.to_string())? {
        return Ok(0);
    }
    let request = crate::control::served::request_id();
    let call = crate::control::state::Call {
        now,
        request: &request,
        inputs: &*crate::control::claimable::LIVE,
    };
    let argv: Vec<String> = ["mending", "sweep", "--actor", "spira-lc.sweep"]
        .iter()
        .map(|s| s.to_string())
        .collect();
    match crate::control::state::run(store, &argv, &call) {
        (0, out) => out
            .trim()
            .parse()
            .map_err(|_| format!("sweep answered {out:?}")),
        (code, out) => Err(format!("exit {code}: {out}")),
    }
}

/// One bounded step of the backward read of the audit index; each sweep takes the next.
fn warm_tick<B: state_store::Backend>(
    store: &crate::control::store::Store<B>,
    now: i64,
    window: u64,
) -> Result<(), String> {
    store
        .warm_dwell(now, window, crate::control::dwell::WARM_SCANNED)
        .map(|_| ())
        .map_err(|e| e.to_string())
}

fn alarm_tick() {
    let lines = crate::slow::latency_transitions(Instant::now());
    if lines.is_empty() {
        return;
    }
    let Some(path) = spira_config::process::cfg("SPIRA_RUN")
        .ok()
        .filter(|r| !r.is_empty())
        .map(|r| std::path::Path::new(&r).join("lc-latency.log"))
    else {
        return;
    };
    let text: String = lines.iter().map(|l| format!("{l}\n")).collect();
    crate::disk::log_line(&path, text);
}

fn handle(stream: UnixStream, accepted: Instant) {
    let door = Door {
        ledger: LEDGER
            .get()
            .expect("the ledger is set before the socket is bound")
            .clone(),
        work: live_work(),
        deadlines: DEADLINES
            .get()
            .expect("the deadlines are set before the socket is bound")
            .clone(),
        task_reads: Some(live_task_reads()),
    };
    serve_one(stream, SPANS.get(), accepted, &door);
}

pub(crate) fn serve_one(
    stream: UnixStream,
    spans: Option<&spira_otel::Sink>,
    accepted: Instant,
    door: &Door,
) {
    let started = SystemTime::now();
    let received = Instant::now();
    let mut reader = BufReader::new(stream.try_clone().expect("clone unix stream"));
    let read_at;
    let (req, size) = match read_request(&mut reader) {
        Ok(None) => return,
        Ok(Some(r)) => {
            read_at = Instant::now();
            r
        }
        Err((size, msg)) => {
            let _ = write_response(&stream, 2, &msg, "", false);
            record_unread(
                spans,
                size,
                &msg,
                started,
                Instant::now().saturating_duration_since(accepted),
            );
            return;
        }
    };
    let mut called = call_request(req, peer_of(&stream), door, received, accepted);
    called.read_at = read_at;
    if crate::slow::first_of_verb(&called.verb) {
        log_rss(&format!("after-first-{}", called.verb));
    }
    let logged = Instant::now();
    // Timed apart from the write: it takes the recorder's lock, which the worker also takes.
    let read_ended = called.read_ended();
    let checked = Instant::now();
    let (mut replied, mut counted) = (checked, checked);
    let mut answered = Duration::ZERO;
    reply_then_settle(
        &stream,
        &called.ans,
        read_ended,
        || {
            replied = Instant::now();
            answered = read_at.elapsed();
            count_answer(&called, answered);
            counted = Instant::now();
        },
        &mut |id, reason| crate::reconcile_content::settle_owed(&mut crate::bd::LiveBd, id, reason),
    );
    for (step, end) in [
        ("rss_log", logged),
        ("read_ended", checked),
        ("reply_write", replied),
        ("count_answer", counted),
        ("settle", Instant::now()),
    ] {
        called.step_ended(step, end);
    }
    record_served(spans, &called, size, started, received, answered);
}

pub(crate) fn record_unread(
    spans: Option<&spira_otel::Sink>,
    size: usize,
    msg: &str,
    started: SystemTime,
    queue_wait: Duration,
) {
    let none = state_store::phases::Snapshot::default();
    let call = spira_otel::Call {
        method: "-",
        caller: "-",
        request_size: size as u64,
        response_size: msg.len() as u64,
        exit_code: 2,
        start: started,
        end: SystemTime::now(),
        queue_wait,
        before_work: Duration::ZERO,
        answer_wait: Duration::ZERO,
        after_answer: Duration::ZERO,
        after_steps: &[],
        cut: false,
        answered: None,
        cut_at: None,
        phases: &none.phases,
        commits_us: &none.commits_us,
        reads: none.reads,
        read_max_us: none.read_max_us,
        reads_ended: none.reads_ended,
        reads_overran: none.reads_overran,
        open_phase: none.open,
        content_queries: none.content_queries,
        content_query_max_us: none.content_query_max_us,
        content_query_max_shape: &none.content_query_max_shape,
        task: None,
        children: none.children,
        programs: &none.programs,
        subverb: None,
        turn_tasks: None,
    };
    record_span(spans, &call);
}

use crate::net::bind_socket;
pub(crate) use crate::net::peer_of;
pub(crate) use ports::Peer;

#[cfg(test)]
pub(crate) fn peer_uid(stream: &UnixStream) -> Option<u32> {
    peer_of(stream).uid
}

#[cfg(test)]
fn peer_pid(stream: &UnixStream) -> Option<i32> {
    peer_of(stream).pid
}

/// One request worked: the answer and what the counters and the span are made from.
pub(crate) struct Called {
    pub(crate) ans: Answer,
    pub(crate) caller: String,
    pub(crate) verb: String,
    argv: Vec<String>,
    task: Option<String>,
    pub(crate) cut_at: Option<Duration>,
    /// The store phase open when the deadline passed; the worker runs on, so a later look differs.
    cut_open: Option<&'static str>,
    /// Every phase open then, with how long each had run: the span is written without waiting
    /// for the worker, so a step it has not ended has no other time on it.
    cut_steps: Vec<(&'static str, u64)>,
    /// Who held the store's writer at a cut that was waiting for it.
    pub(crate) cut_holder: Option<state_store::phases::WriterHold>,
    accepted: Instant,
    /// When the request had been read: where its answer time starts.
    read_at: Instant,
    /// Answered from an earlier send of the same request id: this one had no work of its own to wait for.
    resent: bool,
    worked: (Instant, Instant),
    /// Each step since the answer was in hand, with the instant it ended; a step begins where
    /// the one before it ended, the first at `worked.1`.
    after: Vec<(&'static str, Instant)>,
    began: Arc<std::sync::Mutex<Option<Instant>>>,
    recorder: Arc<state_store::phases::Recorder>,
}

impl Called {
    pub(crate) fn step_ended(&mut self, step: &'static str, at: Instant) {
        self.after.push((step, at));
    }

    pub(crate) fn read_ended(&self) -> bool {
        let ended = self.recorder.snapshot();
        self.ans.code != 0
            && self.cut_at.is_none()
            && ended.reads_ended + ended.reads_overran + ended.reads_ended_by_reset > 0
    }

    fn method(&self) -> String {
        crate::slow::method_of(&self.argv)
    }
}

/// `req` worked: who the caller is, the request's deadline and store scopes, then the work.
pub(crate) fn call_request(
    req: Request,
    peer: Peer,
    door: &Door,
    received: Instant,
    accepted: Instant,
) -> Called {
    let read_at = Instant::now();
    let caller = peer
        .pid
        .map(crate::slow::caller_of_pid)
        .unwrap_or_else(|| "-".to_string());
    let verb = req.argv.first().cloned().unwrap_or_default();
    let argv_seen = req.argv.clone();
    let task = req.task.clone();
    let recorder = Arc::new(state_store::phases::Recorder::default());
    let started_work = Arc::new(std::sync::Mutex::new(None::<Instant>));
    let mut cut_at = None;
    let mut cut_open = None;
    let mut cut_steps = Vec::new();
    let mut cut_holder = None;
    let who = caller.clone();
    let holder_verb = crate::slow::logged_of(&verb, &crate::slow::method_of(&req.argv));
    let began = Arc::clone(&started_work);
    CURRENT.with(|c| {
        if let Some(slot) = c.borrow().as_ref() {
            *slot.asked.lock().unwrap() = Some(Asked {
                logged: {
                    let method = crate::slow::method_of(&req.argv);
                    crate::slow::line_verb(
                        crate::slow::measured_of(&verb, &method),
                        &method,
                        logged_subcommand(&req.argv).as_deref(),
                    )
                },
                caller: caller.clone(),
                since: read_at,
            });
        }
    });
    let limit = request_deadline(&req.argv, &door.deadlines);
    let abandonable = only_reads(&req.argv);
    let ledgered = req.request_id.clone().filter(|_| !abandonable);
    let request_id = req.request_id.clone();
    let worker_rec = Arc::clone(&recorder);
    let finished = Arc::clone(&recorder);
    let work = Arc::clone(&door.work);
    let late = late_sink();
    let named = late_name(&holder_verb, &req.argv);
    let run = move || {
        let mut req = req;
        spend_watch_wait(&mut req.argv, received.elapsed());
        let _tracking = state_store::phases::track_scoped(worker_rec);
        let _holder = state_store::phases::holder_scoped(&holder_verb, &who);
        *began.lock().unwrap_or_else(|e| e.into_inner()) = Some(Instant::now());
        crate::slow::set_verb(&holder_verb);
        crate::slow::set_caller(&who);
        let _deadline = bind_deadline(received, limit);
        let _abandon = abandonable.then(crate::db::abandon_reads_scoped);
        let _request = crate::control::served::client_request_scoped(request_id);
        let ans = work(req);
        if state_store::phases::deadline_passed() {
            late(finished_late_line(
                &named,
                received.elapsed(),
                &finished.snapshot(),
            ));
        }
        ans
    };
    let wait = limit.saturating_sub(received.elapsed());
    let handed = Instant::now();
    let mut resent = false;
    let in_time = match ledgered {
        Some(id) => {
            let _tracking = state_store::phases::track_scoped(Arc::clone(&recorder));
            let mut handed_out = false;
            let answer = door.ledger.answer_in_time(&id, wait, &mut handed_out, run);
            resent = !handed_out;
            answer
        }
        None => within(wait, run),
    };
    let in_time =
        in_time.and_then(|ans| cut_if_given_up(ans, abandonable, received.elapsed() >= limit));
    let worked = (handed, Instant::now());
    let ans = in_time.unwrap_or_else(|lost| {
        cut_at = (lost == NoAnswer::Timeout).then_some(limit);
        if cut_at.is_some() {
            let at_cut = recorder.snapshot();
            (cut_open, cut_steps) = (at_cut.open, at_cut.open_for);
        }
        if cut_open == Some(state_store::phases::Phase::WriterWait.name()) {
            cut_holder = state_store::phases::writer_holder();
        }
        deadline_answer()
    });
    if let (true, Some(task), Some(sink)) = (
        abandonable,
        task.as_deref()
            .filter(|t| crate::task_reads::recorded(t, &verb)),
        &door.task_reads,
    ) {
        let prefixes = recorder.read_prefixes();
        if !prefixes.is_empty() {
            sink(task, &prefixes);
        }
    }
    let bookkept = if cut_at.is_some() {
        Instant::now()
    } else {
        worked.1
    };
    let after = vec![("cut_bookkeeping", bookkept)];
    Called {
        ans,
        caller,
        verb,
        argv: argv_seen,
        task,
        cut_at,
        cut_open,
        cut_holder,
        accepted,
        read_at,
        resent,
        worked,
        after,
        began: started_work,
        recorder,
        cut_steps,
    }
}

/// Whether the request writes nothing: its statements may end at its deadline, and a re-send runs
/// again rather than being answered from the ledger. Wider than `is_read`, which says what a client
/// does with a lost or cut reply.
fn only_reads(argv: &[String]) -> bool {
    spira_store::lc_call::is_read(argv)
        || argv
            .split_first()
            .is_some_and(|(verb, rest)| match verb.as_str() {
                "content" => crate::content::check(rest) == Ok(crate::content::Kind::Read),
                "plan" => crate::plan::is_read(rest),
                "requeue-orphans" => !rest.iter().any(|a| a == "--apply"),
                _ => false,
            })
}

type LateSink = Box<dyn FnOnce(String) + Send>;

fn late_sink() -> LateSink {
    #[cfg(test)]
    if let Some(tx) = LATE_LINES.with(|l| l.borrow_mut().take()) {
        return Box::new(move |line| {
            let _ = tx.send(line);
        });
    }
    Box::new(|line| eprintln!("{line}"))
}

#[cfg(test)]
thread_local! {
    static LATE_LINES: std::cell::RefCell<Option<mpsc::Sender<String>>> = const { std::cell::RefCell::new(None) };
}

/// The next request called on this thread reports finishing late here instead of on stderr.
#[cfg(test)]
pub(crate) fn capture_late_lines() -> mpsc::Receiver<String> {
    let (tx, rx) = mpsc::channel();
    LATE_LINES.with(|l| *l.borrow_mut() = Some(tx));
    rx
}

/// Whether a `content` subcommand's first operand is a bead id; any other's is a key or free text.
fn names_a_bead_first(sub: &str) -> bool {
    matches!(
        sub,
        "show"
            | "note"
            | "update"
            | "close"
            | "comments-add"
            | "label-add"
            | "label-remove"
            | "label-list"
            | "dep-add"
            | "dep-remove"
            | "dep-relate"
            | "dep-list"
            | "state"
            | "comments"
            | "comments-list"
            | "set-state"
            | "duplicate"
            | "gate-resolve"
    )
}

/// What a late request is reported as: a `content` call by its subcommand and the bead it names.
fn late_name(verb: &str, argv: &[String]) -> String {
    if argv.first().is_none_or(|v| v != "content") {
        return verb.to_string();
    }
    let Some(sub) = logged_subcommand(argv) else {
        return verb.to_string();
    };
    let words = if subverb_of(argv).is_some_and(|w| w == sub) {
        1
    } else {
        2
    };
    let id = argv
        .iter()
        .skip(1 + words)
        .find(|a| !a.starts_with('-'))
        .filter(|a| names_a_bead_first(&sub) && is_one_token(a));
    match id {
        Some(id) => format!("{verb} {sub} {id}"),
        None => format!("{verb} {sub}"),
    }
}

fn is_one_token(s: &str) -> bool {
    s.len() <= 64
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

/// The whole of a request that outlived its deadline: its span was written before it ended.
fn finished_late_line(verb: &str, took: Duration, store: &state_store::phases::Snapshot) -> String {
    let phases: Vec<String> = store
        .phases
        .iter()
        .map(|(name, us)| format!(" {name}_us={us}"))
        .collect();
    format!(
        "spira-lc serve: {verb} finished {} ms after receipt, past its deadline:{}",
        took.as_millis(),
        phases.concat()
    )
}

/// The slow-call counters for an answer that went out `answered` after its request was read.
pub(crate) fn count_answer(called: &Called, answered: Duration) {
    let method = called.method();
    let measured = crate::slow::measured_of(&called.verb, &method);
    let subcommand = logged_subcommand(&called.argv);
    let began = *called.began.lock().unwrap_or_else(|e| e.into_inner());
    // Work that has not begun leaves the whole answer time as waiting.
    let waited = (!called.resent).then(|| {
        began.map_or(answered, |b| {
            b.saturating_duration_since(called.read_at).min(answered)
        })
    });
    let ending = crate::slow::Ending {
        subcommand: subcommand.as_deref(),
        cut: called.cut_at.is_some(),
        open: called.cut_open,
        holder: called.cut_holder.clone(),
        waited,
        restart: crate::slow::restarting_at(called.read_at),
        content_unreachable: called.recorder.content_unreachable(),
    };
    crate::slow::request_done(
        measured,
        &method,
        &called.caller,
        called.task.as_deref(),
        answered,
        called.recorder.snapshot().children,
        ending,
    );
    crate::slow::sample(&method, &called.caller, answered);
}

/// Each step's microseconds, as differences of offsets from `from`, so truncation never
/// makes them add up to other than the last end's offset.
fn tiled(
    from: Instant,
    ends: impl Iterator<Item = (&'static str, Instant)>,
) -> Vec<(&'static str, u64)> {
    let mut covered = 0;
    ends.map(|(step, end)| {
        let upto = (end.saturating_duration_since(from).as_micros() as u64).max(covered);
        let took = upto - covered;
        covered = upto;
        (step, took)
    })
    .collect()
}

/// The reads and followups the answer's request made, and its span.
pub(crate) fn record_served(
    spans: Option<&spira_otel::Sink>,
    called: &Called,
    size: usize,
    started: SystemTime,
    received: Instant,
    answered: Duration,
) {
    let method = called.method();
    let measured = crate::slow::measured_of(&called.verb, &method);
    let (caller, ans) = (&called.caller, &called.ans);
    let began = *called.began.lock().unwrap_or_else(|e| e.into_inner());
    let waited = began
        .unwrap_or_else(Instant::now)
        .saturating_duration_since(called.accepted);
    let store = called.recorder.snapshot();
    crate::slow::reads_done(
        measured,
        store.reads_ended,
        store.reads_overran,
        store.reads_ended_by_reset,
    );
    crate::slow::wal_pages(
        &crate::slow::logged_of(measured, &method),
        caller,
        answered,
        store.reads_reset_ended,
        state_store::phases::wal_over_line(),
    );
    let gate_wait = store.phases.iter().find(|p| p.0 == "gate_wait");
    if let Some((_, us)) = gate_wait {
        crate::slow::gate_waited(measured, Duration::from_micros(*us));
    }
    crate::followups::request_done(
        caller,
        measured,
        store.reads_ended > 0
            || store.reads_overran > 0
            || store.reads_ended_by_reset > 0
            || gate_wait.is_some(),
        ans.code,
    );
    let (handed, returned) = called.worked;
    let turn_tasks = crate::journal::turn_tasks(&called.argv);
    let at_cut: Vec<(String, u64)> = called
        .cut_steps
        .iter()
        .map(|(name, us)| (format!("{name}_at_cut"), *us))
        .collect();
    let phases: Vec<(&str, u64)> = store
        .phases
        .iter()
        .copied()
        .chain(at_cut.iter().map(|(name, us)| (name.as_str(), *us)))
        .collect();
    let before_span = Instant::now();
    let after_steps = tiled(
        returned,
        called
            .after
            .iter()
            .copied()
            .chain([("record_prep", before_span)]),
    );
    let call = spira_otel::Call {
        method: measured,
        caller,
        request_size: size as u64,
        response_size: (ans.stdout.len() + ans.stderr.len()) as u64,
        exit_code: ans.code,
        start: started,
        end: SystemTime::now(),
        queue_wait: waited,
        before_work: handed.saturating_duration_since(received),
        answer_wait: returned.saturating_duration_since(handed),
        after_answer: before_span.saturating_duration_since(returned),
        after_steps: &after_steps,
        cut: called.cut_at.is_some(),
        answered: Some(answered),
        cut_at: called.cut_at,
        phases: &phases,
        commits_us: &store.commits_us,
        reads: store.reads,
        read_max_us: store.read_max_us,
        reads_ended: store.reads_ended,
        reads_overran: store.reads_overran,
        open_phase: if called.cut_at.is_some() {
            called.cut_open
        } else {
            store.open
        },
        content_queries: store.content_queries,
        content_query_max_us: store.content_query_max_us,
        content_query_max_shape: &store.content_query_max_shape,
        task: called.task.as_deref(),
        children: store.children,
        programs: &store.programs,
        subverb: subverb_of(&called.argv),
        turn_tasks: turn_tasks.as_deref(),
    };
    record_span(spans, &call);
}

/// One request: the argv `env::args().skip(1)` would have produced, and the bytes the CLI's
/// stdin would have held, when the client sent any.
#[derive(Debug, Clone)]
pub(crate) struct Request {
    pub argv: Vec<String>,
    pub stdin: Option<String>,
    /// The caller's guard variables (`spira_store::lc_call::GUARD_VARS`), which a content
    /// write is judged on as bdq judged it in the caller's own process.
    pub caller: std::collections::BTreeMap<String, String>,
    /// The scheduler task whose effect made the call (`{"task": ...}`); what the store counts it under.
    pub task: Option<String>,
    /// The id the client sent (`{"request_id": ...}`): a write sent twice under it is applied once.
    pub request_id: Option<String>,
}

/// Longest request body read: a readiness publication or a section spec, never a file transfer.
const MAX_BODY: u64 = 16 << 20;

/// A request's first line, parsed: what follows it on the wire is `len` bytes of stdin.
struct Head {
    argv: Vec<String>,
    len: Option<u64>,
    caller: std::collections::BTreeMap<String, String>,
    task: Option<String>,
    request_id: Option<String>,
    line_len: usize,
}

/// The refusal for a request that cannot be read, with the bytes read so far.
type Unread = (usize, String);

fn body_unread(line_len: usize, n: u64, why: &dyn std::fmt::Display) -> Unread {
    (line_len, format!("bad request: the {n}-byte body: {why}"))
}

/// The pure half of reading a request: its first line, a JSON argv array or an
/// `{"argv"[, "len"][, "caller"][, "task"][, "request_id"]}` object.
fn parse_head(line: &str) -> Result<Head, Unread> {
    let bad = |e: &dyn std::fmt::Display| (line.len(), format!("bad request: {e}"));
    let head: serde_json::Value = serde_json::from_str(line.trim()).map_err(|e| bad(&e))?;
    let (argv, len, caller, task, request_id) = match head {
        serde_json::Value::Array(_) => (head, None, Default::default(), None, None),
        serde_json::Value::Object(mut o) => {
            let len = match o.get("len") {
                None if o.contains_key("caller")
                    || o.contains_key("task")
                    || o.contains_key("request_id") =>
                {
                    None
                }
                l => Some(
                    l.and_then(serde_json::Value::as_u64)
                        .ok_or_else(|| bad(&"a request object needs a numeric len"))?,
                ),
            };
            if let Some(len) = len.filter(|&l| l > MAX_BODY) {
                return Err(bad(&format!(
                    "a {len}-byte body is over the {MAX_BODY}-byte bound"
                )));
            }
            let caller = match o.remove("caller") {
                None => Default::default(),
                Some(c) => serde_json::from_value(c).map_err(|e| bad(&format!("caller: {e}")))?,
            };
            let task = match o.remove("task") {
                None => None,
                Some(t) => Some(
                    t.as_str()
                        .ok_or_else(|| bad(&"task is a name"))?
                        .to_string(),
                ),
            };
            let request_id = match o.remove("request_id") {
                None => None,
                Some(r) => Some(
                    r.as_str()
                        .filter(|r| !r.is_empty())
                        .ok_or_else(|| bad(&"request_id is a non-empty string"))?
                        .to_string(),
                ),
            };
            (
                o.remove("argv").unwrap_or_default(),
                len,
                caller,
                task,
                request_id,
            )
        }
        _ => return Err(bad(&"a request is an argv array or an {argv, len} object")),
    };
    let argv: Vec<String> = serde_json::from_value(argv).map_err(|e| bad(&e))?;
    Ok(Head {
        argv,
        len,
        caller,
        task,
        request_id,
        line_len: line.len(),
    })
}

/// The pure half of reading a request's body: `head` and the `len` bytes that followed it.
fn finish_request(head: Head, body: Option<Vec<u8>>) -> Result<(Request, usize), Unread> {
    let Head {
        argv,
        caller,
        task,
        request_id,
        line_len,
        ..
    } = head;
    let stdin = match body {
        None => None,
        Some(b) => Some(String::from_utf8(b).map_err(|e| (line_len, format!("bad request: {e}")))?),
    };
    let size = line_len + stdin.as_ref().map_or(0, String::len);
    Ok((
        Request {
            argv,
            stdin,
            caller,
            task,
            request_id,
        },
        size,
    ))
}

/// The request on `reader`: one line (`parse_head`), then exactly `len` bytes of stdin when it
/// names one. `Ok(None)` when the client sent nothing; `Err` for a request that cannot be read.
fn read_request(reader: &mut impl BufRead) -> Result<Option<(Request, usize)>, Unread> {
    let mut line = String::new();
    if reader.read_line(&mut line).unwrap_or(0) == 0 {
        return Ok(None);
    }
    let head = parse_head(&line)?;
    let body = match head.len {
        None => None,
        Some(n) => {
            let mut body = vec![0u8; n as usize];
            std::io::Read::read_exact(reader, &mut body)
                .map_err(|e| body_unread(head.line_len, n, &e))?;
            Some(body)
        }
    };
    finish_request(head, body).map(Some)
}

/// The primitives, in this process: a composed verb's reads and events never go back out
/// through the socket.
struct Local;

impl crate::callers::Machine for Local {
    fn call(&mut self, args: &[String]) -> (i32, String) {
        crate::dispatch(args)
    }
}

/// `work` reads its text from a trailing `--stdin <body>` pair that sits before `--actor`
/// (`work::split_reserved`); a request already carrying one is left alone.
fn with_stdin_trailer(mut argv: Vec<String>, body: String) -> Vec<String> {
    let at = if argv.len() >= 2 && argv[argv.len() - 2] == "--actor" {
        argv.len() - 2
    } else {
        argv.len()
    };
    if at >= 2 && argv[at - 2] == "--stdin" {
        return argv;
    }
    argv.splice(at..at, ["--stdin".to_string(), body]);
    argv
}

/// The answer to one request. A composed verb (composed.rs) runs here with its bd half; any
/// other verb is a primitive, its stdin body carried inline exactly as the CLI carries it. A
/// verb neither serves is the primitives' own refusal — nothing falls through to a CLI.
pub(crate) fn answer(
    req: Request,
    m: &mut dyn crate::callers::Machine,
    bd: &mut dyn crate::callers::Bd,
    content: &dyn crate::composed::Content,
    run_dir: &dyn Fn() -> Result<std::path::PathBuf, String>,
) -> Answer {
    let Request {
        argv,
        stdin,
        caller,
        ..
    } = req;
    if !argv.first().is_some_and(|v| crate::composed::is_served(v)) {
        let argv = match stdin {
            Some(body) if argv.first().is_some_and(|v| v == "work") => {
                with_stdin_trailer(argv, body)
            }
            Some(body) => crate::cutover::inline_payload_from(argv, &mut body.as_bytes()),
            None => argv,
        };
        let (code, out) = m.call(&argv);
        return Answer::out(code, out);
    }
    let mut body = stdin;
    let mut read_stdin = move || body.take().ok_or_else(|| "nothing was sent".to_string());
    let now = crate::db::now_epoch();
    let ports = crate::composed::Ports {
        m,
        bd,
        content,
        stdin: &mut read_stdin,
        run_dir,
        now,
        caller: &caller,
    };
    let mut ans = crate::composed::run(&argv, ports);
    let id = argv.get(1).map(String::as_str).unwrap_or("");
    if let Some(e) = crate::composed::write_cert_log(id, &ans, run_dir(), now) {
        ans.stderr.push_str(&format!("{e}\n"));
    }
    ans
}

/// The reply goes out first, then `answered` runs; the owed store closes are queued to the settler, or settled here when none is installed.
fn reply_then_settle(
    stream: &UnixStream,
    ans: &Answer,
    read_ended: bool,
    answered: impl FnOnce(),
    settle: &mut dyn FnMut(&str, &str) -> Result<(), String>,
) {
    let _ = write_response(stream, ans.code, &ans.stdout, &ans.stderr, read_ended);
    answered();
    if !crate::settle::owe_closes(&ans.owed) {
        crate::callers::settle_owed_with(&ans.owed, settle);
    }
}

/// `argv[1]` when it is a plain lowercase word, so bead ids and free text are never emitted.
fn subverb_of(argv: &[String]) -> Option<&str> {
    // `work`'s second word is the bound bead; its lane verb follows.
    let at = if argv.first().is_some_and(|v| v == "work") {
        2
    } else {
        1
    };
    let word = argv.get(at)?;
    let mut chars = word.chars();
    let plain = chars.next().is_some_and(|c| c.is_ascii_lowercase())
        && word.len() <= 32
        && chars.all(|c| c.is_ascii_lowercase() || c == '-');
    plain.then_some(word.as_str())
}

/// Which `content` or `journal` call `argv` is: its subcommand, with the second word where a
/// `content` first word only names a group. Only words from the fixed list join it, so a bead id
/// or a key never does.
fn logged_subcommand(argv: &[String]) -> Option<String> {
    match argv.first().map(String::as_str) {
        Some("journal") => return subverb_of(argv).map(str::to_string),
        Some("content") => {}
        _ => return None,
    }
    let sub = subverb_of(argv)?;
    let grouped = crate::content_write::names_a_group(sub);
    let second = argv.get(2).map(String::as_str).filter(|w| {
        grouped
            && matches!(
                *w,
                "add"
                    | "check"
                    | "clear"
                    | "get"
                    | "list"
                    | "relate"
                    | "remove"
                    | "resolve"
                    | "set"
            )
    });
    Some(match second {
        Some(second) => format!("{sub}-{second}"),
        None => sub.to_string(),
    })
}

fn record_span(spans: Option<&spira_otel::Sink>, call: &spira_otel::Call) {
    if let Some(sink) = spans {
        sink.emit(call);
    }
}

// batch-job: just under the 310 s the `work` client waits for a tool-running verb.
pub const TOOL_DEADLINE: Duration = Duration::from_secs(305);

/// The request's deadline: the configured default, for every store call but a `watch`, which keeps its own hold. `work`'s lane verbs are
/// batch jobs this service brokers, not calls: they run a harness tool (groomer sweep, bead
/// filing, mail) for the dwarf, and keep the bound they had.
pub(crate) fn request_deadline(argv: &[String], deadlines: &Deadlines) -> Duration {
    match argv.first().map(String::as_str) {
        // batch-job: a work verb that runs a brokered tool waits the client's tool bound less a margin.
        // A recorded verb is a plain store write; the program it names runs in the scheduler.
        Some("work") if argv.get(2).is_some_and(|v| crate::work::exec_verb(v)) => {
            crate::db::QUERY_DEADLINE
        }
        Some("work") if argv.get(2).is_some_and(|v| crate::work::brokers_tool(v)) => TOOL_DEADLINE,
        Some("work") => crate::db::QUERY_DEADLINE,
        // batch-job: a watch holds as long as its caller asked, so the cutoff is that hold plus a margin, not the request default.
        Some("watch") => {
            let hold = crate::flag(argv, "--wait-ms")
                .and_then(|v| v.parse::<u64>().ok())
                .map_or(state_store::MAX_WATCH_WAIT_MS, |ms| {
                    ms.min(state_store::MAX_WATCH_WAIT_MS)
                });
            Duration::from_millis(hold) + deadlines.watch_margin
        }
        // batch-job: a repair sweep over every row, bounded at the query deadline like census's.
        Some(v) if crate::composed::SWEEPS.contains(&v) => crate::db::QUERY_DEADLINE,
        _ => deadlines.default,
    }
}

/// A watch's hold ends at receipt plus its `--wait-ms`, so work taken up late is handed what is left.
fn spend_watch_wait(argv: &mut Vec<String>, spent: Duration) {
    if argv.first().is_none_or(|v| v != "watch") {
        return;
    }
    let at = argv.iter().position(|a| a == "--wait-ms");
    let asked = match at {
        Some(i) => argv.get(i + 1).and_then(|v| v.parse().ok()),
        None => Some(state_store::MAX_WATCH_WAIT_MS),
    };
    // A wait the store refuses is left for it to refuse.
    let Some(asked) = asked.filter(|ms| *ms <= state_store::MAX_WATCH_WAIT_MS) else {
        return;
    };
    let left = Duration::from_millis(asked)
        .saturating_sub(spent)
        .as_millis()
        .to_string();
    match at {
        Some(i) => argv[i + 1] = left,
        None => argv.extend(["--wait-ms".to_string(), left]),
    }
}

/// A read that answered cannot-tell once its deadline had passed gave up at it, racing the cut:
/// answered as the cut, so the client retries it as one.
fn cut_if_given_up(ans: Answer, read: bool, deadline_passed: bool) -> Result<Answer, NoAnswer> {
    if read && deadline_passed && ans.code == crate::CANNOT_TELL {
        Err(NoAnswer::Timeout)
    } else {
        Ok(ans)
    }
}

/// Binds the worker thread to the request deadline: the control store refuses a write begun past it.
fn bind_deadline(received: Instant, limit: Duration) -> state_store::phases::DeadlineScope {
    state_store::phases::deadline_scoped(received + limit)
}

/// Why there is no answer: `Timeout` is the deadline passing, `Disconnected` the work ending without one.
use std::sync::mpsc::RecvTimeoutError as NoAnswer;

/// `f`'s answer, or why there is none by `deadline`; abandoned work finishes unobserved.
fn within<T: Send + 'static>(
    deadline: Duration,
    f: impl FnOnce() -> T + Send + 'static,
) -> Result<T, NoAnswer> {
    let (tx, rx) = mpsc::channel();
    RUNNERS.run(Box::new(move || {
        let answer = f();
        Box::new(move || {
            let _ = tx.send(answer);
        })
    }));
    #[cfg(test)]
    if let Some(hold) = DEADLINE_HOLD.with(|h| h.borrow_mut().take()) {
        hold();
    }
    rx.recv_timeout(deadline)
}

#[cfg(test)]
thread_local! {
    /// Run once by the next [`within`] on this thread after the work is handed out and before its
    /// deadline starts, so a test can cut the work at a point it reached rather than racing the clock.
    pub(crate) static DEADLINE_HOLD: std::cell::RefCell<Option<Box<dyn FnOnce()>>> = const { std::cell::RefCell::new(None) };
}

/// Runs the work and returns the delivery of its answer, which the runner makes only once it is idle again.
type Job = Box<dyn FnOnce() -> Box<dyn FnOnce()> + Send + 'static>;

/// Process-wide threads that run request work: a job takes an idle runner, and a runner starts
/// only when none is idle, so one still finishing abandoned work is never waited for.
struct Runners {
    queue: std::sync::mpsc::Sender<Job>,
    inbox: Arc<std::sync::Mutex<std::sync::mpsc::Receiver<Job>>>,
    idle: Arc<AtomicUsize>,
}

static RUNNERS: std::sync::LazyLock<Runners> = std::sync::LazyLock::new(|| {
    let (queue, inbox) = std::sync::mpsc::channel();
    Runners {
        queue,
        inbox: Arc::new(std::sync::Mutex::new(inbox)),
        idle: Arc::new(AtomicUsize::new(0)),
    }
});

impl Runners {
    fn run(&self, job: Job) {
        if self
            .idle
            .try_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1))
            .is_ok()
        {
            let _ = self.queue.send(job);
            return;
        }
        let (inbox, idle) = (self.inbox.clone(), self.idle.clone());
        let started = std::thread::Builder::new()
            .name("lc-run".into())
            .spawn(move || {
                let mut next = job;
                loop {
                    let delivery = {
                        let _busy = Busy::enter();
                        std::panic::catch_unwind(std::panic::AssertUnwindSafe(next))
                    };
                    idle.fetch_add(1, Ordering::SeqCst);
                    if let Ok(deliver) = delivery {
                        deliver();
                    }
                    match inbox.lock().unwrap().recv() {
                        Ok(job) => next = job,
                        Err(_) => return,
                    }
                }
            });
        started.expect("spawn lc-run thread");
    }
}

/// A header line, then the stdout bytes; a non-empty stderr follows them, its length in the
/// header's `err_len` (a client that predates it reads `len` bytes and stops).
fn write_response(
    stream: &UnixStream,
    exit_code: i32,
    stdout: &str,
    stderr: &str,
    read_ended: bool,
) -> std::io::Result<()> {
    match CURRENT.with(|c| c.borrow().clone()) {
        None => write_raw(stream, exit_code, stdout, stderr, read_ended),
        Some(slot) => {
            let mut answered = slot.answered.lock().unwrap();
            if *answered {
                return Ok(());
            }
            *answered = true;
            write_raw(stream, exit_code, stdout, stderr, read_ended)
        }
    }
}

/// The bytes of one answer: the header line, then stdout, then stderr.
fn encode_response(exit_code: i32, stdout: &str, stderr: &str, read_ended: bool) -> Vec<u8> {
    let mut buf = Vec::with_capacity(stdout.len() + stderr.len() + 64);
    let mut head = serde_json::json!({"exit_code": exit_code, "len": stdout.len()});
    if !stderr.is_empty() {
        head["err_len"] = stderr.len().into();
    }
    if read_ended {
        head["read_ended"] = true.into();
    }
    buf.extend_from_slice(format!("{head}\n").as_bytes());
    buf.extend_from_slice(stdout.as_bytes());
    buf.extend_from_slice(stderr.as_bytes());
    buf
}

fn write_raw(
    mut stream: &UnixStream,
    exit_code: i32,
    stdout: &str,
    stderr: &str,
    read_ended: bool,
) -> std::io::Result<()> {
    stream.write_all(&encode_response(exit_code, stdout, stderr, read_ended))
}

/// sd_notify `READY=1` to `$NOTIFY_SOCKET` (`@` prefix: abstract namespace); nothing when unset.
/// Either way the start is over here.
pub fn notify_ready(socket: Option<&str>) -> Result<(), String> {
    crate::slow::server_ready();
    use std::os::linux::net::SocketAddrExt;
    use std::os::unix::net::{SocketAddr, UnixDatagram};
    let Some(s) = socket.filter(|s| !s.is_empty()) else {
        return Ok(());
    };
    let fail = |e: std::io::Error| format!("cannot tell systemd READY=1 at {s}: {e}");
    let addr = match s.strip_prefix('@') {
        Some(name) => SocketAddr::from_abstract_name(name.as_bytes()),
        None => SocketAddr::from_pathname(s),
    }
    .map_err(fail)?;
    UnixDatagram::unbound()
        .and_then(|d| d.send_to_addr(b"READY=1", &addr))
        .map(|_| ())
        .map_err(fail)
}

#[cfg(test)]
mod tests;
