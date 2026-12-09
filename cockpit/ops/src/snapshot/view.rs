use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};

use cockpit_collect::probes::inputs::{self, Inputs, Key};
use crate::lcgather::{self, Held};
use spira_store::lc_call::{LcClient, LcError};

pub const FAST: &str = "view";
/// [`FAST`] as a tier names it among its probes.
pub const FAST_PROBE: &str = "cockpit.view";
pub const SLOW: &str = "view_slow";
pub const NO_RUNTIME_DIR: &str = "XDG_RUNTIME_DIR is unset: the cockpit document has no runtime directory to be written to";

/// Whether `name` (a registry name) is one of the view's groups, which [`probe`] answers
/// and the probe library does not dispatch.
pub fn is_view_probe(name: &str) -> bool {
    name == FAST || name == SLOW
}

struct Context {
    supervised: bool,
    run_dir: PathBuf,
    broker: Option<PathBuf>,
    lc: Option<LcClient>,
    units: Option<Arc<dyn runtime::units::Units>>,
    pool: Option<Arc<round_vm::pool::Pool>>,
    resolved: Arc<Resolved>,
}

/// What a pass resolves from the config layers, held while their stamp is unmoved.
struct Resolved {
    digest: Option<u64>,
    release: Option<PathBuf>,
    repos: spira_config::repos::Registry,
}

impl Resolved {
    fn read(digest: Option<u64>) -> Resolved {
        let home = spira_config::resolve::locate_home_for_process().unwrap_or_default();
        Resolved {
            digest,
            release: spira_config::release_env::release_root_for_process().ok(),
            repos: spira_config::repos::Registry::from_env_checkout(
                std::env::vars().collect(),
                &home,
            ),
        }
    }
}

static CONTEXT: Mutex<Option<Context>> = Mutex::new(None);
static FAST_HELD: Mutex<Option<Held>> = Mutex::new(None);
static SLOW_HELD: Mutex<Option<Held>> = Mutex::new(None);

fn held(m: &'static Mutex<Option<Held>>) -> MutexGuard<'static, Option<Held>> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

/// What the probes read through: the run directory, the broker and store sockets, the unit manager and the VM pool.
pub struct Edges {
    pub run_dir: PathBuf,
    pub broker: Option<PathBuf>,
    pub lc_socket: PathBuf,
    pub units: Option<Arc<dyn runtime::units::Units>>,
    pub vm_pool: Option<Arc<round_vm::pool::Pool>>,
}

/// What the next probe reads through. A different run directory starts the groups afresh.
pub fn set_context(e: &Edges, supervised: bool) {
    cockpit_collect::probes::set_units(e.units.clone());
    let mut ctx = CONTEXT.lock().unwrap_or_else(|p| p.into_inner());
    if ctx.as_ref().is_some_and(|c| c.run_dir != e.run_dir) {
        *held(&FAST_HELD) = None;
        *held(&SLOW_HELD) = None;
    }
    let digest = Inputs::config_digest();
    let resolved = match ctx
        .as_ref()
        .map(|c| c.resolved.clone())
        .filter(|r| digest.is_some() && r.digest == digest)
    {
        Some(held) => held,
        None => Arc::new(Resolved::read(digest)),
    };
    *ctx = Some(Context {
        resolved,
        supervised,
        run_dir: e.run_dir.clone(),
        broker: e.broker.clone(),
        lc: (!e.lc_socket.as_os_str().is_empty()).then(|| LcClient::socket(e.lc_socket.clone())),
        units: e.units.clone(),
        pool: e.vm_pool.clone(),
    });
}

fn now() -> i64 {
    spira_config::vtime::now_epoch() as i64
}

/// The snapshot the broker retains; none when it cannot be read.
fn retained_snapshot() -> Option<String> {
    let broker = CONTEXT
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .as_ref()
        .and_then(|c| c.broker.clone());
    match broker {
        Some(socket) => spira_pub::cockpit::read(&socket),
        None => spira_pub::cockpit::read_configured(&spira_config::process::cfg),
    }
    .ok()
}

/// The probe function of the two view groups; any other name is the probe library's.
pub fn probe(name: &str) -> Option<cockpit_collect::probes::Kv> {
    let (slot, fast) = match name {
        FAST => (&FAST_HELD, true),
        SLOW => (&SLOW_HELD, false),
        _ => {
            return cockpit_collect::probes::run(
                name,
                cockpit_collect::probes::Cfg::pinned().ok()?,
            )
        }
    };
    let (run_dir, lc, units, pool, resolved) = {
        let ctx = CONTEXT.lock().unwrap_or_else(|p| p.into_inner());
        let c = ctx.as_ref()?;
        if !c.supervised {
            return Some(Vec::new());
        }
        (
            c.run_dir.clone(),
            c.lc.clone(),
            c.units.clone(),
            c.pool.clone(),
            c.resolved.clone(),
        )
    };
    let read = |args: &[&str]| -> Result<String, LcError> {
        match store_view::held_read(args) {
            Some(held) => held,
            None => crate::lcio::answer(
                lc.as_ref().ok_or_else(|| {
                    LcError::Fault("no store socket is configured".into())
                })?,
                args,
            ),
        }
    };
    let status = || {
        pool.as_ref()
            .ok_or_else(|| "round-vm status: no pool configured".to_string())?
            .status_json()
    };
    let cfg = spira_config::process::cfg;
    let logs = || lcgather::victorialogs(&cfg);
    let env = lcgather::Env {
        run_dir: &run_dir,
        lc: &read,
        units: units.as_deref(),
        vm_status: Some(&status),
        cfg: &cfg,
        release: resolved.release.as_deref(),
        repos: &resolved.repos,
        config_digest: resolved.digest,
        logs: &logs,
        snapshot: &retained_snapshot,
    };
    let mut next = held(slot).clone().unwrap_or_default();
    if fast {
        lcgather::gather_fast(&env, now(), &mut next);
        next.set_collect_cpu_ms_s(cockpit_collect::tiers::collect_cpu_ms_per_s(now()));
    } else {
        lcgather::gather_slow(&env, now(), &mut next);
    }
    *held(slot) = Some(next);
    Some(Vec::new())
}

/// The key of the probe `name`: [`inputs::key_of`] for the library's, and for the two
/// groups here what their gather reads. `None` runs it.
pub fn key_of(name: &str, live_hold: i64) -> Option<Key> {
    let fast = match name {
        FAST => true,
        SLOW => false,
        _ => return inputs::key_of(name, live_hold),
    };
    let mut i = Inputs::watched()?;
    let (supervised, run, pool) = {
        let ctx = CONTEXT.lock().unwrap_or_else(|p| p.into_inner());
        let c = ctx.as_ref()?;
        (
            c.supervised,
            c.run_dir.clone(),
            c.pool.as_ref().map(|p| p.state_dir.clone()),
        )
    };
    i.value((name, supervised, &run));
    i.store();
    let group = held(if fast { &FAST_HELD } else { &SLOW_HELD }).clone();
    if fast {
        // A live dwarf's trace and a leased VM move with nothing here to say so; nor does the
        // scheduler taking a pending ceiling: the key moves once per `live_hold` instead.
        if group.as_ref().and_then(Held::fast).is_some_and(shows_live) {
            i.value(now().div_euclid(live_hold.max(1)));
            return Some(i.key(hold_secs(fast, group.as_ref())));
        }
        fast_inputs(&mut i, &run, pool.as_deref(), live_hold);
        i.value(retained_snapshot());
    }
    Some(i.key(hold_secs(fast, group.as_ref())))
}

fn shows_live(doc: &crate::lcview::Snapshot) -> bool {
    doc.live.as_ref().is_some_and(|l| !l.is_empty())
        || !doc.vm_runs.is_empty()
        || !doc.ceiling_pending.is_empty()
}

/// The slow group counts over trailing windows of its sources' own.
fn hold_secs(fast: bool, group: Option<&Held>) -> i64 {
    if !fast || group.is_some_and(Held::unsure) {
        inputs::UNSURE_HOLD_SECS
    } else {
        inputs::MAX_HOLD_SECS
    }
}

/// What the fast group reads besides the store.
fn fast_inputs(i: &mut Inputs, run: &Path, pool: Option<&Path>, live_hold: i64) {
    i.units(live_hold);
    i.config();
    i.file(&run.join("concierge-session"));
    i.file(&spira_world::halt_stamp_in(run));
    i.file(&tsd::family_path(run, "gate-run"));
    if let Some(state) = pool {
        i.tree(state, 1);
    }
    i.home_refs();
}

/// The files and directories the fast group's key stats.
pub fn fast_paths(run_dir: &Path) -> Vec<PathBuf> {
    let mut i = Inputs::recording();
    let pool = round_vm::config::Config::load()
        .ok()
        .map(|c| round_vm::cli::pool_for(&c).state_dir);
    fast_inputs(&mut i, run_dir, pool.as_deref(), 0);
    i.into_paths()
}

/// When the answer of view group `name`, read at `at`, is read again whatever its inputs say.
pub fn read_again_at(name: &str, at: i64, live_hold: i64) -> i64 {
    let fast = name == FAST;
    let group = held(if fast { &FAST_HELD } else { &SLOW_HELD }).clone();
    if fast && group.as_ref().and_then(Held::fast).is_some_and(shows_live) {
        return at + live_hold;
    }
    at + hold_secs(fast, group.as_ref())
}

/// Tells the probes that read unit states that the effect `name` moved a unit.
pub fn unit_effect(name: &str, input: &str) {
    use runtime::units::{
        UNIT_RESTART, UNIT_RUN_SCOPE, UNIT_START, UNIT_START_INSTALLED, UNIT_STOP,
    };
    if ![
        UNIT_START,
        UNIT_START_INSTALLED,
        UNIT_STOP,
        UNIT_RESTART,
        UNIT_RUN_SCOPE,
    ]
    .contains(&name)
    {
        return;
    }
    if input.contains(runtime::units::DWARF_TASK)
        || input.contains(runtime::units::DWARF_PREFIX)
    {
        inputs::dwarf_started(now());
    } else {
        inputs::units_moved();
    }
}

/// The claim view as the document in memory holds it; none until both groups have read.
pub fn claim(now: i64) -> Option<crate::lcview::Snapshot> {
    let (fast, slow) = (held(&FAST_HELD), held(&SLOW_HELD));
    let mut doc = Held::document(fast.as_ref()?, slow.as_ref()?)?;
    doc.now = now;
    Some(doc)
}

/// The tiers' two groups, written by [`lcgather::write_document`].
pub fn publish(dir: &Path) -> Result<Option<i64>, String> {
    if dir.as_os_str().is_empty() {
        return Err(NO_RUNTIME_DIR.into());
    }
    let (fast, slow) = (held(&FAST_HELD), held(&SLOW_HELD));
    let (Some(fast), Some(slow)) = (fast.as_ref(), slow.as_ref()) else {
        return Ok(None);
    };
    lcgather::write_document(dir, fast, slow, now())
}
