//! Loom's read endpoints: the stuck page and its bead timelines, the lifecycle view, and
//! `GET /api/ops` for the Spira ops dashboard, and `/units`, the per-unit run history. Every one reads the lifecycle read model or
//! the collector's snapshot files; none reads `bd`.

#[cfg(test)]
#[macro_use]
extern crate spira_test_id;
pub mod dwarves;
pub mod factory;
pub mod forge_rounds;
pub mod goodput;
pub mod next;
pub mod now;
pub mod ops;
pub mod rounds;
pub mod shell;
pub mod states;
pub mod stuck;
pub mod telemetry;
pub mod units;
pub mod units_source;

use units_source::{HostUnitsSource, UnitsSource};

use axum::extract::State;
use axum::http::{header, StatusCode};
use axum::response::Response;
use axum::routing::get;
use axum::Router;
use ops::OpsSnapshot;
use serde_json::{json, Value};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::sync::Mutex;

#[derive(Clone, Debug)]
pub struct Config {
    /// The `spira-lc` to run, from `SPIRA_LC_BIN`.
    pub lc: String,
    /// Every child's PATH: the launcher PATH built from `SPIRA_RELEASE`, `HOME` and `SPIRA_PATH`.
    pub path: String,
    /// The deadline on one lifecycle read.
    pub budget: Duration,
    /// How long a parsed snapshot is held. Bounding the cost by TIME rather than by viewer is
    /// what makes ten open tabs cost one query instead of ten. It is a cache and not a
    /// background job: nothing runs when nobody is looking.
    pub cache: Duration,
    /// Where the server listens.
    pub addr: String,
    /// The runtime directory holding the world stamps.
    /// From `SPIRA_RUN`. Empty means no ops endpoint data.
    pub run: String,
    /// The broker whose `cockpit/snapshot` the ops, dwarves and goodput pages read.
    pub broker_socket: String,
    /// The scheduler's control socket, whose status says whether the cockpit is being written.
    /// Empty reads as no answer: the cockpit is shown stale.
    pub scheduler_socket: String,
    /// The user runtime directory the scheduler keeps the cockpit document under, from `XDG_RUNTIME_DIR`.
    pub runtime_dir: String,
    /// Spira instance name, used to construct the sentinel timer unit name.
    /// From `SPIRA_INSTANCE`, default "prod".
    pub instance: String,
    /// The `systemctl` binary to use for sentinel-active checks. Overridable in tests.
    pub systemctl: String,
    /// The metrics store the units page reads executions from, from `SPIRA_METRICS_ENDPOINT`.
    pub metrics_endpoint: Option<String>,
    /// Where the 24 h counts are read, from `SPIRA_VICTORIALOGS_URL`; unset refuses to start.
    pub victorialogs_url: String,
    /// The `broker` the forge batch pages read CI detail through. Overridable in tests.
    pub broker: String,
    /// The `units-install` that lists the enable manifest: the declared unit set the units page scopes to.
    pub units_install: String,
    /// The bounds `watch.transitions` judges by, pinned once; the refusal when they cannot be.
    pub transitions: Result<spira_runtime::tasks::e::watch_transitions::Config, String>,
}

pub mod confwatch;

impl Config {
    pub fn from_env() -> Result<Config, String> {
        use spira_config::process::{cfg, cfg_parse};
        let env: std::collections::BTreeMap<String, String> = std::env::vars().collect();
        let home =
            spira_config::resolve::locate_home_for_process().map_err(|e| format!("loom: {e}"))?;
        Ok(Config {
            lc: spira_store::lifecycle_row::lc_bin()?,
            path: spira_config::release_env::launcher_path(env.get(spira_config::RELEASE_ENV).map(String::as_str), env.get("HOME").map(String::as_str), &cfg("SPIRA_PATH").map_err(|e| format!("loom: {e}"))?).map_err(|e| format!("loom: {e}"))?,
            budget: Duration::from_millis(cfg_parse::<u64>("SPIRA_LOOM_BUDGET_MS").map_err(|e| format!("loom: {e}"))?),
            cache: Duration::from_secs(cfg_parse::<u64>("SPIRA_LOOM_CACHE_S").map_err(|e| format!("loom: {e}"))?),
            addr: cfg("SPIRA_LOOM_ADDR").map_err(|e| format!("loom: {e}"))?,
            run: cfg("SPIRA_RUN").map_err(|e| format!("loom: {e}"))?,
            broker_socket: spira_pub::configured_socket(&cfg).map_err(|e| format!("loom: {e}"))?,
            scheduler_socket: cfg("SPIRA_RUNTIME_SOCKET").map_err(|e| format!("loom: {e}"))?,
            runtime_dir: env.get("XDG_RUNTIME_DIR").filter(|d| !d.is_empty()).cloned().ok_or("loom: XDG_RUNTIME_DIR is unset; refusing to start without the runtime directory the cockpit document is read from")?,
            instance: spira_config::resolve::resolve_instance(&env, &home).map_err(|e| format!("loom: {e}"))?,
            // SPIRA_SYSTEMCTL is not a registered config key — test-only override, left as env.
            systemctl: std::env::var("SPIRA_SYSTEMCTL")
                .ok()
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "systemctl".to_string()),
            metrics_endpoint: cfg("SPIRA_METRICS_ENDPOINT").ok().filter(|e| !e.trim().is_empty()),
            victorialogs_url: cfg("SPIRA_VICTORIALOGS_URL").ok().filter(|e| !e.trim().is_empty()).ok_or("loom: SPIRA_VICTORIALOGS_URL is unset; refusing to start without the store its counts are read from")?,
            broker: match std::env::var("SPIRA_BROKER").ok().filter(|s| !s.is_empty()) {
                Some(b) => b,
                None => spira_config::release_env::tool("broker")?,
            },
            units_install: match std::env::var("SPIRA_UNITS_INSTALL").ok().filter(|s| !s.is_empty()) {
                Some(u) => u,
                None => spira_config::release_env::tool("units-install")?,
            },
            transitions: spira_runtime::tasks::e::watch_transitions::Config::pinned(),
        })
    }
}

/// Reads the named config keys from the files again, not from what this process pinned.
pub type Limits = Arc<
    dyn Fn(&[String]) -> Result<std::collections::BTreeMap<String, String>, String> + Send + Sync,
>;

impl Config {
    /// What `--print-config` prints: every value pinned at startup except the factory limits,
    /// which are read fresh. Two Configs built from the same values render identically.
    pub fn render_pinned(&self) -> String {
        let lines = [
            format!("SPIRA_LOOM_ADDR={}\n", self.addr),
            format!("SPIRA_LOOM_BUDGET_MS={}\n", self.budget.as_millis()),
            format!("SPIRA_LOOM_CACHE_S={}\n", self.cache.as_secs()),
            format!("SPIRA_LC_BIN={}\n", self.lc),
            format!("SPIRA_PATH={}\n", self.path),
            format!("SPIRA_RUN={}\n", self.run),
            format!("SPIRA_RUNTIME_SOCKET={}\n", self.scheduler_socket),
            format!("SPIRA_BROKER_SOCKET={}\n", self.broker_socket),
            format!("SPIRA_INSTANCE={}\n", self.instance),
            format!("SPIRA_SYSTEMCTL={}\n", self.systemctl),
            format!(
                "SPIRA_METRICS_ENDPOINT={}\n",
                self.metrics_endpoint.clone().unwrap_or_default()
            ),
            format!("SPIRA_VICTORIALOGS_URL={}\n", self.victorialogs_url),
            format!("SPIRA_BROKER={}\n", self.broker),
            format!("SPIRA_UNITS_INSTALL={}\n", self.units_install),
            format!("WATCH_TRANSITIONS={:?}\n", self.transitions),
        ];
        lines.concat()
    }
}

/// How old a take is when its history is read once more: unit-run hears the same signal and stores
/// the run only after it.
const UNITS_RECHECK_AFTER: Duration = Duration::from_secs(2);

/// The units snapshot as taken, with what was heard of unit changes when the take began.
struct HeldUnits {
    snap: units::Snapshot,
    heard: Option<u64>,
    settled: bool,
    rechecked: bool,
    history_rev: u64,
}

impl HeldUnits {
    fn recheck_due(&self) -> bool {
        !self.rechecked && self.snap.taken.elapsed() >= UNITS_RECHECK_AFTER
    }
}

/// The held units snapshot as read now.
pub struct UnitsReading {
    pub snap: Arc<units::Snapshot>,
    pub age: Duration,
    /// A retake or a recheck is due, so this reading may be out of date.
    pub due: bool,
}

pub struct Loom {
    cfg: Config,
    limits: Limits,
    /// The ops snapshot cache. A 5-second TTL: two small file reads and one systemctl call.
    ops_cell: Mutex<Option<Arc<OpsSnapshot>>>,
    units: Arc<dyn UnitsSource>,
    /// The last units take, replaced only when one is due (see [`Loom::units_due`]).
    units_cell: std::sync::Mutex<Option<Arc<HeldUnits>>>,
    /// Held across a take so concurrent viewers share one.
    units_taking: Mutex<()>,
    units_refreshing: AtomicBool,
    forge_ci: forge_rounds::Cache,
    /// `spira-lc` batch reads by query, each held for `cfg.cache`; a failed refresh serves the last good read, marked stale.
    batches_cell: Mutex<std::collections::HashMap<String, (std::time::Instant, Value)>>,
    /// The built factory floor, held for `cfg.cache`; the lock is kept across the rebuild so concurrent viewers share one.
    factory_cell: Mutex<Option<(std::time::Instant, Value)>>,
    /// The retained `round/` values: where a running pass's progress is read.
    rounds: RoundValues,
}

type RoundValues = Box<dyn Fn() -> Result<spira_pub::Values, String> + Send + Sync>;

impl Loom {
    pub fn new(cfg: Config) -> Loom {
        let rounds = spira_pub::round::mirror("loom", spira_config::process::cfg);
        // Only a mirror's first read waits, so it is taken here and never by a request.
        if let Err(e) = rounds() {
            eprintln!("loom: no round progress yet: {e}");
        }
        Loom::with_limits(cfg, Arc::new(spira_config::process::fresh)).reading_rounds(rounds)
    }

    pub fn with_limits(cfg: Config, limits: Limits) -> Loom {
        let units = Arc::new(HostUnitsSource::new(cfg.clone()));
        Loom::with_units(cfg, limits, units)
    }

    pub fn with_units(cfg: Config, limits: Limits, units: Arc<dyn UnitsSource>) -> Loom {
        Loom {
            cfg,
            limits,
            ops_cell: Mutex::new(None),
            units,
            units_cell: Default::default(),
            units_taking: Mutex::new(()),
            units_refreshing: AtomicBool::new(false),
            forge_ci: forge_rounds::Cache::default(),
            batches_cell: Mutex::new(Default::default()),
            factory_cell: Mutex::new(None),
            rounds: Box::new(|| Ok(Default::default())),
        }
    }

    pub fn reading_rounds(
        mut self,
        rounds: impl Fn() -> Result<spira_pub::Values, String> + Send + Sync + 'static,
    ) -> Loom {
        self.rounds = Box::new(rounds);
        self
    }

    pub fn config(&self) -> &Config {
        &self.cfg
    }

    fn held_units(&self) -> Option<Arc<HeldUnits>> {
        self.units_cell
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// A take stands until a unit change is signalled. `cfg.cache` bounds only a take that was not
    /// settled, and every take while changes are not being followed.
    fn units_due(&self, held: &HeldUnits) -> bool {
        let expired = held.snap.taken.elapsed() >= self.cfg.cache;
        match self.units.changes() {
            Ok(heard) => held.heard != Some(heard) || (!held.settled && expired),
            Err(_) => expired,
        }
    }

    /// `held` judged at this moment, naming why changes are not followed if they are not.
    fn read_units(&self, held: &HeldUnits) -> Arc<units::Snapshot> {
        let mut snap = held.snap.at(now_s());
        if let Err(why) = self.units.changes() {
            snap.errors.push(format!(
                "{} ({why}); units are retaken every {} s while viewed",
                units::NOT_FOLLOWING,
                self.cfg.cache.as_secs()
            ));
        }
        Arc::new(snap)
    }

    pub async fn units_snapshot(self: &Arc<Self>) -> Arc<units::Snapshot> {
        let _taking = self.units_taking.lock().await;
        let next = match self.held_units() {
            Some(held) if !self.units_due(&held) => {
                if !held.recheck_due() {
                    return self.read_units(&held);
                }
                self.recheck_units(&held).await
            }
            _ => self.take_units().await,
        };
        let held = Arc::new(next);
        *self
            .units_cell
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(held.clone());
        self.read_units(&held)
    }

    async fn take_units(&self) -> HeldUnits {
        // Heard before the take begins, so a change during it makes the next read due.
        let heard = self.units.changes().ok();
        let units_source::Taken {
            snap,
            settled,
            history_rev,
        } = self.units.take().await;
        HeldUnits {
            snap,
            heard,
            settled,
            rechecked: false,
            history_rev,
        }
    }

    /// `held` after the one re-read of its history. It stays as old as its take, so a re-read never
    /// puts off a retake.
    async fn recheck_units(&self, held: &HeldUnits) -> HeldUnits {
        let (snap, settled, history_rev) = match self.units.recheck(held.history_rev).await {
            Some(new) => (
                units::Snapshot {
                    taken: held.snap.taken,
                    ..new.snap
                },
                held.settled && new.settled,
                new.history_rev,
            ),
            None => (held.snap.clone(), held.settled, held.history_rev),
        };
        HeldUnits {
            snap,
            heard: held.heard,
            settled,
            rechecked: true,
            history_rev,
        }
    }

    /// The units snapshot as held, never waiting on the source: a page with a latency budget
    /// shows what it has and, when a retake or a recheck is due, starts at most one behind it.
    pub fn units_held(self: &Arc<Self>) -> Option<UnitsReading> {
        let held = self.held_units();
        let due = held
            .as_deref()
            .is_none_or(|h| self.units_due(h) || h.recheck_due());
        if due && !self.units_refreshing.swap(true, Ordering::AcqRel) {
            let me = self.clone();
            tokio::spawn(async move {
                me.units_snapshot().await;
                me.units_refreshing.store(false, Ordering::Release);
            });
        }
        held.map(|h| UnitsReading {
            snap: self.read_units(&h),
            age: h.snap.taken.elapsed(),
            due,
        })
    }

    /// `list --batches` for `args`: the cached read, the fresh one, or the last good one with the error that kept it from refreshing.
    pub async fn batches(&self, args: &[&str]) -> Result<(Vec<Value>, Option<String>), String> {
        let key = args.join(" ");
        let mut held = self.batches_cell.lock().await;
        if let Some((_, v)) = held
            .get(&key)
            .filter(|(at, _)| at.elapsed() < self.cfg.cache)
        {
            return Ok((v.as_array().cloned().unwrap_or_default(), None));
        }
        let mut full = vec!["list", "--batches"];
        full.extend_from_slice(args);
        let read = match store_views(self).ok().and_then(|v| v.list_answer(&full)) {
            Some(held) => held
                .map_err(|e| format!("spira-lc {}: {e}", full.join(" ")))
                .and_then(|t| {
                    serde_json::from_str(&t)
                        .map_err(|e| format!("spira-lc {}: {e}", full.join(" ")))
                }),
            None => lc_json(self, &full).await,
        };
        match read {
            Ok(v) => {
                held.insert(key, (std::time::Instant::now(), v.clone()));
                Ok((v.as_array().cloned().unwrap_or_default(), None))
            }
            Err(e) => match held.get(&key) {
                Some((_, v)) => Ok((v.as_array().cloned().unwrap_or_default(), Some(e))),
                None => Err(e),
            },
        }
    }

    /// The factory floor: the held build, or a fresh one. A failed build is not held.
    pub async fn factory(&self) -> Result<Value, String> {
        self.factory_via(
            || spira_store::lc_call::LcClient::for_bin(&self.cfg.lc),
            store_views(self).ok(),
        )
        .await
    }

    async fn factory_via(
        &self,
        client: impl FnOnce() -> Result<spira_store::lc_call::LcClient, String>,
        views: Option<&store_view::Projection>,
    ) -> Result<Value, String> {
        let mut held = self.factory_cell.lock().await;
        if let Some((_, v)) = held
            .as_ref()
            .filter(|(at, _)| at.elapsed() < self.cfg.cache)
        {
            return Ok(v.clone());
        }
        let now = now_s();
        let sensing = factory::Sensing {
            victorialogs_url: self.cfg.victorialogs_url.clone(),
            transitions: self.cfg.transitions.clone(),
            tsd_endpoint: self.cfg.metrics_endpoint.clone(),
            now,
        };
        let mut reads =
            factory::gather(client()?, views, self.cfg.budget, &self.cfg.run, &sensing).await;
        let keys: Vec<String> = factory::LIMIT_KEYS.iter().map(|k| k.to_string()).collect();
        reads.limits = (self.limits)(&keys)?;
        let floor = factory::build(&reads, now)?;
        *held = Some((std::time::Instant::now(), floor.clone()));
        Ok(floor)
    }

    /// Serve the ops dashboard, refreshing first if the held snapshot has aged out (5 s TTL).
    pub async fn serve_ops(&self) -> (StatusCode, String) {
        const OPS_CACHE: Duration = Duration::from_secs(5);
        let mut held = self.ops_cell.lock().await;
        let fresh = held
            .as_ref()
            .map(|s| s.taken.elapsed() < OPS_CACHE)
            .unwrap_or(false);
        if !fresh {
            let reply = scheduler_reply(&self.cfg).await;
            let snap = OpsSnapshot::take(
                &self.cfg.run,
                &self.cfg.broker_socket,
                &self.cfg.instance,
                host_units(),
                reply.as_deref(),
            )
            .await;
            *held = Some(Arc::new(snap));
        }
        let s = held.as_ref().expect("a snapshot was just stored");
        let claim = lifecycle_snapshot(self)
            .ok()
            .filter(|(_, age)| *age <= LIFECYCLE_STALE_S)
            .map(|(snap, _)| snap);
        (StatusCode::OK, s.body(claim.as_ref()))
    }
}

async fn ops_route(State(loom): State<Arc<Loom>>) -> Response {
    let (status, body) = loom.serve_ops().await;
    Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::CACHE_CONTROL, "no-store")
        .body(body.into())
        .expect("a response with a valid status and headers")
}

/// The lifecycle-lens ops view (sp-lpw5ol): the snapshot the cockpit's `lc-view` pane wrote on
/// its last pass, rendered from the same `View` the pane drew — so the phone page and the pane
/// cannot disagree. Read from the scheduler's document under the runtime directory, drawn at the
/// time of the read; its age is that of its last write, or how late its writer is for a wake it is owed. Never runs `bd`.
fn lifecycle_snapshot(loom: &Loom) -> Result<(cockpit_ops::lcview::Snapshot, i64), String> {
    let dir = spira_config::cockpit_view_dir(std::path::Path::new(&loom.config().runtime_dir));
    let now = now_s();
    let socket = loom.config().scheduler_socket.trim().to_string();
    let writer_age = |now| {
        let reply = (!socket.is_empty())
            .then(|| {
                spira_config::scheduler_link::tasks(
                    std::path::Path::new(&socket),
                    &[spira_config::scheduler_link::COCKPIT_WRITER_TASK],
                )
                .ok()
            })
            .flatten();
        spira_config::scheduler_link::cockpit_writer_overdue(reply.as_deref(), now)
    };
    let (mut snap, age) = cockpit_ops::lcview::read_document_of(&dir, now, writer_age)
        .map_err(|e| format!("{e} — is the scheduler running?"))?;
    snap.now = now;
    Ok((snap, age))
}

/// The scheduler's `scheduler tasks` reply of the rows the cockpit readers use, asked off the async workers: the socket call
/// blocks for as long as its deadline. `None` is no answer.
async fn scheduler_reply(cfg: &Config) -> Option<String> {
    let socket = cfg.scheduler_socket.trim().to_string();
    if socket.is_empty() {
        return None;
    }
    tokio::task::spawn_blocking(move || {
        spira_config::scheduler_link::tasks(
            std::path::Path::new(&socket),
            &cockpit_ops::health::ages::reply_tasks(),
        )
        .ok()
    })
    .await
    .ok()
    .flatten()
}

/// The collector's snapshot as the broker retains it.
pub(crate) async fn cockpit_snapshot(broker_socket: &str) -> Result<String, String> {
    let socket = std::path::PathBuf::from(broker_socket);
    tokio::task::spawn_blocking(move || spira_pub::cockpit::read(&socket))
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| format!("cannot read {}: {e}", spira_pub::topics::COCKPIT_SNAPSHOT))
}

/// Work in flight, read from the collector's snapshot through the same `Flight` the pane
/// uses. A missing snapshot is the unreadable view (`?`), never an idle one.
async fn inflight(loom: &Loom) -> cockpit_ops::health::inflight::Flight {
    use cockpit_ops::health::{inflight::Flight, model::Snapshot};
    let text = cockpit_snapshot(&loom.config().broker_socket)
        .await
        .unwrap_or_default();
    let reply = scheduler_reply(loom.config()).await;
    let writer_age =
        spira_config::scheduler_link::cockpit_writer_overdue(reply.as_deref(), now_s());
    Flight::from_snapshot(&Snapshot::parse(&text), writer_age, LIFECYCLE_STALE_S)
}

/// Older than this, the page says the collector has stopped rather than showing old numbers as live.
pub(crate) const LIFECYCLE_STALE_S: i64 = 60;

async fn vm_round_route(
    State(loom): State<Arc<Loom>>,
    axum::extract::Path(batch): axum::extract::Path<String>,
) -> Response {
    const TAIL: u64 = 256 * 1024;
    let (snap, _) = match lifecycle_snapshot(&loom) {
        Ok(x) => x,
        Err(e) => return unavailable("round view", &e),
    };
    let Some(b) = snap
        .batches
        .iter()
        .find(|b| b.id == batch && !b.log.is_empty())
    else {
        return html_response(
            StatusCode::NOT_FOUND,
            "<!doctype html><p>no such round</p>".into(),
        );
    };
    let vm = snap
        .vm_runs
        .iter()
        .filter(|r| r.run == b.id || r.cmd.iter().any(|a| a.contains(&b.id)))
        .map(|r| r.vm.clone())
        .next()
        .unwrap_or_default();
    let log = match std::fs::File::open(&b.log) {
        Ok(mut f) => {
            use std::io::{Read, Seek, SeekFrom};
            let len = f.metadata().map(|m| m.len()).unwrap_or(0);
            let _ = f.seek(SeekFrom::Start(len.saturating_sub(TAIL)));
            let mut buf = Vec::new();
            let _ = f.read_to_end(&mut buf);
            String::from_utf8_lossy(&buf).into_owned()
        }
        Err(e) => format!("(log not readable: {e})"),
    };
    let members = b
        .members
        .iter()
        .filter(|m| !b.ejected.contains(m))
        .map(|m| format!("<a href=/beads/{0}>{0}</a>", stuck::esc(m)))
        .collect::<Vec<_>>()
        .join(" ");
    let live = snap.vm_runs.iter().any(|r| !r.held && r.run == b.id);
    let refresh = if live {
        "<meta http-equiv=refresh content=5>"
    } else {
        ""
    };
    html_response(
        StatusCode::OK,
        format!(
            "<!doctype html><meta charset=utf-8><meta name=viewport content='width=device-width,initial-scale=1'>{refresh}<title>{id}</title><style>body{{font:14px monospace;margin:8px;background:#111;color:#ddd}}a{{color:#8cf}}pre{{white-space:pre-wrap;word-break:break-all}}</style><h3>{repo} · {id}</h3><p>{phase} · VM {vm}</p><p>members {members}</p><p><a href=/>back</a></p><pre>{log}</pre>",
            id = stuck::esc(&b.id),
            repo = stuck::esc(&b.repo),
            phase = stuck::esc(&b.phase),
            vm = if vm.is_empty() { "—".to_string() } else { stuck::esc(&vm) },
            log = stuck::esc(&log),
        ),
    )
}

async fn lifecycle_api_route(State(loom): State<Arc<Loom>>) -> Response {
    let (status, body) = match lifecycle_snapshot(&loom) {
        Ok((snap, age)) => {
            let v = cockpit_ops::lcview::view(&snap);
            (StatusCode::OK, serde_json::json!({ "age_s": age, "stale": age > LIFECYCLE_STALE_S, "view": v, "inflight": inflight(&loom).await }).to_string())
        }
        Err(e) => (
            StatusCode::SERVICE_UNAVAILABLE,
            serde_json::json!({ "error": e }).to_string(),
        ),
    };
    Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::CACHE_CONTROL, "no-store")
        .body(body.into())
        .expect("a response with a valid status and headers")
}

/// The verbs the lifecycle socket does not serve: answered by the `spira-lc` CLI.
const CLI_ONLY: [&str; 1] = ["content"];

/// One lifecycle read as JSON within the page budget: in-process over the socket, or for a
/// verb it does not serve, the CLI.
async fn lc_json(loom: &Loom, args: &[&str]) -> Result<Value, String> {
    if args.first().is_some_and(|v| CLI_ONLY.contains(v)) {
        return lc_cli_json(loom, args).await;
    }
    let cfg = loom.config();
    let client = spira_store::lc_call::LcClient::for_bin(&cfg.lc)?;
    lc_answer_json(client, args, cfg.budget).await
}

/// `args` on `client`, bounded at `budget`, parsed as JSON.
async fn lc_answer_json(
    client: spira_store::lc_call::LcClient,
    args: &[&str],
    budget: Duration,
) -> Result<Value, String> {
    let argv: Vec<String> = args.iter().map(|a| a.to_string()).collect();
    let shown = args.join(" ");
    let call = tokio::task::spawn_blocking(move || client.at_most(budget).call(&argv));
    let reply = tokio::time::timeout(budget, call)
        .await
        .map_err(|_| format!("spira-lc {shown} over its {} ms budget", budget.as_millis()))?
        .map_err(|e| format!("spira-lc {shown}: {e}"))?
        .map_err(|e| format!("spira-lc {shown}: {e}"))?;
    if reply.code != 0 {
        return Err(format!(
            "spira-lc {shown} exited {}: {}",
            reply.code,
            reply.why().chars().take(300).collect::<String>()
        ));
    }
    serde_json::from_str(&reply.out).map_err(|e| format!("spira-lc {shown}: {e}"))
}

async fn lc_cli_json(loom: &Loom, args: &[&str]) -> Result<Value, String> {
    let cfg = loom.config();
    // FORK-EDGE: unserved verb content — bead content comes through the spira-lc CLI.
    let mut cmd = tokio::process::Command::new(&cfg.lc);
    cmd.args(args)
        .env("PATH", &cfg.path)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);
    let out = tokio::time::timeout(cfg.budget, cmd.output())
        .await
        .map_err(|_| {
            format!(
                "spira-lc {} over its {} ms budget",
                args.join(" "),
                cfg.budget.as_millis()
            )
        })?
        .map_err(|e| format!("could not run {}: {e}", cfg.lc))?;
    if !out.status.success() {
        return Err(format!(
            "spira-lc {} exited {}: {}",
            args.join(" "),
            out.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&out.stderr)
                .trim()
                .chars()
                .take(300)
                .collect::<String>()
        ));
    }
    serde_json::from_slice(&out.stdout).map_err(|e| format!("spira-lc {}: {e}", args.join(" ")))
}

#[cfg(target_os = "linux")]
type HostManager = Arc<runtime::units::SessionUnits>;

/// This process's connection to the user manager, opened once; `Err` says why there is none.
#[cfg(target_os = "linux")]
fn host_manager() -> Result<&'static HostManager, String> {
    static MANAGER: std::sync::OnceLock<Result<HostManager, String>> = std::sync::OnceLock::new();
    MANAGER
        .get_or_init(|| {
            runtime::units::SystemdUnits::connect(Arc::new(runtime::ports::WallClock))
                .map(Arc::new)
                .map_err(|e| e.to_string())
        })
        .as_ref()
        .map_err(Clone::clone)
}

fn host_units() -> Option<&'static dyn runtime::units::Units> {
    #[cfg(target_os = "linux")]
    {
        host_manager()
            .ok()
            .map(|m| &**m as &dyn runtime::units::Units)
    }
    #[cfg(not(target_os = "linux"))]
    {
        None
    }
}

fn host_changes() -> Result<Arc<dyn runtime::units::UnitChanges>, String> {
    #[cfg(target_os = "linux")]
    {
        host_manager().map(|m| m.clone() as Arc<dyn runtime::units::UnitChanges>)
    }
    #[cfg(not(target_os = "linux"))]
    {
        Err("no user manager on this platform".into())
    }
}

/// The store's round/batch views, loaded once and kept current by their watch on a thread of
/// their own; `Err` names why there are none.
fn store_views(loom: &Loom) -> Result<&'static store_view::Projection, String> {
    static VIEWS: std::sync::OnceLock<Result<Arc<store_view::Projection>, String>> =
        std::sync::OnceLock::new();
    let lc = loom.config().lc.clone();
    VIEWS
        .get_or_init(|| {
            let p = Arc::new(store_view::Projection::configured(
                spira_store::lc_call::LcClient::for_bin(&lc)?,
            )?);
            if let Err(e) = p.load() {
                eprintln!("loom: store views not loaded at boot: {e}");
            }
            let watcher = Arc::clone(&p);
            std::thread::spawn(move || {
                watcher.run(&std::sync::atomic::AtomicBool::new(false), &mut |_| {})
            });
            Ok(p)
        })
        .as_ref()
        .map(|p| &**p)
        .map_err(Clone::clone)
}

/// `queue batch show --repo <repo>`'s text from `views`.
fn batch_shown(views: &store_view::Projection, repo: &str) -> Result<String, String> {
    views
        .batch_view(repo)
        .map(|r| r.value.shown())
        .map_err(|e| format!("queue batch show --repo {repo}: {e}"))
}

fn now_s() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn html_response(status: StatusCode, body: String) -> Response {
    Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, "text/html; charset=utf-8")
        .header(header::CACHE_CONTROL, "no-store")
        .body(body.into())
        .expect("a response with a valid status and headers")
}

fn unavailable(what: &str, e: &str) -> Response {
    html_response(StatusCode::SERVICE_UNAVAILABLE, format!("<!doctype html><meta charset=utf-8><meta http-equiv=refresh content=10><p>{what} unavailable: {}</p>", stuck::esc(e)))
}

async fn stuck_rows(loom: &Loom) -> Result<(i64, Vec<stuck::Row>), String> {
    let (transitions, dwell, p95) = tokio::join!(
        lc_json(loom, &["ops-transitions"]),
        lc_json(loom, &["ops-view", "ops_dwell"]),
        lc_json(loom, &["ops-view", "ops_dwell_p95"])
    );
    let (transitions, dwell, p95) = (transitions?, dwell?, p95?);
    let rows = |v: &Value| v.as_array().cloned().unwrap_or_default();
    let now = stuck::num(&transitions["now"]).unwrap_or_else(now_s);
    Ok((
        now,
        stuck::build(
            now,
            &rows(&transitions["events"]),
            &rows(&dwell),
            &stuck::p95_map(&rows(&p95)),
        ),
    ))
}

fn page_bar(loom: &Loom) -> shell::Bar {
    now::bar(
        lifecycle_snapshot(loom).ok().map(|(s, _)| s).as_ref(),
        now_s(),
    )
}

async fn stuck_page_route(State(loom): State<Arc<Loom>>) -> Response {
    match stuck_rows(&loom).await {
        Ok((now, rows)) => html_response(
            StatusCode::OK,
            shell::with_bar(&stuck::render_page(now, &rows), &page_bar(&loom)),
        ),
        Err(e) => unavailable("stuck view", &e),
    }
}

async fn stuck_api_route(State(loom): State<Arc<Loom>>) -> Response {
    let (status, body) = match stuck_rows(&loom).await {
        Ok((now, rows)) => (
            StatusCode::OK,
            json!({ "now": now, "rows": rows.iter().map(stuck::row_json).collect::<Vec<_>>() })
                .to_string(),
        ),
        Err(e) => (
            StatusCode::SERVICE_UNAVAILABLE,
            json!({ "error": e }).to_string(),
        ),
    };
    Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::CACHE_CONTROL, "no-store")
        .body(body.into())
        .expect("a response with a valid status and headers")
}

async fn factory_page_route(State(loom): State<Arc<Loom>>) -> Response {
    html_response(
        StatusCode::OK,
        shell::wrap_foreign(include_str!("factory.html"), "factory", &page_bar(&loom)),
    )
}

async fn factory_api_route(State(loom): State<Arc<Loom>>) -> Response {
    let (status, body) = match loom.factory().await {
        Ok(floor) => (StatusCode::OK, floor.to_string()),
        Err(e) => (
            StatusCode::SERVICE_UNAVAILABLE,
            json!({ "error": e }).to_string(),
        ),
    };
    Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::CACHE_CONTROL, "no-store")
        .body(body.into())
        .expect("a response with a valid status and headers")
}

fn valid_bead_id(id: &str) -> bool {
    !id.is_empty()
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '.')
}

fn bead_rounds_html(snap: &cockpit_ops::lcview::Snapshot, id: &str) -> String {
    let mut rows: Vec<_> = snap
        .batches
        .iter()
        .filter(|b| b.members.iter().any(|m| m == id))
        .collect();
    rows.sort_by_key(|b| std::cmp::Reverse(b.opened_at.max(b.last_at)));
    if rows.is_empty() {
        return String::new();
    }
    let mut out = String::from("<div style=\"padding:.5rem .8rem\"><div class=dim>rounds</div>");
    for b in rows {
        let name = if b.log.is_empty() {
            stuck::esc(&b.id)
        } else {
            format!("<a href=/rounds/{0}>{0}</a>", stuck::esc(&b.id))
        };
        let outcome = if b.ejected.iter().any(|m| m == id) {
            "<span class=red>ejected</span>"
        } else {
            "in round"
        };
        out.push_str(&format!(
            "<div>{name} · {} · {} · {outcome}</div>",
            stuck::esc(&b.repo),
            stuck::esc(&b.state)
        ));
    }
    out.push_str("</div>");
    out
}

async fn stuck_bead_route(
    State(loom): State<Arc<Loom>>,
    axum::extract::Path(id): axum::extract::Path<String>,
) -> Response {
    if !valid_bead_id(&id) {
        return html_response(
            StatusCode::BAD_REQUEST,
            "<!doctype html><p>not a bead id</p>".into(),
        );
    }
    let rounds = lifecycle_snapshot(&loom)
        .map(|(s, _)| bead_rounds_html(&s, &id))
        .unwrap_or_default();
    match lc_json(&loom, &["ops-bead", &id]).await {
        Ok(d) if d.get("events").is_some() => html_response(
            StatusCode::OK,
            shell::with_bar(
                &stuck::render_bead(
                    stuck::num(&d["now"]).unwrap_or_else(now_s),
                    &id,
                    &d,
                    &rounds,
                ),
                &page_bar(&loom),
            ),
        ),
        Ok(_) => ask_page_or_missing(&loom, &id).await,
        Err(e) if e.contains("exited 1") => ask_page_or_missing(&loom, &id).await,
        Err(e) => unavailable("bead timeline", &e),
    }
}

async fn ask_page_or_missing(loom: &Loom, id: &str) -> Response {
    let missing = || {
        html_response(
            StatusCode::NOT_FOUND,
            "<!doctype html><p>no such bead</p>".into(),
        )
    };
    match lc_json(loom, &["show-ask", id]).await {
        Ok(ask) => {
            let content = lc_json(loom, &["content", "show", id, "--json"])
                .await
                .unwrap_or(Value::Null);
            html_response(
                StatusCode::OK,
                shell::with_bar(
                    &stuck::render_ask(now_s(), id, &ask, &content),
                    &page_bar(loom),
                ),
            )
        }
        Err(e) if e.contains("exited 1") => missing(),
        Err(e) => unavailable("ask", &e),
    }
}

async fn units_page_route(State(loom): State<Arc<Loom>>) -> Response {
    html_response(
        StatusCode::OK,
        shell::with_bar(
            &units::render_page(loom.units_snapshot().await.as_ref()),
            &page_bar(&loom),
        ),
    )
}

async fn units_api_route(State(loom): State<Arc<Loom>>) -> Response {
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::CACHE_CONTROL, "no-store")
        .body(
            units::snapshot_json(loom.units_snapshot().await.as_ref())
                .to_string()
                .into(),
        )
        .expect("a response with a valid status and headers")
}

async fn states_api_route(State(loom): State<Arc<Loom>>) -> Response {
    let (status, body) = match lifecycle_snapshot(&loom) {
        Ok((snap, age)) => (
            StatusCode::OK,
            states::api_json(&cockpit_ops::lcview::view(&snap), age).to_string(),
        ),
        Err(e) => (
            StatusCode::SERVICE_UNAVAILABLE,
            json!({ "error": e }).to_string(),
        ),
    };
    Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::CACHE_CONTROL, "no-store")
        .body(body.into())
        .expect("a response with a valid status and headers")
}

/// The `(bead, phase)` WORKING rows the pane reads, or why they could not be read.
async fn working_rows(loom: &Loom) -> (Vec<(String, String)>, Option<String>) {
    match lc_json(loom, &["list", "--state", "WORKING"])
        .await
        .and_then(|v| spira_store::lc_state::parse_rows(&v.to_string()))
    {
        Ok(rows) => (
            rows.into_iter()
                .map(|r| (r.bead_id, r.phase.unwrap_or_else(|| "?".into())))
                .collect(),
            None,
        ),
        Err(e) => (Vec::new(), Some(format!("phases unknown: {e}"))),
    }
}

async fn dwarves_data(
    loom: &Loom,
) -> Result<
    (
        cockpit_ops::health::model::Snapshot,
        Vec<(String, String)>,
        Option<String>,
    ),
    String,
> {
    let text = cockpit_snapshot(&loom.config().broker_socket).await?;
    let (working, note) = working_rows(loom).await;
    Ok((
        cockpit_ops::health::model::Snapshot::parse_at(&text, now_s()),
        working,
        note,
    ))
}

async fn goodput_data(loom: &Loom) -> Result<(cockpit_ops::health::model::Snapshot, i64), String> {
    let text = cockpit_snapshot(&loom.config().broker_socket).await?;
    Ok((cockpit_ops::health::model::Snapshot::parse(&text), now_s()))
}

async fn goodput_page_route(State(loom): State<Arc<Loom>>) -> Response {
    match goodput_data(&loom).await {
        Ok((snap, now)) => {
            let bar = lifecycle_snapshot(&loom)
                .map_or_else(|_| shell::Bar::default(), |(s, _)| now::bar(Some(&s), now));
            html_response(
                StatusCode::OK,
                shell::with_bar(&goodput::render_page(&snap, now), &bar),
            )
        }
        Err(e) => unavailable("goodput view", &e),
    }
}

async fn goodput_api_route(State(loom): State<Arc<Loom>>) -> Response {
    let (status, body) = match goodput_data(&loom).await {
        Ok((snap, now)) => (StatusCode::OK, goodput::render_json(&snap, now).to_string()),
        Err(e) => (
            StatusCode::SERVICE_UNAVAILABLE,
            serde_json::json!({ "error": e }).to_string(),
        ),
    };
    Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::CACHE_CONTROL, "no-store")
        .body(body.into())
        .expect("a response with a valid status and headers")
}

async fn dwarves_page_route(State(loom): State<Arc<Loom>>) -> Response {
    match dwarves_data(&loom).await {
        Ok((snap, working, note)) => {
            let bar = lifecycle_snapshot(&loom).map_or_else(
                |_| shell::Bar::default(),
                |(s, _)| now::bar(Some(&s), now_s()),
            );
            html_response(
                StatusCode::OK,
                shell::with_bar(
                    &dwarves::render_page(&snap, &working, note.as_deref()),
                    &bar,
                ),
            )
        }
        Err(e) => unavailable("dwarves view", &e),
    }
}

async fn dwarves_api_route(State(loom): State<Arc<Loom>>) -> Response {
    let (status, body) = match dwarves_data(&loom).await {
        Ok((snap, working, note)) => {
            let mut v = dwarves::render_json(&snap, &working);
            v["note"] = serde_json::json!(note);
            (StatusCode::OK, v.to_string())
        }
        Err(e) => (
            StatusCode::SERVICE_UNAVAILABLE,
            serde_json::json!({ "error": e }).to_string(),
        ),
    };
    Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::CACHE_CONTROL, "no-store")
        .body(body.into())
        .expect("a response with a valid status and headers")
}

async fn round_route(
    State(loom): State<Arc<Loom>>,
    axum::extract::Path((repo, batch)): axum::extract::Path<(String, String)>,
) -> Response {
    if let Some(b) = forge_batches(&loom)
        .await
        .into_iter()
        .find(|b| b.repo == repo && b.key == batch)
    {
        let target = format!("{}/{}", b.repo, b.run);
        let fetch = {
            let loom = loom.clone();
            async move { broker_json(&loom, &["read", "run-jobs", &target]).await }
        };
        let ci = loom.forge_ci.ci(&b, fetch).await;
        let snap = lifecycle_snapshot(&loom).ok().map(|(snap, _)| snap);
        let page = forge_rounds::render_detail(
            now_s(),
            &b,
            &ci,
            snap.as_ref().map_or("", |s| s.forge_base.as_str()),
        );
        let bar = snap
            .map(|snap| now::bar(Some(&snap), now_s()))
            .unwrap_or_default();
        return html_response(StatusCode::OK, shell::with_bar(&page, &bar));
    }
    match lifecycle_snapshot(&loom) {
        Ok((snap, _)) => match snap
            .batches
            .iter()
            .find(|b| b.id == batch && b.repo == repo)
        {
            Some(b) => html_response(
                StatusCode::OK,
                shell::with_bar(
                    &now::render_round(&snap, b),
                    &now::bar(Some(&snap), now_s()),
                ),
            ),
            None => html_response(
                StatusCode::NOT_FOUND,
                "<!doctype html><p>no such round</p>".into(),
            ),
        },
        Err(_) => html_response(
            StatusCode::NOT_FOUND,
            "<!doctype html><p>no such round</p>".into(),
        ),
    }
}

async fn broker_json(loom: &Loom, args: &[&str]) -> Result<Value, String> {
    let cfg = loom.config();
    let bin = cfg.broker.clone();
    let mut cmd = tokio::process::Command::new(&bin);
    cmd.args(args)
        .env("PATH", &cfg.path)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);
    let out = tokio::time::timeout(cfg.budget, cmd.output())
        .await
        .map_err(|_| {
            format!(
                "broker {} over its {} ms budget",
                args.join(" "),
                cfg.budget.as_millis()
            )
        })?
        .map_err(|e| format!("could not run {bin}: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "broker {} exited {}: {}",
            args.join(" "),
            out.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&out.stderr)
                .trim()
                .chars()
                .take(300)
                .collect::<String>()
        ));
    }
    serde_json::from_slice(&out.stdout).map_err(|e| format!("broker {}: {e}", args.join(" ")))
}

fn forge_queue_dir(loom: &Loom) -> std::path::PathBuf {
    std::path::Path::new(&loom.config().run).join("queue")
}

/// Every forge batch on record, each repo's open one as `queue batch show` gives it and its ended
/// ones as `queue batch show --ended` does, both from the store views.
async fn forge_batches(loom: &Loom) -> Vec<forge_rounds::Batch> {
    let dir = forge_queue_dir(loom);
    let mut open = std::collections::BTreeMap::new();
    let mut ended = std::collections::BTreeMap::new();
    for repo in forge_rounds::repos(&dir) {
        let views = store_views(loom);
        open.insert(
            repo.clone(),
            views.clone().and_then(|v| batch_shown(v, &repo)),
        );
        let closed =
            views.and_then(|v| ended_shown(v, &dir.join(&repo), &repo, forge_rounds::CLOSED_SHOWN));
        ended.insert(repo, closed);
    }
    forge_rounds::read_all(&dir, &open, &ended)
}

/// The queue's archive of a forge batch closed before the batch records were on the store.
const CLOSED_ARCHIVE: &str = "closed-pr";

/// `queue batch show --repo <repo> --ended <n>`'s text: the store's ended forge batches and the
/// queue's closed-PR archives in `queue_dir`, newest opened first, `n` of them, each record
/// followed by a blank line. A view the store cannot vouch for could not say.
fn ended_shown(
    views: &store_view::Projection,
    queue_dir: &std::path::Path,
    repo: &str,
    n: usize,
) -> Result<String, String> {
    let ended = views
        .batch_view_ended(repo)
        .map_err(|e| format!("queue batch show --repo {repo} --ended: {e}"))?;
    let mut records: Vec<String> = ended.value.iter().map(store_view::Record::render).collect();
    match std::fs::read_dir(queue_dir) {
        Ok(entries) => {
            for e in entries
                .flatten()
                .filter(|e| e.file_name().to_string_lossy().starts_with(CLOSED_ARCHIVE))
            {
                let text = std::fs::read_to_string(e.path())
                    .map_err(|err| format!("{}: {err}", e.path().display()))?;
                records.push(
                    text.lines()
                        .filter(|l| l.contains('='))
                        .map(|l| format!("{l}\n"))
                        .collect(),
                );
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(format!("{}: {e}", queue_dir.display())),
    }
    let opened = |r: &str| {
        r.lines()
            .find_map(|l| l.strip_prefix("opened="))
            .and_then(|o| o.trim().parse::<i64>().ok())
            .unwrap_or(0)
    };
    records.sort_by_key(|r| std::cmp::Reverse(opened(r)));
    Ok(records
        .into_iter()
        .take(n)
        .map(|r| format!("{r}\n"))
        .collect())
}

async fn rounds_page_route(State(loom): State<Arc<Loom>>) -> Response {
    let window = rounds::WINDOW_S.to_string();
    let forge = forge_rounds::render_list(now_s(), &forge_batches(&loom).await);
    match loom.batches(&["--window", &window]).await {
        Ok((batches, stale)) => {
            let page = rounds::render_list(now_s(), &batches, stale.as_deref()).replacen(
                "</main>",
                &format!("{forge}</main>"),
                1,
            );
            html_response(StatusCode::OK, shell::with_bar(&page, &page_bar(&loom)))
        }
        Err(e) => {
            let page = shell::shell("rounds", "Rounds", 15, &format!("<header><h1>Rounds</h1></header><main><p class=dim>round records unavailable: {}</p>{forge}</main>", stuck::esc(&e)));
            html_response(
                StatusCode::OK,
                shell::with_bar(&page, &shell::Bar::default()),
            )
        }
    }
}

fn log_param(uri: &axum::http::Uri) -> Option<String> {
    uri.query()?
        .split('&')
        .find_map(|kv| kv.strip_prefix("log="))
        .filter(|v| safe_id(v))
        .map(str::to_string)
}

fn safe_id(id: &str) -> bool {
    !id.is_empty()
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '.' || c == '_')
}

/// The round, its pass logs and the selected log (default newest); `None` is a 404.
async fn round_detail(
    loom: &Loom,
    id: &str,
) -> Result<Option<(Value, Option<String>, Vec<std::path::PathBuf>)>, String> {
    let (rows, stale) = loom.batches(&["--batch", id]).await?;
    let Some(batch) = rows.into_iter().next() else {
        return Ok(None);
    };
    let heads: Vec<String> = batch["passes"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|p| p["head"].as_str().map(str::to_string))
        .collect();
    let logs = rounds::pass_logs(
        &loom.config().run,
        id,
        &heads,
        batch["log"].as_str().unwrap_or(""),
    );
    Ok(Some((batch, stale, logs)))
}

fn pick_log<'a>(
    logs: &'a [std::path::PathBuf],
    want: Option<&str>,
) -> Option<&'a std::path::PathBuf> {
    match want {
        Some(w) => logs.iter().find(|p| rounds::stem(p) == w),
        None => logs.last(),
    }
}

async fn round_page_route(
    State(loom): State<Arc<Loom>>,
    axum::extract::Path(id): axum::extract::Path<String>,
    uri: axum::http::Uri,
) -> Response {
    if !safe_id(&id) {
        return html_response(
            StatusCode::BAD_REQUEST,
            "<!doctype html><p>not a round id</p>".into(),
        );
    }
    match round_detail(&loom, &id).await {
        Ok(Some((batch, stale, logs))) => {
            let chosen = pick_log(&logs, log_param(&uri).as_deref());
            let detail = rounds::Detail {
                now: now_s(),
                batch: &batch,
                logs: logs
                    .iter()
                    .map(|p| (rounds::stem(p), rounds::read_pass_log(p)))
                    .collect(),
                selected: chosen.map(|p| rounds::stem(p)),
                tail: chosen.map(|p| rounds::tail(p)).unwrap_or_default(),
            };
            html_response(
                StatusCode::OK,
                shell::with_bar(
                    &rounds::render_detail(&detail, stale.as_deref()),
                    &page_bar(&loom),
                ),
            )
        }
        Ok(None) => html_response(
            StatusCode::NOT_FOUND,
            "<!doctype html><p>no such round</p>".into(),
        ),
        Err(e) => unavailable("round", &e),
    }
}

async fn round_api_route(
    State(loom): State<Arc<Loom>>,
    axum::extract::Path(id): axum::extract::Path<String>,
) -> Response {
    let json_response = |status, body: Value| {
        Response::builder()
            .status(status)
            .header(header::CONTENT_TYPE, "application/json")
            .header(header::CACHE_CONTROL, "no-store")
            .body(body.to_string().into())
            .expect("a response with a valid status and headers")
    };
    if !safe_id(&id) {
        return json_response(
            StatusCode::BAD_REQUEST,
            json!({ "error": "not a round id" }),
        );
    }
    match round_detail(&loom, &id).await {
        Ok(Some((batch, stale, logs))) => {
            let detail = rounds::Detail {
                now: now_s(),
                batch: &batch,
                logs: logs
                    .iter()
                    .map(|p| (rounds::stem(p), rounds::read_pass_log(p)))
                    .collect(),
                selected: None,
                tail: String::new(),
            };
            let mut body = rounds::detail_json(&detail);
            body["stale"] = json!(stale);
            json_response(StatusCode::OK, body)
        }
        Ok(None) => json_response(StatusCode::NOT_FOUND, json!({ "error": "no such round" })),
        Err(e) => json_response(StatusCode::SERVICE_UNAVAILABLE, json!({ "error": e })),
    }
}

async fn round_log_route(
    State(loom): State<Arc<Loom>>,
    axum::extract::Path(id): axum::extract::Path<String>,
    uri: axum::http::Uri,
) -> Response {
    let plain = |status, body: String| {
        Response::builder()
            .status(status)
            .header(header::CONTENT_TYPE, "text/plain; charset=utf-8")
            .header(header::CACHE_CONTROL, "no-store")
            .body(body.into())
            .expect("a response with a valid status and headers")
    };
    if !safe_id(&id) {
        return plain(StatusCode::BAD_REQUEST, "not a round id".into());
    }
    let batch = loom
        .batches(&["--batch", &id])
        .await
        .ok()
        .and_then(|(rows, _)| rows.into_iter().next())
        .unwrap_or(Value::Null);
    let heads = batch["passes"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|p| p["head"].as_str().map(str::to_string))
        .collect::<Vec<_>>();
    let logs = rounds::pass_logs(
        &loom.config().run,
        &id,
        &heads,
        batch["log"].as_str().unwrap_or(""),
    );
    match pick_log(&logs, log_param(&uri).as_deref()) {
        Some(p) => plain(StatusCode::OK, rounds::tail(p)),
        None => plain(StatusCode::NOT_FOUND, "no such pass log".into()),
    }
}

/// The file a `/shots/<bead>/<tip>/<file>` request names under `run/shots`, or `None` for anything
/// that is not a bead id, a full commit name and a plain `.png` name.
pub fn shot_path(run: &str, bead: &str, tip: &str, file: &str) -> Option<std::path::PathBuf> {
    let plain = |s: &str, extra: &[char]| {
        !s.is_empty()
            && s.chars()
                .all(|c| c.is_ascii_alphanumeric() || extra.contains(&c))
    };
    let stem = file.strip_suffix(".png")?;
    let ok = !run.is_empty()
        && plain(bead, &['-', '.'])
        && !bead.starts_with('.')
        && tip.len() == 40
        && tip.bytes().all(|b| b.is_ascii_hexdigit())
        && plain(stem, &['-', '_']);
    ok.then(|| {
        std::path::Path::new(run)
            .join("shots")
            .join(bead)
            .join(tip)
            .join(file)
    })
}

async fn shot_route(
    State(loom): State<Arc<Loom>>,
    axum::extract::Path((bead, tip, file)): axum::extract::Path<(String, String, String)>,
) -> Response {
    let status = |code: StatusCode| {
        Response::builder()
            .status(code)
            .body(axum::body::Body::empty())
            .expect("a response with a valid status")
    };
    let Some(path) = shot_path(&loom.config().run, &bead, &tip, &file) else {
        return status(StatusCode::BAD_REQUEST);
    };
    match tokio::task::spawn_blocking(move || std::fs::read(path))
        .await
        .unwrap_or_else(|_| Err(std::io::ErrorKind::Other.into()))
    {
        Ok(bytes) => Response::builder()
            .status(StatusCode::OK)
            .header(header::CONTENT_TYPE, "image/png")
            .header(header::CACHE_CONTROL, "no-store")
            .body(bytes.into())
            .expect("a response with a valid status and headers"),
        Err(_) => status(StatusCode::NOT_FOUND),
    }
}

async fn next_route(State(loom): State<Arc<Loom>>, uri: axum::http::Uri) -> Response {
    let fragment = uri.query().is_some_and(|q| {
        q.split('&')
            .any(|kv| kv == "fragment" || kv.starts_with("fragment="))
    });
    let (mut snap, age) = match lifecycle_snapshot(&loom) {
        Ok(x) => x,
        Err(e) => return unavailable("overview", &e),
    };
    let now = now_s();
    // The retained values are read fresh, so the bar is live; the
    // overview draws it once, on the round it names.
    let passes = (loom.rounds)()
        .map(|values| spira_pub::round::passes(&values))
        .unwrap_or_default();
    if let Some(p) =
        spira_pub::round::newest(&passes).and_then(cockpit_ops::lcview::PassProgress::from_json)
    {
        snap.progress = Some(p);
    }
    snap.loom_base = Some(String::new());
    let view = cockpit_ops::lcview::view(&snap);
    let flight = inflight(&loom).await;
    let held = loom.units_held();
    let units = match held.as_ref() {
        None => now::UnitsState::Pending,
        Some(u) => now::UnitsState::Held {
            snap: &u.snap,
            age_s: u.age.as_secs() as i64,
            stale: u.due,
        },
    };
    let page = next::Page {
        snap: &snap,
        view: &view,
        flight: &flight,
        units: &units,
        now,
        age_s: age,
    };
    let (ctype, body) = if fragment {
        ("application/json", next::fragment(&page))
    } else {
        ("text/html; charset=utf-8", next::page(&page))
    };
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, ctype)
        .header(header::CACHE_CONTROL, "no-store")
        .body(body.into())
        .expect("a response with a valid status and headers")
}

pub fn router(loom: Arc<Loom>) -> Router {
    Router::new()
        .route("/shots/{bead}/{tip}/{file}", get(shot_route))
        .route("/rounds/{batch}", get(vm_round_route))
        .route("/api/lifecycle", get(lifecycle_api_route))
        .route("/stuck", get(stuck_page_route))
        .route("/api/stuck", get(stuck_api_route))
        .route("/factory", get(factory_page_route))
        .route("/api/factory", get(factory_api_route))
        .route("/beads/{id}", get(stuck_bead_route))
        .route("/units", get(units_page_route))
        .route("/api/units", get(units_api_route))
        .route("/api/states", get(states_api_route))
        .route("/rounds", get(rounds_page_route))
        .route("/rounds/spira/{id}", get(round_page_route))
        .route("/rounds/spira/{id}/log", get(round_log_route))
        .route("/api/rounds/spira/{id}", get(round_api_route))
        .route("/api/ops", get(ops_route))
        .route("/dwarves", get(dwarves_page_route))
        .route("/goodput", get(goodput_page_route))
        .route("/api/goodput", get(goodput_api_route))
        .route("/api/dwarves", get(dwarves_api_route))
        .route("/", get(next_route))
        .route("/rounds/{repo}/{batch}", get(round_route))
        .with_state(loom)
}

/// Must exceed the longest gap between idle requests, so an idle minute retires no
/// blocking-pool thread only to start another for the next request.
pub const BLOCKING_KEEP_ALIVE: Duration = Duration::from_secs(3600);

pub fn server_runtime_with(keep_alive: Duration) -> std::io::Result<tokio::runtime::Runtime> {
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .thread_keep_alive(keep_alive)
        .build()
}

pub fn server_runtime() -> std::io::Result<tokio::runtime::Runtime> {
    server_runtime_with(BLOCKING_KEEP_ALIVE)
}

#[cfg(test)]
mod runtime_tests {
    use super::server_runtime_with;
    use std::sync::mpsc;
    use std::thread::ThreadId;
    use std::time::Duration;

    struct ExitSignal(mpsc::Sender<()>);
    impl Drop for ExitSignal {
        fn drop(&mut self) {
            let _ = self.0.send(());
        }
    }
    thread_local! { static EXIT: std::cell::RefCell<Option<ExitSignal>> = const { std::cell::RefCell::new(None) }; }

    /// Two blocking calls; returns both thread ids and whether the first thread exited in between.
    fn two_calls(keep_alive: Duration, wait: Duration) -> (ThreadId, ThreadId, bool) {
        let rt = server_runtime_with(keep_alive).expect("runtime");
        let (tx, rx) = mpsc::channel();
        let first = rt
            .block_on(rt.spawn_blocking(move || {
                EXIT.with(|e| *e.borrow_mut() = Some(ExitSignal(tx)));
                std::thread::current().id()
            }))
            .expect("first");
        let exited = rx.recv_timeout(wait).is_ok();
        let second = rt
            .block_on(rt.spawn_blocking(|| std::thread::current().id()))
            .expect("second");
        (first, second, exited)
    }

    #[test_id(ttzmf93)]
    #[test]
    fn a_blocking_thread_outlives_a_gap_shorter_than_its_keep_alive_and_retires_past_it() {
        let (a, b, exited) = two_calls(Duration::from_millis(30), Duration::from_millis(500));
        assert!(exited, "the idle thread must retire past its keep-alive");
        assert_ne!(a, b);
        let (a, b, exited) = two_calls(Duration::from_secs(60), Duration::from_millis(80));
        assert!(!exited);
        assert_eq!(a, b);
    }
}

#[cfg(test)]
mod shot_path_tests {
    use super::shot_path;

    const TIP: &str = "0123456789abcdef0123456789abcdef01234567";

    #[test_id(t6igpfn)]
    #[test]
    fn only_a_bead_a_full_tip_and_a_plain_png_name_resolve() {
        let ok = shot_path("r", "sp-ab.1", TIP, "index-390.png").expect("a valid shot");
        assert_eq!(
            ok,
            std::path::Path::new("r/shots/sp-ab.1")
                .join(TIP)
                .join("index-390.png")
        );
        for (b, t, f) in [
            ("..", TIP, "a.png"),
            ("sp-a", "abc", "a.png"),
            ("sp-a", TIP, "../a.png"),
            ("sp-a", TIP, "a.txt"),
            ("sp-a/b", TIP, "a.png"),
            ("sp-a", TIP, ".png"),
        ] {
            assert!(shot_path("r", b, t, f).is_none(), "{b} {t} {f}");
        }
        assert!(shot_path("", "sp-a", TIP, "a.png").is_none());
    }
}

#[cfg(test)]
pub(crate) mod in_process_tests {
    use super::*;
    use crate::ops::check_sentinel;
    use runtime::units::{ScriptedUnits, UnitFacts, UnitState};
    use spira_store::lc_call::{LcClient, Reply, Transport};

    struct Scripted(Vec<(&'static str, i32, String)>);

    impl Transport for Scripted {
        fn exchange(&self, argv: &[String], _: Option<&str>, _: Duration) -> Result<Reply, String> {
            let key = argv.iter().take(2).cloned().collect::<Vec<_>>().join(" ");
            self.0
                .iter()
                .find(|(k, _, _)| key == *k || argv.first().map(String::as_str) == Some(*k))
                .map(|(_, code, out)| Reply {
                    code: *code,
                    out: out.clone(),
                    err: String::new(),
                    read_ended: false,
                })
                .ok_or_else(|| format!("unscripted {argv:?}"))
        }
    }

    fn client(answers: Vec<(&'static str, i32, String)>) -> LcClient {
        LcClient::over(Arc::new(Scripted(answers)), true)
    }

    #[test_id(tvgyzbt)]
    #[tokio::test]
    async fn a_served_read_is_answered_over_the_socket_and_a_refusal_is_an_error() {
        let c = client(vec![
            ("ops-transitions", 0, "{\"edges\":[]}".into()),
            ("show-ask", 3, "no such ask".into()),
        ]);
        assert_eq!(
            lc_answer_json(c.clone(), &["ops-transitions"], Duration::from_secs(2))
                .await
                .unwrap(),
            json!({"edges": []})
        );
        let e = lc_answer_json(c, &["show-ask", "sp-x"], Duration::from_secs(2))
            .await
            .unwrap_err();
        assert!(e.contains("exited 3") && e.contains("no such ask"), "{e}");
    }

    /// A throwaway broker retaining `body` as the cockpit snapshot.
    pub(crate) fn retaining(body: &str) -> testkit::broker::Broker {
        let broker = testkit::broker::Broker::up();
        let socket = broker.socket().to_path_buf();
        let held = [(
            spira_pub::topics::COCKPIT_SNAPSHOT.to_string(),
            spira_pub::cockpit::payload(body).to_string(),
        )];
        // The blocking client cannot be driven from inside a test's async runtime.
        std::thread::spawn(move || testkit::broker::retain(&socket, &held))
            .join()
            .unwrap();
        broker
    }

    pub(crate) fn test_config() -> Config {
        Config {
            broker_socket: "nonexistent-broker".into(),
            lc: "spira-lc".into(),
            path: String::new(),
            budget: Duration::from_secs(2),
            cache: Duration::from_secs(60),
            addr: String::new(),
            run: "nonexistent-run".into(),
            scheduler_socket: String::new(),
            runtime_dir: "nonexistent-runtime".into(),
            instance: "test".into(),
            systemctl: "systemctl".into(),
            metrics_endpoint: None,
            victorialogs_url: String::new(),
            broker: String::new(),
            units_install: String::new(),
            transitions: Err("not pinned in this test".into()),
        }
    }

    #[test_id(tbzcv4x)]
    #[tokio::test]
    async fn refreshing_the_units_snapshot_five_times_starts_the_installer_once() {
        let d = testkit::TempDir::new("loom-units-once");
        let starts = d.join("starts");
        testkit::write_exe(
            d.join("units-install"),
            &format!(
                "#!/bin/sh\necho start >> '{}'\necho a.service\n",
                starts.display()
            ),
        );
        std::fs::create_dir(d.join("desired")).unwrap();
        let cfg = Config {
            cache: Duration::ZERO,
            systemctl: d.join("no-systemctl").display().to_string(),
            units_install: d.join("units-install").display().to_string(),
            ..test_config()
        };
        let source = HostUnitsSource::following(
            cfg.clone(),
            Box::new(|| Err("no manager in this test".into())),
        );
        let loom = Arc::new(Loom::with_units(
            cfg,
            Arc::new(|_| Ok(Default::default())),
            Arc::new(source),
        ));
        for _ in 0..5 {
            loom.units_snapshot().await;
        }
        assert_eq!(std::fs::read_to_string(starts).unwrap().lines().count(), 1);
    }

    /// A units source that reads nothing: it counts takes and hears what the test signals.
    #[derive(Default)]
    struct CountingUnits {
        takes: std::sync::atomic::AtomicUsize,
        heard: std::sync::atomic::AtomicU64,
        lost: std::sync::Mutex<Option<String>>,
        unsettled: AtomicBool,
        /// When set, every take is dated here and holds a timer's job last successful then.
        taken_at: std::sync::atomic::AtomicI64,
        rechecks: std::sync::atomic::AtomicUsize,
        /// When set, every take is dated `UNITS_RECHECK_AFTER` ago, so no test waits for it to age.
        backdate: AtomicBool,
        recheck_unsettled: AtomicBool,
        change_during_recheck: AtomicBool,
        history: std::sync::Mutex<units::History>,
    }

    impl CountingUnits {
        fn takes(&self) -> usize {
            self.takes.load(Ordering::SeqCst)
        }

        fn rechecks(&self) -> usize {
            self.rechecks.load(Ordering::SeqCst)
        }

        fn store_run(&self, unit: &str, t: i64) {
            self.history
                .lock()
                .unwrap()
                .insert(&units::store_row(unit, t));
        }
    }

    fn job_listing() -> units::Listing {
        let live = [(
            "job.timer".to_string(),
            units::Live {
                active: "active".into(),
                ..Default::default()
            },
        )]
        .into();
        units::Listing {
            names: vec!["job.service".into(), "job.timer".into()],
            live,
            declared: None,
            errors: vec![],
        }
    }

    impl UnitsSource for CountingUnits {
        fn changes(&self) -> Result<u64, String> {
            match self.lost.lock().unwrap().clone() {
                Some(why) => Err(why),
                None => Ok(self.heard.load(Ordering::SeqCst)),
            }
        }

        fn take(
            &self,
        ) -> std::pin::Pin<Box<dyn std::future::Future<Output = units_source::Taken> + Send + '_>>
        {
            self.takes.fetch_add(1, Ordering::SeqCst);
            Box::pin(async move {
                let at = Some(self.taken_at.load(Ordering::SeqCst)).filter(|t| *t > 0);
                let history = self.history.lock().unwrap();
                let rows = at.map_or_else(
                    || units::snapshot(&job_listing(), now_s(), &history).rows,
                    timer_job_rows,
                );
                let age = if self.backdate.load(Ordering::SeqCst) {
                    UNITS_RECHECK_AFTER
                } else {
                    Duration::ZERO
                };
                let taken = std::time::Instant::now()
                    .checked_sub(age)
                    .expect("the host has been up longer than the recheck delay");
                let snap = units::Snapshot {
                    taken,
                    now: at.unwrap_or_else(now_s),
                    rows,
                    foreign: 0,
                    errors: vec![],
                };
                units_source::Taken {
                    snap,
                    settled: !self.unsettled.load(Ordering::SeqCst),
                    history_rev: history.revision(),
                }
            })
        }

        fn recheck(
            &self,
            after_rev: u64,
        ) -> std::pin::Pin<
            Box<dyn std::future::Future<Output = Option<units_source::Taken>> + Send + '_>,
        > {
            self.rechecks.fetch_add(1, Ordering::SeqCst);
            Box::pin(async move {
                if self.change_during_recheck.load(Ordering::SeqCst) {
                    self.heard.fetch_add(1, Ordering::SeqCst);
                }
                let history = self.history.lock().unwrap();
                let settled = !self.recheck_unsettled.load(Ordering::SeqCst);
                (!settled || history.revision() > after_rev).then(|| units_source::Taken {
                    snap: units::snapshot(&job_listing(), now_s(), &history),
                    settled,
                    history_rev: history.revision(),
                })
            })
        }
    }

    /// `job.service` as built at `at`: run every 300 s by an active timer, the last run then.
    fn timer_job_rows(at: i64) -> Vec<units::Row> {
        let names = vec!["job.service".to_string(), "job.timer".to_string()];
        let live = [(
            "job.timer".to_string(),
            units::Live {
                active: "active".into(),
                ..Default::default()
            },
        )]
        .into();
        let runs: Vec<Value> = (0..5)
            .map(|i| json!({"unit": "job.service", "t": at - i * 300, "result": "success"}))
            .collect();
        units::build(at, &[], None, &names, &live, &units::parse_execs(&runs)).0
    }

    #[test_id(tbq7iaw)]
    #[tokio::test]
    async fn both_reads_judge_a_held_take_at_the_present_without_retaking() {
        let (loom, source) = counting_loom();
        let then = now_s() - 3600;
        source.taken_at.store(then, Ordering::SeqCst);
        assert!(!timer_job_rows(then)[0].stale, "on time when it was taken");
        held_then_settled(&loom).await;
        for snap in [
            held_then_settled(&loom).await.unwrap().snap,
            loom.units_snapshot().await,
        ] {
            assert!(snap.now >= then + 3600);
            assert_eq!(
                (snap.rows[0].stale, snap.rows[0].verdict),
                (true, units::Verdict::Late)
            );
        }
        assert_eq!(source.takes(), 1);
    }

    #[test_id(t4lp72z)]
    #[tokio::test]
    async fn a_host_take_with_a_failed_read_is_unsettled() {
        let d = testkit::TempDir::new("loom-units-unsettled");
        std::fs::create_dir(d.join("desired")).unwrap();
        let cfg = Config {
            systemctl: d.join("no-systemctl").display().to_string(),
            units_install: d.join("no-installer").display().to_string(),
            ..test_config()
        };
        let taken = HostUnitsSource::following(cfg, Box::new(|| Err("none".into())))
            .take()
            .await;
        assert!(!taken.settled);
        assert!(
            taken
                .snap
                .errors
                .iter()
                .any(|e| e.starts_with("unit list:")),
            "{:?}",
            taken.snap.errors
        );
    }

    /// A zero cache, so every call is past it.
    fn counting_loom() -> (Arc<Loom>, Arc<CountingUnits>) {
        let source = Arc::new(CountingUnits::default());
        let cfg = Config {
            cache: Duration::ZERO,
            ..test_config()
        };
        (
            Arc::new(Loom::with_units(
                cfg,
                Arc::new(|_| Ok(Default::default())),
                source.clone(),
            )),
            source,
        )
    }

    /// `units_held`, then any refresh it started run to its end.
    async fn held_then_settled(loom: &Arc<Loom>) -> Option<UnitsReading> {
        let held = loom.units_held();
        while loom.units_refreshing.load(Ordering::Acquire) {
            tokio::task::yield_now().await;
        }
        held
    }

    #[test_id(t6q7wc2)]
    #[tokio::test]
    async fn a_held_units_snapshot_is_retaken_only_after_a_signalled_change() {
        let (loom, source) = counting_loom();
        held_then_settled(&loom).await;
        let again = held_then_settled(&loom).await.unwrap();
        loom.units_snapshot().await;
        assert_eq!(
            source.takes(),
            1,
            "no change signalled between calls past the cache"
        );
        assert!(!again.due, "current however old");
        source.heard.fetch_add(1, Ordering::SeqCst);
        assert!(held_then_settled(&loom).await.unwrap().due);
        held_then_settled(&loom).await;
        assert_eq!(source.takes(), 2);
    }

    #[test_id(tnmnmhm)]
    #[tokio::test]
    async fn with_changes_not_followed_the_snapshot_expires_by_age_and_says_why() {
        let (loom, source) = counting_loom();
        *source.lost.lock().unwrap() = Some("bus closed the connection".into());
        held_then_settled(&loom).await;
        let held = held_then_settled(&loom).await.unwrap();
        assert_eq!(source.takes(), 2);
        assert!(held.due);
        assert!(
            held.snap
                .errors
                .iter()
                .any(|e| e.starts_with("not following unit changes (bus closed the connection)")),
            "{:?}",
            held.snap.errors
        );
        let page = loom.units_snapshot().await;
        assert_eq!(source.takes(), 3);
        assert_eq!(
            page.errors.len(),
            1,
            "named once, not once per read: {:?}",
            page.errors
        );
    }

    #[test_id(tj3ak4e)]
    #[tokio::test]
    async fn an_unsettled_take_is_retaken_past_the_cache() {
        let (loom, source) = counting_loom();
        source.unsettled.store(true, Ordering::SeqCst);
        held_then_settled(&loom).await;
        held_then_settled(&loom).await;
        assert_eq!(source.takes(), 2);
    }

    fn job_row(snap: &units::Snapshot) -> &units::Row {
        snap.rows
            .iter()
            .find(|r| r.unit == "job.service")
            .expect("a job.service row")
    }

    #[test_id(toqsvp4)]
    #[tokio::test]
    async fn a_run_stored_after_the_take_is_shown_by_one_recheck_with_no_retake() {
        let (loom, source) = counting_loom();
        source.backdate.store(true, Ordering::SeqCst);
        let page = loom.units_snapshot().await;
        assert_eq!(job_row(&page).last_success, None);
        let ran = now_s() - 5;
        source.store_run("job.service", ran);
        assert!(
            held_then_settled(&loom).await.unwrap().due,
            "a pending recheck marks the reading stale"
        );
        let second = held_then_settled(&loom).await.unwrap();
        assert_eq!((source.takes(), source.rechecks()), (1, 1));
        assert_eq!(job_row(&second.snap).last_success, Some(ran));
        assert!(!second.due);
        assert!(
            second.age >= UNITS_RECHECK_AFTER,
            "the reading is as old as its take"
        );
        held_then_settled(&loom).await;
        loom.units_snapshot().await;
        assert_eq!((source.takes(), source.rechecks()), (1, 1));
    }

    #[test_id(tdxsmlf)]
    #[tokio::test]
    async fn a_take_younger_than_the_recheck_delay_is_not_rechecked() {
        let (loom, source) = counting_loom();
        held_then_settled(&loom).await;
        source.store_run("job.service", now_s());
        assert!(!held_then_settled(&loom).await.unwrap().due);
        loom.units_snapshot().await;
        assert_eq!((source.takes(), source.rechecks()), (1, 0));
    }

    #[test_id(t1ia4n3)]
    #[tokio::test]
    async fn a_recheck_that_finds_nothing_new_keeps_the_held_rows_and_is_not_repeated() {
        let (loom, source) = counting_loom();
        source.backdate.store(true, Ordering::SeqCst);
        let then = now_s() - 60;
        source.taken_at.store(then, Ordering::SeqCst);
        loom.units_snapshot().await;
        assert!(held_then_settled(&loom).await.unwrap().due);
        for _ in 0..2 {
            let held = held_then_settled(&loom).await.unwrap();
            assert!(!held.due);
            assert_eq!(job_row(&held.snap).last_success, Some(then));
        }
        let page = loom.units_snapshot().await;
        assert_eq!(job_row(&page).last_success, Some(then));
        assert_eq!((source.takes(), source.rechecks()), (1, 1));
    }

    /// A settled take, then one run stored late and the recheck that finds it, with `set` applied to
    /// the source first. Returns the takes made by the end of the read after the recheck.
    async fn takes_after_a_recheck(set: fn(&CountingUnits) -> &AtomicBool) -> usize {
        let (loom, source) = counting_loom();
        source.backdate.store(true, Ordering::SeqCst);
        loom.units_snapshot().await;
        source.store_run("job.service", now_s());
        set(&source).store(true, Ordering::SeqCst);
        held_then_settled(&loom).await;
        assert_eq!((source.takes(), source.rechecks()), (1, 1));
        held_then_settled(&loom).await;
        source.takes()
    }

    #[test_id(t66xq9z)]
    #[tokio::test]
    async fn an_unsettled_recheck_leaves_the_take_to_be_retaken_past_the_cache() {
        assert_eq!(takes_after_a_recheck(|s| &s.recheck_unsettled).await, 2);
    }

    #[test_id(t2bc3hp)]
    #[tokio::test]
    async fn a_run_the_unfinished_recheck_missed_is_shown_by_a_retake_past_the_cache() {
        let (loom, source) = counting_loom();
        source.backdate.store(true, Ordering::SeqCst);
        loom.units_snapshot().await;
        source.recheck_unsettled.store(true, Ordering::SeqCst);
        held_then_settled(&loom).await;
        assert_eq!((source.takes(), source.rechecks()), (1, 1));
        let ran = now_s() - 5;
        source.store_run("job.service", ran);
        let page = loom.units_snapshot().await;
        assert_eq!(source.takes(), 2);
        assert_eq!(job_row(&page).last_success, Some(ran));
        assert_eq!(source.heard.load(Ordering::SeqCst), 0, "no unit changed");
    }

    #[test_id(tna71p7)]
    #[tokio::test]
    async fn a_change_signalled_during_a_recheck_still_causes_a_retake() {
        assert_eq!(takes_after_a_recheck(|s| &s.change_during_recheck).await, 2);
    }

    fn serve_claim_snapshot(run: &std::path::Path, ids: &[&str], at: i64) {
        use cockpit_ops::lcview::{apply_claim_views, ClaimView, Row, Snapshot};
        let mut s = Snapshot {
            now: at,
            ..Default::default()
        };
        for id in ids {
            let claim = ClaimView {
                verdict: spira_claim::verdicts::Kind::Claimable,
                blocker: None,
                runes: vec!["builder".into()],
            };
            s.rows.push(Row {
                id: id.to_string(),
                state: "READY".into(),
                claim: Some(claim),
                ..Default::default()
            });
        }
        apply_claim_views(&mut s);
        plant_document(run, &serde_json::to_string(&s).unwrap(), at);
    }

    /// The scheduler's document under the runtime directory `runtime`, last touched at `touched`.
    fn plant_document(runtime: &std::path::Path, body: &str, touched: i64) {
        let path = cockpit_ops::lcview::document_path(&spira_config::cockpit_view_dir(runtime));
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, body).unwrap();
        std::fs::File::open(&path)
            .unwrap()
            .set_modified(std::time::UNIX_EPOCH + Duration::from_secs(touched.max(0) as u64))
            .unwrap();
    }

    #[test_id(tvcka0x)]
    #[tokio::test]
    async fn the_overview_chip_names_the_sources_failing_in_the_latest_gather_and_no_total() {
        let d = testkit::TempDir::new("loom-serve-failing");
        let cfg = Config {
            run: d.path().to_str().unwrap().into(),
            runtime_dir: d.path().to_str().unwrap().into(),
            ..test_config()
        };
        let loom = Arc::new(Loom::with_limits(cfg, Arc::new(|_| Ok(Default::default()))));
        async fn body(loom: &Arc<Loom>) -> String {
            let r = next_route(State(loom.clone()), "/".parse().unwrap()).await;
            String::from_utf8(
                axum::body::to_bytes(r.into_body(), usize::MAX)
                    .await
                    .unwrap()
                    .to_vec(),
            )
            .unwrap()
        }
        let old = serde_json::json!({"now": now_s(), "release": "", "world": "", "base": "", "rows": [], "meta": {}, "on_base": {}, "ceiling": 0, "tails": {}, "errors": [], "store_errors": [], "failures": 2849});
        plant_document(d.path(), &old.to_string(), now_s());
        let b = body(&loom).await;
        assert!(
            !b.contains("source failure") && !b.contains("source failing") && !b.contains("2849")
        );
        let one = serde_json::json!({"now": now_s(), "release": "", "world": "", "base": "", "rows": [], "meta": {}, "on_base": {}, "ceiling": 0, "tails": {}, "errors": [], "store_errors": [], "failed": ["victorialogs: refused"]});
        plant_document(d.path(), &one.to_string(), now_s());
        let b = body(&loom).await;
        assert!(
            b.contains("chip bad") && b.contains("1 source failing: victorialogs: refused"),
            "{b}"
        );
        let two = serde_json::json!({"now": now_s(), "release": "", "world": "", "base": "", "rows": [], "meta": {}, "on_base": {}, "ceiling": 0, "tails": {}, "errors": [], "store_errors": [], "failed": ["a<b", "c&d"]});
        plant_document(d.path(), &two.to_string(), now_s());
        let b = body(&loom).await;
        assert!(
            b.contains("title=\"a&lt;b\nc&amp;d\"") && b.contains("2 source"),
            "{b}"
        );
    }

    #[test_id(tmutz19)]
    #[tokio::test]
    async fn api_ops_claimable_keys_follow_the_claim_view_and_go_unknown_when_it_is_stale() {
        let d = testkit::TempDir::new("loom-serve-ops");
        let broker = retaining("SP_NEXT_N='1'\nSP_READY='1'\nSP_NEXT0='P0 a sp-z t'\nSP_NEXT1='P0 a sp-y t'\nSP_NEXT7='P0 a sp-x t'\nSP_NEXTRA='keep'\n");
        let cfg = Config {
            run: d.path().to_str().unwrap().into(),
            runtime_dir: d.path().to_str().unwrap().into(),
            broker_socket: broker.socket().display().to_string(),
            ..test_config()
        };
        async fn served(cfg: &Config) -> Value {
            let loom = Loom::with_limits(cfg.clone(), Arc::new(|_| Ok(Default::default())));
            serde_json::from_str(&loom.serve_ops().await.1).unwrap()
        }

        serve_claim_snapshot(d.path(), &["sp-a", "sp-b", "sp-c", "sp-d"], now_s());
        let four = served(&cfg).await;
        assert!(four["cockpit_env_error"].is_null(), "{four}");
        assert_eq!(
            (four["SP_NEXT_N"].as_str(), four["SP_READY"].as_str()),
            (Some("4"), Some("4"))
        );
        assert!(four["SP_NEXT3"].is_string() && four.get("SP_NEXT7").is_none());
        assert_eq!(
            four["SP_NEXTRA"], "keep",
            "a key that merely starts with SP_NEXT passes through"
        );

        serve_claim_snapshot(d.path(), &["sp-a"], now_s());
        let one = served(&cfg).await;
        assert_eq!(one["SP_NEXT_N"], "1");
        assert!(
            one["SP_NEXT0"].is_string() && one.get("SP_NEXT1").is_none(),
            "{one}"
        );

        serve_claim_snapshot(d.path(), &["sp-a"], now_s() - LIFECYCLE_STALE_S - 5);
        let stale = served(&cfg).await;
        assert!(
            stale.get("SP_NEXT_N").is_none() && stale.get("SP_READY").is_none(),
            "an old claim view is unknown, not current: {stale}"
        );
    }

    #[test_id(tct3hp5)]
    #[tokio::test]
    async fn the_lifecycle_handler_serves_the_scheduler_document_and_ages_it_by_its_last_touch() {
        let d = testkit::TempDir::new("loom-lifecycle-doc");
        let loom = Arc::new(Loom::with_limits(
            Config {
                run: d.path().to_str().unwrap().into(),
                runtime_dir: d.path().to_str().unwrap().into(),
                ..test_config()
            },
            Arc::new(|_| Ok(Default::default())),
        ));
        async fn served(loom: &Arc<Loom>) -> (StatusCode, Value) {
            let r = lifecycle_api_route(State(loom.clone())).await;
            let status = r.status();
            (
                status,
                serde_json::from_slice(
                    &axum::body::to_bytes(r.into_body(), usize::MAX)
                        .await
                        .unwrap(),
                )
                .unwrap(),
            )
        }
        let (status, none) = served(&loom).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
        assert!(
            none["error"]
                .as_str()
                .unwrap()
                .contains("spira-cockpit/snapshot.json"),
            "the absent document is named: {none}"
        );

        let quiet = serde_json::json!({"now": now_s() - 3600, "release": "", "world": "", "base": "", "rows": [], "meta": {}, "on_base": {}, "ceiling": 0, "tails": {}, "errors": [], "store_errors": []});
        plant_document(d.path(), &quiet.to_string(), now_s() - 5);
        let (status, fresh) = served(&loom).await;
        assert_eq!(
            (status, fresh["stale"].clone()),
            (StatusCode::OK, json!(false)),
            "an old read, touched five seconds ago, is current: {fresh}"
        );

        plant_document(
            d.path(),
            &quiet.to_string(),
            now_s() - LIFECYCLE_STALE_S - 30,
        );
        let (_, old) = served(&loom).await;
        assert_eq!(old["stale"], json!(true), "{old}");
    }

    /// The status line of a `GET path` served by the real router.
    async fn router_status(path: &str) -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            axum::serve(listener, router(Arc::new(Loom::new(test_config())))).await
        });
        let request = format!("GET {path} HTTP/1.1\r\nHost: loom\r\nConnection: close\r\n\r\n");
        let status = tokio::task::spawn_blocking(move || {
            use std::io::{BufRead, Write};
            let mut stream = std::net::TcpStream::connect(addr).unwrap();
            stream.write_all(request.as_bytes()).unwrap();
            let mut line = String::new();
            std::io::BufReader::new(stream)
                .read_line(&mut line)
                .unwrap();
            line.trim_end().to_string()
        })
        .await
        .unwrap();
        server.abort();
        status
    }

    #[test_id(tnlgn35)]
    #[tokio::test]
    async fn no_page_links_to_a_retired_path_and_the_retired_paths_are_not_found() {
        let d = testkit::TempDir::new("loom-no-retired-links");
        let broker = retaining("SP_AT='1'\n");
        let loom = Arc::new(Loom::with_limits(
            Config {
                run: d.path().to_str().unwrap().into(),
                runtime_dir: d.path().to_str().unwrap().into(),
                broker_socket: broker.socket().display().to_string(),
                ..test_config()
            },
            Arc::new(|_| Ok(Default::default())),
        ));
        let log = d.join("r1.log");
        std::fs::write(&log, "building\n").unwrap();
        let doc = serde_json::json!({"now": now_s(), "release": "", "world": "", "base": "", "rows": [], "meta": {}, "on_base": {}, "ceiling": 0, "tails": {}, "errors": [], "store_errors": [],
            "batches": [{"id": "r1", "state": "OPEN", "last_at": 0, "members": ["sp-a"], "repo": "spira", "log": log.to_str().unwrap()}]});
        plant_document(d.path(), &doc.to_string(), now_s());
        async fn html(r: Response) -> String {
            assert_eq!(r.status(), StatusCode::OK);
            String::from_utf8(
                axum::body::to_bytes(r.into_body(), usize::MAX)
                    .await
                    .unwrap()
                    .to_vec(),
            )
            .unwrap()
        }
        let forge = forge_rounds::Batch {
            repo: "deck".into(),
            pr: "12".into(),
            members: vec![("sp-a".into(), "abc".into())],
            ..Default::default()
        };
        let (units_loom, _) = counting_loom();
        let at = now_s() - 7200;
        let stuck_rows = stuck::build(
            now_s(),
            &[],
            &[
                json!({"bead_id": "sp-a", "state": "WORKING", "holds": "[]", "entered_at": at, "p95_s": 60, "samples": 20}),
            ],
            &Default::default(),
        );
        assert!(!stuck_rows.is_empty(), "the stuck page draws a row to link");
        let bead = json!({"bead": {"state": "WORKING", "holds": "[]", "title": "t", "gate_key": "waits on sp-abcd12"}, "events": []});
        let batch = json!({"batch_id": "r1", "state": "OPEN", "members": [{"bead_id": "sp-a"}]});
        let round = rounds::Detail {
            now: now_s(),
            batch: &batch,
            logs: Vec::new(),
            selected: None,
            tail: String::new(),
        };
        let pages = [
            (
                "/",
                html(next_route(State(loom.clone()), "/".parse().unwrap()).await).await,
            ),
            (
                "/rounds/{batch}",
                html(vm_round_route(State(loom.clone()), axum::extract::Path("r1".into())).await)
                    .await,
            ), // not a path: route URL
            (
                "/rounds/{repo}/{batch}",
                forge_rounds::render_detail(now_s(), &forge, &forge_rounds::CiView::NoRun, ""),
            ), // not a path: route URL
            ("/stuck", stuck::render_page(now_s(), &stuck_rows)), // not a path: route URL
            (
                "/beads/{id}",
                stuck::render_bead(now_s(), "sp-a", &bead, ""),
            ), // not a path: route URL
            (
                "/beads/{ask}",
                stuck::render_ask(
                    now_s(),
                    "sp-q",
                    &json!({"state": "OPEN", "work_bead": "sp-a"}),
                    &Value::Null,
                ),
            ), // not a path: route URL
            (
                "/rounds",
                rounds::render_list(now_s(), std::slice::from_ref(&batch), None),
            ), // not a path: route URL
            ("/rounds/spira/{id}", rounds::render_detail(&round, None)), // not a path: route URL
            (
                "/units",
                html(units_page_route(State(units_loom)).await).await,
            ), // not a path: route URL
            (
                "/dwarves",
                html(dwarves_page_route(State(loom.clone())).await).await,
            ), // not a path: route URL
            (
                "/goodput",
                html(goodput_page_route(State(loom.clone())).await).await,
            ), // not a path: route URL
            (
                "/factory",
                html(factory_page_route(State(loom.clone())).await).await,
            ), // not a path: route URL
        ];
        for (path, page) in pages {
            let bare = page.replace(['"', '\''], "");
            assert!(bare.contains("href=/"), "{path} has links to judge: {page}");
            for retired in [
                "href=/next",
                "href=/lifecycle",
                "href=/states",
                "href=/stuck/",
            ] {
                assert!(!bare.contains(retired), "{path} carries {retired}");
            }
        }
        assert_eq!(
            router_status("/factory").await,
            "HTTP/1.1 200 OK",
            "the probe reaches the router"
        ); // not a path: route URL
        for path in ["/next", "/next/", "/lifecycle", "/states", "/stuck/sp-a"] {
            // not a path: route URLs
            assert_eq!(
                router_status(path).await,
                "HTTP/1.1 404 Not Found",
                "{path}"
            );
        }
    }

    // covers: UC-cockpit-observability-52
    #[test_id(to8j2ns)]
    #[tokio::test]
    async fn the_served_page_header_carries_the_week_alone_though_the_document_still_names_a_concierge(
    ) {
        let d = testkit::TempDir::new("loom-lifecycle-week");
        let loom = Arc::new(Loom::with_limits(
            Config {
                run: d.path().to_str().unwrap().into(),
                runtime_dir: d.path().to_str().unwrap().into(),
                ..test_config()
            },
            Arc::new(|_| Ok(Default::default())),
        ));
        let now = now_s();
        let doc = serde_json::json!({"now": now, "release": "", "world": "", "base": "", "rows": [], "meta": {}, "on_base": {}, "ceiling": 0, "tails": {}, "errors": [], "store_errors": [],
            "week": {"pct": 13, "full": {"At": now + 101_000}, "resets_at": now + 538_200, "observed_at": now},
            "concierge": {"session": "sess-1", "state": "none", "items_filed": "0", "retry_at": 0, "state_mtime": null, "sweep_skipped": false}});
        plant_document(d.path(), &doc.to_string(), now);
        let r = next_route(State(loom.clone()), "/?fragment=1".parse().unwrap()).await;
        let page: Value = serde_json::from_slice(
            &axum::body::to_bytes(r.into_body(), usize::MAX)
                .await
                .unwrap(),
        )
        .unwrap();
        let head = page["head"].as_str().unwrap();
        for want in [
            "<div class=week>week <span class=grn>13%</span>",
            "full in ~1d4h",
            "resets 6d5h",
        ] {
            assert!(head.contains(want), "{want}: {head}");
        }
        assert!(!head.contains("concierge"), "{head}");
    }

    #[test_id(t72ais3)]
    #[tokio::test]
    async fn the_served_overview_draws_the_pass_from_the_rounds_retained_progress() {
        let d = testkit::TempDir::new("loom-round-progress");
        let now = now_s();
        let sha = "a".repeat(40);
        let value = json!({"kind": "open", "progress": {"round": sha, "phase": "suites",
            "tests": {"done": 7, "total": 40, "red": []}, "suites_started": now - 60,
            "cap": 900, "updated_at": now}})
        .to_string();
        let loom = Arc::new(
            Loom::with_limits(
                Config {
                    run: d.path().to_str().unwrap().into(),
                    runtime_dir: d.path().to_str().unwrap().into(),
                    ..test_config()
                },
                Arc::new(|_| Ok(Default::default())),
            )
            .reading_rounds(move || {
                Ok(
                    [("round/spira/r-1".to_string(), value.clone().into_bytes())]
                        .into_iter()
                        .collect(),
                )
            }),
        );
        let doc = serde_json::to_string(&cockpit_ops::lcview::Snapshot {
            now,
            batches: vec![cockpit_ops::lcview::BatchRow {
                id: "r-1".into(),
                repo: "spira".into(),
                state: "CI_RUNNING".into(),
                opened_at: now - 300,
                last_at: now - 5,
                members: vec!["sp-a".into()],
                ..Default::default()
            }],
            ..Default::default()
        })
        .unwrap();
        plant_document(d.path(), &doc, now);
        let r = next_route(State(loom.clone()), "/".parse().unwrap()).await;
        let page = String::from_utf8(
            axum::body::to_bytes(r.into_body(), usize::MAX)
                .await
                .unwrap()
                .to_vec(),
        )
        .unwrap();
        assert!(page.contains("7/40 tests"), "{page}");
    }

    #[test_id(t3u7kbk)]
    #[tokio::test]
    async fn the_served_page_header_carries_the_collectors_cpu_from_the_document() {
        let d = testkit::TempDir::new("loom-collect-cpu");
        let loom = Arc::new(Loom::with_limits(
            Config {
                run: d.path().to_str().unwrap().into(),
                runtime_dir: d.path().to_str().unwrap().into(),
                ..test_config()
            },
            Arc::new(|_| Ok(Default::default())),
        ));
        let now = now_s();
        let doc = serde_json::json!({"now": now, "release": "", "world": "", "base": "", "rows": [], "meta": {}, "on_base": {}, "ceiling": 0, "tails": {}, "errors": [], "store_errors": [], "collect_cpu_ms_s": 12});
        plant_document(d.path(), &doc.to_string(), now);
        let r = next_route(State(loom.clone()), "/?fragment=1".parse().unwrap()).await;
        let page: Value = serde_json::from_slice(
            &axum::body::to_bytes(r.into_body(), usize::MAX)
                .await
                .unwrap(),
        )
        .unwrap();
        let head = page["head"].as_str().unwrap();
        assert!(head.contains("collect 12ms/s"), "{head}");
    }

    struct Counted(
        std::sync::atomic::AtomicUsize,
        Vec<(&'static str, i32, String)>,
    );

    impl Transport for Counted {
        fn exchange(&self, argv: &[String], _: Option<&str>, _: Duration) -> Result<Reply, String> {
            self.0.fetch_add(1, Ordering::SeqCst);
            let key = argv.join(" ");
            let edge = |from: &str, event: &str, to: &str| {
                json!([{"from": from, "event": event, "to": to}]).to_string()
            };
            let (code, out) = match key.as_str() {
                "ops-graph --machine bead" => (0, edge("READY", "Claim", "WORKING")),
                "ops-graph --machine batch" => (0, edge("OPEN", "Abandon", "ABANDONED")),
                "ops-graph --machine ask" => (0, edge("OPEN", "Answer", "ANSWERED")),
                "ops-graph --machine mending" => (0, edge("WAITING", "Pickup", "MENDING")),
                "ops-transitions --machine bead" | "ops-transitions --machine batch" => {
                    (0, json!({"now": 1, "events": []}).to_string())
                }
                "list --live" | "list --batches" | "list-asks" | "mending list --live" => {
                    (0, "[]".to_string())
                }
                other => return Err(format!("unscripted {other}")),
            };
            let (code, out) = self
                .1
                .iter()
                .find(|(k, _, _)| *k == key)
                .map(|(_, c, o)| (*c, o.clone()))
                .unwrap_or((code, out));
            Ok(Reply {
                code,
                out,
                err: String::new(),
                read_ended: false,
            })
        }
    }

    #[test_id(tatwy8h)]
    #[tokio::test]
    async fn the_factory_is_held_for_the_cache_and_a_failed_build_is_not_held() {
        let loom = Loom::with_limits(
            test_config(),
            Arc::new(|_| {
                Ok(std::collections::BTreeMap::from([(
                    "SPIRA_COLD_PAR".to_string(),
                    "9".to_string(),
                )]))
            }),
        );
        let refused = Arc::new(Counted(
            Default::default(),
            vec![("ops-graph --machine ask", 3, "refused".into())],
        ));
        let e = loom
            .factory_via(|| Ok(LcClient::over(refused.clone(), true)), None)
            .await
            .unwrap_err();
        assert!(e.contains("ops-graph --machine ask"), "{e}");

        let healthy = Arc::new(Counted(Default::default(), vec![]));
        let first = loom
            .factory_via(|| Ok(LcClient::over(healthy.clone(), true)), None)
            .await
            .unwrap();
        let reads = healthy.0.load(Ordering::SeqCst);
        assert!(
            reads >= 10,
            "the refusal left nothing held, so the healthy build read afresh: {reads}"
        );
        assert_eq!(
            first["components"]
                .as_array()
                .unwrap()
                .iter()
                .find(|c| c["id"] == "build-dir")
                .unwrap()["queues"][0]["config"],
            9,
            "limits come from the config"
        );
        let second = loom
            .factory_via(|| Ok(LcClient::over(healthy.clone(), true)), None)
            .await
            .unwrap();
        assert_eq!(
            healthy.0.load(Ordering::SeqCst),
            reads,
            "the second viewer is served from the held build"
        );
        assert_eq!(first, second);
    }

    #[derive(Default)]
    struct Followed(
        std::sync::Mutex<Vec<String>>,
        std::sync::Mutex<bool>,
        std::sync::Condvar,
    );

    impl Followed {
        fn end_long_poll(&self) {
            *self.1.lock().unwrap() = true;
            self.2.notify_all();
        }
    }

    impl Transport for Followed {
        fn exchange(&self, argv: &[String], _: Option<&str>, _: Duration) -> Result<Reply, String> {
            self.0.lock().unwrap().push(argv.join(" "));
            let out = match argv[0].as_str() {
                "rc" => json!({ "ok": { "items": [], "list_rev": 5 } }).to_string(),
                "watch" => {
                    drop(
                        self.2
                            .wait_while(self.1.lock().unwrap(), |ended| !*ended)
                            .unwrap(),
                    );
                    json!({ "progress_rev": 5 }).to_string()
                }
                _ => "[]".to_string(),
            };
            Ok(Reply {
                code: 0,
                out,
                err: String::new(),
                read_ended: false,
            })
        }
    }

    #[test_id(trwf4dx)]
    #[tokio::test]
    async fn a_second_factory_build_with_no_store_change_asks_the_store_for_no_list() {
        let followed = Arc::new(Followed::default());
        let views = Arc::new(store_view::Projection::new(
            LcClient::over(followed.clone(), true),
            Duration::from_secs(30),
            Arc::new(std::time::Instant::now),
        ));
        views.load().unwrap();
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let watch = {
            let (v, s) = (views.clone(), stop.clone());
            std::thread::spawn(move || v.run(&s, &mut |_| {}))
        };
        // clock-safe: a cap on the wait for the watch thread to start
        for _ in 0..6000 {
            if views.watching() {
                break;
            }
            // clock-safe: a poll interval under that cap
            std::thread::sleep(Duration::from_millis(5));
        }
        let loom = Loom::with_limits(
            Config {
                cache: Duration::ZERO,
                ..test_config()
            },
            Arc::new(|_| Ok(std::collections::BTreeMap::new())),
        );
        struct Recording(Counted, std::sync::Mutex<Vec<String>>);
        impl Transport for Recording {
            fn exchange(
                &self,
                argv: &[String],
                stdin: Option<&str>,
                d: Duration,
            ) -> Result<Reply, String> {
                self.1.lock().unwrap().push(argv.join(" "));
                self.0.exchange(argv, stdin, d)
            }
        }
        let counted = Arc::new(Recording(
            Counted(Default::default(), vec![]),
            std::sync::Mutex::new(Vec::new()),
        ));
        loom.factory_via(|| Ok(LcClient::over(counted.clone(), true)), Some(&views))
            .await
            .unwrap();
        let first = counted.1.lock().unwrap().len();
        loom.factory_via(|| Ok(LcClient::over(counted.clone(), true)), Some(&views))
            .await
            .unwrap();
        stop.store(true, Ordering::Relaxed);
        followed.end_long_poll();
        watch.join().unwrap();
        let sent = counted.1.lock().unwrap().clone();
        assert!(
            first > 0 && sent.len() >= 2 * first - 2,
            "the builds did read the store for what the views do not hold: {sent:?}"
        );
        assert!(
            !sent
                .iter()
                .any(|a| a.starts_with("list --live") || a.starts_with("list --batches")),
            "{sent:?}"
        );
        let asked_batches = followed
            .0
            .lock()
            .unwrap()
            .iter()
            .filter(|a| a.starts_with("list --batches"))
            .count();
        assert_eq!(
            asked_batches, 1,
            "the store was asked for the rounds once, however many builds followed"
        );
    }

    fn fleet_ceiling(floor: &Value) -> Value {
        floor["components"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["id"] == "dwarf-session")
            .unwrap()["queues"][0]["config"]
            .clone()
    }

    #[test_id(ti3lr5j)]
    #[tokio::test]
    async fn a_limit_changed_in_the_file_reaches_the_same_loom_when_the_cache_ages_out_and_a_reader_error_fails_the_build(
    ) {
        let reads = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let n = reads.clone();
        let reader: Limits = Arc::new(move |keys| {
            let asked: Vec<&str> = keys.iter().map(String::as_str).collect();
            assert_eq!(
                asked,
                factory::LIMIT_KEYS,
                "the floor asks for exactly the limit keys"
            );
            let live = |v: &str| {
                Ok(std::collections::BTreeMap::from([(
                    "SPIRA_MAX_LIVE_DWARVES".to_string(),
                    v.to_string(),
                )]))
            };
            match n.fetch_add(1, Ordering::SeqCst) {
                0 => live("8"),
                1 => live("9"),
                _ => Err("config no longer resolves".to_string()),
            }
        });
        let loom = Loom::with_limits(
            Config {
                cache: Duration::ZERO,
                ..test_config()
            },
            reader,
        );
        let healthy = Arc::new(Counted(Default::default(), vec![]));
        assert_eq!(
            fleet_ceiling(
                &loom
                    .factory_via(|| Ok(LcClient::over(healthy.clone(), true)), None)
                    .await
                    .unwrap()
            ),
            8
        );
        assert_eq!(
            fleet_ceiling(
                &loom
                    .factory_via(|| Ok(LcClient::over(healthy.clone(), true)), None)
                    .await
                    .unwrap()
            ),
            9
        );
        let e = loom
            .factory_via(|| Ok(LcClient::over(healthy.clone(), true)), None)
            .await
            .unwrap_err();
        assert_eq!(e, "config no longer resolves");
    }

    #[test_id(tybel5k)]
    #[test]
    fn the_printed_config_is_byte_identical_for_equal_values_and_carries_no_limit_key() {
        let (a, b) = (test_config().render_pinned(), test_config().render_pinned());
        assert_eq!(a, b);
        assert!(a.starts_with("SPIRA_LOOM_ADDR=\nSPIRA_LOOM_BUDGET_MS=2000\nSPIRA_LOOM_CACHE_S=60\nSPIRA_LC_BIN=spira-lc\n"), "{a}");
        for k in factory::LIMIT_KEYS {
            assert!(
                !a.contains(k),
                "{k} is read fresh, so it is not a pinned value"
            );
        }
        let moved = Config {
            addr: "127.0.0.1:1".into(),
            ..test_config()
        }
        .render_pinned();
        assert_ne!(a, moved);
    }

    #[test_id(txzd1zc)]
    #[tokio::test]
    async fn the_factory_page_carries_the_bar_the_tabs_and_the_fetch_of_the_factory_json() {
        let loom = Arc::new(Loom::new(test_config()));
        let res = factory_page_route(State(loom)).await;
        assert_eq!(res.status(), StatusCode::OK);
        let html = String::from_utf8(
            axum::body::to_bytes(res.into_body(), usize::MAX)
                .await
                .unwrap()
                .to_vec(),
        )
        .unwrap();
        assert!(html.contains("class=lm-top"), "the bar");
        assert!(
            html.contains("<a href=\"/factory\" class=on aria-current=page>Factory</a>"),
            "the tabs, Factory current"
        );
        assert!(
            html.contains("fetch(\"/api/factory\""),
            "the page reads the factory JSON itself"
        );
    }

    async fn goodput_routes(
        snapshot: Option<&str>,
    ) -> ((StatusCode, String), (StatusCode, String)) {
        let run = testkit::TempDir::new("loom-goodput");
        let broker = snapshot.map(retaining);
        let mut cfg = test_config();
        cfg.run = run.path().to_string_lossy().into_owned();
        if let Some(broker) = &broker {
            cfg.broker_socket = broker.socket().display().to_string();
        }
        let loom = Arc::new(Loom::new(cfg));
        let read = |res: Response| async move {
            let status = res.status();
            (
                status,
                String::from_utf8(
                    axum::body::to_bytes(res.into_body(), usize::MAX)
                        .await
                        .unwrap()
                        .to_vec(),
                )
                .unwrap(),
            )
        };
        (
            read(goodput_api_route(State(loom.clone())).await).await,
            read(goodput_page_route(State(loom)).await).await,
        )
    }

    /// A control socket answering every request with `reply`, as the scheduler frames it.
    fn scheduler_saying(path: &std::path::Path, reply: String) {
        use std::io::{BufRead, Write};
        let listener = std::os::unix::net::UnixListener::bind(path).unwrap();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let mut stream = stream.unwrap();
                std::io::BufReader::new(&stream)
                    .read_line(&mut String::new())
                    .unwrap();
                write!(
                    stream,
                    "{{\"exit_code\":0,\"len\":{}}}\n{reply}",
                    reply.len()
                )
                .unwrap();
            }
        });
    }

    #[test_id(tkv8c9t)]
    #[tokio::test]
    async fn work_in_flight_is_fresh_by_the_writers_last_fire_and_the_dwarves_page_reads_ages() {
        let run = testkit::TempDir::new("loom-writer");
        let now = now_s();
        let broker = retaining(&format!("SP_AT='1000000000'\nSP_INFLIGHT_WORLD='running'\nSP_INFLIGHT_SEG='1 dwarf'\nSP_DWARF_N='1'\nSP_DWARF0_BEAD='sp-a'\nSP_DWARF0_MIN='{}'\n", now - 600));
        let socket = run.join("c.sock");
        scheduler_saying(
            &socket,
            format!(
                r#"{{"tasks":[{{"name":"cockpit-tier-5s","next_due_at":{}}}]}}"#,
                (now - 3) * 1000
            ),
        );
        let with = |scheduler_socket: String| {
            Loom::new(Config {
                run: run.path().to_string_lossy().into_owned(),
                broker_socket: broker.socket().display().to_string(),
                scheduler_socket,
                ..test_config()
            })
        };

        let live = with(socket.display().to_string());
        assert!(inflight(&live).await.readable, "an old SP_AT says nothing");
        let (snap, _, _) = dwarves_data(&live).await.unwrap();
        assert_eq!(snap.get("SP_DWARF0_MIN"), Some("10"));
        assert!(
            !inflight(&with(run.join("absent.sock").display().to_string()))
                .await
                .readable,
            "no reply is stale"
        );
    }

    #[test_id(tyemkqn)]
    #[test]
    fn an_ops_document_left_unwritten_is_as_old_as_its_writers_last_fire() {
        let runtime = testkit::TempDir::new("loom-quiet-document");
        let dir = spira_config::cockpit_view_dir(runtime.path());
        let path = cockpit_ops::lcview::document_path(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            &path,
            serde_json::to_string(&cockpit_ops::lcview::Snapshot::default()).unwrap(),
        )
        .unwrap();
        std::fs::File::open(&path)
            .unwrap()
            .set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_000))
            .unwrap();
        let socket = runtime.join("c.sock");
        scheduler_saying(
            &socket,
            format!(
                r#"{{"tasks":[{{"name":"cockpit-tier-5s","next_due_at":{}}}]}}"#,
                (now_s() - 3) * 1000
            ),
        );
        let age = |scheduler_socket: String| {
            lifecycle_snapshot(&Loom::new(Config {
                runtime_dir: runtime.path().to_string_lossy().into_owned(),
                scheduler_socket,
                ..test_config()
            }))
            .unwrap()
            .1
        };
        assert!(age(socket.display().to_string()) <= LIFECYCLE_STALE_S);
        assert!(age(runtime.join("absent.sock").display().to_string()) > LIFECYCLE_STALE_S);
    }

    #[test_id(tf1l86l)]
    #[tokio::test]
    async fn the_goodput_routes_serve_the_snapshot_the_collector_wrote() {
        let snap = "SP_GP_RATE='3.2'\nSP_GP_TARGET='5'\nSP_GP_SEC_N='0'\n";
        let ((status, api), (_, page)) = goodput_routes(Some(snap)).await;
        assert_eq!(status, StatusCode::OK, "{api}");
        assert!(
            api.contains("GOODPUT 3.2/day of 5") && page.contains("GOODPUT 3.2/day of 5"),
            "{api} {page}"
        );
    }

    #[test_id(t1z734n)]
    #[tokio::test]
    async fn the_goodput_routes_say_so_when_the_snapshot_cannot_be_read() {
        let ((status, api), (page_status, _)) = goodput_routes(None).await;
        assert_eq!(
            (status, page_status),
            (
                StatusCode::SERVICE_UNAVAILABLE,
                StatusCode::SERVICE_UNAVAILABLE
            )
        );
        assert!(api.contains("cannot read"), "{api}");
    }

    #[test_id(tkpl0n6)]
    #[test]
    fn the_sentinel_timer_is_read_through_the_units_port() {
        let units = ScriptedUnits::new(Arc::new(runtime::ports::VirtualClock::new(0)));
        assert_eq!(
            check_sentinel(&units, "prod"),
            Some(false),
            "unknown timers read inactive"
        );
        let mut active = UnitFacts::absent();
        active.state = UnitState::Active;
        units.install("spira-sentinel.timer", active);
        assert_eq!(check_sentinel(&units, "prod"), Some(true));
        assert!(units.calls().is_empty());
    }

    #[test_id(tfi8iwd)]
    #[test]
    fn batch_show_ended_is_the_stores_ended_forge_batches_and_the_closed_archives_newest_first() {
        let store = json!({"ok": {"list_rev": 4, "items": [
            {"key": "batches/spira/b1", "create_rev": {"main": 2}, "value": {"data": {
                "batch_id": "b1", "state": "OPEN", "repo": "spira",
                "round": {"forge.phase": "pr-open", "pr": "12", "opened": "900"}}}},
            {"key": "batches/spira/b0", "create_rev": {"main": 1}, "value": {"data": {
                "batch_id": "b0", "state": "ABANDONED", "repo": "spira",
                "round": {"forge.phase": "armed", "pr": "11", "opened": "800", "reason": "red"}}}}]}});
        let views = store_view::Projection::new(
            client(vec![("rc list", 0, store.to_string())]),
            Duration::from_secs(60),
            Arc::new(std::time::Instant::now),
        );
        let t = testkit::TempDir::new("loom-ended-shown");
        assert!(
            ended_shown(&views, t.path(), "spira", 5)
                .unwrap_err()
                .contains("not loaded"),
            "an unloaded view could not say"
        );
        views.refresh_batches().unwrap();
        std::fs::write(
            t.path().join("closed-pr7-20260901T000000Z"),
            "pr=7\nopened=100\nbranch=spira/queue/old\n",
        )
        .unwrap();
        std::fs::write(
            t.path().join("closed-pr9-20260902T000000Z"),
            "pr=9\nopened=850\nbranch=spira/queue/mid\n",
        )
        .unwrap();
        let shown = ended_shown(&views, t.path(), "spira", 5).unwrap();
        let prs: Vec<&str> = shown
            .split("\n\n")
            .filter(|r| !r.trim().is_empty())
            .filter_map(|r| r.lines().find_map(|l| l.strip_prefix("pr=")))
            .collect();
        assert_eq!(
            prs,
            ["9", "11", "7"],
            "the open batch left out, store and archive ended batches newest first: {shown}"
        );
        assert!(
            shown.contains(
                "batch_id=b0\nrepo=spira\nopened=800\nforge.phase=armed\npr=11\nreason=red\n\n"
            ),
            "{shown}"
        );
        assert_eq!(
            ended_shown(&views, t.path(), "spira", 1).unwrap(),
            "pr=9\nopened=850\nbranch=spira/queue/mid\n\n"
        );
        assert_eq!(
            ended_shown(&views, &t.path().join("absent"), "spira", 5).unwrap(),
            "batch_id=b0\nrepo=spira\nopened=800\nforge.phase=armed\npr=11\nreason=red\n\n"
        );
    }

    #[test_id(tw4l2lw)]
    #[test]
    fn batch_show_is_the_open_forge_batch_from_the_store_views() {
        let store = json!({"ok": {"list_rev": 4, "items": [
            {"key": "batches/spira/b1", "create_rev": {"main": 2}, "value": {"data": {
                "batch_id": "b1", "state": "OPEN", "repo": "spira",
                "round": {"head": "h1", "members": "sp-a:t1", "forge.phase": "pr-open"}}}}]}});
        let views = store_view::Projection::new(
            client(vec![
                ("rc list", 0, store.to_string()),
                ("list", 0, "[]".into()),
            ]),
            Duration::from_secs(60),
            Arc::new(std::time::Instant::now),
        );
        views.load().unwrap();
        let shown = batch_shown(&views, "spira").unwrap();
        assert!(
            shown.starts_with("batch_id=b1\nrepo=spira\n")
                && shown.contains("forge.phase=pr-open\n"),
            "{shown}"
        );
        assert_eq!(batch_shown(&views, "other").unwrap(), "");
    }
}
