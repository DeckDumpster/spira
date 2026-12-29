//! `cockpit-snapshot`: the long-running program that publishes the cockpit's snapshot. Three
//! tiers, each its own thread and cadence, read their probes and publish what changed: the merged
//! `Kv` retained on `cockpit/snapshot`, the ops document, and the `slots` rows. A tier runs when
//! a store prefix, topic, file or unit end it reads moves, or when a time its own answer names
//! arrives, and no sooner than a cadence after its last run.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use cockpit_collect::probes::inputs::{self, Key};
use cockpit_collect::probes::Kv;
use cockpit_collect::tiers::Outlet;
use serde_json::Value;

use super::{
    carry_fragments, digest, merged, no_later_than, read_again_in_ms, registry_name, render, view,
    Carry, Fragment, FragmentState, WRITE_KEY,
};

/// One cadence group: the probes it reads, the config key of its cadence, and what wakes it.
pub struct TierSpec {
    /// The name of its file under the run directory's tier directory.
    pub name: &'static str,
    pub probes: &'static [(&'static str, u64)],
    pub cadence_key: &'static str,
    /// Store key prefixes whose change wakes it.
    pub store: &'static [&'static str],
    /// Topic filters whose change wakes it.
    pub topics: &'static [&'static str],
    /// Whether it writes the ops document, which needs the runtime directory.
    pub needs_view_dir: bool,
}

pub const FAST: TierSpec = TierSpec {
    name: "5s",
    probes: &[
        ("cockpit.now", 30_000),
        ("cockpit.slots", 20_000),
        ("cockpit.view", 60_000),
    ],
    cadence_key: "SPIRA_RUNTIME_COCKPIT_TIER_5S_SECS",
    store: &[
        "lifecycle/",
        "readiness/",
        "batches/",
        "planning/",
        "conditions/",
        "asks/",
        "mendings/",
        "landed/",
        "deliveries/",
        "duties/",
    ],
    topics: &["ref/#", "world/state", "stop/#", "cost/units"],
    needs_view_dir: true,
};

pub const MINUTE: TierSpec = TierSpec {
    name: "60s",
    probes: &[
        ("cockpit.inflight", 60_000),
        ("cockpit.well", 90_000),
        ("cockpit.repo_labels", 90_000),
        ("cockpit.strands", 90_000),
        ("cockpit.ratelim", 90_000),
        ("cockpit.goodput", 30_000),
        ("cockpit.view_slow", 90_000),
    ],
    cadence_key: "SPIRA_RUNTIME_COCKPIT_TIER_60S_SECS",
    store: &[
        "lifecycle/",
        "readiness/",
        "batches/",
        "planning/",
        "asks/",
        "edges/",
        "stays/",
        "telemetry/sections/",
        "deliveries/",
    ],
    topics: &["world/state"],
    needs_view_dir: false,
};

pub const SLOW: TierSpec = TierSpec {
    name: "600s",
    probes: &[
        ("cockpit.core_detail", 600_000),
        ("cockpit.dup_refs", 300_000),
        ("cockpit.unsent", 300_000),
        ("cockpit.hel", 300_000),
    ],
    cadence_key: "SPIRA_RUNTIME_COCKPIT_TIER_600S_SECS",
    store: &["lifecycle/", "readiness/", "batches/", "planning/"],
    topics: &["ref/#"],
    needs_view_dir: false,
};

pub const TIERS: [&TierSpec; 3] = [&FAST, &MINUTE, &SLOW];

/// The store prefixes beyond the projection's own six that a tier wakes on.
pub fn extra_store_prefixes() -> Vec<&'static str> {
    let mut out: Vec<&str> = vec![];
    for p in TIERS.iter().flat_map(|t| t.store) {
        if !out.contains(p) {
            out.push(p);
        }
    }
    out
}

/// What a pass reads and writes through.
pub struct Env<'a> {
    pub run_dir: &'a Path,
    pub view_dir: &'a Path,
    pub edges: &'a view::Edges,
    /// Whether this instance is the one `SPIRA_RUNTIME_COCKPIT_TIER_WRITE` names.
    pub supervised: bool,
    pub probe: fn(&str) -> Option<Kv>,
    pub key_of: fn(&str) -> Option<Key>,
    pub send: &'a Outlet<'a>,
    /// Where the program says why it published nothing.
    pub log: &'a dyn Fn(&str),
}

/// What one pass did.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Outcome {
    pub published: bool,
    /// Why nothing was published when this instance may not write.
    pub refused: Option<String>,
    /// Why a publish did not complete; the next pass publishes again.
    pub failed: Option<String>,
    /// Ms until the earliest time an answer names; none when it names none.
    pub read_again_ms: Option<u64>,
}

/// One cadence group and what it has carried from its last pass.
pub struct Tier {
    pub spec: &'static TierSpec,
    carry: Carry,
}

impl Tier {
    pub fn new(spec: &'static TierSpec) -> Tier {
        Tier {
            spec,
            carry: Carry::default(),
        }
    }

    /// Reads the group's probes, and publishes the merged `Kv` when it differs from the last one
    /// published. A pass that read the same values publishes nothing.
    pub fn pass(&mut self, env: &Env) -> Outcome {
        let spec = self.spec;
        view::set_context(env.edges, env.supervised);
        let probes: Vec<(String, Duration)> = spec
            .probes
            .iter()
            .map(|(n, ms)| (registry_name(n).to_string(), Duration::from_millis(*ms)))
            .collect();
        let got = cockpit_collect::tiers::observe_gated(&probes, env.probe, &env.key_of);
        let fragments: BTreeMap<String, Fragment> = spec
            .probes
            .iter()
            .zip(got)
            .map(|((name, _), f)| {
                (
                    name.to_string(),
                    Fragment {
                        status: FragmentState::of_word(f.status).unwrap_or(FragmentState::Error),
                        at: f.at.max(0) as u64,
                        killed: f.killed,
                        kv: f.kv.into_iter().collect(),
                    },
                )
            })
            .collect();
        let mut out = Outcome::default();
        if !env.supervised {
            let why =
                format!("may_write: not the supervised instance; {WRITE_KEY} names the one writer");
            (env.log)(&format!(
                "cockpit-snapshot: {}: nothing published: {why}",
                spec.name
            ));
            out.refused = Some(why);
            return out;
        }
        let run_dir_set = !env.run_dir.as_os_str().is_empty();
        let unpublished = run_dir_set && !cockpit_collect::tiers::published(env.run_dir, spec.name);
        out.read_again_ms = read_again_in_ms(&fragments, cockpit_collect::io::now());
        out.read_again_ms = every_pass(env, &fragments, out.read_again_ms);

        let carried = carry_fragments(&self.carry, &fragments);
        let kv = merged(&fragments, &carried);
        let d = digest(&kv);
        let changed = self.carry.digest.as_deref() != Some(d.as_str());
        self.carry.fragments = carried;
        if !(changed || unpublished) {
            return out;
        }
        match self.publish(env, &render(&kv)) {
            Ok(()) => {
                self.carry.digest = Some(d);
                out.published = true;
            }
            Err(why) => {
                (env.log)(&format!(
                    "cockpit-snapshot: {}: publish failed: {why}",
                    spec.name
                ));
                self.carry.digest = None;
                out.failed = Some(why);
            }
        }
        out
    }

    fn publish(&self, env: &Env, text: &str) -> Result<(), String> {
        if !env.run_dir.as_os_str().is_empty()
            && self.spec.needs_view_dir
            && env.view_dir.as_os_str().is_empty()
        {
            return Err(view::NO_RUNTIME_DIR.into());
        }
        if env.run_dir.as_os_str().is_empty() {
            return Err("no run dir configured".into());
        }
        let names: Vec<&str> = TIERS.iter().map(|t| t.name).collect();
        cockpit_collect::tiers::publish(env.run_dir, self.spec.name, text, &names, env.send)
            .map(drop)
    }
}

/// What every pass does whether or not it publishes: the ops document, after a read of either of
/// its groups and only when it shows something new, and the `slots` row. A document the fast tier
/// must write again though nothing moves shortens that tier's wait to then.
fn every_pass(
    env: &Env,
    fragments: &BTreeMap<String, Fragment>,
    mut read_again_ms: Option<u64>,
) -> Option<u64> {
    let fast = fragments.contains_key(view::FAST_PROBE);
    if (fast || fragments.contains_key(view::SLOW_PROBE)) && !env.view_dir.as_os_str().is_empty() {
        match view::publish(env.view_dir) {
            Ok(due) if fast => {
                read_again_ms = no_later_than(read_again_ms, due, cockpit_collect::io::now())
            }
            Ok(_) => {}
            Err(why) => eprintln!("cockpit-snapshot: the ops document was not written: {why}"),
        }
    }
    if env.run_dir.as_os_str().is_empty() {
        return read_again_ms;
    }
    if let Some(slots) = fragments
        .get("cockpit.slots")
        .filter(|f| f.status == FragmentState::Ok)
    {
        if let Err(why) = sample_slots(env.run_dir, &slots.kv) {
            eprintln!("cockpit-snapshot: the slots sample was not written: {why}");
        }
    }
    read_again_ms
}

/// The `slots` tsd fields an ok `slots` fragment carries, by the field names `tsd-write`
/// wrote; `ready` is not among them, it is read from the claim view.
const SAMPLED: &[(&str, &str)] = &[
    ("live", "SP_SLOTS_LIVE"),
    ("ceiling", "SP_SLOTS_CEILING"),
    ("capacity_paused", "SP_SLOTS_CAPACITY_PAUSED"),
];

fn sampled(slots: &BTreeMap<String, String>) -> String {
    SAMPLED
        .iter()
        .map(|(field, key)| format!("{field}={}\n", slots.get(*key).map_or("?", String::as_str)))
        .collect()
}

/// One `slots` tsd row under the run dir, if a field changed.
fn sample_slots(run_dir: &Path, slots: &BTreeMap<String, String>) -> Result<String, String> {
    let claim = view::claim(cockpit_collect::io::now());
    cockpit_collect::tiers::slots_sample(run_dir, &with_ready(&sampled(slots), claim.as_ref()))
}

/// `input` plus the `ready` field as the claim view counts it; no claim view leaves it unwritten,
/// which the row reads as `?`.
fn with_ready(input: &str, claim: Option<&crate::lcview::Snapshot>) -> String {
    let ready = claim
        .and_then(|c| {
            crate::lcview::claim_keys(c)
                .into_iter()
                .find(|(k, _)| k == "SP_READY")
        })
        .map(|(_, v)| v);
    match ready {
        Some(n) => format!("{input}ready={n}\n"),
        None => input.to_string(),
    }
}

/// The retained snapshot's way out: a broker that is down is handed the last snapshot when it returns.
pub struct Broker {
    publisher: spira_pub::Publisher,
    held: Arc<Mutex<BTreeMap<String, Value>>>,
}

impl Broker {
    /// The publisher the configuration names, under `name`.
    pub fn connect(name: &str) -> Result<Broker, String> {
        spira_pub::Publisher::new(name)
            .map_err(|e| e.to_string())
            .map(Broker::over)
    }

    /// `publisher` as the snapshot's way out.
    pub fn over(publisher: spira_pub::Publisher) -> Broker {
        publisher.resident();
        let held: Arc<Mutex<BTreeMap<String, Value>>> = Arc::default();
        let again = held.clone();
        publisher.on_connect(move |republish| {
            for (topic, payload) in again.lock().unwrap_or_else(|p| p.into_inner()).iter() {
                let _ = republish.publish(spira_pub::Class::State, topic, payload);
            }
        });
        Broker { publisher, held }
    }

    pub fn send(&self, topic: &str, payload: &Value) -> Result<(), String> {
        use spira_pub::PubError;
        match self
            .publisher
            .publish(spira_pub::Class::State, topic, payload)
        {
            Ok(()) | Err(PubError::Unreachable { .. } | PubError::Timeout) => {
                self.held
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .insert(topic.to_string(), payload.clone());
                Ok(())
            }
            Err(e) => Err(e.to_string()),
        }
    }
}

/// Which tiers have been told to run, and when each next owes a run.
#[derive(Default)]
pub struct Wakes {
    pending: Mutex<[bool; 3]>,
    moved: Condvar,
}

impl Wakes {
    /// Wakes every tier for which `wants` holds.
    pub fn wake(&self, wants: impl Fn(&TierSpec) -> bool) {
        let mut p = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        for (i, t) in TIERS.iter().enumerate() {
            if wants(t) {
                p[i] = true;
            }
        }
        self.moved.notify_all();
    }

    pub fn wake_all(&self) {
        self.wake(|_| true);
    }

    /// Returns when tier `i` was woken or `deadline` came, neither before `earliest`; a wake that
    /// comes sooner is held until then. No `deadline` waits for a wake alone.
    fn wait_from(&self, i: usize, earliest: Instant, deadline: Option<Instant>) -> bool {
        let mut p = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            let now = Instant::now();
            match after(now, earliest, deadline, p[i]) {
                Step::Woken => {
                    p[i] = false;
                    return true;
                }
                Step::Elapsed => return false,
                Step::Until(Some(t)) => {
                    p = self
                        .moved
                        .wait_timeout(p, t.saturating_duration_since(now))
                        .unwrap_or_else(|e| e.into_inner())
                        .0;
                }
                Step::Until(None) => p = self.moved.wait(p).unwrap_or_else(|e| e.into_inner()),
            }
        }
    }
}

/// What a tier's wait does next.
#[derive(Debug, PartialEq, Eq)]
enum Step {
    Woken,
    Elapsed,
    Until(Option<Instant>),
}

/// The next step of a wait at `now` for a tier that is `pending` a wake: nothing ends before
/// `earliest`, and with no `deadline` only a wake does.
fn after(now: Instant, earliest: Instant, deadline: Option<Instant>, pending: bool) -> Step {
    let deadline = deadline.map(|d| d.max(earliest));
    if now >= earliest && pending {
        Step::Woken
    } else if deadline.is_some_and(|d| now >= d) {
        Step::Elapsed
    } else if now < earliest {
        Step::Until(Some(earliest))
    } else {
        Step::Until(deadline)
    }
}

/// The files and directories whose change can change an answer of `spec`: what its probes' keys stat.
pub fn tier_files(spec: &TierSpec, run_dir: &Path) -> Vec<PathBuf> {
    let names: Vec<&str> = spec.probes.iter().map(|(n, _)| registry_name(n)).collect();
    let library: Vec<&str> = names
        .iter()
        .copied()
        .filter(|n| !view::is_view_probe(n))
        .collect();
    let mut all = inputs::watched_paths(&library);
    if names.contains(&view::FAST) {
        all.extend(view::fast_paths(run_dir));
    }
    all.retain(|p| !published_files(run_dir).contains(p));
    all.sort();
    all.dedup();
    all
}

/// The files a host publishes under the run directory, which the tiers do not watch.
fn published_files(run: &Path) -> Vec<PathBuf> {
    let mut files = vec![spira_world::halt_stamp_in(run)];
    files.extend(
        spira_world::sysctl::PLANES
            .iter()
            .map(|p| run.join(format!("world.halted.{}", p.name()))),
    );
    files.extend(
        [
            "world.draining",
            "world.reboot-drain",
            "capacity-pause",
            "capacity-pause.d",
            "holds",
            "scoped-stops",
            "gate-yield",
            "noverdict",
            "queue-throttled",
            "lapsed",
        ]
        .map(|f| run.join(f)),
    );
    files
}

/// Whether `spec` shows a live dwarf, whose traces and leases are named by the dwarf and so by
/// no list of paths.
fn shows_dwarves(spec: &TierSpec) -> bool {
    spec.probes.iter().any(|(n, _)| registry_name(n) == "now")
}

/// The tiers an event on `name` in `dir` moves: those that stat that path or the directory that
/// holds it, and those showing a dwarf for a lease or trace in the run directory.
fn tiers_moved(
    per_tier: &[Vec<PathBuf>],
    run_dir: &Path,
    prefix: &str,
    dir: &Path,
    name: &str,
) -> Vec<usize> {
    let full = dir.join(name);
    let dwarf = dir == run_dir && inputs::is_dwarf_file(name, prefix, true);
    (0..TIERS.len())
        .filter(|&i| {
            per_tier[i].iter().any(|p| p.starts_with(&full) || p == dir)
                || (dwarf && shows_dwarves(TIERS[i]))
        })
        .collect()
}

/// Wakes the tiers a write to the files their keys stat moves, as the kernel reports it, and
/// makes no call between writes.
fn watch_files(run_dir: PathBuf, wakes: Arc<Wakes>) -> Result<(), String> {
    let per_tier = TIERS.iter().map(|t| tier_files(t, &run_dir)).collect();
    watch_tier_files(run_dir, per_tier, wakes)
}

fn watch_tier_files(
    run_dir: PathBuf,
    per_tier: Vec<Vec<PathBuf>>,
    wakes: Arc<Wakes>,
) -> Result<(), String> {
    use inotify::{EventMask, Inotify, WatchMask};
    let prefix = spira_config::process::cfg("SPIRA_ID_PREFIX").unwrap_or_default();
    let mut inotify = Inotify::init().map_err(|e| format!("inotify: {e}"))?;
    let mask = WatchMask::CREATE
        | WatchMask::DELETE
        | WatchMask::MOVED_TO
        | WatchMask::MOVED_FROM
        | WatchMask::CLOSE_WRITE
        | WatchMask::MODIFY
        | WatchMask::ATTRIB;
    let mut dirs = BTreeMap::new();
    let mut watch = |dir: &Path| -> Result<(), String> {
        if dirs.values().any(|d: &PathBuf| d == dir) {
            return Ok(());
        }
        let wd = inotify
            .watches()
            .add(dir, mask)
            .map_err(|e| format!("cannot watch {}: {e}", dir.display()))?;
        dirs.insert(wd, dir.to_path_buf());
        Ok(())
    };
    watch(&run_dir)?;
    for p in per_tier.iter().flatten() {
        if p.is_dir() {
            watch(p).unwrap_or_else(|why| eprintln!("cockpit-snapshot: {why}"));
        }
        if let Some(near) = p.ancestors().skip(1).find(|d| d.is_dir()) {
            watch(near).unwrap_or_else(|why| eprintln!("cockpit-snapshot: {why}"));
        }
    }
    std::thread::Builder::new()
        .name("cockpit-files".into())
        .spawn(move || {
            let mut buf = [0u8; 16 * 1024];
            loop {
                let Ok(events) = inotify.read_events_blocking(&mut buf) else {
                    eprintln!("cockpit-snapshot: the file watch ended");
                    return;
                };
                for ev in events {
                    if ev.mask.contains(EventMask::Q_OVERFLOW) {
                        wakes.wake_all();
                        continue;
                    }
                    let Some(dir) = dirs.get(&ev.wd) else {
                        continue;
                    };
                    let name = ev.name.and_then(|n| n.to_str()).unwrap_or_default();
                    let moved = tiers_moved(&per_tier, &run_dir, prefix.trim(), dir, name);
                    wakes.wake(|t| moved.iter().any(|&i| TIERS[i].name == t.name));
                }
            }
        })
        .map(drop)
        .map_err(|e| format!("cockpit-files: {e}"))
}

/// Takes up each unit end when the bus says there is one, and holds no timer between.
fn watch_units(completions: Arc<dyn runtime::units::UnitCompletions>, wakes: Arc<Wakes>) {
    use std::os::fd::AsRawFd;
    let bus = match completions.wake() {
        Ok(Some(runtime::units::Wake::Bus(bus))) => bus,
        other => {
            let why = other.err().map(|e| e.to_string()).unwrap_or_default();
            eprintln!("cockpit-snapshot: no unit wake: {why}");
            return;
        }
    };
    loop {
        if matches!(completions.ran(), Ok(ran) if !ran.is_empty()) {
            inputs::units_moved();
            wakes.wake_all();
        }
        let mut p = libc::pollfd {
            fd: bus.fd.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: one valid pollfd for the descriptor `bus` keeps open for the call.
        let ready = unsafe { libc::poll(&mut p, 1, -1) };
        let err = std::io::Error::last_os_error().kind();
        if ready < 0 && err != std::io::ErrorKind::Interrupted
            || p.revents & (libc::POLLHUP | libc::POLLERR | libc::POLLNVAL) != 0
        {
            eprintln!("cockpit-snapshot: the unit wake ended");
            return;
        }
    }
}

fn watch_topics(socket: PathBuf, wakes: Arc<Wakes>, stop: Arc<AtomicBool>) {
    let mut filters: Vec<&str> = vec![];
    for f in TIERS.iter().flat_map(|t| t.topics) {
        if !filters.contains(f) {
            filters.push(f);
        }
    }
    for filter in filters {
        let id = format!(
            "cockpit-snapshot-{}-{}",
            std::process::id(),
            filter.replace(['/', '#', '+'], "")
        );
        let mirror = match spira_pub::Retained::on(&socket, filter, &id) {
            Ok(m) => m,
            Err(why) => {
                eprintln!("cockpit-snapshot: no topic wake on {filter}: {why}");
                continue;
            }
        };
        let (wakes, stop) = (wakes.clone(), stop.clone());
        let _ = std::thread::Builder::new()
            .name("cockpit-topic".into())
            .spawn(move || {
                let mut seen = None;
                while !stop.load(Ordering::Relaxed) {
                    let held =
                        mirror.wait_for(Duration::from_secs(30), |v| seen.as_ref() != Some(v));
                    if let Ok(values) = held {
                        seen = Some(values);
                        wakes.wake(|t| t.topics.contains(&filter));
                    }
                }
            });
    }
}

/// What a poll of the store wakes: every tier on a reload, and on applied keys the tiers that
/// name a prefix of one.
fn wake_for_store(wakes: &Wakes, polled: &store_view::Polled) {
    use store_view::Polled;
    match polled {
        Polled::Quiet { .. } => {}
        Polled::Reloaded { .. } => wakes.wake_all(),
        Polled::Applied { keys, .. } => wakes.wake(|t| {
            keys.iter()
                .any(|k| t.store.iter().any(|p| k.starts_with(p)))
        }),
    }
}

fn watch_store(views: Arc<store_view::Projection>, wakes: Arc<Wakes>, stop: Arc<AtomicBool>) {
    views.run(&stop, &mut |polled| wake_for_store(&wakes, polled));
}

/// How long a tier may go without a pass before its pulse reads as late.
pub fn cadence_secs(spec: &TierSpec) -> Result<i64, String> {
    spira_config::process::cfg_parse::<i64>(spec.cadence_key)
}

/// Whether this instance is the one the snapshot is published from.
pub fn supervised() -> bool {
    spira_config::process::cfg(WRITE_KEY).is_ok_and(|v| matches!(v.trim(), "1" | "true"))
}

/// Runs the program until the process ends.
pub fn run() -> Result<(), String> {
    let run_dir = spira_config::process::run_dir()?;
    let view_dir = std::env::var_os("XDG_RUNTIME_DIR")
        .filter(|d| !d.is_empty())
        .map(|d| spira_config::cockpit_view_dir(Path::new(&d)))
        .unwrap_or_default();
    let cfg = spira_config::process::cfg;
    let units = runtime::units::from_value_for_start(
        Arc::new(runtime::ports::WallClock),
        cfg(runtime::units::UNITS_KEY).ok().as_deref(),
    )
    .map_err(|e| format!("unit manager: {e}"))?;
    let lc_socket = PathBuf::from(cfg("SPIRA_LC_SOCKET")?.trim());
    let edges = Arc::new(view::Edges {
        run_dir: run_dir.clone(),
        broker: None,
        lc_socket: lc_socket.clone(),
        units: Some(units.units()),
        vm_pool: round_vm::config::Config::load()
            .ok()
            .map(|c| Arc::new(round_vm::cli::pool_for(&c))),
    });
    let views = Arc::new(
        store_view::Projection::configured(spira_store::lc_call::LcClient::socket(lc_socket))?
            .with_prefixes(&extra_store_prefixes()),
    );
    let views = store_view::install(views);
    if let Err(e) = views.load() {
        eprintln!("cockpit-snapshot: store views not loaded at boot: {e}");
    }
    let broker = Arc::new(Broker::connect("cockpit-snapshot")?);
    let wakes = Arc::new(Wakes::default());
    let stop = Arc::new(AtomicBool::new(false));
    let spawn = |name: &str, f: Box<dyn FnOnce() + Send>| {
        std::thread::Builder::new()
            .name(name.into())
            .spawn(f)
            .map(drop)
            .map_err(|e| format!("{name}: {e}"))
    };
    {
        let (w, s) = (wakes.clone(), stop.clone());
        spawn(
            "cockpit-store",
            Box::new(move || {
                spira_store::lc_call::as_task("store-watch", || watch_store(views, w, s))
            }),
        )?;
    }
    {
        watch_files(run_dir.clone(), wakes.clone())?;
    }
    {
        let (u, w) = (units.completions(), wakes.clone());
        spawn("cockpit-units", Box::new(move || watch_units(u, w)))?;
    }
    if let Ok(socket) = spira_pub::configured_socket(&cfg) {
        let (w, s) = (wakes.clone(), stop.clone());
        spawn(
            "cockpit-topics",
            Box::new(move || watch_topics(PathBuf::from(socket), w, s)),
        )?;
    }
    let (ended, hears) = std::sync::mpsc::channel::<String>();
    for (i, spec) in TIERS.iter().enumerate() {
        let (run_dir, view_dir, edges, broker, wakes, ended) = (
            run_dir.clone(),
            view_dir.clone(),
            edges.clone(),
            broker.clone(),
            wakes.clone(),
            ended.clone(),
        );
        std::thread::Builder::new()
            .name(format!("tier-{}", spec.name))
            .spawn(move || {
                let how = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    tier_loop(i, spec, &run_dir, &view_dir, &edges, &broker, &wakes)
                }));
                let _ = ended.send(format!("tier {} ended: {how:?}", spec.name));
            })
            .map_err(|e| e.to_string())?;
    }
    // A tier that ends ends the program, so the unit restarts it rather than leaving a writer
    // whose pulse looks alive with a tier gone.
    Err(hears.recv().unwrap_or_else(|_| "every tier ended".into()))
}

/// The writer's pulse: the fast tier's pass at `started_s` and the wait to its next, which is
/// what the readers of the writer's liveness count a late run from. The other tiers write none.
fn write_pulse(
    run_dir: &Path,
    spec: &TierSpec,
    started_s: i64,
    wait_ms: Option<u64>,
) -> Result<(), String> {
    if spec.name != FAST.name {
        return Ok(());
    }
    let fired = started_s.max(0) as u64 * 1000;
    spira_config::scheduler_link::record_cockpit_writer(
        run_dir,
        fired,
        wait_ms.map(|ms| fired + ms),
    )
}

fn tier_loop(
    i: usize,
    spec: &'static TierSpec,
    run_dir: &Path,
    view_dir: &Path,
    edges: &view::Edges,
    broker: &Broker,
    wakes: &Wakes,
) {
    let mut tier = Tier::new(spec);
    let send = |topic: &str, payload: &Value| broker.send(topic, payload);
    loop {
        let cadence = match cadence_secs(spec) {
            Ok(s) if s > 0 => s,
            Ok(_) | Err(_) => 60,
        };
        let started = cockpit_collect::io::now();
        let env = Env {
            run_dir,
            view_dir,
            edges,
            supervised: supervised(),
            probe: view::probe,
            key_of: view::key_of,
            send: &send,
            log: &|line| eprintln!("{line}"),
        };
        let began = Instant::now();
        let out =
            spira_store::lc_call::as_task(spira_config::scheduler_link::COCKPIT_WRITER, || {
                tier.pass(&env)
            });
        let wait_ms = if out.failed.is_some() {
            Some(cadence as u64 * 1000)
        } else {
            out.read_again_ms
        };
        let deadline = wait_ms.map(|ms| Instant::now() + Duration::from_millis(ms));
        if let Err(why) = write_pulse(run_dir, spec, started, wait_ms) {
            eprintln!("cockpit-snapshot: the pulse was not written: {why}");
        }
        wakes.wait_from(i, began + Duration::from_secs(cadence as u64), deadline);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use store_view::Polled;

    fn woken(wakes: &Wakes) -> Vec<&'static str> {
        TIERS
            .iter()
            .enumerate()
            .filter(|(i, _)| wakes.wait_from(*i, Instant::now(), Some(Instant::now())))
            .map(|(_, t)| t.name)
            .collect()
    }

    fn applied(keys: &[&str]) -> Polled {
        Polled::Applied {
            through: 1,
            keys: keys.iter().map(|k| k.to_string()).collect(),
        }
    }

    static READS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    static MOVED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    const PARK_DUE: i64 = 2_000_003_700;

    const QUIET: TierSpec = TierSpec {
        name: "idle-test",
        probes: &[("cockpit.idle_live", 1_000), ("cockpit.idle_park", 1_000)],
        cadence_key: "SPIRA_RUNTIME_COCKPIT_TIER_5S_SECS",
        store: &[],
        topics: &[],
        needs_view_dir: false,
    };

    fn read(name: &str) -> Option<Kv> {
        READS.fetch_add(1, Ordering::SeqCst);
        Some(match name {
            "idle_live" => vec![("SP_DWARF_N".into(), "1".into())],
            _ => vec![(inputs::DUE.into(), PARK_DUE.to_string())],
        })
    }

    fn moved_key(_: &str) -> Option<Key> {
        let mut i = inputs::Inputs::bare();
        i.value(MOVED.load(Ordering::SeqCst));
        Some(i.key())
    }

    fn pass_at(tier: &mut Tier, run: &Path, now: u64) -> (usize, Outcome) {
        let edges = view::Edges {
            run_dir: run.to_path_buf(),
            broker: None,
            lc_socket: PathBuf::new(),
            units: None,
            vm_pool: None,
        };
        let send = |_: &str, _: &Value| Ok(());
        let env = Env {
            run_dir: run,
            view_dir: Path::new(""),
            edges: &edges,
            supervised: true,
            probe: read,
            key_of: moved_key,
            send: &send,
            log: &|_| {},
        };
        let before = READS.load(Ordering::SeqCst);
        let out = spira_config::vtime::with_now_for_test(now, || tier.pass(&env));
        (READS.load(Ordering::SeqCst) - before, out)
    }

    #[test_id(t4c1kdg)]
    #[test]
    fn a_tier_with_a_dwarf_live_and_no_input_moving_reads_nothing_for_an_hour_but_a_time_its_value_names(
    ) {
        let run = testkit::TempDir::new("snapshot-idle-hour");
        let mut tier = Tier::new(&QUIET);
        let t0: u64 = 2_000_000_000;
        let (first, out) = pass_at(&mut tier, run.path(), t0);
        assert_eq!(first, 2, "each probe is read once to begin with");
        assert_eq!(out.read_again_ms, Some((PARK_DUE as u64 - t0) * 1000));
        for step in 1..=60 {
            let (reads, _) = pass_at(&mut tier, run.path(), t0 + step * 60);
            assert_eq!(
                reads, 0,
                "{step} minutes in, nothing moved and no time arrived"
            );
        }
        let (at_due, _) = pass_at(&mut tier, run.path(), PARK_DUE as u64);
        assert_eq!(
            at_due, 1,
            "the park's deadline reads the fragment that named it, and not the other"
        );
        MOVED.fetch_add(1, Ordering::SeqCst);
        let (moved, _) = pass_at(&mut tier, run.path(), PARK_DUE as u64 + 1);
        assert_eq!(moved, 2, "an input that moves reads both again");
    }

    #[test_id(t72snmm)]
    #[test]
    fn a_tier_whose_values_name_no_time_has_no_deadline() {
        static NAMES_NONE: TierSpec = TierSpec {
            probes: &[("cockpit.idle_live", 1_000)],
            ..QUIET
        };
        let run = testkit::TempDir::new("snapshot-no-deadline");
        let mut tier = Tier::new(&NAMES_NONE);
        let (_, out) = pass_at(&mut tier, run.path(), 2_000_000_000);
        assert_eq!(out.read_again_ms, None, "a live dwarf names no time");
    }

    fn per_tier(run: &Path) -> Vec<Vec<PathBuf>> {
        TIERS.iter().map(|t| tier_files(t, run)).collect()
    }

    fn names_of(tiers: Vec<usize>) -> Vec<&'static str> {
        tiers.into_iter().map(|i| TIERS[i].name).collect()
    }

    #[test_id(tlscoxe)]
    #[test]
    fn a_dwarf_trace_or_lease_written_moves_the_tier_that_shows_a_dwarf_and_no_other_file_does() {
        let run = Path::new("run-under-test");
        let tiers = per_tier(run);
        let moved = |name: &str| names_of(tiers_moved(&tiers, run, "sp", run, name));
        assert_eq!(moved("sp-n1.log"), ["5s"]);
        assert_eq!(moved("sweep-a.log"), ["5s"]);
        assert_eq!(moved("dwarf-n1.lease"), ["5s"]);
        assert!(
            moved("unrelated.log").is_empty(),
            "positive control above: a file no tier reads moves none"
        );
        assert!(moved("other-n1.log").is_empty(), "another prefix's trace");
    }

    #[test_id(tfe83ir)]
    #[test]
    fn the_scheduler_marking_a_value_it_took_is_a_file_the_fast_tier_watches_and_the_others_do_not()
    {
        let run = testkit::TempDir::new("snapshot-repin-mark");
        let mark = run.path().join(inputs::REPINNED_FILE);
        let watched = |spec: &TierSpec| tier_files(spec, run.path()).contains(&mark);
        assert!(watched(&FAST));
        assert!(!watched(&SLOW));
        let tiers = per_tier(run.path());
        let moved = names_of(tiers_moved(
            &tiers,
            run.path(),
            "",
            run.path(),
            inputs::REPINNED_FILE,
        ));
        assert_eq!(moved, ["5s"]);
    }

    #[test_id(tq7w2nd)]
    #[test]
    fn the_file_watch_is_woken_by_a_lease_written() {
        let run = testkit::TempDir::new("snapshot-quiet-files");
        let wakes = Arc::new(Wakes::default());
        let none = vec![Vec::new(); TIERS.len()];
        watch_tier_files(run.path().to_path_buf(), none, wakes.clone()).unwrap();
        assert!(woken(&wakes).is_empty(), "nothing written, nothing woken");
        std::fs::write(run.path().join("dwarf-n1.lease"), "x").unwrap();
        assert!(
            wakes.wait_from(
                0,
                Instant::now(),
                Some(Instant::now() + Duration::from_secs(60))
            ),
            "a lease written wakes the fast tier"
        );
    }

    static NOW: std::sync::atomic::AtomicI64 = std::sync::atomic::AtomicI64::new(2_000_000_000);
    static LOGS_UP: AtomicBool = AtomicBool::new(false);

    /// The view groups over an empty store and a logs read that fails until [`LOGS_UP`].
    fn view_read(name: &str) -> Option<Kv> {
        let fast = match name {
            "view" => true,
            "view_slow" => false,
            "now" | "slots" => return None,
            _ => return Some(vec![]),
        };
        let lc = |_: &[&str]| -> Result<String, spira_store::lc_call::LcError> { Ok("[]".into()) };
        let cfg = |key: &str| match key {
            "SPIRA_RUNTIME_COCKPIT_TIER_60S_SECS" => Ok("47".to_string()),
            _ => Err(format!("{key} is not declared")),
        };
        let logs = || match LOGS_UP.load(Ordering::SeqCst) {
            true => Ok((
                crate::lcview::Closed24h {
                    landed: 3,
                    ..Default::default()
                },
                vec![],
            )),
            false => Err("victorialogs: connection refused".to_string()),
        };
        let repos = spira_config::repos::Registry::new(None, &Default::default(), Path::new(""));
        let env = crate::lcgather::Env {
            run_dir: Path::new("no-run"),
            lc: &lc,
            units: None,
            vm_status: None,
            cfg: &cfg,
            release: None,
            repos: &repos,
            config_digest: None,
            logs: &logs,
            snapshot: &|| None,
            costs: &|| Err("no broker".into()),
        };
        Some(view::gather(fast, &env, NOW.load(Ordering::SeqCst)))
    }

    fn unmoved_key(_: &str) -> Option<Key> {
        Some(inputs::Inputs::bare().key())
    }

    #[test_id(tfkulsk)]
    #[test]
    fn a_minute_pass_reads_the_recovered_logs_when_due_and_writes_the_document_only_when_it_moved()
    {
        let run = testkit::TempDir::new("snapshot-logs-recovered");
        let view_dir = run.path().join("spira-cockpit");
        let path = crate::lcview::document_path(&view_dir);
        let edges = view::Edges {
            run_dir: run.path().to_path_buf(),
            broker: None,
            lc_socket: PathBuf::new(),
            units: None,
            vm_pool: None,
        };
        let send = |_: &str, _: &Value| Ok(());
        let env = Env {
            run_dir: run.path(),
            view_dir: &view_dir,
            edges: &edges,
            supervised: true,
            probe: view_read,
            key_of: unmoved_key,
            send: &send,
            log: &|_| {},
        };
        let (mut fast, mut minute) = (Tier::new(&FAST), Tier::new(&MINUTE));
        let pass = |tier: &mut Tier, at: i64| {
            NOW.store(at, Ordering::SeqCst);
            spira_config::vtime::with_now_for_test(at as u64, || tier.pass(&env))
        };
        let shown = || {
            let at = NOW.load(Ordering::SeqCst);
            let doc = crate::lcview::read_document(&view_dir, at).unwrap().0;
            let landed = doc.closed.map(|c| c.landed);
            (
                landed,
                doc.errors.iter().any(|e| e.contains("victorialogs")),
            )
        };
        let t0 = 2_000_000_000;
        pass(&mut minute, t0);
        pass(&mut fast, t0);
        assert_eq!(shown(), (None, true));

        LOGS_UP.store(true, Ordering::SeqCst);
        pass(&mut minute, t0 + 47);
        assert_eq!(shown(), (Some(3), false));

        let long_ago = std::time::UNIX_EPOCH + Duration::from_secs(1_000);
        std::fs::File::open(&path)
            .unwrap()
            .set_modified(long_ago)
            .unwrap();
        pass(&mut minute, t0 + 94);
        assert_eq!(
            std::fs::metadata(&path).unwrap().modified().unwrap(),
            long_ago,
            "nothing moved, so nothing is rewritten"
        );
    }

    #[test_id(tw5mlay)]
    #[test]
    fn a_wake_inside_the_gap_is_held_to_its_end_and_a_deadline_inside_it_is_lifted_to_it() {
        let t0 = Instant::now();
        let at = |s: u64| t0 + Duration::from_secs(s);
        assert_eq!(after(at(1), at(5), None, true), Step::Until(Some(at(5))));
        assert_eq!(after(at(5), at(5), None, true), Step::Woken);
        assert_eq!(
            after(at(2), at(5), Some(at(3)), false),
            Step::Until(Some(at(5)))
        );
        assert_eq!(after(at(5), at(5), Some(at(3)), false), Step::Elapsed);
        assert_eq!(after(at(9), at(5), None, false), Step::Until(None));
        assert_eq!(
            after(at(9), at(5), Some(at(20)), false),
            Step::Until(Some(at(20)))
        );
    }

    #[test_id(t8z8g0m)]
    #[test]
    fn a_wait_with_no_deadline_ends_on_a_wake_alone_pending_or_sent_later() {
        let wakes = Arc::new(Wakes::default());
        wakes.wake(|t| t.name == "5s");
        assert!(
            wakes.wait_from(0, Instant::now(), None),
            "a pending wake ends a wait with no deadline"
        );
        let waker = wakes.clone();
        let sent = std::thread::spawn(move || waker.wake(|t| t.name == "5s"));
        assert!(
            wakes.wait_from(0, Instant::now(), None),
            "no deadline ends only on a wake"
        );
        sent.join().unwrap();
    }

    #[test_id(tao73k2)]
    #[test]
    fn a_store_key_wakes_the_tiers_that_name_its_prefix_and_no_other() {
        let wakes = Wakes::default();
        wake_for_store(&wakes, &applied(&["lifecycle/sp-1"]));
        assert_eq!(woken(&wakes), ["5s", "60s", "600s"]);
        wake_for_store(&wakes, &applied(&["asks/a"]));
        assert_eq!(woken(&wakes), ["5s", "60s"]);
        wake_for_store(&wakes, &applied(&["edges/e"]));
        assert_eq!(woken(&wakes), ["60s"]);
        wake_for_store(&wakes, &applied(&["unrelated/x"]));
        assert!(
            woken(&wakes).is_empty(),
            "positive control above: a prefix no tier names wakes none"
        );
    }

    #[test_id(tdutyw1)]
    #[test]
    fn a_duty_write_wakes_the_fast_tier_alone_and_the_projection_watches_for_it() {
        let wakes = Wakes::default();
        wake_for_store(&wakes, &applied(&["duties/d-1"]));
        assert_eq!(woken(&wakes), ["5s"]);
        assert!(extra_store_prefixes().contains(&"duties/"));
    }

    #[test_id(tndcz07)]
    #[test]
    fn a_quiet_poll_wakes_nobody_and_a_reload_wakes_every_tier() {
        let wakes = Wakes::default();
        wake_for_store(&wakes, &Polled::Quiet { rev: 3 });
        assert!(woken(&wakes).is_empty());
        wake_for_store(&wakes, &Polled::Reloaded { rev: 4 });
        assert_eq!(woken(&wakes), ["5s", "60s", "600s"]);
    }

    #[test_id(tugmh42)]
    #[test]
    fn a_wake_is_taken_once_and_a_wait_with_nothing_pending_ends_at_its_deadline() {
        let wakes = Wakes::default();
        wakes.wake(|t| t.name == "600s");
        assert_eq!(woken(&wakes), ["600s"]);
        assert!(woken(&wakes).is_empty());
    }

    #[test_id(tq0962s)]
    #[test]
    fn only_the_fast_tier_writes_the_pulse_and_it_owes_its_next_run_one_wait_on() {
        let run = testkit::TempDir::new("snapshot-pulse");
        write_pulse(run.path(), &SLOW, 1_900_000_000, Some(15_000)).unwrap();
        assert!(spira_config::scheduler_link::cockpit_writer_reply(run.path()).is_err());
        write_pulse(run.path(), &FAST, 1_900_000_000, Some(15_000)).unwrap();
        let reply = spira_config::scheduler_link::cockpit_writer_reply(run.path()).unwrap();
        assert_eq!(
            spira_config::scheduler_link::cockpit_writer_overdue(Some(&reply), 1_900_000_020),
            Some(5)
        );
    }
}
