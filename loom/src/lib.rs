//! Loom's endpoints: the stuck page and its bead timelines, the lifecycle view,
//! `GET /api/ops` for the Spira ops dashboard, and `/units`, the per-unit run history. Every one reads the lifecycle read model or
//! the collector's snapshot files; none reads `bd`. The one write is the operator's answer to a
//! question, delivered as mail ([`asks`]).

#[cfg(test)]
#[macro_use]
extern crate spira_test_id;
pub mod asks;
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
use axum::routing::{get, post};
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
    /// The bounds the factory page judges waits by, pinned once; the refusal when they cannot be.
    pub transitions: Result<waits::Config, String>,
    /// The tailnet login an answer is taken from, from `SPIRA_OPERATOR_LOGIN`; empty takes none.
    pub operator_login: String,
    /// The maildir root the questions are read from and an answer is delivered into.
    pub mail_root: std::path::PathBuf,
    pub mail_mute: bool,
    /// The name an answer is sent under, from `SPIRA_OPERATOR_ACTOR`.
    pub operator_actor: String,
    /// The harness home, which says whose mailbox a reply goes to.
    pub home: std::path::PathBuf,
}

pub mod confwatch;
pub mod waits;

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
            transitions: waits::pinned(),
            operator_login: cfg("SPIRA_OPERATOR_LOGIN").map_err(|e| format!("loom: {e}"))?.trim().to_string(),
            mail_root: cfg("SPIRA_MAIL").map_err(|e| format!("loom: {e}"))?.into(),
            mail_mute: matches!(cfg("SPIRA_MAIL_MUTE").map_err(|e| format!("loom: {e}"))?.as_str(), "1" | "true"),
            operator_actor: cfg("SPIRA_OPERATOR_ACTOR").map_err(|e| format!("loom: {e}"))?,
            home,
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
            format!("WAIT_BOUNDS={:?}\n", self.transitions),
            format!("SPIRA_OPERATOR_LOGIN={}\n", self.operator_login),
            format!("SPIRA_MAIL={}\n", self.mail_root.display()),
            format!("SPIRA_MAIL_MUTE={}\n", self.mail_mute),
            format!("SPIRA_OPERATOR_ACTOR={}\n", self.operator_actor),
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
    /// Held across one answer's check and delivery, so two sends deliver once.
    answering: Mutex<()>,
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
            answering: Mutex::new(()),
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
    let writer_age = |now| {
        let reply = spira_config::scheduler_link::cockpit_writer_status().ok();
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
    tokio::task::spawn_blocking(move || {
        let reply = (!socket.is_empty())
            .then(|| {
                spira_config::scheduler_link::tasks(
                    std::path::Path::new(&socket),
                    &cockpit_ops::health::ages::reply_tasks(),
                )
                .ok()
            })
            .flatten();
        spira_config::scheduler_link::with_cockpit_writer(reply)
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
        Err(e) => return unavailable(&loom, "round view", &e),
    };
    let Some(b) = snap
        .batches
        .iter()
        .find(|b| b.id == batch && !b.log.is_empty())
    else {
        return notice(&loom, StatusCode::NOT_FOUND, 0, "no such round");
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
    let body = format!(
        "<header><h1>{repo} · {id}</h1></header><main><p>{phase} · VM {vm}</p><p>members {members}</p><p><a href=/>back</a></p><pre style=\"white-space:pre-wrap;word-break:break-all\">{log}</pre></main>",
        id = stuck::esc(&b.id),
        repo = stuck::esc(&b.repo),
        phase = stuck::esc(&b.phase),
        vm = if vm.is_empty() { "—".to_string() } else { stuck::esc(&vm) },
        log = stuck::esc(&log),
    );
    let page = shell::shell("rounds", &b.id, if live { 5 } else { 0 }, &body);
    html_response(
        StatusCode::OK,
        shell::with_bar(&page, &now::bar(Some(&snap), now_s())),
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

type HostManager = Arc<runtime::units::SessionUnits>;

/// This process's connection to the user manager, opened once; `Err` says why there is none.
fn host_manager() -> Result<&'static HostManager, String> {
    static MANAGER: std::sync::OnceLock<Result<HostManager, String>> = std::sync::OnceLock::new();
    MANAGER
        .get_or_init(|| {
            runtime::units::connect(Arc::new(runtime::ports::WallClock))
                .map(Arc::new)
                .map_err(|e| e.to_string())
        })
        .as_ref()
        .map_err(Clone::clone)
}

fn host_units() -> Option<&'static dyn runtime::units::Units> {
    host_manager()
        .ok()
        .map(|m| &**m as &dyn runtime::units::Units)
}

fn host_changes() -> Result<Arc<dyn runtime::units::UnitChanges>, String> {
    host_manager().map(|m| m.clone() as Arc<dyn runtime::units::UnitChanges>)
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

/// A page that only says why there is nothing to show.
fn notice(loom: &Loom, status: StatusCode, refresh_s: u32, said: &str) -> Response {
    let page = shell::shell(
        "",
        said,
        refresh_s,
        &format!("<main><p>{}</p></main>", stuck::esc(said)),
    );
    html_response(status, shell::with_bar(&page, &page_bar(loom)))
}

fn unavailable(loom: &Loom, what: &str, e: &str) -> Response {
    let said = format!("{what} unavailable: {e}");
    notice(loom, StatusCode::SERVICE_UNAVAILABLE, 10, &said)
}

/// What the stuck page read: its rows, and why each part it could not read was not.
struct Stuck {
    now: i64,
    rows: Vec<stuck::Row>,
    unread: stuck::Unread,
}

/// The page from its three reads; `Err` only when none was read.
fn stuck_view(
    transitions: Result<Value, String>,
    dwell: Result<Value, String>,
    p95: Result<Value, String>,
) -> Result<Stuck, String> {
    let unread = stuck::Unread {
        moves: transitions.as_ref().err().cloned(),
        dwell: dwell.as_ref().err().cloned(),
        p95: p95.as_ref().err().cloned(),
    };
    if unread.all() {
        return Err(unread.named().join("; "));
    }
    let rows = |v: &Value| v.as_array().cloned().unwrap_or_default();
    let transitions = transitions.unwrap_or_default();
    let dwell = rows(&dwell.unwrap_or_default());
    // Each live bead carries its state's p95 too, so an unread view does not unmark a stuck one.
    let mut usual = stuck::p95_map(&dwell);
    usual.extend(stuck::p95_map(&rows(&p95.unwrap_or_default())));
    let now = stuck::num(&transitions["now"]).unwrap_or_else(now_s);
    Ok(Stuck {
        now,
        rows: stuck::build(now, &rows(&transitions["events"]), &dwell, &usual),
        unread,
    })
}

async fn stuck_read(loom: &Loom) -> Result<Stuck, String> {
    stuck_read_by(|args| lc_json(loom, args)).await
}

async fn stuck_read_by<F>(read: impl Fn(&'static [&'static str]) -> F) -> Result<Stuck, String>
where
    F: std::future::Future<Output = Result<Value, String>>,
{
    let (transitions, dwell, p95) = tokio::join!(
        read(&["ops-transitions"]),
        read(&["ops-view", "ops_dwell"]),
        read(&["ops-view", "ops_dwell_p95"])
    );
    stuck_view(transitions, dwell, p95)
}

fn page_bar(loom: &Loom) -> shell::Bar {
    now::bar(
        lifecycle_snapshot(loom).ok().map(|(s, _)| s).as_ref(),
        now_s(),
    )
}

async fn stuck_page_route(State(loom): State<Arc<Loom>>) -> Response {
    stuck_page(&loom, stuck_read(&loom).await)
}

fn stuck_page(loom: &Loom, read: Result<Stuck, String>) -> Response {
    match read {
        Ok(v) => html_response(
            StatusCode::OK,
            shell::with_bar(
                &stuck::render_page(v.now, &v.rows, &v.unread),
                &page_bar(loom),
            ),
        ),
        Err(e) => unavailable(loom, "stuck view", &e),
    }
}

async fn stuck_api_route(State(loom): State<Arc<Loom>>) -> Response {
    stuck_api(stuck_read(&loom).await)
}

fn stuck_api(read: Result<Stuck, String>) -> Response {
    let (status, body) = match read {
        Ok(v) => (
            StatusCode::OK,
            json!({
                "now": v.now,
                "rows": v.rows.iter().map(stuck::row_json).collect::<Vec<_>>(),
                "unread": v.unread.named(),
            })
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
        return notice(&loom, StatusCode::BAD_REQUEST, 0, "not a bead id");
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
        Err(e) => unavailable(&loom, "bead timeline", &e),
    }
}

async fn ask_page_or_missing(loom: &Loom, id: &str) -> Response {
    match lc_json(loom, &["show-ask", id]).await {
        Ok(ask) => {
            question_response(loom, id, &ask, StatusCode::OK, &Default::default(), None).await
        }
        Err(e) if e.contains("exited 1") => notice(loom, StatusCode::NOT_FOUND, 0, "no such bead"),
        Err(e) => unavailable(loom, "ask", &e),
    }
}

/// The bead row of an ask, or `Null`.
async fn ask_content(loom: &Loom, id: &str) -> Value {
    let v = lc_json(loom, &["content", "show", id, "--json"])
        .await
        .unwrap_or(Value::Null);
    v.as_array().and_then(|a| a.first()).cloned().unwrap_or(v)
}

/// The items the ask holds: its work bead, and what the snapshot shows blocked on it.
fn held_items(loom: &Loom, id: &str, ask: &Value) -> Vec<String> {
    let mut held = lifecycle_snapshot(loom)
        .map(|(s, _)| cockpit_ops::blockers::held_by(&s, id))
        .unwrap_or_default();
    let work = stuck::text(&ask["work_bead"]);
    if !work.is_empty() && !held.contains(&work) {
        held.insert(0, work);
    }
    held
}

/// The open questions other than `id` that no answer is on its way to.
fn questions_left(loom: &Loom, ledger: &std::path::Path, id: &str) -> Option<usize> {
    let (snap, _) = lifecycle_snapshot(loom).ok()?;
    let view = cockpit_ops::lcview::view(&snap);
    view.decide_error.is_none().then(|| {
        view.decide
            .iter()
            .filter(|i| i.id != id)
            .filter(|i| asks::sent(&loom.config().mail_root, ledger, &i.id).is_none_or(|s| s.spent))
            .count()
    })
}

async fn question_response(
    loom: &Loom,
    id: &str,
    ask: &Value,
    status: StatusCode,
    form: &asks::Fields,
    outcome: Option<&asks::Submitted>,
) -> Response {
    let content = ask_content(loom, id).await;
    let comments = lc_json(loom, &["content", "comments", id, "--json"])
        .await
        .unwrap_or_else(|e| json!([{ "author": "comments unread", "text": e }]));
    let held = held_items(loom, id, ask);
    let mail_root = &loom.config().mail_root;
    let asked = asks::asked(mail_root).remove(id);
    let ledger = mail::reconcile::ledger_under(std::path::Path::new(&loom.config().run));
    let sent = asks::sent(mail_root, &ledger, id);
    let left = questions_left(loom, &ledger, id);
    let page = asks::render_question(&asks::Question {
        id,
        ask,
        title: &stuck::text(&content["title"]),
        description: &stuck::text(&content["description"]),
        comments: &comments,
        notes: &stuck::text(&content["notes"]),
        held: &held,
        asked: asked.as_ref(),
        sent: sent.as_ref(),
        form,
        outcome,
        left,
    });
    html_response(status, shell::with_bar(&page, &page_bar(loom)))
}

async fn answer_route(
    State(loom): State<Arc<Loom>>,
    axum::extract::Path(id): axum::extract::Path<String>,
    headers: axum::http::HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    if !valid_bead_id(&id) {
        return notice(&loom, StatusCode::BAD_REQUEST, 0, "not a bead id");
    }
    let form = asks::fields(&body);
    let _one = loom.answering.lock().await;
    let ask = lc_json(&loom, &["show-ask", &id]).await;
    answered(&loom, &id, &headers, &form, ask).await
}

/// The response to one posted answer, given the ask as read.
async fn answered(
    loom: &Loom,
    id: &str,
    headers: &axum::http::HeaderMap,
    form: &asks::Fields,
    ask: Result<Value, String>,
) -> Response {
    let ask = match ask {
        Ok(ask) => ask,
        Err(e) => {
            let status = StatusCode::SERVICE_UNAVAILABLE;
            let failed = asks::Submitted::Failed(status, e);
            return question_response(loom, id, &Value::Null, status, form, Some(&failed)).await;
        }
    };
    let cfg = loom.config();
    let answering = asks::Answering {
        operator_login: &cfg.operator_login,
        addr: &cfg.addr,
        mail_root: cfg.mail_root.clone(),
        ledger: mail::reconcile::ledger_under(std::path::Path::new(&cfg.run)),
        run: std::path::PathBuf::from(&cfg.run),
        home: cfg.home.clone(),
        mute: cfg.mail_mute,
        actor: &cfg.operator_actor,
    };
    let description = stuck::text(&ask_content(loom, id).await["description"]);
    let held = held_items(loom, id, &ask);
    let outcome = asks::submit(&answering, headers, &ask, &description, &held, form);
    let status = match &outcome {
        asks::Submitted::Sent => {
            // See Other: a reload of the page it lands on posts nothing.
            return Response::builder()
                .status(StatusCode::SEE_OTHER)
                .header(header::LOCATION, format!("/beads/{id}")) // not a path: route URL
                .body(axum::body::Body::empty())
                .expect("a response with a valid status and headers");
        }
        asks::Submitted::Closed => StatusCode::CONFLICT,
        asks::Submitted::Unanswered(_) => StatusCode::OK,
        asks::Submitted::Failed(status, _) => *status,
    };
    question_response(loom, id, &ask, status, form, Some(&outcome)).await
}

async fn waiting_route(State(loom): State<Arc<Loom>>) -> Response {
    let (snap, _) = match lifecycle_snapshot(&loom) {
        Ok(x) => x,
        Err(e) => return unavailable(&loom, "waiting on you", &e),
    };
    let view = cockpit_ops::lcview::view(&snap);
    let asked = asks::asked(&loom.config().mail_root);
    let rows: Vec<asks::Waiting> = view
        .decide
        .iter()
        .map(|item| asks::Waiting {
            item,
            recommendation: asked.get(&item.id).map_or("", |a| &a.default),
            asked_back: asked.get(&item.id).is_some_and(|a| a.asked_back),
        })
        .collect();
    let page = asks::render_list(&rows, view.decide_error.as_deref());
    html_response(
        StatusCode::OK,
        shell::with_bar(&page, &now::bar(Some(&snap), now_s())),
    )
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
        Err(e) => unavailable(&loom, "goodput view", &e),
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
        Err(e) => unavailable(&loom, "dwarves view", &e),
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
            None => notice(&loom, StatusCode::NOT_FOUND, 0, "no such round"),
        },
        Err(_) => notice(&loom, StatusCode::NOT_FOUND, 0, "no such round"),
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
            html_response(StatusCode::OK, shell::with_bar(&page, &page_bar(&loom)))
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
        return notice(&loom, StatusCode::BAD_REQUEST, 0, "not a round id");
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
        Ok(None) => notice(&loom, StatusCode::NOT_FOUND, 0, "no such round"),
        Err(e) => unavailable(&loom, "round", &e),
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
        Err(e) => return unavailable(&loom, "overview", &e),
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
    let repo = uri
        .query()
        .and_then(|q| q.split('&').find_map(|kv| kv.strip_prefix("repo=")))
        .filter(|r| !r.is_empty());
    let view = cockpit_ops::narrow::view_of(&snap, repo);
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
        .route("/beads/{id}/answer", post(answer_route))
        .route("/waiting", get(waiting_route))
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
mod route_tests {
    use super::*;
    use axum::http::HeaderMap;

    fn loom(at: &std::path::Path) -> Loom {
        let cfg = Config {
            lc: "no-such-spira-lc".into(),
            path: String::new(),
            budget: Duration::from_secs(1),
            cache: Duration::ZERO,
            addr: "127.0.0.1:1".into(),
            run: at.join("run").display().to_string(),
            broker_socket: String::new(),
            scheduler_socket: String::new(),
            runtime_dir: at.display().to_string(),
            instance: "test".into(),
            systemctl: "no-such-systemctl".into(),
            metrics_endpoint: None,
            victorialogs_url: String::new(),
            broker: "no-such-broker".into(),
            units_install: "no-such-units-install".into(),
            transitions: Err("unused".into()),
            operator_login: "op@example.org".into(),
            mail_root: at.join("mail"),
            mail_mute: false,
            operator_actor: "boss".into(),
            home: at.to_path_buf(),
        };
        Loom::with_limits(cfg, Arc::new(|_| Ok(Default::default())))
    }

    async fn body(r: Response) -> String {
        let bytes = axum::body::to_bytes(r.into_body(), usize::MAX).await;
        String::from_utf8(bytes.unwrap().to_vec()).unwrap()
    }

    #[test_id(tk5x748)]
    #[tokio::test]
    async fn a_sent_answer_redirects_and_an_unread_ask_keeps_his_words() {
        let at = testkit::TempDir::new("loom-route");
        let operator = at.path().join("mail/operator");
        mail::maildir::mail_ensure(&operator).unwrap();
        std::fs::write(
            operator.join("new/q1"),
            "X-Spira-Kind: question\nX-Spira-Bead: sp-ask\nMessage-ID: <q1@spira>\n\nq\n",
        )
        .unwrap();
        let loom = loom(at.path());
        let mut headers = HeaderMap::new();
        headers.insert(asks::LOGIN_HEADER, "op@example.org".parse().unwrap());
        let form = asks::fields(b"answer=my+words");

        let down = answered(&loom, "sp-ask", &headers, &form, Err("store down".into())).await;
        assert_eq!(down.status(), StatusCode::SERVICE_UNAVAILABLE);
        let page = body(down).await;
        assert!(
            page.contains("store down") && page.contains(">my words</textarea>"),
            "{page}"
        );

        let ask = json!({"ask_id": "sp-ask", "state": "OPEN", "work_bead": "sp-work"});
        let ok = answered(&loom, "sp-ask", &headers, &form, Ok(ask)).await;
        assert_eq!(ok.status(), StatusCode::SEE_OTHER);
        assert_eq!(ok.headers()[header::LOCATION], "/beads/sp-ask"); // not a path: route URL
    }

    #[test_id(trpt8nr)]
    #[tokio::test]
    async fn the_waiting_page_and_its_header_count_what_the_ops_pane_heads() {
        let at = testkit::TempDir::new("loom-waiting");
        let snap = cockpit_ops::lcview::Snapshot {
            now: now_s(),
            asks: cockpit_ops::lcview::ask_rows(
                r#"[{"ask_id":"sp-a","title":"first?"},{"ask_id":"sp-b","title":"second?"}]"#,
            )
            .unwrap(),
            ..Default::default()
        };
        let dir = spira_config::cockpit_view_dir(at.path());
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            cockpit_ops::lcview::document_path(&dir),
            serde_json::to_string(&snap).unwrap(),
        )
        .unwrap();
        let headed = cockpit_ops::lcview::view(&snap).decide.len();
        let page = body(waiting_route(State(Arc::new(loom(at.path())))).await).await;
        assert_eq!(headed, 2);
        assert!(
            page.contains(&format!("waiting on you {headed}<"))
                && page.contains(&format!(">Questions {headed}</a>")),
            "{page}"
        );
        assert!(
            page.find("first?") < page.find("second?") && page.contains("href=\"/beads/sp-b\""),
            "{page}"
        );
    }

    #[test_id(tm7v4kf)]
    #[tokio::test]
    async fn the_stuck_page_shows_what_it_read_and_names_each_part_it_did_not() {
        let at = testkit::TempDir::new("loom-stuck-parts");
        let loom = loom(at.path());
        let now = now_s();
        let parts = || {
            [
                json!({ "now": now, "events": [{ "seq": "1", "bead_id": "sp-moved",
                    "event": "Claim", "from_state": "READY", "to_state": "WORKING",
                    "at": (now - 60).to_string() }] }),
                json!([{ "bead_id": "sp-slow", "state": "SUBMITTED",
                    "entered_at": (now - 600).to_string(), "p95_s": "100" }]),
                json!([{ "state": "SUBMITTED", "p95_s": "100" }]),
            ]
        };
        let read = |failed: &'static [usize]| {
            stuck_read_by(move |args: &'static [&'static str]| {
                let [moves, dwell, usual] = parts();
                let (n, v) = match args.last() {
                    Some(&"ops-transitions") => (0, moves),
                    Some(&"ops_dwell") => (1, dwell),
                    Some(&"ops_dwell_p95") => (2, usual),
                    _ => panic!("the page read {args:?}"),
                };
                std::future::ready(if failed.contains(&n) {
                    Err(format!("broken part {n}"))
                } else {
                    Ok(v)
                })
            })
        };
        let page = body(stuck_page(&loom, read(&[]).await)).await;
        assert!(
            page.contains("2 beads in 24 h")
                && page.contains("1 past p95")
                && !page.contains("unread:"),
            "{page}"
        );
        for (only, name) in [
            (&[0], "the day's moves"),
            (&[1], "the live beads' dwell"),
            (&[2], "the usual dwell"),
        ] {
            let [failed] = *only;
            let why = format!("broken part {failed}");
            let api = stuck_api(read(only).await);
            assert_eq!(api.status(), StatusCode::OK, "{name}");
            let api: Value = serde_json::from_str(&body(api).await).unwrap();
            assert_eq!(api["unread"], json!([format!("{name}: {why}")]));
            assert!(!api["rows"].as_array().unwrap().is_empty(), "{name}");

            let response = stuck_page(&loom, read(only).await);
            assert_eq!(response.status(), StatusCode::OK, "{name}");
            let page = body(response).await;
            assert!(
                page.contains("unread:")
                    && page.contains(&stuck::esc(name))
                    && page.contains(&why)
                    && !page.contains("0 past p95")
                    && !page.contains("no bead touched"),
                "{name}: {page}"
            );
            assert_eq!(page.contains("sp-moved"), failed != 0, "{name}: {page}");
            assert_eq!(page.contains("sp-slow"), failed != 1, "{name}: {page}");
        }
        let no_moves = body(stuck_page(
            &loom,
            stuck_view(Err("x".into()), Ok(json!([])), Ok(json!([]))),
        ))
        .await;
        assert!(
            !no_moves.contains("no bead touched") && !no_moves.contains("0 beads"),
            "{no_moves}"
        );
        let api = stuck_api(read(&[0, 1, 2]).await);
        assert_eq!(api.status(), StatusCode::SERVICE_UNAVAILABLE);
        let page = stuck_page(&loom, read(&[0, 1, 2]).await);
        assert_eq!(page.status(), StatusCode::SERVICE_UNAVAILABLE);
        let page = body(page).await;
        assert!(page.contains("broken part 2"), "{page}");
    }

    /// The lifecycle document with one open question per id in `open`, and one running round.
    fn write_snapshot(at: &std::path::Path, open: &[&str]) {
        let asks: Vec<Value> = open
            .iter()
            .map(|id| json!({ "ask_id": id, "title": "q?" }))
            .collect();
        let log = at.join("round.log");
        std::fs::write(&log, "line\n").unwrap();
        let snap = cockpit_ops::lcview::Snapshot {
            now: now_s(),
            asks: cockpit_ops::lcview::ask_rows(&json!(asks).to_string()).unwrap(),
            batches: vec![cockpit_ops::lcview::BatchRow {
                id: "b1".into(),
                repo: "alpha".into(),
                log: log.display().to_string(),
                ..Default::default()
            }],
            ..Default::default()
        };
        let dir = spira_config::cockpit_view_dir(at);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            cockpit_ops::lcview::document_path(&dir),
            serde_json::to_string(&snap).unwrap(),
        )
        .unwrap();
    }

    async fn get_page(addr: std::net::SocketAddr, path: &str) -> String {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let mut s = tokio::net::TcpStream::connect(addr).await.unwrap();
        let ask = format!("GET {path} HTTP/1.1\r\nhost: loom\r\nconnection: close\r\n\r\n");
        s.write_all(ask.as_bytes()).await.unwrap();
        let mut got = String::new();
        s.read_to_string(&mut got).await.unwrap();
        got
    }

    #[test_id(t7c1qg6)]
    #[tokio::test]
    async fn every_page_holds_the_questions_tab_with_the_number_open() {
        for open in [&[][..], &["sp-a"], &["sp-a", "sp-b", "sp-c"]] {
            let at = testkit::TempDir::new("loom-tabs");
            write_snapshot(at.path(), open);
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let app = router(Arc::new(loom(at.path())));
            tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
            for path in [
                "/",
                "/waiting",              // not a path: route URL
                "/dwarves",              // not a path: route URL
                "/goodput",              // not a path: route URL
                "/rounds",               // not a path: route URL
                "/rounds/b1",            // not a path: route URL
                "/rounds/nope",          // not a path: route URL
                "/rounds/alpha/b1",      // not a path: route URL
                "/rounds/alpha/nope",    // not a path: route URL
                "/rounds/spira/nope",    // not a path: route URL
                "/rounds/spira/no%20id", // not a path: route URL
                "/stuck",                // not a path: route URL
                "/units",                // not a path: route URL
                "/factory",              // not a path: route URL
                "/beads/sp-a",           // not a path: route URL
                "/beads/no%20id",        // not a path: route URL
            ] {
                let page = get_page(addr, path).await;
                let tabs = page
                    .split_once("<nav class=lm-tabs>")
                    .and_then(|(_, rest)| rest.split_once("</nav>"))
                    .unwrap_or_else(|| panic!("{path}: no tab bar: {page}"))
                    .0;
                let n = open.len();
                assert!(
                    tabs.contains("href=\"/waiting\"")
                        && tabs.contains(&format!(">Questions {n}</a>")),
                    "{path}: {tabs}"
                );
                assert_eq!(tabs.matches("<a ").count(), shell::SECTIONS.len(), "{path}");
                assert!(!page.contains("<!--lm-"), "{path}: {page}");
            }
        }
    }

    #[test_id(tt4gtrv)]
    #[tokio::test]
    async fn after_each_of_the_three_actions_the_page_holds_the_way_back_and_what_is_left() {
        for (posted, left) in [
            ("take=1", Some("1 question left.")),
            ("answer=words", Some("1 question left.")),
            ("back=why", None),
        ] {
            let at = testkit::TempDir::new("loom-after");
            write_snapshot(at.path(), &["sp-ask", "sp-b"]);
            let operator = at.path().join("mail/operator");
            mail::maildir::mail_ensure(&operator).unwrap();
            std::fs::write(
                operator.join("new/q1"),
                "X-Spira-Kind: question\nX-Spira-Default: yes\nX-Spira-Bead: sp-ask\nMessage-ID: <q1@spira>\n\nq\n",
            )
            .unwrap();
            std::fs::create_dir_all(at.path().join("runes")).unwrap();
            std::fs::write(at.path().join("runes/concierge.md"), "").unwrap();
            let loom = loom(at.path());
            let mut headers = HeaderMap::new();
            headers.insert(asks::LOGIN_HEADER, "op@example.org".parse().unwrap());
            let ask = json!({"ask_id": "sp-ask", "state": "OPEN"});
            let form = asks::fields(posted.as_bytes());
            let sent = answered(&loom, "sp-ask", &headers, &form, Ok(ask.clone())).await;
            assert_eq!(sent.status(), StatusCode::SEE_OTHER, "{posted}");
            let shown = question_response(&loom, "sp-ask", &ask, StatusCode::OK, &form, None).await;
            let page = body(shown).await;
            assert!(
                page.contains("<div class=back><a href=/waiting>"),
                "{posted}: {page}"
            );
            match left {
                Some(left) => assert!(page.contains(left), "{posted}: {page}"),
                None => assert!(!page.contains(" left."), "{posted}: {page}"),
            }
        }
    }
}
