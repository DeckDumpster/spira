//! The control store at `SPIRA_LC_STORE_PATH`, opened once per process on first use and held
//! for the process's life: its opener is exclusive, so in practice lc-serve holds it and any
//! other opener answers "cannot tell". Every lifecycle verb is served from it; with the key
//! unset they answer "cannot tell" rather than fall back to a store that no longer exists.

use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use runtime::ports::Clock;
use state_store::{Config, Contract, MonotonicClock, Ports};
use state_store_sqlite::{Options, SqliteBackend, WriterHoldReport};

use super::store::Store;
use super::{claimable, dwell, readiness, sections, state, verbs};
use crate::{CANNOT_TELL, REFUSED};

/// A failed open is not kept, so the next call tries again.
static OPENED: Mutex<Option<Arc<Store<Served>>>> = Mutex::new(None);

/// The store path the config declares: `None` while the key is unset or the config is
/// unreadable, so the dolt path answers and reports its own config error.
fn store_path() -> Option<Result<String, String>> {
    let path = spira_config::process::cfg("SPIRA_LC_STORE_PATH")
        .ok()
        .filter(|p| !p.is_empty())?;
    Some(confined(&path).map(|()| path))
}

fn confined(path: &str) -> Result<(), String> {
    let instance = spira_config::process::cfg("SPIRA_INSTANCE")?;
    let workspaces = spira_config::process::cfg("SPIRA_WORKSPACES")?;
    spira_config::containment::check_path(&instance, &workspaces, "SPIRA_LC_STORE_PATH", path)
}

/// The shortest lock the contract grants, and so the shortest claim: `SPIRA_LC_LOCK_TTL_MIN_MS`.
fn lock_floor_ms() -> Result<u64, String> {
    match spira_config::process::cfg_parse::<u64>("SPIRA_LC_LOCK_TTL_MIN_MS")? {
        0 => Err("SPIRA_LC_LOCK_TTL_MIN_MS must be at least 1".into()),
        n => Ok(n),
    }
}

/// The longest one read may hold before the store ends it: `SPIRA_LC_MAX_READ_MS`.
fn max_read_ms() -> Result<u64, String> {
    nonzero_read_limit(spira_config::process::cfg_parse::<u64>(
        "SPIRA_LC_MAX_READ_MS",
    )?)
}

fn nonzero_read_limit(ms: u64) -> Result<u64, String> {
    match ms {
        0 => Err("SPIRA_LC_MAX_READ_MS must be at least 1".into()),
        n => Ok(n),
    }
}

/// Why the configured store did not open.
pub(crate) enum Unopened {
    /// The declared path was refused before anything was opened.
    Path(String),
    Store(String),
}

type Open = dyn Fn() -> Option<Result<Arc<Store<Served>>, Unopened>> + Send + Sync;

/// What a verb is handed: the control store and the clock it reads. A verb reaches neither any
/// other way.
#[derive(Clone)]
pub(crate) struct Host {
    open: Arc<Open>,
    declared: Arc<dyn Fn() -> bool + Send + Sync>,
    pub clock: Arc<dyn Clock>,
}

impl Host {
    /// A host with no control store: every verb that needs one says it is not configured.
    pub fn unconfigured(clock: Arc<dyn Clock>) -> Host {
        Host {
            open: Arc::new(|| None),
            declared: Arc::new(|| false),
            clock,
        }
    }

    /// A host on a store the caller has already opened.
    #[cfg(test)]
    pub fn on(store: Arc<Store<Served>>, clock: Arc<dyn Clock>) -> Host {
        Host {
            open: Arc::new(move || Some(Ok(Arc::clone(&store)))),
            declared: Arc::new(|| true),
            clock,
        }
    }

    /// Whether there is a store to ask for; nothing is opened to say so.
    pub fn declared(&self) -> bool {
        (self.declared)()
    }

    /// The store, opened on first use; `None` where none is configured.
    pub fn opened(&self) -> Option<Result<Arc<Store<Served>>, Unopened>> {
        (self.open)()
    }

    /// [`opened`](Self::opened) with the reason as text.
    pub fn configured(&self) -> Option<Result<Arc<Store<Served>>, String>> {
        self.opened()
            .map(|r| r.map_err(|(Unopened::Path(e) | Unopened::Store(e))| e))
    }

    /// The store, or the reason a verb that needs it cannot be answered.
    pub fn store(&self) -> Result<Arc<Store<Served>>, String> {
        match self.configured() {
            Some(r) => r.map_err(|e| format!("the control store: {e}")),
            None => Err(
                "the control store is not configured: SPIRA_LC_STORE_PATH is unset or unreadable"
                    .into(),
            ),
        }
    }

    /// The clock's time in whole epoch seconds.
    pub fn now(&self) -> i64 {
        epoch(&*self.clock)
    }

    /// The planning watermark the store's read model holds, or `None` without one.
    pub fn watermark(&self) -> Option<u64> {
        let store = self.configured()?.ok()?;
        crate::plan::current_watermark(&store)
    }
}

pub(crate) fn epoch(clock: &dyn Clock) -> i64 {
    (clock.now_ms() / 1_000) as i64
}

/// The production host: this process's one store and its time.
pub(crate) fn process() -> Host {
    Host {
        open: Arc::new(slot),
        declared: Arc::new(|| store_path().is_some()),
        clock: Arc::new(Wall),
    }
}

/// The wall clock events are stamped on: the whole second pinned with the rest of the process by
/// `SPIRA_NOW`, so a lease reads back as the second it was asked for. A lock's life is judged on
/// the store's monotonic clock (`lock_clock`), not on this one.
pub(crate) struct Wall;

impl Clock for Wall {
    fn now_ms(&self) -> u64 {
        spira_config::vtime::now_epoch().saturating_mul(1_000)
    }
}

/// The clock a lock's life is judged on. With `SPIRA_LC_LOCK_CLOCK_FILE` empty it is the elapsed
/// real time since the process started; with a path it is the milliseconds that file holds
/// (0 until it exists; a garbled or unreadable file panics rather than freeze the locks), which a test rewrites to move every lock's life.
pub(crate) fn lock_clock(file: &str) -> Arc<dyn Clock> {
    if file.is_empty() {
        Arc::new(MonotonicClock::new())
    } else {
        Arc::new(FileClock(std::path::PathBuf::from(file)))
    }
}

struct FileClock(std::path::PathBuf);

impl Clock for FileClock {
    fn now_ms(&self) -> u64 {
        match std::fs::read_to_string(&self.0) {
            Ok(t) => t
                .trim()
                .parse()
                .unwrap_or_else(|e| panic!("lock clock file {}: {t:?}: {e}", self.0.display())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => 0,
            Err(e) => panic!("lock clock file {}: {e}", self.0.display()),
        }
    }
}

fn ports_for(edge: &StoreEdge) -> Ports {
    Ports {
        mono: lock_clock(&edge.lock_clock_file),
        wall: Arc::new(Wall),
        watch_slice: None,
        watch_page: state_store::WATCH_PAGE,
    }
}

/// The store as this process opens it: SQLite alone, every read served from it.
pub type Served = SqliteBackend;

/// Reader connections on the main file. With the backend's default of four, requests were
/// measured waiting 1.7 to 2.5 s of a 3 s deadline for a reader (`spira.phase.reader_wait_us`)
/// while the server ran ten or more request threads; a WAL reader costs a file handle and its
/// page cache, so there is one for each thread that can ask.
pub(crate) const READERS: usize = 16;

fn backend_at(path: &str, opts: Options) -> Result<Served, String> {
    // Opening creates a missing file, which would answer every read as an empty store.
    if !Path::new(path).is_file() {
        return Err(format!("no control store at {path}"));
    }
    let began = std::time::Instant::now();
    let backend = SqliteBackend::open(Path::new(path), opts).map_err(|e| format!("{path}: {e}"))?;
    eprintln!(
        "{}",
        crate::serve::startup_line("open-sqlite", began.elapsed(), crate::serve::wall_ms())
    );
    Ok(backend)
}

/// `serving` is lc-serve, which outlives its commits and so drains off them; any other opener
/// may exit as soon as it has committed.
fn served_options(
    serving: bool,
    history_bytes: usize,
    wal_line_bytes: u64,
    max_read_ms: u64,
    metrics: Option<spira_otel::metrics::MetricsSink>,
) -> Result<Options, String> {
    served_options_over(
        serving,
        history_bytes,
        wal_line_bytes,
        max_read_ms,
        metrics,
        crate::slow::threshold_from(spira_config::process::cfg("SPIRA_SLOW_QUERY_MS"))?,
    )
}

fn served_options_over(
    serving: bool,
    history_bytes: usize,
    wal_line_bytes: u64,
    max_read_ms: u64,
    metrics: Option<spira_otel::metrics::MetricsSink>,
    over: std::time::Duration,
) -> Result<Options, String> {
    let writer_holds = Some(WriterHoldReport {
        over,
        report: Arc::new(crate::slow::writer_hold),
    });
    Ok(Options {
        history_bytes,
        wal_line_bytes,
        max_read_ms,
        wall: Arc::new(Wall),
        metrics,
        readers: READERS,
        drain_on_own_thread: serving,
        writer_holds,
        ..Options::default()
    })
}

/// Everything opening the control store reads outside the file itself, resolved by the caller.
#[derive(Clone)]
pub(crate) struct StoreEdge {
    pub path: String,
    pub history_bytes: usize,
    pub wal_line_bytes: u64,
    pub change_values: bool,
    pub max_read_ms: u64,
    pub slow_query: std::time::Duration,
    pub lock_floor_ms: u64,
    pub lock_clock_file: String,
    pub logs_url: String,
    pub metrics_endpoint: Option<String>,
    pub serving: bool,
    pub run_dir: Result<std::path::PathBuf, String>,
}

impl StoreEdge {
    pub(crate) fn from_process(path: &str, serving: bool) -> Result<StoreEdge, String> {
        let cfg = spira_config::process::cfg;
        Ok(StoreEdge {
            path: path.to_string(),
            history_bytes: spira_config::process::cfg_parse::<usize>(
                "SPIRA_LC_HISTORY_RING_BYTES",
            )?,
            wal_line_bytes: spira_config::process::cfg_parse::<u64>("SPIRA_LC_WAL_LINE_BYTES")?,
            change_values: spira_config::process::cfg_parse::<crate::control::served::Switch>(
                "SPIRA_LC_CHANGE_VALUES",
            )?
            .0,
            max_read_ms: max_read_ms()?,
            metrics_endpoint: cfg("SPIRA_METRICS_ENDPOINT").ok(),
            slow_query: crate::slow::threshold_from(cfg("SPIRA_SLOW_QUERY_MS"))?,
            lock_floor_ms: lock_floor_ms()?,
            lock_clock_file: cfg("SPIRA_LC_LOCK_CLOCK_FILE")?,
            logs_url: cfg("SPIRA_VICTORIALOGS_URL").map_err(|e| e.to_string())?,
            serving,
            run_dir: crate::lifecycle_run_dir(),
        })
    }
}

/// The store the config declares, resolved to its edges: `None` while the key is unset.
pub(crate) fn configured_edge(serving: bool) -> Option<Result<StoreEdge, String>> {
    Some(store_path()?.and_then(|p| StoreEdge::from_process(&p, serving)))
}

pub(crate) struct Switch(bool);

impl std::str::FromStr for Switch {
    type Err = String;
    fn from_str(v: &str) -> Result<Self, String> {
        match v.trim() {
            "1" | "true" => Ok(Switch(true)),
            "0" | "false" => Ok(Switch(false)),
            o => Err(format!("{o:?} is not a boolean")),
        }
    }
}

fn open(path: &str) -> Result<Store<Served>, String> {
    open_with(&StoreEdge::from_process(path, crate::plan::serving())?)
}

fn open_with(edge: &StoreEdge) -> Result<Store<Served>, String> {
    let sink = spira_otel::metrics::MetricsSink::new(
        edge.metrics_endpoint.as_deref(),
        "spira-lc",
        std::time::Duration::from_millis(250),
    );
    let metrics = Some(sink.clone());
    let backend = backend_at(
        &edge.path,
        served_options_over(
            edge.serving,
            edge.history_bytes,
            edge.wal_line_bytes,
            edge.max_read_ms,
            metrics,
            edge.slow_query,
        )?,
    )?;
    let floor = edge.lock_floor_ms;
    let ports = ports_for(edge);
    let contract = Contract::open(
        backend,
        ports,
        Config {
            min_lock_ttl_ms: floor,
        },
    )
    .map_err(|e| format!("{}: {e}", edge.path))?;
    if edge.logs_url.trim().is_empty() {
        return Err("SPIRA_VICTORIALOGS_URL is empty: every transition is shipped there and there is no fallback".into());
    }
    Ok(Store::new(contract, floor)
        .with_change_values(edge.change_values)
        .with_shipper(spira_otel::vlogs::Shipper::start(&edge.logs_url))
        .with_metrics(sink)
        .with_refs(Arc::new(crate::bd::external_ref_of)))
}

/// Opens the store at `edge` once and holds it as the process's control store.
pub(crate) fn install(edge: &StoreEdge) -> Result<Arc<Store<Served>>, String> {
    let mut slot = OPENED.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(s) = slot.as_ref() {
        return Ok(Arc::clone(s));
    }
    let s = Arc::new(open_with(edge)?);
    *slot = Some(Arc::clone(&s));
    prime_dwell(Arc::clone(&s), edge.run_dir.clone());
    Ok(s)
}

fn run_dir(run: std::path::PathBuf) -> &'static sections::lifecycle::RunDir {
    static RUN_DIR: std::sync::OnceLock<sections::lifecycle::RunDir> = std::sync::OnceLock::new();
    RUN_DIR.get_or_init(|| sections::lifecycle::RunDir::new(run))
}

fn opened(path: &str) -> Result<Arc<Store<Served>>, String> {
    if let Some(s) = OPENED.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
        return Ok(Arc::clone(s));
    }
    install(&StoreEdge::from_process(path, crate::plan::serving())?)
}

/// The window the audit index is warmed to, widened by the run directory's lifecycle lookback.
pub fn warm_window(run: Result<std::path::PathBuf, String>, now: u64) -> Result<u64, String> {
    dwell::warm_window_s(
        run.map(|p| run_dir(p) as &dyn sections::lifecycle::Outside),
        now,
    )
}

/// Reads the audit index back to the widest window its callers ask, off the caller's thread.
fn prime_dwell(s: Arc<Store<Served>>, run: Result<std::path::PathBuf, String>) {
    std::thread::spawn(move || {
        let _holder = state_store::phases::holder_scoped("dwell-prime", crate::slow::SERVER_CALLER);
        let now = || epoch(&Wall);
        let window = match warm_window(run, now() as u64) {
            Ok(w) => w,
            Err(e) => return eprintln!("spira-lc serve: dwell prime: {e}"),
        };
        match s.prime_dwell(now, window, dwell::WARM_SCANNED) {
            Ok(read) => {
                let complete = s
                    .warm_dwell(now(), window, 0)
                    .map(|(c, _)| c)
                    .unwrap_or(false);
                eprintln!("spira-lc serve: dwell prime: read {read} keys, complete={complete}")
            }
            Err(e) => eprintln!("spira-lc serve: dwell prime: {e}"),
        }
    });
}

/// The store the config declares, opened: `None` while the key is unset.
fn slot() -> Option<Result<Arc<Store<Served>>, Unopened>> {
    if let Some(s) = OPENED.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
        return Some(Ok(Arc::clone(s)));
    }
    Some(match store_path()? {
        Ok(p) => opened(&p).map_err(Unopened::Store),
        Err(e) => Err(Unopened::Path(e)),
    })
}

/// `admin-create-store`: a new, empty control store at `SPIRA_LC_STORE_PATH`, which no verb
/// creates on open (an absent store opened empty would answer every read as nothing there).
/// Refused on an empty key, a path outside the instance's workspaces, or a file already there.
pub fn create_store() -> (i32, String) {
    let refuse = |why: String| (REFUSED, format!("admin-create-store: {why}"));
    let path = match spira_config::process::cfg("SPIRA_LC_STORE_PATH") {
        Err(e) => return (CANNOT_TELL, format!("cannot tell: admin-create-store: {e}")),
        Ok(p) if p.is_empty() => {
            return refuse("SPIRA_LC_STORE_PATH is empty: there is no store to create".into())
        }
        Ok(p) => p,
    };
    if let Err(e) = confined(&path) {
        return refuse(e);
    }
    let floor = match lock_floor_ms() {
        Ok(f) => f,
        Err(e) => return (CANNOT_TELL, format!("cannot tell: admin-create-store: {e}")),
    };
    // create_new claims the path atomically, so two creators cannot both believe they made it.
    match std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path)
    {
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
            return refuse(format!("{path} already exists"))
        }
        Err(e) => {
            return (
                CANNOT_TELL,
                format!("cannot tell: admin-create-store: {path}: {e}"),
            )
        }
        Ok(_) => {}
    }
    match open(&path) {
        Ok(_) => (
            0,
            format!("admin-create-store: created {path} (locks of at least {floor} ms)"),
        ),
        Err(e) => {
            let _ = std::fs::remove_file(&path);
            (CANNOT_TELL, format!("cannot tell: admin-create-store: {e}"))
        }
    }
}

thread_local! {
    static CLIENT_REQUEST: std::cell::RefCell<Option<(String, u32)>> = const { std::cell::RefCell::new(None) };
}

/// Binds the id the client sent to this thread's calls until dropped.
pub(crate) struct ClientRequest(Option<(String, u32)>);

pub(crate) fn client_request_scoped(id: Option<String>) -> ClientRequest {
    ClientRequest(CLIENT_REQUEST.with(|c| c.replace(id.map(|i| (i, 0)))))
}

impl Drop for ClientRequest {
    fn drop(&mut self) {
        CLIENT_REQUEST.with(|c| *c.borrow_mut() = self.0.take());
    }
}

/// The id for the next store txn of this call: the client's own for the first, `<id>#<n>` for
/// each further one (a composed verb makes several, and the store dedupes on the id alone),
/// else a minted one.
pub(crate) fn call_request_id() -> String {
    let sent = CLIENT_REQUEST.with(|c| {
        c.borrow_mut().as_mut().map(|(id, n)| {
            *n += 1;
            if *n == 1 {
                id.clone()
            } else {
                format!("{id}#{n}")
            }
        })
    });
    sent.unwrap_or_else(request_id)
}

/// A request id no other call in any process mints: each call, a retry included, is its own
/// request, so a request that lost its race is never answered again as if it had not.
pub(crate) fn request_id() -> String {
    static N: AtomicU64 = AtomicU64::new(0);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    format!(
        "lc/{}/{nanos}/{}",
        std::process::id(),
        N.fetch_add(1, Ordering::Relaxed)
    )
}

/// The control plane's planning watermark, `planning/watermark {seq}`: `None` while no control
/// store is configured, `Ok(None)` while nothing is stamped.
pub(crate) fn planning_watermark(host: &Host) -> Option<Result<Option<u64>, String>> {
    let store = match host.configured()? {
        Ok(s) => s,
        Err(e) => return Some(Err(e)),
    };
    let item = store.contract().get(crate::skew::CONTROL_KEY);
    Some(match item {
        Err(e) => Err(e.to_string()),
        Ok(None) => Ok(None),
        Ok(Some(i)) => i.value.data["seq"]
            .as_u64()
            .map(Some)
            .ok_or_else(|| format!("{} holds no seq", crate::skew::CONTROL_KEY)),
    })
}

pub(crate) type Watermark = fn(&Host, &[String]) -> (i32, String);

/// `planning-watermark`, `plane-watermarks` and `skew-check`, which answer with or without a
/// control store.
const WATERMARK: &[(&str, Watermark)] = &[
    (crate::skew::BOTH_VERB, |host, args| {
        let control = match planning_watermark(host) {
            None => Ok(None),
            Some(r) => r,
        };
        let planning = crate::callers::Bd::planning_watermark(&mut crate::bd::LiveBd(host.clone()));
        let manifest = args.iter().any(|a| a == "--manifest");
        crate::skew::both(control, planning, manifest)
    }),
    (crate::skew::VERB, |host, _| {
        match planning_watermark(host) {
            None | Some(Ok(None)) => (0, "null".into()),
            Some(Ok(Some(seq))) => (0, serde_json::json!({ "seq": seq }).to_string()),
            Some(Err(e)) => (CANNOT_TELL, format!("cannot tell: the control store: {e}")),
        }
    }),
    (crate::skew::CHECK_VERB, |host, _| {
        let max = spira_config::process::cfg_parse::<u64>("SPIRA_PLANE_SKEW_MAX");
        crate::skew::served(
            planning_watermark(host),
            &mut crate::bd::LiveBd(host.clone()),
            max,
        )
    }),
];

/// The verb that says whether a rune is on this install's roster.
pub const ROSTERED_VERB: &str = "rostered";

/// `rostered <rune>`: `{"rune", "rostered"}` from the declared roster at this call, null with `why`
/// when it cannot be read, so a reader's other facts are not lost with it.
pub(crate) fn rostered(args: &[String]) -> (i32, String) {
    let [_, rune] = args else {
        return (
            CANNOT_TELL,
            format!("usage: spira-lc {ROSTERED_VERB} <rune>"),
        );
    };
    let on = spira_config::resolve::locate_home_for_process().and_then(|home| {
        let roster = spira_config::process::cfg("SPIRA_RUNES")?;
        Ok(
            spira_config::runes::spira_runes(&home, Some(roster.as_str()))
                .split_whitespace()
                .any(|r| r == rune),
        )
    });
    match on {
        Ok(on) => (
            0,
            serde_json::json!({ "rune": rune, "rostered": on }).to_string(),
        ),
        Err(why) => (
            0,
            serde_json::json!({ "rune": rune, "rostered": null, "why": why }).to_string(),
        ),
    }
}

/// How the control store serves a verb it serves from a store.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Lifecycle,
    Closeout,
    GateWait,
    GitFact,
    WorkRequest,
    Primitive,
}

/// The verbs served from a store by one kind each; the lifecycle's are [`state`]'s and the two
/// groups beside it.
const KINDS: &[(&str, Kind)] = &[
    (super::gh_closeout::VERB, Kind::Closeout),
    (super::gate_wait::VERB, Kind::GateWait),
    (super::git_facts::VERB, Kind::GitFact),
    (super::work_requests::VERB, Kind::WorkRequest),
];

fn lifecycle_verbs() -> impl Iterator<Item = &'static str> {
    state::verbs()
        .chain(readiness::VERBS.iter().copied())
        .chain(claimable::VERBS.iter().copied())
}

fn kind_of(verb: &str) -> Option<Kind> {
    if lifecycle_verbs().any(|v| v == verb) {
        Some(Kind::Lifecycle)
    } else if verbs::VERBS.contains(&verb) {
        Some(Kind::Primitive)
    } else {
        spira_config::verbs::find(KINDS, verb).copied()
    }
}

const SECTIONS: &[&[&str]] = &[
    sections::VERBS,
    &[sections::lifecycle::VERB, spira_lc::rc::VERB],
];

fn section_verbs() -> impl Iterator<Item = &'static str> {
    SECTIONS.iter().copied().flatten().copied()
}

fn is_sections(verb: &str) -> bool {
    section_verbs().any(|v| v == verb)
}

/// Every verb [`dispatch`] answers.
pub(crate) fn verbs() -> impl Iterator<Item = &'static str> {
    spira_config::verbs::names(WATERMARK)
        .chain(std::iter::once(ROSTERED_VERB))
        .chain(section_verbs())
        .chain(lifecycle_verbs())
        .chain(verbs::VERBS.iter().copied())
        .chain(spira_config::verbs::names(KINDS))
}

pub(crate) enum Route {
    Watermark(Watermark),
    Rostered,
    Sections,
    Store,
}

/// Which part of the control store takes `verb`, if any; nothing is opened to say so.
pub(crate) fn route(verb: &str) -> Option<Route> {
    if let Some(serve) = spira_config::verbs::find(WATERMARK, verb) {
        Some(Route::Watermark(*serve))
    } else if verb == ROSTERED_VERB {
        Some(Route::Rostered)
    } else if is_sections(verb) {
        Some(Route::Sections)
    } else {
        kind_of(verb).map(|_| Route::Store)
    }
}

/// The control store's answer to `args`, or `None` for a verb it does not serve.
pub(crate) fn dispatch(host: &Host, args: &[String]) -> Option<(i32, String)> {
    let verb = args.first()?;
    match route(verb)? {
        Route::Watermark(serve) => return Some(serve(host, args)),
        Route::Rostered => return Some(rostered(args)),
        Route::Sections => return Some(dispatch_sections(host, args)),
        Route::Store => {}
    }
    state_store::phases::step("open_store");
    Some(match host.opened() {
        Some(Ok(store)) => serve_on(&store, args, &*host.clock).unwrap_or_else(|| {
            (
                CANNOT_TELL,
                format!("cannot tell: {verb} is not served from a store"),
            )
        }),
        Some(Err(Unopened::Path(e))) => (CANNOT_TELL, format!("cannot tell: {e}")),
        Some(Err(Unopened::Store(e))) => {
            (CANNOT_TELL, format!("cannot tell: the control store: {e}"))
        }
        None => (
            CANNOT_TELL,
            format!("cannot tell: {verb} is served by the control store, and SPIRA_LC_STORE_PATH is unset or unreadable"),
        ),
    })
}

/// `args` answered from `store` on `clock`: the lifecycle, closeout, git-fact, work-request and
/// primitive verbs of the control store, and its `section`, `lock` and `rc` verbs with `run_dir`
/// as the lifecycle publisher's directory. `None` for a verb the store does not serve.
pub(crate) fn dispatch_on<B: state_store::Backend>(
    store: &Store<B>,
    args: &[String],
    run_dir: &dyn Fn() -> Result<std::path::PathBuf, String>,
    clock: &dyn Clock,
) -> Option<(i32, String)> {
    let verb = args.first()?;
    if is_sections(verb) {
        return Some(sections_on(store, args, run_dir, clock));
    }
    serve_on(store, args, clock)
}

fn lifecycle_call<'a>(request: &'a str, clock: &dyn Clock) -> state::Call<'a> {
    state::Call {
        now: epoch(clock),
        request,
        inputs: &*crate::control::claimable::LIVE,
    }
}

fn serve_on<B: state_store::Backend>(
    store: &Store<B>,
    args: &[String],
    clock: &dyn Clock,
) -> Option<(i32, String)> {
    let verb = args.first()?;
    let kind = kind_of(verb)?;
    Some(match kind {
        Kind::Lifecycle => {
            let request = call_request_id();
            let call = lifecycle_call(&request, clock);
            if claimable::VERBS.contains(&verb.as_str()) {
                claimable::run(store, args, &*claimable::LIVE, &call)
            } else if readiness::VERBS.contains(&verb.as_str()) {
                readiness::run(store, args, &call)
            } else {
                state::run(store, args, &call)
            }
        }
        Kind::Closeout => super::gh_closeout::run(store, args, &call_request_id(), epoch(clock)),
        Kind::GateWait => super::gate_wait::run(
            store,
            args,
            &call_request_id(),
            &crate::slow::current_caller(),
        ),
        Kind::GitFact => super::git_facts::run(
            store,
            args,
            &call_request_id(),
            &crate::slow::current_caller(),
        ),
        Kind::WorkRequest => {
            super::work_requests::run(store, args, &call_request_id(), epoch(clock))
        }
        Kind::Primitive if args.iter().any(|a| a == "--rows") => {
            let request = call_request_id();
            let call = lifecycle_call(&request, clock);
            verbs::run_with_rows(store, args, &call)
        }
        Kind::Primitive => verbs::run(store, args, epoch(clock)),
    })
}

/// `section`, `lock`, `publish-section` and `rc`, which only the control store
/// serves: JSON on every path.
fn dispatch_sections(host: &Host, args: &[String]) -> (i32, String) {
    match host.opened() {
        Some(Ok(store)) => sections_on(&store, args, &crate::lifecycle_run_dir, &*host.clock),
        Some(Err(Unopened::Path(e))) => sections::cannot_tell(&e),
        Some(Err(Unopened::Store(e))) => sections::cannot_tell(&format!("the control store: {e}")),
        // A lock lives only in the control store, so with none configured nothing holds one; an
        // unreadable config is not "none configured".
        None if args.get(1).map(String::as_str) == Some("show") && args[0] == "lock" => {
            match spira_config::process::cfg("SPIRA_LC_STORE_PATH") {
                Ok(p) if p.is_empty() => sections::unheld(args.get(2).map_or("", String::as_str)),
                Ok(_) => sections::cannot_tell("SPIRA_LC_STORE_PATH is set and did not resolve"),
                Err(e) => sections::cannot_tell(&e),
            }
        }
        None => sections::cannot_tell(&format!(
            "{} is served by the control store, and SPIRA_LC_STORE_PATH is unset or unreadable",
            args[0]
        )),
    }
}

fn sections_on<B: state_store::Backend>(
    store: &Store<B>,
    args: &[String],
    run_dir_of: &dyn Fn() -> Result<std::path::PathBuf, String>,
    clock: &dyn Clock,
) -> (i32, String) {
    if args[0] == spira_lc::rc::VERB {
        return spira_lc::rc::run(store.contract(), args);
    }
    let request = call_request_id();
    let endpoint = spira_config::process::cfg("SPIRA_METRICS_ENDPOINT").ok();
    let metrics = spira_otel::metrics::MetricsSink::new(
        endpoint.as_deref(),
        "spira-lc",
        std::time::Duration::from_millis(250),
    );
    let call = sections::Call {
        heard: &store.heard,
        now_ms: clock.now_ms(),
        request: &request,
        metrics: &metrics,
    };
    if args[0] != sections::lifecycle::VERB {
        return sections::run(store.contract(), args, &call);
    }
    match run_dir_of() {
        Ok(run) => sections::lifecycle::run(store, args, &call, run_dir(run)),
        Err(e) => sections::cannot_tell(&format!("the run directory: {e}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lifecycle::bead::BeadEventKind;

    #[test_id(tkjvdl1)]
    #[test]
    fn the_lock_clock_is_elapsed_real_time_unset_and_the_file_a_test_moves_when_set() {
        let dir = testkit::TempDir::new("lock-clock");
        let file = dir.join("now_ms");
        std::fs::write(&file, "123456789").unwrap();

        let real = lock_clock("");
        let (first, later) = (real.now_ms(), real.now_ms());
        assert!(first <= later && first != 123_456_789, "{first} {later}");

        let moved = lock_clock(file.to_str().unwrap());
        assert_eq!(moved.now_ms(), 123_456_789);
        std::fs::write(&file, "123456790\n").unwrap();
        assert_eq!(moved.now_ms(), 123_456_790);
        assert_eq!(lock_clock(dir.join("absent").to_str().unwrap()).now_ms(), 0);
    }

    #[test_id(t5x8pc6)]
    #[test]
    fn the_store_edge_reads_the_lock_clock_key_and_the_store_opens_on_it() {
        keep_no_config_file();
        let dir = testkit::TempDir::new("lock-clock-edge");
        let file = dir.join("now_ms");
        let toml = spira_config::process::fixture_toml(
            dir.path(),
            &[("lc_lock_clock_file", file.to_str().unwrap())],
        );
        let _env = testkit::env(&[("SPIRA_TOML", Some(toml.to_str().unwrap()))]);
        let edge = StoreEdge::from_process("unused", false).unwrap();
        assert_eq!(edge.lock_clock_file, file.to_str().unwrap());
        std::fs::write(&file, "123456789").unwrap();
        assert_eq!(ports_for(&edge).mono.now_ms(), 123_456_789);
        let unset = StoreEdge {
            lock_clock_file: String::new(),
            ..edge
        };
        assert_ne!(ports_for(&unset).mono.now_ms(), 123_456_789);
    }

    #[test_id(tn9s0et)]
    #[test]
    fn the_retired_row_engine_verb_is_not_served_while_a_served_verb_is() {
        assert!(
            kind_of("gh-closeout").is_some(),
            "the matcher finds a served verb"
        );
        assert!(kind_of("reconciler-row").is_none());
    }

    /// The fixture config the served options are read from, and the slow-query log in `dir`. The
    /// guard is exclusive, so no two of these stores stamp the writer's holder at once.
    fn served_env(dir: &testkit::TempDir) -> impl Drop {
        keep_no_config_file();
        let toml = spira_config::process::fixture_toml(dir.path(), &[]);
        let log = dir.join("slow.log");
        testkit::env(&[
            ("SPIRA_TOML", Some(toml.to_str().unwrap())),
            ("SPIRA_SLOW_QUERY_LOG", Some(log.to_str().unwrap())),
        ])
    }

    /// [`served_options`] read from `SPIRA_TOML` as it stands now. The process pins the first
    /// config it reads, so a test that read past the pin would decide what every later one sees.
    fn fixture_options(
        serving: bool,
        history_bytes: usize,
        wal_line_bytes: u64,
        max_read_ms: u64,
    ) -> Options {
        spira_config::process::with_fresh(|| {
            served_options(serving, history_bytes, wal_line_bytes, max_read_ms, None)
        })
        .unwrap()
        .unwrap()
    }

    #[test_id(tq4kz7m)]
    #[test]
    fn a_verb_past_the_control_stores_own_dispatch_writes_the_hosts_store_on_its_clock() {
        use runtime::ports::VirtualClock;

        let dir = testkit::TempDir::new("two-hosts");
        let toml = spira_config::process::fixture_toml(&dir, &[("SPIRA_LC_SOCKET", "")]);
        let _env = testkit::env(&[("SPIRA_TOML", toml.to_str())]);
        let host = |name: &str, at: i64| {
            let clock = VirtualClock::new(at as u64 * 1_000);
            let backend = SqliteBackend::open(&dir.join(name), Options::default()).unwrap();
            let contract = Contract::open(
                backend,
                Ports::virtual_clock(&clock),
                Config {
                    min_lock_ttl_ms: 1_000,
                },
            )
            .unwrap();
            Host::on(Arc::new(Store::new(contract, 1_000)), Arc::new(clock))
        };
        let run = |h: &Host, argv: &[&str]| {
            let argv: Vec<String> = argv.iter().map(|s| s.to_string()).collect();
            let (rc, out) = crate::dispatch_with(h, &argv);
            assert_eq!(rc, 0, "{out}");
            out
        };
        let (a, b) = (host("a", 1_000_000), host("b", 2_000_000));
        run(
            &a,
            &["fact", "add", "sp-a", "--kind", "reclaimed", "--actor", "t"],
        );
        let listed = run(&a, &["fact", "list", "--ids", "sp-a"]);
        assert!(listed.contains("1970-01-12"), "{listed}");
        assert_eq!(run(&b, &["fact", "list", "--ids", "sp-a"]), "[]");
    }

    #[test_id(tw2rq9n)]
    #[test]
    fn two_stores_on_their_own_clocks_answer_independently_in_one_process() {
        use runtime::ports::VirtualClock;
        use state_store::MemBackend;

        let dir = testkit::TempDir::new("two-worlds");
        let toml = spira_config::process::fixture_toml(&dir, &[]);
        let _env = testkit::env(&[("SPIRA_TOML", toml.to_str())]);
        let world = |start: i64| {
            let clock = VirtualClock::new(start as u64 * 1_000);
            let contract = Contract::open(
                MemBackend::new(),
                Ports::virtual_clock(&clock),
                Config {
                    min_lock_ttl_ms: 1_000,
                },
            )
            .unwrap();
            (Store::new(contract, 1_000), clock)
        };
        let (at_a, at_b) = (1_767_225_600, 1_767_225_600 + 3_600);
        let (a, b) = (world(at_a), world(at_b));
        let run = |w: &(Store<MemBackend>, VirtualClock), argv: &[&str]| {
            let argv: Vec<String> = argv.iter().map(|s| s.to_string()).collect();
            let no_run_dir = || Err("no run directory".to_string());
            dispatch_on(&w.0, &argv, &no_run_dir, &w.1).expect("a store verb")
        };
        let shown = |w, id: &str| -> serde_json::Value {
            let (rc, out) = run(w, &["show", id]);
            assert_eq!(rc, 0, "{out}");
            serde_json::from_str::<serde_json::Value>(&out).unwrap()["bead"].take()
        };
        let event = |w, id: &str, expect: &str, kind: BeadEventKind| {
            let version = shown(w, id)["version"].as_str().unwrap().to_string();
            let kind = serde_json::to_string(&kind).unwrap();
            run(
                w,
                &[
                    "event",
                    "bead",
                    id,
                    "--expect",
                    expect,
                    "--version",
                    &version,
                    "--actor",
                    "dwarf-1",
                    "--kind",
                    &kind,
                ],
            )
        };

        for (w, id) in [(&a, "sp-onlya"), (&a, "sp-both"), (&b, "sp-both")] {
            let (rc, out) = run(w, &["create-bead", id, "--repo", "spira", "--ready"]);
            assert_eq!(rc, 0, "{out}");
        }
        assert_ne!(run(&b, &["show", "sp-onlya"]).0, 0, "B saw A's write");
        let listed = run(&b, &["list", "--ids", "sp-onlya,sp-both"]).1;
        assert!(
            listed.contains("sp-both") && !listed.contains("sp-onlya"),
            "{listed}"
        );

        for (w, at) in [(&a, at_a), (&b, at_b)] {
            let claim = BeadEventKind::Claim {
                holder: "dwarf-1".into(),
                lease_until: at + 60,
                stack: Default::default(),
                stack_depth: 0,
                stack_max_depth: 4,
                persona: None,
                directed: None,
                account: None,
                launch: None,
            };
            let (rc, out) = event(w, "sp-both", "READY", claim);
            assert_eq!(rc, 0, "{out}");
            let (rc, out) = run(w, &["list", "--ids", "sp-both"]);
            assert_eq!(rc, 0, "{out}");
            let row = serde_json::from_str::<serde_json::Value>(&out).unwrap()[0].take();
            assert_eq!(row["since"], at.to_string(), "{row}");
            assert_eq!(shown(w, "sp-both")["updated_at"], at.to_string());
        }

        a.1.advance(61_000);
        let newest = |w| -> serde_json::Value {
            let (rc, out) = run(w, &["audits", "--newest", "--window", "30"]);
            assert_eq!(rc, 0, "{out}");
            serde_json::from_str::<serde_json::Value>(&out).unwrap()["newest_at"].take()
        };
        assert_eq!(
            newest(&a),
            serde_json::Value::Null,
            "A's window is on A's clock"
        );
        assert_eq!(newest(&b), at_b, "B's window moved with A's clock");
        let renew = |until| BeadEventKind::Renew { lease_until: until };
        let (rc, out) = event(&a, "sp-both", "WORKING", renew(at_a + 600));
        assert_ne!(rc, 0, "A's lapsed claim was renewed: {out}");
        let (rc, out) = event(&b, "sp-both", "WORKING", renew(at_b + 600));
        assert_eq!(rc, 0, "B's claim lapsed with A's clock: {out}");
    }

    /// `spira-config` keeps, for the life of the process, the file its first read found, and would
    /// answer a later test's missing key from it. A first read with no file named keeps none.
    fn keep_no_config_file() {
        let _env = testkit::env(&[("SPIRA_TOML", None)]);
        let _ = spira_config::process::cfg("SPIRA_SLOW_QUERY_MS");
    }

    fn steps_to_open(tag: &str, keys: usize) -> (u64, testkit::TempDir, Contract<Served>) {
        let dir = testkit::TempDir::new(tag);
        let path = dir.join("control.db");
        let seed = SqliteBackend::open(
            &path,
            Options {
                max_read_ms: testkit::LOADED_HOST_MAX_READ_MS,
                ..Options::default()
            },
        )
        .unwrap();
        let rows: Vec<_> = (0..keys)
            .map(|i| {
                (
                    format!("{}sp-{i:05}", crate::control::keys::LIFECYCLE),
                    b"{}".to_vec(),
                )
            })
            .collect();
        seed.bulk_load(2, rows).unwrap();
        drop(seed);
        let backend = backend_at(
            path.to_str().unwrap(),
            Options {
                max_read_ms: testkit::LOADED_HOST_MAX_READ_MS,
                ..Options::default()
            },
        )
        .unwrap();
        let clock = runtime::ports::VirtualClock::new(0);
        let contract = Contract::open(
            backend,
            Ports::virtual_clock(&clock),
            Config {
                min_lock_ttl_ms: 1_000,
            },
        )
        .unwrap();
        (contract.backend().take_read_steps(), dir, contract)
    }

    struct Steered(AtomicU64);

    impl Clock for Steered {
        fn now_ms(&self) -> u64 {
            self.0.load(Ordering::SeqCst)
        }
    }

    #[test_id(tuu6gpz)]
    #[test]
    fn a_read_of_150_ms_is_ended_for_every_verb_on_the_store_as_served() {
        let dir = testkit::TempDir::new("lc-served-limit");
        let _env = served_env(&dir);
        let path = dir.join("control.db");
        drop(SqliteBackend::open(&path, Options::default()).unwrap());
        let clock = Arc::new(Steered(AtomicU64::new(0)));
        let (probe_clock, armed) = (
            clock.clone(),
            Arc::new(std::sync::atomic::AtomicBool::new(false)),
        );
        let probe_armed = armed.clone();
        let opts = Options {
            clock: clock.clone(),
            read_probe: Some(Arc::new(move || {
                if probe_armed.load(Ordering::SeqCst) {
                    probe_clock.0.fetch_add(150, Ordering::SeqCst);
                }
            })),
            ..fixture_options(false, 1 << 20, 8 << 20, 100)
        };
        let backend = backend_at(path.to_str().unwrap(), opts).unwrap();
        let vclock = runtime::ports::VirtualClock::new(0);
        let contract = Contract::open(
            backend,
            Ports::virtual_clock(&vclock),
            Config {
                min_lock_ttl_ms: 1_000,
            },
        )
        .unwrap();
        let store = Store::new(contract, 1_000);
        armed.store(true, Ordering::SeqCst);
        let call = state::Call {
            now: 0,
            request: "r",
            inputs: &claimable::FIXED,
        };
        let argv = |a: &[&str]| a.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let answers = [
            (
                "audits",
                verbs::run(
                    &store,
                    &argv(&["audits", "--limit", "5"]),
                    crate::control::served::process().now(),
                ),
            ),
            (
                "history",
                verbs::run(
                    &store,
                    &argv(&["history", "p/"]),
                    crate::control::served::process().now(),
                ),
            ),
            (
                "list",
                state::run(&store, &argv(&["list", "--ids", "sp-a"]), &call),
            ),
            ("show", state::run(&store, &argv(&["show", "sp-a"]), &call)),
        ];
        for (verb, (code, out)) in answers {
            assert_eq!(code, CANNOT_TELL, "{verb}: {out}");
            assert!(out.contains(state_store::READ_ENDED), "{verb}: {out}");
        }
    }

    #[test_id(tl21ykh)]
    #[test]
    fn journal_turns_just_after_a_restart_answer_inside_the_deadline_while_the_drain_is_stalled() {
        let dir = testkit::TempDir::new("lc-served-restart-journal");
        let _env = served_env(&dir);
        let path = dir.join("control.db");
        drop(SqliteBackend::open(&path, Options::default()).unwrap());
        let (release, released) = std::sync::mpsc::channel::<()>();
        let released = Mutex::new(released);
        let stalls = std::sync::atomic::AtomicBool::new(true);
        let opts = Options {
            drain_probe: Some(Arc::new(move || {
                if stalls.swap(false, Ordering::SeqCst) {
                    // The cap lets a drain run inline end, so the cut it causes is reported rather than hung on.
                    let _ = released
                        .lock()
                        .unwrap()
                        .recv_timeout(std::time::Duration::from_secs(10));
                }
            })),
            ..fixture_options(true, 1 << 20, 8 << 20, testkit::LOADED_HOST_MAX_READ_MS)
        };
        let backend = backend_at(path.to_str().unwrap(), opts).unwrap();
        let clock = runtime::ports::VirtualClock::new(0);
        let store = Arc::new(Store::new(
            Contract::open(
                backend,
                Ports::virtual_clock(&clock),
                Config {
                    min_lock_ttl_ms: 1_000,
                },
            )
            .unwrap(),
            1_000,
        ));
        let served = Arc::clone(&store);
        let work: crate::serve::Work = Arc::new(move |req| {
            let (code, out) = crate::journal::answer(crate::journal::run(&req.argv[1..], &served));
            crate::callers::Answer::out(code, out)
        });
        let deadlines = crate::serve::Deadlines::of(std::time::Duration::from_millis(1000));
        let door = crate::serve::Door {
            ledger: crate::serve::Ledger::new(std::time::Duration::from_secs(60)),
            work,
            deadlines,
            task_reads: None,
            host: crate::control::served::process(),
        };
        let turn = r#"{"state":[{"task":"watch.skew","skey":"k","value":"v","at":1}]}"#;
        let req = crate::serve::Request {
            argv: ["journal", "turn", turn].map(String::from).to_vec(),
            stdin: None,
            caller: Default::default(),
            task: None,
            request_id: None,
            because: None,
        };
        let now = std::time::Instant::now();
        let called = crate::serve::call_request(
            req,
            crate::serve::Peer {
                pid: None,
                uid: None,
            },
            &door,
            now,
            now,
        );
        let (cut, code, out) = (called.cut_at, called.ans.code, called.ans.stdout.clone());
        let _ = release.send(());
        assert_eq!((cut, code), (None, 0), "{out}");
    }

    /// A served store whose first drain pass keeps the writer until the sender is used, with one
    /// journal turn committed so that pass is owed and running.
    fn served_with_a_stalled_drain(
        dir: &testkit::TempDir,
        adjust: impl FnOnce(Options) -> Options,
    ) -> (Arc<Store<Served>>, std::sync::mpsc::Sender<()>) {
        let path = dir.join("control.db");
        drop(SqliteBackend::open(&path, Options::default()).unwrap());
        let (stalled_tx, stalled) = std::sync::mpsc::channel::<()>();
        let (release, released) = std::sync::mpsc::channel::<()>();
        let stall = Mutex::new((stalled_tx, released));
        let stalls = std::sync::atomic::AtomicBool::new(true);
        let mut opts = fixture_options(true, 1 << 20, 8 << 20, testkit::LOADED_HOST_MAX_READ_MS);
        opts.drain_probe = Some(Arc::new(move || {
            if stalls.swap(false, Ordering::SeqCst) {
                let stall = stall.lock().unwrap();
                let _ = stall.0.send(());
                let _ = stall.1.recv_timeout(HANG_GUARD);
            }
        }));
        let backend = backend_at(path.to_str().unwrap(), adjust(opts)).unwrap();
        let clock = runtime::ports::VirtualClock::new(0);
        let store = Arc::new(Store::new(
            Contract::open(
                backend,
                Ports::virtual_clock(&clock),
                Config {
                    min_lock_ttl_ms: 1_000,
                },
            )
            .unwrap(),
            1_000,
        ));
        let (code, out) = crate::journal::answer(crate::journal::run(
            &["turn".to_string(), TURN.to_string()],
            &store,
        ));
        assert_eq!(code, 0, "{out}");
        stalled
            .recv_timeout(HANG_GUARD)
            .expect("the drain pass started");
        (store, release)
    }

    const TURN: &str = r#"{"state":[{"task":"watch.skew","skey":"k","value":"v","at":1}]}"#;
    const HANG_GUARD: std::time::Duration = std::time::Duration::from_secs(10);

    fn slow_lines(log: &Path) -> Vec<Vec<String>> {
        let text = std::fs::read_to_string(log).unwrap_or_default();
        text.lines()
            .map(|l| l.split('\t').map(str::to_string).collect())
            .collect()
    }

    #[test_id(t9d1804)]
    #[test]
    fn a_journal_turn_cut_while_the_drain_holds_the_writer_names_the_drain() {
        let dir = testkit::TempDir::new("lc-served-cut-holder");
        let _env = served_env(&dir);
        let log = dir.join("slow.log");
        let (store, release) = served_with_a_stalled_drain(&dir, |o| o);
        let served = Arc::clone(&store);
        let work: crate::serve::Work = Arc::new(move |req| {
            let (code, out) = crate::journal::answer(crate::journal::run(&req.argv[1..], &served));
            crate::callers::Answer::out(code, out)
        });
        let limit = std::time::Duration::from_millis(50);
        let deadlines = crate::serve::Deadlines::of(limit);
        let door = crate::serve::Door {
            ledger: crate::serve::Ledger::new(std::time::Duration::from_secs(60)),
            work,
            deadlines,
            task_reads: None,
            host: crate::control::served::process(),
        };
        let req = crate::serve::Request {
            argv: ["journal", "turn", TURN].map(String::from).to_vec(),
            stdin: None,
            caller: Default::default(),
            task: None,
            request_id: None,
            because: None,
        };
        let waiting = Arc::clone(&store);
        crate::serve::DEADLINE_HOLD.with(|h| {
            *h.borrow_mut() = Some(Box::new(move || {
                let until = std::time::Instant::now() + HANG_GUARD; // clock-safe: caps the wait for the store's waiting-commit count
                while waiting.contract().backend().commits_waiting() == 0
                    && std::time::Instant::now() < until
                {
                    std::thread::sleep(std::time::Duration::from_millis(1)); // clock-safe: polls the store's waiting-commit count
                }
            }))
        });
        let now = std::time::Instant::now();
        // Received later than the hold can last, so a worker the host delays is not refused at the store before it waits.
        let received = now + HANG_GUARD;
        let called = crate::serve::call_request(
            req,
            crate::serve::Peer {
                pid: None,
                uid: None,
            },
            &door,
            received,
            now,
        );
        crate::serve::count_answer(&called, now.elapsed());
        let lines = slow_lines(&log);
        let _ = release.send(());

        assert_eq!(called.cut_at, Some(limit), "{}", called.ans.stdout);
        assert_eq!(
            called.cut_holder.as_ref().map(|h| h.verb.as_str()),
            Some("sqlite-drain")
        );
        let cut: Vec<&Vec<String>> = lines
            .iter()
            .filter(|f| f[4] == crate::slow::REQUEST_CUT)
            .collect();
        assert_eq!(cut.len(), 1, "{lines:?}");
        assert_eq!(cut[0][1], "journal:turn@writer_wait", "{lines:?}");
        assert_eq!(
            cut[0][5..7],
            [
                "held_by=sqlite-drain".to_string(),
                "held_by_caller=-".to_string()
            ],
            "{lines:?}"
        );
        let held: u128 = cut[0][7]
            .strip_prefix("held_ms=")
            .expect("held_ms")
            .parse()
            .unwrap();
        assert!(held >= limit.as_millis(), "{lines:?}");
    }

    #[test_id(tekk9fl)]
    #[test]
    fn a_hold_past_the_threshold_with_nothing_cut_logs_one_writer_hold_line() {
        let dir = testkit::TempDir::new("lc-served-writer-hold");
        let _env = served_env(&dir);
        let log = dir.join("slow.log");
        // Only this test's `advance` moves the clock, so only the stalled pass can reach the threshold.
        let clock = runtime::ports::VirtualClock::new(0);
        let (reported_tx, reported) = std::sync::mpsc::channel();
        let reported_tx = Mutex::new(reported_tx);
        let (_store, release) = served_with_a_stalled_drain(&dir, |mut o| {
            let holds = o
                .writer_holds
                .take()
                .expect("the served store reports its writer's holds");
            let served = holds.report;
            o.writer_holds = Some(WriterHoldReport {
                over: std::time::Duration::from_millis(20),
                report: Arc::new(move |h| {
                    served(h);
                    let _ = reported_tx.lock().unwrap().send(());
                }),
            });
            o.clock = Arc::new(clock.clone());
            o
        });
        clock.advance(1_500);
        release.send(()).unwrap();
        reported
            .recv_timeout(HANG_GUARD)
            .expect("the hold was reported when the drain let go");
        let lines = slow_lines(&log);
        assert_eq!(lines.len(), 1, "{lines:?}");
        assert_eq!(
            lines[0][1..],
            ["sqlite-drain", "-", "1500", "WRITER-HOLD"],
            "{lines:?}"
        );
    }

    #[test_id(t9v167j)]
    #[test]
    fn served_options_without_the_slow_query_threshold_are_refused_naming_the_key() {
        keep_no_config_file();
        let dir = testkit::TempDir::new("lc-served-slow-threshold-absent");
        let toml = spira_config::process::fixture_toml(dir.path(), &[]);
        let text = std::fs::read_to_string(&toml).unwrap();
        assert!(
            text.contains("slow_query_ms"),
            "the complete fixture declares the key"
        );
        let without: String = text
            .lines()
            .filter(|l| !l.starts_with("slow_query_ms"))
            .map(|l| format!("{l}\n"))
            .collect();
        std::fs::write(&toml, without).unwrap();
        let _env = testkit::env(&[("SPIRA_TOML", Some(toml.to_str().unwrap()))]);
        let err = served_options(true, 1, 1, 1, None)
            .err()
            .expect("a missing key is refused");
        assert!(err.contains("SPIRA_SLOW_QUERY_MS"), "{err}");
    }

    #[test_id(tpsnny7)]
    #[test]
    fn opening_a_store_holding_20000_keys_reads_no_lifecycle_row() {
        let (empty, _d, _c) = steps_to_open("lc-served-restart-empty", 0);
        let (full, _dir, contract) = steps_to_open("lc-served-restart-full", 20_000);
        assert_eq!(
            full, empty,
            "open reads the same few rows however many keys the file holds"
        );
        assert!(full < 100, "{full}");
        let head = state_store::Backend::head(contract.backend()).unwrap();
        let listed = state_store::Backend::range(
            contract.backend(),
            crate::control::keys::LIFECYCLE,
            None,
            10,
            head,
        )
        .unwrap();
        assert_eq!(listed.len(), 10);
        assert!(
            contract.backend().take_read_steps() >= 10,
            "the counter sees a range read, so the low count above is real"
        );
    }

    #[test_id(ty5aq3e)]
    #[test]
    fn open_refuses_a_config_that_lacks_the_wal_line_naming_the_key() {
        keep_no_config_file();
        let dir = testkit::TempDir::new("lc-served-wal-line");
        let toml = spira_config::process::fixture_toml(dir.path(), &[]);
        let text = std::fs::read_to_string(&toml).unwrap();
        assert!(
            text.contains("lc_wal_line_bytes"),
            "the complete fixture declares the key"
        );
        let without: String = text
            .lines()
            .filter(|l| !l.contains("lc_wal_line_bytes"))
            .map(|l| format!("{l}\n"))
            .collect();
        std::fs::write(&toml, without).unwrap();
        let _env = testkit::env(&[("SPIRA_TOML", Some(toml.to_str().unwrap()))]);
        let err = open(dir.path().join("control.db").to_str().unwrap())
            .err()
            .expect("a missing key is refused");
        assert!(err.contains("SPIRA_LC_WAL_LINE_BYTES"), "{err}");
    }

    #[test_id(t89ptjp)]
    #[test]
    fn the_served_store_reads_under_the_fixture_allowance() {
        let dir = testkit::TempDir::new("lc-served-max-read");
        let _env = served_env(&dir);
        let toml = spira_config::process::fixture_toml(dir.path(), &[]);
        let doc = spira_config::validate(&std::fs::read_to_string(toml).unwrap()).unwrap();
        let declared = doc
            .spira
            .as_ref()
            .unwrap()
            .get_u64("SPIRA_LC_MAX_READ_MS")
            .unwrap()
            .expect("the fixture declares the key");
        let opts = fixture_options(false, 1, 1, nonzero_read_limit(declared).unwrap());
        assert_eq!(opts.max_read_ms, testkit::LOADED_HOST_MAX_READ_MS);
    }

    #[test_id(ts2crs5)]
    #[test]
    fn open_refuses_a_config_that_lacks_the_read_limit_naming_the_key() {
        keep_no_config_file();
        let dir = testkit::TempDir::new("lc-served-read-limit-absent");
        let toml = spira_config::process::fixture_toml(dir.path(), &[]);
        let text = std::fs::read_to_string(&toml).unwrap();
        assert!(
            text.contains("lc_max_read_ms = 120000"),
            "the complete fixture declares the key"
        );
        let without: String = text
            .lines()
            .filter(|l| !l.starts_with("lc_max_read_ms"))
            .map(|l| format!("{l}\n"))
            .collect();
        std::fs::write(&toml, without).unwrap();
        let _env = testkit::env(&[("SPIRA_TOML", Some(toml.to_str().unwrap()))]);
        let err = open(dir.path().join("control.db").to_str().unwrap())
            .err()
            .expect("a missing key is refused");
        assert!(err.contains("SPIRA_LC_MAX_READ_MS"), "{err}");
    }

    #[test_id(tab8s4z)]
    #[test]
    fn a_zero_read_limit_is_refused_naming_the_key() {
        let err = nonzero_read_limit(0).unwrap_err();
        assert!(err.contains("SPIRA_LC_MAX_READ_MS"), "{err}");
        assert_eq!(nonzero_read_limit(100), Ok(100));
    }

    #[test_id(t2odk9h)]
    #[test]
    fn a_call_under_a_client_id_spends_it_on_its_first_txn_and_suffixes_each_further_one() {
        let _bound = client_request_scoped(Some("req-1".to_string()));
        assert_eq!(
            (call_request_id(), call_request_id(), call_request_id()),
            ("req-1".into(), "req-1#2".into(), "req-1#3".into())
        );
        drop(_bound);
        let (a, b) = (call_request_id(), call_request_id());
        assert!(
            a.starts_with("lc/") && a != b,
            "unbound calls mint their own: {a} {b}"
        );
    }

    #[test_id(tgcirlp)]
    #[test]
    fn the_new_verbs_take_no_name_an_existing_verb_answers() {
        for v in sections::VERBS
            .iter()
            .chain([&sections::lifecycle::VERB, &spira_lc::rc::VERB])
        {
            assert!(!state::VERBS.contains(v), "{v}");
            assert!(!verbs::VERBS.contains(v), "{v}");
            assert!(!crate::callers::is_verb(v), "{v}");
        }
    }
}
