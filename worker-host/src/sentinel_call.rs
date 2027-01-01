//! What `sentinel-call` asks `worker-host` to run: the observe that reads the world for its
//! decider, the start and stop of dwarf units, the preemption log, the metric and the lift of a
//! hold.

use crate::env::Env;
use crate::waiting::{Filter, Waiting};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

pub use deciders::sentinel_call::*;
use runtime::units::{self, UnitRan, UnitSpec};
use spira_config::holds::{self, LiftedBy};

use crate::claim_fact;

/// The environment variable that names a session's attempt; its claim binds the attempt to the claim's fence.
pub const ATTEMPT_ENV: &str = "DWARF_ATTEMPT";
/// The prefix every dwarf unit the binary started carries; still counted while any is live.
pub const DWARF_PREFIX: &str = units::DWARF_PREFIX;

/// One value for this run of the service, taken at its first use.
pub(crate) fn reader_stamp() -> u64 {
    static STAMP: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *STAMP.get_or_init(now_ms)
}

fn reading_holds(r: &Reading, rev: u64, local: &str, now_s: i64) -> bool {
    r.at.holds_for(rev, local, now_s, reader_stamp())
}

// ---------------------------------------------------------------------------------------------
// The runners: the world read in-process, and the calls made through the Units port.

fn pinned_num(pinned: &BTreeMap<String, String>, key: &str) -> Option<u32> {
    pinned.get(key).and_then(|v| v.trim().parse().ok())
}

fn run_dir(e: &Env, pinned: &BTreeMap<String, String>) -> PathBuf {
    pinned
        .get("SPIRA_RUN")
        .filter(|r| !r.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| e.run_dir.as_path().to_path_buf())
}

/// What a spira-claim verb reads from its environment: the pinned keys, then this process's
/// config, then its environment.
fn claim(pinned: &BTreeMap<String, String>, args: &[String]) -> sentinel::claim::Outcome {
    let lookup = |k: &str| {
        pinned
            .get(k)
            .cloned()
            .or_else(|| spira_config::process::cfg(k).ok())
            .or_else(|| std::env::var(k).ok())
    };
    sentinel::claim::dispatch_in(args, &mut std::io::empty(), &lookup)
}

/// Whether an express bead carries `labels` and none of the `rune-exclude` answer's labels.
fn any_express(
    labels: String,
    exclude: sentinel::claim::Outcome,
    count: impl FnOnce(&[String]) -> sentinel::claim::Outcome,
) -> Result<bool, String> {
    // A refusal prints nothing, and counting with no exclusions would count everything.
    if exclude.code != 0 {
        return Err(format!(
            "rune-exclude for {labels}: exit {}: {}",
            exclude.code,
            exclude.err.trim()
        ));
    }
    let n = count(&[
        "ready-count".into(),
        labels.clone(),
        exclude.out.trim().to_string(),
        "--express".into(),
    ]);
    let unread = |why: String| format!("express ready-count for {labels}: {why}: {}", n.err.trim());
    if n.code != 0 {
        return Err(unread(format!("exit {}", n.code)));
    }
    n.out
        .trim()
        .parse::<u64>()
        .map(|c| c > 0)
        .map_err(|e| unread(format!("{:?} is not a count ({e})", n.out)))
}

/// Whether any labelled rune has express work; `None` when none shows any and one could not be read.
fn express_waiting(
    parts: Vec<(String, sentinel::claim::Outcome)>,
    mut count: impl FnMut(&[String]) -> sentinel::claim::Outcome,
) -> Option<u32> {
    let mut unread = false;
    for (labels, ex) in parts {
        match any_express(labels, ex, &mut count) {
            Ok(true) => return Some(1),
            Ok(false) => {}
            Err(why) => {
                eprintln!("CHECK7 CLAIM-ERROR: {why} — not counted as no express work");
                unread = true;
            }
        }
    }
    (!unread).then_some(0)
}

fn world_of(run: &Path) -> World {
    if run.join("world.halted").is_file() {
        World::Halted
    } else if run.join("world.draining").is_file() {
        World::Draining
    } else {
        World::Running
    }
}

fn skew() -> Option<String> {
    let own = std::env::var(spira_config::RELEASE_ENV)
        .ok()
        .filter(|r| !r.is_empty())?;
    spira_config::release_skew::skew(Path::new(&own)).map(|s| s.describe())
}

fn capacity_of(run: &Path, now_s: i64) -> Capacity {
    capacity_of_dirs(run, "", &[], now_s)
}

/// How a rune's capacity is gated.
enum Account {
    /// By its own pause over these scopes.
    Own(Vec<PathBuf>),
    /// Its sessions run on a registered executor, which answers for its own readiness: its own
    /// pause does not gate it, and it does not fall to the default pause.
    Executor,
}

/// Each of `runes` that has its own pause scope. A config that cannot be read names none: dwarf
/// refuses the session itself then, so the default pause is all that is left to gate on.
fn accounts_of<'a>(runes: impl IntoIterator<Item = &'a String>) -> BTreeMap<String, Account> {
    let Some(doc) = spira_config::process::spec()
        .ok()
        .and_then(|spec| spira_config::load(Path::new(&spec)).ok())
    else {
        return BTreeMap::new();
    };
    runes
        .into_iter()
        .filter_map(|r| {
            let scopes = doc.persona.get(r)?.pause_scopes();
            if scopes.is_empty() {
                None
            } else if spira_config::launch::runs_on_registered(&doc, r) {
                Some((r.clone(), Account::Executor))
            } else {
                Some((r.clone(), Account::Own(scopes)))
            }
        })
        .collect()
}

fn capacity_of_account(run: &Path, rune: &str, account: &Account, now_s: i64) -> Capacity {
    match account {
        Account::Own(dirs) => capacity_of_dirs(run, rune, dirs, now_s),
        Account::Executor => Capacity::Clear,
    }
}

fn rune_capacities(
    run: &Path,
    accounts: &BTreeMap<String, Account>,
    now_s: i64,
) -> BTreeMap<String, Capacity> {
    accounts
        .iter()
        .map(|(r, a)| (r.clone(), capacity_of_account(run, r, a, now_s)))
        .collect()
}

/// When the pause of `rune` (the default pause for an empty name) ends, in epoch seconds, while one is in force.
fn capacity_ends(run: &Path, rune: &str, dirs: &[PathBuf], now_s: i64) -> Option<i64> {
    match sentinel::capacity::rune_pause_state(&run.join("capacity-pause"), rune, dirs, now_s) {
        sentinel::capacity::PauseState::Paused { until, .. } => Some(until).filter(|u| *u > now_s),
        _ => None,
    }
}

/// The pause of `rune`: its own config directories' when it signs in from them, else the default.
fn capacity_of_rune(run: &Path, rune: &str, now_s: i64) -> Capacity {
    match accounts_of([&rune.to_string()]).remove(rune) {
        Some(account) => capacity_of_account(run, rune, &account, now_s),
        None => capacity_of(run, now_s),
    }
}

fn capacity_of_dirs(run: &Path, rune: &str, dirs: &[PathBuf], now_s: i64) -> Capacity {
    match sentinel::capacity::rune_pause_state(&run.join("capacity-pause"), rune, dirs, now_s) {
        sentinel::capacity::PauseState::Open => Capacity::Clear,
        sentinel::capacity::PauseState::Paused { .. } => Capacity::Paused,
        sentinel::capacity::PauseState::Unknown => Capacity::Unknown,
    }
}

/// The rune a unit this task started was called for: its key is `<rune>-<at>-<n>`.
fn rune_of_key(key: &str) -> Option<String> {
    key.rsplitn(3, '-').nth(2).map(str::to_string)
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

/// The live dwarf fleet as the fleet ceiling counts it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Fleet {
    pub live_by_rune: BTreeMap<String, u32>,
    /// Live dwarves of no rune on the roster.
    pub other_live: u32,
    /// The live units this task started, by name.
    pub live_units: Vec<String>,
    /// Every unit counted, by name.
    pub counted: std::collections::BTreeSet<String>,
}

impl Fleet {
    fn counted_into(self, snap: &mut Snapshot) {
        snap.live_by_rune = self.live_by_rune;
        snap.other_live = self.other_live;
        snap.live_units = self.live_units;
        snap.counted_units = self.counted;
    }

    /// Every live dwarf, on the roster or not: what `SPIRA_MAX_LIVE_DWARVES` bounds.
    pub fn total(&self) -> u32 {
        self.live_by_rune.values().sum::<u32>() + self.other_live
    }
}

/// The live dwarves the unit manager lists, by rune: the units this task started (their key
/// names the rune) and the `spira-dwarf-*` units started by name (`rune_name` gives each rune's
/// `RUNE_NAME`, the name their units carry). The set and the liveness rule are
/// `runtime::units::{dwarf_globs, is_live_dwarf}`, the ones dwarves counts by (sp-bpnmzg:
/// listing `spira-run-sentinel-call-*` unescaped matched none of this task's own units, so
/// the ceiling never bound on them).
pub fn fleet(
    unitp: &dyn units::Units,
    roster: &[String],
    rune_name: &dyn Fn(&str) -> String,
) -> Result<Fleet, String> {
    let mut fleet = Fleet::default();
    let mut seen = std::collections::BTreeSet::new();
    for glob in units::dwarf_globs() {
        for (name, state) in unitp.live_states(&glob).map_err(|e| e.to_string())? {
            if !units::is_live_dwarf(&name, state) || !seen.insert(name.clone()) {
                continue;
            }
            let ran = UnitRan {
                handle: units::UnitHandle::named(&name),
                exit: units::Exit::Unknown,
                duration_ms: 0,
            };
            let rune = match ran.key_for(NAME) {
                Some(key) => {
                    fleet.live_units.push(name.clone());
                    rune_of_key(&key).filter(|r| roster.contains(r))
                }
                None => {
                    let rest = name.trim_start_matches(DWARF_PREFIX);
                    roster
                        .iter()
                        .find(|f| rest.starts_with(&format!("{}-", rune_name(f))))
                        .cloned()
                }
            };
            match rune {
                Some(r) => *fleet.live_by_rune.entry(r).or_default() += 1,
                None => fleet.other_live += 1,
            }
        }
    }
    fleet.counted = seen;
    Ok(fleet)
}

/// Everything an observe reads before the claim answers, and the key of the inputs they turn on.
#[derive(Clone)]
pub(crate) struct Gathered {
    pub roster: Vec<String>,
    pub task: Vec<String>,
    pub express_parts: Vec<(String, sentinel::claim::Outcome)>,
    pub snap: Snapshot,
    pub snap_ms: u64,
    pub local: String,
}

impl Gathered {
    fn at(&self, now_ms: u64) -> Gathered {
        Gathered {
            snap_ms: now_ms,
            ..self.clone()
        }
    }

    fn live(&self) -> bool {
        let s = &self.snap;
        !s.live_units.is_empty() || !s.live_by_rune.is_empty() || s.other_live != 0
    }
}

/// The last full read, held until something it read moves. A change made while the program was
/// down is read by its first pass, which holds nothing.
pub struct Observed {
    held: std::sync::Mutex<Option<Held>>,
    /// What a held read's deadlines are judged against.
    now_ms: Box<dyn Fn() -> u64 + Send + Sync>,
}

impl Default for Observed {
    fn default() -> Self {
        Observed::clocked(now_ms)
    }
}

struct Held {
    pinned: BTreeMap<String, String>,
    /// The claim view's beads, whose worktrees are watched.
    beads: Vec<String>,
    run: PathBuf,
    gathered: Gathered,
    waiting: Waiting,
    /// Watched apart: the pressure band is written often, and only it is read again.
    band: Option<Waiting>,
    /// The first time the clock alone changes the answer, in epoch milliseconds.
    until_ms: u64,
    moved: bool,
}

/// Whether the manager has said a dwarf unit changed; an unreadable answer is a change.
fn dwarves_moved(e: &Env) -> bool {
    let dwarf = |name: &str| {
        units::dwarf_globs()
            .iter()
            .any(|g| units::glob_match(g, name))
    };
    e.unit_changes
        .as_deref()
        .is_some_and(|u| u.drain_matching(&dwarf).unwrap_or(true))
}

impl Observed {
    pub fn clocked(now_ms: impl Fn() -> u64 + Send + Sync + 'static) -> Observed {
        Observed {
            held: Default::default(),
            now_ms: Box::new(now_ms),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Option<Held>> {
        self.held.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// The held read, while it still stands.
    fn current(
        &self,
        e: &Env,
        pinned: &BTreeMap<String, String>,
        beads: &[String],
    ) -> Option<Gathered> {
        let units = dwarves_moved(e);
        let mut held = self.lock();
        let h = held.as_mut()?;
        h.moved |= units || h.waiting.moved();
        if h.band.as_mut().is_some_and(Waiting::moved) {
            // Armed again before the read: the first write may have made its directory.
            h.band = Some(watch_band(&h.run));
            match as_decided(&holds::read_band(&h.run)) {
                Ok(band) => h.gathered.snap.band = Some(band),
                Err(_) => h.moved = true,
            }
        }
        let now = (self.now_ms)();
        (!h.moved && h.pinned == *pinned && h.beads == beads && now < h.until_ms)
            .then(|| h.gathered.at(now))
    }
}

fn gather(
    e: &Env,
    pinned: &BTreeMap<String, String>,
    beads: &[String],
) -> Result<Gathered, String> {
    if let Some(held) = e.observed.current(e, pinned, beads) {
        return Ok(held);
    }
    *e.observed.lock() = None;
    let run = run_dir(e, pinned);
    let home = spira_config::resolve::locate_home_for_process()?;
    let (waiting, lease_ends_ms) = arm(&run, &home, beads);
    let band = arm_band(&run);
    let gathered = gather_fresh(e, pinned, beads)?;
    let until_ms = gathered
        .snap
        .capacity_ends_s
        .map(|s| (s * 1000) as u64)
        .into_iter()
        .chain(gathered.snap.marker_ends_ms.iter().copied())
        .chain(lease_ends_ms)
        // No watch covers every reading the sign-ins' room is judged on.
        .chain(
            (!gathered.snap.sign_in_room.is_empty())
                .then(|| gathered.snap_ms + deciders::sentinel_call::CADENCE_MS),
        )
        .min()
        .unwrap_or(u64::MAX);
    // An unread exclusion is asked again; a dwarf whose end nothing would report is read again.
    let holds = !waiting.deaf()
        && !band.as_ref().is_some_and(Waiting::deaf)
        && gathered.express_parts.iter().all(|(_, o)| o.code == 0)
        && (e.unit_changes.is_some() || !gathered.live());
    *e.observed.lock() = holds.then(|| Held {
        pinned: pinned.clone(),
        beads: beads.to_vec(),
        run,
        gathered: gathered.clone(),
        waiting,
        band,
        until_ms,
        moved: false,
    });
    Ok(gathered)
}

/// Watches the pressure band, which is read only while a hold stands.
fn arm_band(run: &Path) -> Option<Waiting> {
    let none = holds::standing(run).is_ok_and(|h| h.is_empty());
    (!none).then(|| watch_band(run))
}

fn watch_band(run: &Path) -> Waiting {
    let mut w = Waiting::default();
    w.file(&holds::band_path(run));
    w
}

/// Watches everything else [`gather_fresh`] reads, and when the first lease that decides a dwarf's
/// life runs out. It lists the folders that hold build directories, never inside one, and looks
/// at the worktrees of `beads` only.
fn arm(run: &Path, home: &Path, beads: &[String]) -> (Waiting, Option<u64>) {
    let mut w = Waiting::default();
    for layer in spira_config::process::spec().unwrap_or_default().split(':') {
        w.file(Path::new(layer));
    }
    if let Ok(map) = spira_config::process::cfg("SPIRA_REPO_MAP") {
        w.file(Path::new(&map));
    }
    if let Some(releases) = std::env::var_os(spira_config::RELEASE_ENV)
        .filter(|r| !r.is_empty())
        .and_then(|r| std::fs::canonicalize(r).ok())
        .and_then(|own| own.parent().map(Path::to_path_buf))
    {
        w.dir(
            &releases,
            Filter::Named(spira_config::release_skew::CURRENT.into()),
        );
    }
    w.dir(&spira_config::runes::runes_dir(home), Filter::Any);
    // Before the holders are listed, so one that lands meanwhile is heard.
    w.dir(run, Filter::Run);
    let lease_ends_ms = arm_holders(&mut w, run);
    for dir in [
        run.join("capacity-pause.d"),
        spira_config::scoped_stop::dir(run),
        holds::dir(run).join("standing"),
        run.join(spira_config::stack_conflict::DIR),
        spira_config::start_refusal::dir(run),
        run.join(crate::exit_record::DIR),
    ] {
        w.dir(&dir, Filter::Any);
    }
    let trees = run.join("worktree");
    w.dir(&trees, Filter::Any);
    for bead in beads {
        w.dir(
            &trees.join(bead),
            Filter::Named(hel::terminal::KEEP_MARKER.into()),
        );
    }
    for base in spira_config::build_dir::configured_bases() {
        w.dir(&base, Filter::Visible);
        // Hidden, and its removal is room coming back.
        w.file(&base.join(spira_config::build_dir::pool::NO_ROOM));
        for repo in subdirs(&base) {
            w.dir(&repo, Filter::Visible);
        }
    }
    arm_refusals(&mut w, run);
    (w, lease_ends_ms)
}

/// The visible directories directly under `dir`.
fn subdirs(dir: &Path) -> impl Iterator<Item = PathBuf> {
    std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| !e.file_name().to_string_lossy().starts_with('.'))
        .map(|e| e.path())
        .filter(|p| p.is_dir())
}

/// Watches each holder's process or unit, and returns when the first lease that decides a dwarf's
/// life runs out.
fn arm_holders(w: &mut Waiting, run: &Path) -> Option<u64> {
    let mut ends: Option<u64> = None;
    let Some(names) = hel::reap::holder_names(run) else {
        return ends;
    };
    let now_s = now_ms() / 1000;
    for name in names.iter() {
        let path = run.join(name);
        let read = |p: &Path| std::fs::read_to_string(p).unwrap_or_default();
        if name.ends_with(".unit") {
            if let Some(cgroup) = read(&path).lines().nth(1) {
                w.file(Path::new(cgroup.trim()));
            }
        } else if name.starts_with("hold-") {
            if let Ok(pid) = read(&path).trim().parse() {
                w.process(pid);
            }
        } else if let Some(session) =
            spira_config::session::parse(read(&hel::reap::session_file(&path)).trim())
        {
            w.process(session.pid);
            let lease = hel::reap::lease_file(&path);
            // A renewal is written beside the lease and renamed over it.
            for p in [lease.with_extension("lease.tmp"), lease] {
                if let Some(name) = p.file_name() {
                    w.ignore(name.to_os_string());
                }
            }
        } else if let Ok(end) = read(&hel::reap::lease_file(&path)).trim().parse::<u64>() {
            if end > now_s {
                let end = end.saturating_mul(1000);
                ends = Some(ends.map_or(end, |e| e.min(end)));
            }
        }
    }
    ends
}

/// Watches the input of each standing refusal, so its mending is heard.
fn arm_refusals(w: &mut Waiting, run: &Path) {
    use spira_config::start_refusal::{self, Kind};
    let registry = std::cell::LazyCell::new(repo_registry);
    for r in start_refusal::read_all(run) {
        match r.kind {
            Kind::SignIn => w.file(&Path::new(&r.input).join(".credentials.json")),
            Kind::Agent if r.input.contains('/') => w.file(Path::new(&r.input)),
            Kind::Agent => {
                for dir in std::env::var_os("PATH")
                    .iter()
                    .flat_map(std::env::split_paths)
                {
                    w.file(&dir.join(&r.input));
                }
            }
            Kind::Repo => {
                if let Some(root) = registry.as_ref().ok().and_then(|g| g.root(&r.input)) {
                    w.file(&Path::new(&root).join(".git"));
                }
            }
        }
    }
}

/// Read only when a refusal names a repository: finding it costs the same on every host.
fn repo_registry() -> Result<spira_config::repos::Registry, String> {
    spira_config::resolve::locate_home_for_process().map(|home| {
        spira_config::repos::Registry::from_env_checkout(std::env::vars().collect(), &home)
    })
}

fn gather_fresh(
    e: &Env,
    pinned: &BTreeMap<String, String>,
    beads: &[String],
) -> Result<Gathered, String> {
    let run = run_dir(e, pinned);
    let home = spira_config::resolve::locate_home_for_process()?;
    let unitp = e.units.as_deref().ok_or("no unit manager configured")?;
    let roster_all = spira_config::runes::spira_runes(
        &home,
        pinned
            .get("SPIRA_RUNES")
            .map(String::as_str)
            .filter(|v| !v.is_empty()),
    );
    let get = |f: &str, k: &str, d: &str| spira_config::runes::rune_get(&home, f, k, d);
    let mut uses: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let roster: Vec<String> = roster_all
        .split_whitespace()
        .filter(|f| get(f, "RUNE_CALL", "auto") == "auto" && get(f, "RUNE_ROLE", "task") != "party")
        .filter(|f| match spira_config::runes::rune_uses(&home, f) {
            Ok(u) => {
                uses.insert(f.to_string(), u);
                true
            }
            Err(why) => {
                eprintln!("CHECK7 {why} — not calling");
                false
            }
        })
        .map(str::to_string)
        .collect();
    let runes: BTreeMap<String, RuneCfg> = roster
        .iter()
        .map(|f| {
            let cfg = RuneCfg {
                single_flight: get(f, "RUNE_SINGLE_FLIGHT", "0") == "1",
                elastic: get(f, "RUNE_ELASTIC", "0") == "1",
                uses: uses.remove(f).unwrap_or_default(),
                reactive: get(f, "RUNE_REACTIVE", "0") == "1",
            };
            (f.clone(), cfg)
        })
        .collect();
    let snap_ms = now_ms();
    let dirs = accounts_of(&roster);
    let now_s = (snap_ms / 1000) as i64;
    let capacity_ends_s = std::iter::once(capacity_ends(&run, "", &[], now_s))
        .chain(dirs.iter().map(|(r, a)| match a {
            Account::Own(d) => capacity_ends(&run, r, d, now_s),
            Account::Executor => None,
        }))
        .flatten()
        .min();
    let capacity_by_rune = rune_capacities(&run, &dirs, now_s);
    let mut snap = Snapshot {
        world: world_of(&run),
        skew: skew(),
        capacity: capacity_of(&run, now_s),
        capacity_by_rune,
        capacity_ends_s,
        roster: roster.clone(),
        runes,
        ..Snapshot::default()
    };
    snap.max_dwarves = pinned_num(pinned, "SPIRA_MAX_DWARVES");
    snap.max_live = pinned_num(pinned, "SPIRA_MAX_LIVE_DWARVES");
    for (class, key) in [
        ("cpu", "SPIRA_LIMIT_CPU"),
        ("memory", "SPIRA_LIMIT_MEMORY"),
        ("network", "SPIRA_LIMIT_NETWORK"),
    ] {
        if let Some(n) = pinned_num(pinned, key) {
            snap.class_limits.insert(class.to_string(), n);
        }
    }
    let rune_name = |f: &str| get(f, "RUNE_NAME", f);
    let fleet = fleet(unitp, &roster, &rune_name)?;
    fleet.counted_into(&mut snap);
    let task: Vec<String> = roster
        .iter()
        .filter(|f| !snap.runes[*f].reactive)
        .cloned()
        .collect();
    // Each labelled task rune with its exclusions, which read rune files and build folders only.
    let express_parts: Vec<(String, sentinel::claim::Outcome)> = task
        .iter()
        .filter_map(|f| {
            let p = spira_config::runes::rune_predicate(&home, f)
                .ok()
                .filter(|p| !p.labels.is_empty())?;
            Some((
                p.labels,
                claim(
                    pinned,
                    &["rune-exclude".into(), f.clone(), p.exclude_labels],
                ),
            ))
        })
        .collect();
    // A reactive rune has no exclusion above, so its labels are keyed here.
    let reactive: Vec<(&String, Option<(String, String)>)> = roster
        .iter()
        .filter(|f| snap.runes[*f].reactive)
        .map(|f| {
            let p = spira_config::runes::rune_predicate(&home, f).ok();
            (f, p.map(|p| (p.labels, p.exclude_labels)))
        })
        .collect();
    scan_pidfiles(&run, &mut snap, &rune_name);
    snap.holds = holds::standing(&run)?
        .iter()
        .map(as_decided)
        .collect::<Result<_, _>>()?;
    snap.band = (!snap.holds.is_empty())
        .then(|| as_decided(&holds::read_band(&run)))
        .transpose()?;
    // A reactive rune's exclusions are not asked, so a short disk is keyed here.
    let short: Vec<bool> = spira_config::build_dir::configured_bases()
        .iter()
        .map(|b| spira_config::build_dir::pool::no_room(b).is_some())
        .collect();
    // The claim verbs read the pinned settings first.
    let local = format!(
        "{}{reactive:?}{short:?}{pinned:?}",
        local_inputs(&run, &snap, &express_parts, beads)
    );
    snap.marker_ends_ms = marker_ends_ms(&run, snap_ms);
    snap.start_refusals = standing_refusals(&run);
    snap.sign_in_room = sign_in_room(&run, &roster, now_s)?;
    snap.throttle = plan::ck7_throttled(
        run.join("queue-throttled").is_file(),
        pinned
            .get("SPIRA_QUEUE_THROTTLE_OVERRIDE")
            .map_or("", String::as_str),
    );
    Ok(Gathered {
        roster,
        task,
        express_parts,
        snap,
        snap_ms,
        local,
    })
}

/// The further sessions each rune's sign-ins can carry, asked of the rule its dwarf would ask, so
/// none is started to be refused. A rune that runs on a registered executor is not refused there.
fn sign_in_room(
    run: &Path,
    roster: &[String],
    now_s: i64,
) -> Result<BTreeMap<String, u32>, String> {
    let Ok(spec) = spira_config::process::spec() else {
        return Ok(BTreeMap::new());
    };
    let Ok(doc) = spira_config::load(Path::new(&spec)) else {
        return Ok(BTreeMap::new());
    };
    let mut room = BTreeMap::new();
    for rune in roster {
        let entries = doc
            .persona
            .get(rune)
            .map(|p| p.sign_in_entries())
            .unwrap_or_default();
        if entries.len() < 2 || spira_config::launch::runs_on_registered(&doc, rune) {
            continue;
        }
        let params = dwarf::account_pick::Params::read(&spira_config::process::cfg)?;
        // Only a tool's usage takes a reader, which is the release's own dwarf.
        let readers: Box<dyn dwarf::restrict::UsageReaders> =
            if entries.iter().all(spira_config::SignInEntry::is_claude) {
                Box::new(dwarf::restrict::NoReaders)
            } else {
                Box::new(dwarf::restrict::SpawnReaders {
                    exe: spira_config::release_env::tool("dwarf")?.into(),
                })
            };
        let n = dwarf::restrict::sessions_room(
            rune,
            &spec,
            &entries,
            run,
            &run.join("capacity-pause"),
            now_s,
            readers.as_ref(),
            &params,
        );
        room.extend(n.map(|n| (rune.clone(), n)));
    }
    Ok(room)
}

/// The refusals to start whose input has not changed since a dwarf recorded them; the rest are
/// deleted, which ends their episode.
fn standing_refusals(run: &Path) -> Vec<spira_config::start_refusal::Refusal> {
    let registry = std::cell::LazyCell::new(repo_registry);
    let resolves = |name: &str| registry.as_ref().is_ok_and(|r| r.has_checkout(name));
    spira_config::start_refusal::standing(run, &resolves)
}

/// `sentinel-call.observe`: the world, the fleet, the runes and the machine's ready counts.
/// A finished walk's request to the Concierge is sent from here, and again on the next pass
/// until the mail takes it.
fn send_pilgrimage_requests(run_dir: &std::path::Path) {
    let walks = pilgrimage::Walks::new(
        run_dir,
        spira_config::process::metrics_sink("spira-pilgrimage"),
        spira_config::vtime::now_epoch(),
    );
    for e in walks
        .send_pending(&pilgrimage::Mail)
        .into_iter()
        .filter_map(Result::err)
    {
        eprintln!("sentinel-call: pilgrimage request not sent: {e}");
    }
}

pub fn observe(e: &Env, input: &str) -> Result<String, String> {
    let req: ObserveIn = serde_json::from_str(input).unwrap_or_default();
    if let Some(runes) = &req.recheck {
        return recheck(e, runes);
    }
    let beads = req
        .claimable
        .as_deref()
        .map(claim_fact::beads_of)
        .unwrap_or_default();
    if let Some(units) = &e.units {
        let attempts = crate::attempts::LcAttempts::socket(e.lc_socket.as_path());
        let adapters = crate::attempts::Adapters {
            spec: spira_config::process::spec().unwrap_or_default(),
            run_dir: e.run_dir.clone(),
            cuts: Default::default(),
        };
        let now_s = (now_ms() / 1000) as i64;
        // Exit records are listed for sweeping only when something has moved.
        let sweep = e.observed.current(e, &req.pinned, &beads).is_none();
        crate::attempts::say(crate::attempts::reconcile_local(
            &attempts, &**units, &adapters, now_s, sweep,
        ));
        crate::attempts::reconcile_apart(
            std::sync::Arc::new(attempts),
            units.clone(),
            adapters,
            now_s,
        );
    }
    send_pilgrimage_requests(&e.run_dir);
    let pinned = &req.pinned;
    // One claim view and one read of the config for every verb of the pass.
    let _one_view = sentinel::claim::TickView::begin();
    let Gathered {
        roster,
        task,
        express_parts,
        mut snap,
        snap_ms,
        local,
        ..
    } = gather(e, pinned, &beads)?;
    let local = format!("{local}{:?}", snap.start_refusals);
    let rev = req.claimable.as_deref().and_then(claim_fact::rev_of);
    let now_s = (snap_ms / 1000) as i64;
    match req
        .reading
        .as_ref()
        .filter(|r| rev.is_some_and(|rev| reading_holds(r, rev, &local, now_s)))
    {
        Some(r) => {
            (snap.ready_by_rune, snap.urgent, snap.express_ready) =
                (r.ready_by_rune.clone(), r.urgent.clone(), r.express_ready);
            snap.waiting_by_rune = r.waiting_by_rune.clone();
            snap.read_at = Some(r.at.clone());
        }
        None => {
            let _held_reads = claim_fact::begin(req.claimable.clone());
            let counted = read_claims(pinned, &roster, &task, express_parts, &mut snap);
            let reusable = answered(counted, &snap);
            snap.read_at = rev.filter(|_| reusable).map(|rev| ReadAt {
                rev,
                local,
                until_s: sentinel::claim::TickView::next_due(now_s),
                reader: reader_stamp(),
            });
        }
    }
    serde_json::to_string(&snap).map_err(|e| e.to_string())
}

/// When each stack-conflict marker in `run` stops blocking, in epoch milliseconds.
fn marker_ends_ms(run: &Path, now_ms: u64) -> Vec<u64> {
    spira_config::stack_conflict::marked(run)
        .into_iter()
        .filter_map(|id| spira_config::stack_conflict::ends(run, &id))
        .filter_map(|end| end.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|end| end.as_millis() as u64)
        .filter(|end| *end >= now_ms)
        .collect()
}

/// A value the store or a file gave in the decider's own shape, which is the same JSON.
fn as_decided<T: serde::Serialize, D: serde::de::DeserializeOwned>(v: &T) -> Result<D, String> {
    serde_json::to_value(v)
        .and_then(serde_json::from_value)
        .map_err(|e| e.to_string())
}

/// Whether every claim read answered; only such a reading is carried to the next tick.
fn answered(counted: bool, snap: &Snapshot) -> bool {
    counted
        && snap.urgent.is_some()
        && snap.express_ready.is_some()
        && snap.ready_by_rune.values().all(Option::is_some)
}

/// The ready counts, the urgent list and whether express work waits, as spira-claim answers
/// them. `false` when the ready counts were not read, so the next tick must read them again.
/// Publishes nothing: an observe cannot read what a publish reads.
fn read_claims(
    pinned: &BTreeMap<String, String>,
    roster: &[String],
    task: &[String],
    express_parts: Vec<(String, sentinel::claim::Outcome)>,
    snap: &mut Snapshot,
) -> bool {
    let bulk = claim(
        pinned,
        &["bulk-ready-by-rune".into(), "--no-publish".into()],
    );
    let counts: BTreeMap<String, usize> = if bulk.code == 0 {
        plan::parse_cache(&bulk.out).into_iter().collect()
    } else {
        BTreeMap::new()
    };
    if bulk.code == 0 {
        snap.waiting_by_rune = plan::parse_waiting(&bulk.out);
    }
    for f in roster {
        let n = match counts.get(f) {
            Some(n) => Some(*n as u32),
            None => {
                let one = claim(pinned, &["rune-ready".into(), f.clone()]);
                (one.code == 0)
                    .then(|| one.out.trim().parse().ok())
                    .flatten()
            }
        };
        snap.ready_by_rune.insert(f.clone(), n);
    }
    snap.urgent = if task.is_empty() {
        Some(vec![])
    } else {
        let o = claim(
            pinned,
            &std::iter::once("urgent".to_string())
                .chain(task.iter().cloned())
                .collect::<Vec<_>>(),
        );
        (o.code == 0).then(|| {
            o.out
                .lines()
                .filter_map(|l| {
                    let f: Vec<&str> = l.split('\t').collect();
                    let [id, prio, _, express] = f[..] else {
                        return None;
                    };
                    Some(UrgentBead {
                        id: id.into(),
                        p0: prio == "0",
                        express: express == "1",
                    })
                })
                .collect()
        })
    };
    snap.express_ready = express_waiting(express_parts, |args| claim(pinned, args));
    bulk.code == 0
}

/// What the claim reads turn on that no store change reports: the roster and its settings, the
/// live dwarves (whose end frees a build folder), occupied worktrees of the view's beads, each rune's exclusions
/// (rune files, full build folders), the scoped stops and the stack-conflict markers still
/// young enough to block. Snoozes and deferrals are [`ReadAt::until_s`].
fn local_inputs(
    run: &Path,
    snap: &Snapshot,
    express_parts: &[(String, sentinel::claim::Outcome)],
    beads: &[String],
) -> String {
    let mut stops: Vec<(String, Option<std::time::SystemTime>)> =
        std::fs::read_dir(spira_config::scoped_stop::dir(run))
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| {
                (
                    e.file_name().to_string_lossy().into_owned(),
                    e.metadata().and_then(|m| m.modified()).ok(),
                )
            })
            .collect();
    stops.sort();
    let exclusions: Vec<(&str, i32, &str)> = express_parts
        .iter()
        .map(|(labels, o)| (labels.as_str(), o.code, o.out.as_str()))
        .collect();
    let dwarves: Vec<&str> = snap.live_dwarves.iter().map(|d| d.unit.as_str()).collect();
    let mut units = snap.live_units.clone();
    units.sort();
    let mut conflicts: Vec<(String, Option<(String, bool)>)> =
        spira_config::stack_conflict::marked(run)
            .into_iter()
            .map(|id| {
                let marker = spira_config::stack_conflict::recorded(run, &id)
                    .map(|(tip, age)| (tip, age < spira_config::stack_conflict::MAX_AGE));
                (id, marker)
            })
            .collect();
    conflicts.sort();
    let occupied = sentinel::claim::occupied_worktrees(run, beads);
    format!(
        "{:?}",
        (
            &snap.roster,
            &snap.runes,
            &snap.live_by_rune,
            snap.other_live,
            units,
            dwarves,
            exclusions,
            stops,
            conflicts,
            occupied
        )
    )
}

/// The live dwarves the pidfiles in `run` name, for each rune on `snap`'s roster.
fn scan_pidfiles(run: &Path, snap: &mut Snapshot, rune_name: &dyn Fn(&str) -> String) {
    let names: Vec<(String, String)> = snap
        .roster
        .iter()
        .map(|f| (f.clone(), rune_name(f)))
        .collect();
    for entry in std::fs::read_dir(run).into_iter().flatten().flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let Some(stem) = name
            .strip_prefix("dwarf-")
            .and_then(|n| n.strip_suffix(".pid"))
        else {
            continue;
        };
        if !sentinel::dwarf_alive(&entry.path()) {
            continue;
        }
        let start = read_start(&entry.path());
        let (directed, record_unit) = match &start {
            Some(r) => (
                r.direction.clone().map_or(Directed::No, Directed::Yes),
                r.unit.clone(),
            ),
            None => (Directed::Unrecorded, String::new()),
        };
        let started_ms = entry
            .metadata()
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map_or(0, |d| d.as_millis() as u64);
        let dwarf = |rune: String, bead: String| LiveUnit {
            unit: format!("dwarf-{stem}"),
            rune,
            bead,
            started_ms,
            directed,
            record_unit,
        };
        let Some((rune, unit)) = names
            .iter()
            .find(|(_, u)| stem.starts_with(&format!("{u}-")))
        else {
            if let Some(r) = start {
                snap.unplanned_dwarves
                    .push(dwarf(r.rune, r.bead.unwrap_or_default()));
            }
            continue;
        };
        let bead = &stem[unit.len() + 1..];
        if bead.starts_with("sweep-") {
            snap.unplanned_dwarves
                .push(dwarf(rune.clone(), String::new()));
            continue;
        }
        let dwarf = dwarf(rune.clone(), bead.to_string());
        if snap.runes[rune].reactive {
            snap.reactive_dwarves.push(dwarf.clone());
        }
        snap.live_dwarves.push(dwarf);
    }
    for dwarves in [&mut snap.live_dwarves, &mut snap.unplanned_dwarves] {
        dwarves.sort_by(|a, b| {
            b.started_ms
                .cmp(&a.started_ms)
                .then_with(|| a.unit.cmp(&b.unit))
        });
    }
}

/// The start record of the dwarf whose pidfile is `pidfile`; one that cannot be read says nothing.
fn read_start(pidfile: &Path) -> Option<unit_model::fleet::StartRecord> {
    let path = unit_model::fleet::start_record(pidfile);
    let read = match std::fs::read_to_string(&path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return None,
        Err(e) => Err(e.to_string()),
        Ok(body) => serde_json::from_str(&body).map_err(|e| e.to_string()),
    };
    read.map_err(|e| eprintln!("{NAME}: start record {}: {e}", path.display()))
        .ok()
}

/// The dwarf call's unit properties. When the unit ends, `record_exit` keeps the main process's
/// exit, then `stop_post` reaps its session's containers. The record comes first: the manager
/// skips what follows a failed command, and a reap can fail.
fn start_props(
    timeout: &str,
    cpu_weight: u64,
    record_exit: Vec<String>,
    stop_post: Vec<String>,
) -> Result<units::UnitProps, String> {
    Ok(units::UnitProps {
        exec_stop_post: vec![record_exit, stop_post],
        ..units::dwarf_props(timeout, cpu_weight)?
    })
}

/// What a start of each of `runes` must still find, read just before it.
fn recheck(e: &Env, runes: &[String]) -> Result<String, String> {
    let run = e.run_dir.as_path().to_path_buf();
    let runes_dir = spira_config::resolve::locate_home_for_process()
        .map(|home| spira_config::runes::runes_dir(&home))?;
    let now_s = (now_ms() / 1000) as i64;
    let read = Recheck {
        world: world_of(&run),
        skew: skew(),
        capacity: capacity_of(&run, now_s),
        capacity_by_rune: rune_capacities(&run, &accounts_of(runes), now_s),
        runes: runes
            .iter()
            .filter(|r| runes_dir.join(format!("{r}.rune")).is_file())
            .map(|r| (r.clone(), RuneCfg::default()))
            .collect(),
    };
    serde_json::to_string(&read).map_err(|e| e.to_string())
}

/// What a dwarf's start reads of the process, each read again when the start is asked so a world
/// that halted since the probe calls nobody.
pub trait Calling {
    fn run_dir(&self) -> &Path;
    fn skew(&self) -> Option<String>;
    fn capacity(&self, rune: &str) -> Capacity;
    fn home(&self) -> Result<PathBuf, String>;
    fn dwarf(&self) -> Result<String, String>;
    fn unit_env(&self) -> Result<Vec<(String, String)>, String>;
    fn cpu_weight(&self) -> Result<u64, String>;
    /// The command that reaps the session's containers when the unit ends.
    fn stop_post(&self) -> Result<Vec<String>, String>;
    /// The program that records the main process's exit when the unit ends.
    fn recorder(&self) -> Result<String, String>;
    /// The control store's attempts, where each start is reserved before it is sent.
    fn attempts(&self) -> &dyn crate::attempts::Attempts;
    /// The executor the unit starts on, as the attempt records it.
    fn worker(&self) -> String {
        "local".into()
    }
}

/// [`Calling`] over this process's config, environment and run directory `0`.
pub struct ProcessCalling {
    run: PathBuf,
    attempts: crate::attempts::LcAttempts,
}

impl ProcessCalling {
    pub fn new(run: PathBuf, lc_socket: &Path) -> Self {
        ProcessCalling {
            run,
            attempts: crate::attempts::LcAttempts::socket(lc_socket),
        }
    }
}

impl Calling for ProcessCalling {
    fn attempts(&self) -> &dyn crate::attempts::Attempts {
        &self.attempts
    }
    fn run_dir(&self) -> &Path {
        &self.run
    }
    fn skew(&self) -> Option<String> {
        skew()
    }
    fn capacity(&self, rune: &str) -> Capacity {
        capacity_of_rune(&self.run, rune, (now_ms() / 1000) as i64)
    }
    fn home(&self) -> Result<PathBuf, String> {
        spira_config::resolve::locate_home_for_process()
    }
    fn dwarf(&self) -> Result<String, String> {
        spira_config::release_env::tool("dwarf")
    }
    fn unit_env(&self) -> Result<Vec<(String, String)>, String> {
        spira_config::release_env::dwarf_unit_env()
    }
    fn cpu_weight(&self) -> Result<u64, String> {
        spira_config::process::build_cpu_weight()
    }
    fn stop_post(&self) -> Result<Vec<String>, String> {
        spira_config::session_containers::stop_post_for_process()
    }
    fn recorder(&self) -> Result<String, String> {
        spira_config::release_env::tool(crate::NAME)
    }
}

/// `sentinel-call.unit_start`: the dwarf for one rune, as a unit under the naming rule, refused
/// when the world, the release, the account's capacity or the rune no longer allow it.
pub fn unit_start(
    c: &dyn Calling,
    unitp: &dyn units::Units,
    input: &str,
) -> Result<String, String> {
    let start: Start = serde_json::from_str(input).map_err(|e| format!("{UNIT_START}: {e}"))?;
    match world_of(c.run_dir()) {
        World::Running => {}
        w => {
            return Err(format!(
                "{UNIT_START} {}: the world is {w:?} — not calling",
                start.rune
            ))
        }
    }
    if let Some(s) = c.skew() {
        return Err(format!("{UNIT_START} {}: RELEASE SKEW — {s}", start.rune));
    }
    if c.capacity(&start.rune) != Capacity::Clear {
        return Err(format!(
            "{UNIT_START} {}: the account's capacity is paused or unreadable — not calling",
            start.rune
        ));
    }
    let home = c.home()?;
    if !spira_config::runes::runes_dir(&home)
        .join(format!("{}.rune", start.rune))
        .is_file()
    {
        return Err(format!("{UNIT_START} {}: no rune in the runes", start.rune));
    }
    let dwarf = c
        .dwarf()
        .map_err(|e| format!("{UNIT_START} {}: {e} — not calling", start.rune))?;
    let mut env = c.unit_env()?;
    if start.require_express {
        env.push(("SPIRA_REQUIRE_EXPRESS".into(), "1".into()));
    }
    let slot = units::UnitHandle::of(NAME, &start.key)
        .map_err(|e| format!("{UNIT_START} {}: {e}", start.rune))?
        .name;
    let attempt = c
        .attempts()
        .reserve(&start.rune, &c.worker(), &slot)
        .map_err(|e| {
            format!(
                "{UNIT_START} {}: no attempt reserved: {e} — not calling",
                start.rune
            )
        })?;
    env.push((ATTEMPT_ENV.into(), attempt.clone()));
    let unit = UnitSpec {
        task: NAME.into(),
        key: start.key.clone(),
        argv: vec![
            dwarf,
            "--home".into(),
            home.to_string_lossy().into_owned(),
            start.rune.clone(),
        ],
        env,
        cwd: None,
    };
    let timeout = spira_config::runes::rune_get(&home, &start.rune, "RUNE_TIMEOUT_SECONDS", "3600");
    let input = serde_json::to_string(&units::StartSpec {
        unit,
        props: start_props(
            &timeout,
            c.cpu_weight()?,
            crate::exit_record::argv(&c.recorder()?, c.run_dir(), &attempt),
            c.stop_post()?,
        )?,
    })
    .map_err(|e| e.to_string())?;
    let started = units::effect(unitp, units::UNIT_START, &input)?;
    c.attempts().started(&attempt).map_err(|e| {
        format!(
            "{UNIT_START} {}: attempt {attempt} not marked started: {e}",
            start.rune
        )
    })?;
    Ok(started)
}

/// `sentinel-call.preempt`: stop the unit the reactive dwarf on `bead` runs in, found by the pid
/// its pidfile under `run` names.
pub fn preempt(
    run: &Path,
    unitp: &dyn units::Units,
    attempts: &dyn crate::attempts::Attempts,
    input: &str,
) -> Result<String, String> {
    let p: Preempt = serde_json::from_str(input).map_err(|e| format!("{PREEMPT}: {e}"))?;
    let home = spira_config::resolve::locate_home_for_process()?;
    let unit_name = spira_config::runes::rune_get(&home, &p.rune, "RUNE_NAME", &p.rune);
    let pidfile = run.join(format!("dwarf-{unit_name}-{}.pid", p.bead));
    let pid: u32 = std::fs::read_to_string(&pidfile)
        .map_err(|err| format!("{PREEMPT}: {}: {err}", pidfile.display()))?
        .split_whitespace()
        .next()
        .and_then(|s| s.parse().ok())
        .ok_or_else(|| format!("{PREEMPT}: {} names no pid", pidfile.display()))?;
    let mut found = vec![];
    for glob in units::dwarf_globs() {
        found.extend(unitp.list(&glob).map_err(|e| e.to_string())?);
    }
    let unit = found
        .into_iter()
        .find(|d| d.main_pid == Some(pid))
        .ok_or_else(|| format!("{PREEMPT}: no live unit runs pid {pid} for {}", p.bead))?;
    crate::attempts::cancel_slot(attempts, &unit.name)?;
    unitp
        .stop(&units::UnitHandle::named(&unit.name))
        .map_err(|e| e.to_string())?;
    Ok(format!(
        "preempted a {} reactive dwarf on {} for P0 express {}",
        p.rune, p.bead, p.express
    ))
}

/// `sentinel-call.preempt_log`: one line in `lane-preemptions`, as the binary wrote it.
pub fn preempt_log(e: &Env, input: &str) -> Result<String, String> {
    use std::io::Write;
    let p: Preempt = serde_json::from_str(input).map_err(|e| format!("{PREEMPT_LOG}: {e}"))?;
    let path = e.run_dir.as_path().join("lane-preemptions");
    let mut f = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .map_err(|err| format!("{}: {err}", path.display()))?;
    writeln!(
        f,
        "{}\t{}\t{}\t{}",
        p.at_ms / 1000,
        p.rune,
        p.bead,
        p.express
    )
    .map_err(|err| err.to_string())?;
    Ok(path.display().to_string())
}

/// `sentinel-call.hold_lift`: the hold file is written, and its standing said on its `stop/`
/// topic whatever the write answered.
pub fn hold_lift(e: &Env, input: &str) -> Result<String, String> {
    let l: HoldLift = serde_json::from_str(input).map_err(|e| format!("{HOLD_LIFT}: {e}"))?;
    let lifted = hold_write(&e.run_dir, input);
    e.dial
        .say_stop(spira_pub::standing::hold_now(&e.run_dir, &l.id));
    lifted
}

/// Lifts one hold on the band that cleared, recording the reading. A hold already lifted by this
/// act is not an error, so a retried act is harmless.
pub fn hold_write(run: &Path, input: &str) -> Result<String, String> {
    let l: HoldLift = serde_json::from_str(input).map_err(|e| format!("{HOLD_LIFT}: {e}"))?;
    let band = serde_json::from_value(l.band).map_err(|e| format!("{HOLD_LIFT}: {e}"))?;
    match holds::lift(run, &l.id, LiftedBy::Pressure(band), l.at_ms) {
        Ok(_) => Ok(format!("lifted {} on a clear host/pressure reading", l.id)),
        Err(err) if holds::lifted(run)?.iter().any(|x| x.hold.id == l.id) => {
            Ok(format!("{} was already lifted ({err})", l.id))
        }
        Err(err) => Err(format!("{HOLD_LIFT}: {err}")),
    }
}

/// `sentinel-call.metric`: the `call` row of the metrics store, in-process.
pub fn metric(e: &Env, input: &str) -> Result<String, String> {
    let v: serde_json::Value = serde_json::from_str(input).map_err(|e| format!("{METRIC}: {e}"))?;
    let fields: Vec<(String, serde_json::Value)> = ["rune", "result"]
        .iter()
        .map(|k| (k.to_string(), v[*k].clone()))
        .collect();
    tsd::store::Pusher::new(e.metrics_endpoint.as_deref().map(String::from))
        .push("call", &tsd::now_iso(), &fields)
        .map_err(|e| e.to_string())?;
    Ok("call".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(t6tzman)]
    #[test]
    fn the_holds_and_band_the_store_files_give_reach_the_decider_and_come_back_as_they_were() {
        let hold = holds::Hold {
            id: "h1".into(),
            placed_by: "watcher".into(),
            placed_at_ms: 5,
            bead: "sp-x".into(),
            release: holds::Release::PressureClear,
        };
        let band = |cpu_over: bool| holds::Band {
            cpu: 0.4,
            io: 0.2,
            cpu_over,
            at: 9,
            consumers: vec![holds::Consumer {
                unit: "dwarf-builder-1".into(),
                avg10: 1.5,
                avg60: 0.5,
                item: Some("sp-x".into()),
            }],
            ..holds::Band::default()
        };
        let decided: Hold = as_decided(&hold).unwrap();
        assert_eq!(
            (
                decided.id.as_str(),
                decided.bead.as_str(),
                decided.placed_at_ms
            ),
            ("h1", "sp-x", 5)
        );
        for read in [
            holds::BandRead::Band(band(false)),
            holds::BandRead::Band(band(true)),
            holds::BandRead::Unreadable("no band".into()),
        ] {
            let snap = Snapshot {
                holds: vec![decided.clone()],
                band: Some(as_decided(&read).unwrap()),
                ..Snapshot::default()
            };
            let (lifted, standing, unread) = hold_verdict(&snap);
            match &read {
                holds::BandRead::Band(b) => {
                    assert_eq!(
                        (lifted.len(), standing.len()),
                        if b.clear() { (1, 0) } else { (0, 1) }
                    );
                    assert_eq!(unread, None);
                    if let Some((_, lifted_by)) = lifted.first() {
                        let back: holds::Band = serde_json::from_value(lifted_by.clone()).unwrap();
                        assert_eq!(&back, b);
                    }
                }
                holds::BandRead::Unreadable(why) => {
                    assert_eq!((lifted.len(), unread.as_deref()), (0, Some(why.as_str())))
                }
            }
        }
    }

    #[test_id(t89i27h)]
    #[test]
    fn a_reading_is_carried_only_when_every_claim_answered() {
        let mut s = Snapshot {
            ready_by_rune: [("builder".to_string(), Some(1))].into(),
            urgent: Some(vec![]),
            express_ready: Some(0),
            ..Snapshot::default()
        };
        assert!(answered(true, &s));
        assert!(!answered(false, &s));
        s.urgent = None;
        assert!(!answered(true, &s));
        s.urgent = Some(vec![]);
        s.express_ready = None;
        assert!(!answered(true, &s));
        s.express_ready = Some(0);
        s.ready_by_rune.insert("x".into(), None);
        assert!(!answered(true, &s));
    }

    #[test_id(tpsrm95)]
    #[test]
    fn the_claim_reads_of_an_observe_answer_in_full_and_ask_for_nothing_it_is_refused() {
        let dir = testkit::TempDir::new("sentinel-call-claim-reads");
        let runes = dir.path().join("runes");
        std::fs::create_dir_all(&runes).unwrap();
        std::fs::write(
            runes.join("builder.rune"),
            "RUNE_NAME=builder\nRUNE_LABELS=plan\n",
        )
        .unwrap();
        let store = dir.path().join("control.db");
        let toml = spira_config::process::fixture_toml(
            dir.path(),
            &[("SPIRA_LC_STORE_PATH", store.to_str().unwrap())],
        );
        let _env = testkit::env(&[
            ("SPIRA_TOML", toml.to_str()),
            ("SPIRA_HOME", dir.path().to_str()),
            ("SPIRA_RUNES_DIR", runes.to_str()),
            ("SPIRA_RELEASE", dir.path().to_str()),
        ]);
        std::fs::create_dir_all(dir.path().join("bin")).unwrap();
        testkit::write_exe(dir.path().join("bin/spira-lc"), "#!/bin/sh\nexit 1\n");
        let _held = claim_fact::begin(Some(r#"{"rev":4,"beads":[]}"#.to_string()));
        let mut snap = Snapshot::default();
        let pinned = BTreeMap::from([("SPIRA_RUNES".to_string(), "builder".to_string())]);
        let roster = ["builder".to_string()];
        assert!(read_claims(&pinned, &roster, &[], vec![], &mut snap));
        assert_eq!(snap.ready_by_rune["builder"], Some(0));
        let refused = claim_fact::refused::take();
        assert!(
            !refused.iter().any(|r| r.starts_with("list ")),
            "{refused:?}"
        );
    }

    #[test_id(t08uhw5)]
    #[test]
    fn a_live_dwarfs_start_record_says_whether_it_was_directed_and_none_is_unrecorded() {
        let dir = testkit::TempDir::new("sentinel-call-start-records");
        let plant = |name: &str, record: Option<&str>| {
            let pidfile = dir.path().join(format!("dwarf-{name}.pid"));
            std::fs::write(&pidfile, "1").unwrap();
            std::fs::write(pidfile.with_extension("lease"), i64::MAX.to_string()).unwrap();
            if let Some(body) = record {
                std::fs::write(unit_model::fleet::start_record(&pidfile), body).unwrap();
            }
        };
        plant(
            "builder-sp-directed",
            Some(
                r#"{"rune":"builder","unit":"u1","bead":"sp-directed","direction":{"by":"concierge","reason":"r"}}"#,
            ),
        );
        plant(
            "builder-sp-pool",
            Some(r#"{"rune":"builder","unit":"u2","bead":"sp-pool","direction":null}"#),
        );
        plant("builder-sp-old", None);
        plant(
            "builder-sweep-7",
            Some(r#"{"rune":"builder","unit":"u3","bead":null,"direction":null}"#),
        );
        plant(
            "stranger-sp-x",
            Some(r#"{"rune":"stranger","unit":"u4","bead":"sp-x","direction":null}"#),
        );
        let mut snap = Snapshot {
            roster: vec!["builder".into()],
            runes: [("builder".to_string(), RuneCfg::default())].into(),
            ..Snapshot::default()
        };
        scan_pidfiles(dir.path(), &mut snap, &|r| r.to_string());
        let directed: BTreeMap<&str, &Directed> = snap
            .live_dwarves
            .iter()
            .map(|d| (d.bead.as_str(), &d.directed))
            .collect();
        assert_eq!(
            directed,
            [
                (
                    "sp-directed",
                    &Directed::Yes(unit_model::fleet::Direction {
                        by: "concierge".into(),
                        reason: "r".into()
                    })
                ),
                ("sp-old", &Directed::Unrecorded),
                ("sp-pool", &Directed::No),
            ]
            .into()
        );
        let unplanned: BTreeMap<&str, (&str, &str)> = snap
            .unplanned_dwarves
            .iter()
            .map(|d| (d.record_unit.as_str(), (d.rune.as_str(), d.bead.as_str())))
            .collect();
        assert_eq!(
            unplanned,
            [("u3", ("builder", "")), ("u4", ("stranger", "sp-x"))].into()
        );
    }

    #[test_id(txvzeoq)]
    #[test]
    fn a_dwarf_the_unit_listing_counts_is_joined_to_the_record_that_names_its_unit() {
        let dir = testkit::TempDir::new("sentinel-call-counted-units");
        let units =
            units::ScriptedUnits::new(std::sync::Arc::new(runtime::ports::VirtualClock::new(0)));
        units.script(NAME, 60_000, units::Exit::Code(0));
        let unit = units::Units::start(
            &units,
            &UnitSpec {
                task: NAME.into(),
                key: "builder-1-0".into(),
                argv: vec!["dwarf".into()],
                env: vec![],
                cwd: None,
            },
        )
        .unwrap()
        .name;
        let pidfile = dir.path().join("dwarf-builder-sp-x.pid");
        std::fs::write(&pidfile, "1").unwrap();
        std::fs::write(pidfile.with_extension("lease"), i64::MAX.to_string()).unwrap();
        std::fs::write(
            unit_model::fleet::start_record(&pidfile),
            serde_json::json!({"rune": "builder", "unit": unit, "bead": "sp-x", "direction": null})
                .to_string(),
        )
        .unwrap();
        let mut snap = Snapshot {
            roster: vec!["builder".into()],
            runes: [("builder".to_string(), RuneCfg::default())].into(),
            ..Snapshot::default()
        };
        let rune_name = |r: &str| r.to_string();
        fleet(&units, &snap.roster, &rune_name)
            .unwrap()
            .counted_into(&mut snap);
        scan_pidfiles(dir.path(), &mut snap, &rune_name);
        let split = fleet_split(&snap, 1);
        assert_eq!(
            (split.pool.count, split.pool.beads, split.unrecorded.count),
            (1, vec!["sp-x".to_string()], 0),
            "{:?}",
            snap.counted_units
        );
    }

    const EXEC: &str = "[executor.remote]\ncommand = [\"@/adapter\"]\n\n\
        [launch_profile.near]\nagent = \"@/near\"\nmodel = \"m\"\n\n\
        [launch_profile.far]\nexecutor = \"remote\"\nagent = \"@/far\"\nmodel = \"m\"\n\n";

    /// A config with each persona in `personas` (name, body), under `SPIRA_TOML`.
    fn config(dir: &Path, personas: &[(&str, &str)]) -> PathBuf {
        let toml = spira_config::process::fixture_toml(dir, &[]);
        let mut text = std::fs::read_to_string(&toml).unwrap();
        text.push('\n');
        text.push_str(&EXEC.replace('@', &dir.display().to_string()));
        for (name, body) in personas {
            let body = body.replace('@', &dir.display().to_string());
            text.push_str(&format!("[persona.{name}]\n{body}\n\n"));
        }
        std::fs::write(&toml, text).unwrap();
        toml
    }

    fn plant_pause(run: &Path, rune: &str, scope: &Path, body: &str) {
        let file = spira_config::claude_usage::pause_file(&run.join("capacity-pause"), rune, scope);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, format!("{body}\n{}\n", scope.display())).unwrap();
    }

    const PERSONAS: &[(&str, &str)] = &[
        ("regagent", "executor = \"remote\"\nagent = \"@/far\""),
        (
            "regdir",
            "executor = \"remote\"\nsign_ins = \"claude:@/regdir\"",
        ),
        (
            "mixed",
            "agent = \"@/near\"\nlaunch_policy = { near = 1, far = 1 }",
        ),
        (
            "localonly",
            "agent = \"@/near\"\nlaunch_policy = { near = 1 }",
        ),
        (
            "zeroed",
            "agent = \"@/near\"\nlaunch_policy = { near = 1, far = 0 }",
        ),
        ("plain", "executor = \"remote\""),
    ];

    fn pause_all(run: &Path, body: &str) {
        let agent =
            |a: &str| spira_config::claude_usage::agent_scope(&format!("{}/{a}", run.display()));
        plant_pause(run, "regagent", &agent("far"), body);
        plant_pause(run, "regdir", &run.join("regdir"), body);
        plant_pause(run, "mixed", &agent("near"), body);
        plant_pause(run, "localonly", &agent("near"), body);
        plant_pause(run, "zeroed", &agent("near"), body);
    }

    fn capacities_under(body: &str) -> (testkit::TempDir, BTreeMap<String, Capacity>) {
        let dir = testkit::TempDir::new("sentinel-call-registered-capacity");
        let toml = config(dir.path(), PERSONAS);
        let _env = testkit::env(&[("SPIRA_TOML", toml.to_str())]);
        pause_all(dir.path(), body);
        let runes: Vec<String> = PERSONAS.iter().map(|(n, _)| n.to_string()).collect();
        let got = rune_capacities(dir.path(), &accounts_of(&runes), 1_000);
        (dir, got)
    }

    #[test_id(tr3gst1)]
    #[test]
    fn a_rune_that_runs_on_a_registered_executor_is_not_gated_by_its_own_pause_and_a_local_one_still_is(
    ) {
        for (body, local) in [
            ("9999999999 2099-01-01T00:00:00Z out", Capacity::Paused),
            ("garbage", Capacity::Unknown),
        ] {
            let (_dir, got) = capacities_under(body);
            for r in ["regagent", "regdir", "mixed"] {
                assert_eq!(got[r], Capacity::Clear, "{r} under {body}");
            }
            for r in ["localonly", "zeroed"] {
                assert_eq!(got[r], local, "{r} under {body}");
            }
            assert!(
                !got.contains_key("plain"),
                "no scope: the default pause governs it"
            );
        }
    }

    #[test_id(tr3gst2)]
    #[test]
    fn the_recheck_and_the_unit_start_let_a_registered_rune_through_its_own_pause_and_refuse_a_local_one(
    ) {
        let (dir, got) = capacities_under("9999999999 2099-01-01T00:00:00Z out");
        let recheck = |r: &str| {
            let read = deciders::sentinel_call::Recheck {
                capacity: Capacity::Clear,
                capacity_by_rune: got.clone(),
                runes: [(r.to_string(), RuneCfg::default())].into(),
                ..Default::default()
            };
            deciders::sentinel_call::start_refusal(r, &read)
        };
        assert_eq!(recheck("regagent"), None);
        assert_eq!(recheck("mixed"), None);
        assert!(recheck("localonly")
            .unwrap()
            .ends_with("the account's capacity is paused or unreadable — not calling"));

        let toml = dir.path().join(spira_config::FILE_NAME);
        let home = dir.path().join("home");
        let runes = home.join("runes");
        let _env = testkit::env(&[
            ("SPIRA_TOML", toml.to_str()),
            ("SPIRA_RUNES_DIR", runes.to_str()),
        ]);
        std::fs::create_dir_all(&runes).unwrap();
        for r in ["regagent", "regdir", "mixed", "localonly"] {
            std::fs::write(runes.join(format!("{r}.rune")), "RUNE_NAME=x\n").unwrap();
        }
        let run_all = || {
            for (rune, reserved) in [
                ("regagent", true),
                ("regdir", true),
                ("mixed", true),
                ("localonly", false),
            ] {
                let calling = Pausing {
                    run: dir.path().to_path_buf(),
                    home: home.clone(),
                    reserved: Default::default(),
                };
                let units = units::ScriptedUnits::new(std::sync::Arc::new(
                    runtime::ports::VirtualClock::new(0),
                ));
                let input =
                    serde_json::json!({"rune": rune, "key": "k-1", "require_express": false})
                        .to_string();
                let said = unit_start(&calling, &units, &input);
                let asked = !calling.reserved.lock().unwrap().is_empty();
                assert_eq!(asked, reserved, "{rune}: {said:?}");
                if !reserved {
                    assert!(said
                        .unwrap_err()
                        .contains("capacity is paused or unreadable"));
                }
            }
        };
        run_all();
        pause_all(dir.path(), "garbage");
        run_all();

        std::fs::write(
            dir.path().join("capacity-pause"),
            "9999999999 2099-01-01T00:00:00Z out\n",
        )
        .unwrap();
        std::fs::write(runes.join("plain.rune"), "RUNE_NAME=x\n").unwrap();
        let default_paused = deciders::sentinel_call::Recheck {
            capacity: Capacity::Paused,
            capacity_by_rune: got.clone(),
            runes: [("plain".to_string(), RuneCfg::default())].into(),
            ..Default::default()
        };
        assert!(deciders::sentinel_call::start_refusal("plain", &default_paused).is_some());
        let calling = Pausing {
            run: dir.path().to_path_buf(),
            home: home.clone(),
            reserved: Default::default(),
        };
        let units =
            units::ScriptedUnits::new(std::sync::Arc::new(runtime::ports::VirtualClock::new(0)));
        let input = r#"{"rune":"plain","key":"k-1","require_express":false}"#;
        assert!(unit_start(&calling, &units, input)
            .unwrap_err()
            .contains("capacity is paused"));
        assert!(calling.reserved.lock().unwrap().is_empty());
    }

    /// [`Calling`] over a run directory, as the process reads its pauses, reserving nothing for real.
    struct Pausing {
        run: PathBuf,
        home: PathBuf,
        reserved: std::sync::Mutex<Vec<String>>,
    }

    impl crate::attempts::Attempts for Pausing {
        fn reserve(&self, rune: &str, _: &str, _: &str) -> Result<String, String> {
            self.reserved.lock().unwrap().push(rune.to_string());
            Err("no store in this test".into())
        }
        fn started(&self, _: &str) -> Result<(), String> {
            Ok(())
        }
        fn running(&self, _: &str) -> Result<(), String> {
            Ok(())
        }
        fn cancel(&self, _: &str) -> Result<(), String> {
            Ok(())
        }
        fn settle(&self, _: &str, _: &str, _: &str) -> Result<(), String> {
            Ok(())
        }
        fn awaiting(&self, _: &str, _: &str) -> Result<(), String> {
            Ok(())
        }
        fn open(&self) -> Result<Vec<crate::attempts::Attempt>, String> {
            Ok(vec![])
        }
    }

    impl Calling for Pausing {
        fn attempts(&self) -> &dyn crate::attempts::Attempts {
            self
        }
        fn run_dir(&self) -> &Path {
            &self.run
        }
        fn skew(&self) -> Option<String> {
            None
        }
        fn capacity(&self, rune: &str) -> Capacity {
            capacity_of_rune(&self.run, rune, 1_000)
        }
        fn home(&self) -> Result<PathBuf, String> {
            Ok(self.home.clone())
        }
        fn dwarf(&self) -> Result<String, String> {
            Ok("rel/bin/dwarf".into())
        }
        fn unit_env(&self) -> Result<Vec<(String, String)>, String> {
            Ok(vec![])
        }
        fn cpu_weight(&self) -> Result<u64, String> {
            Ok(30)
        }
        fn stop_post(&self) -> Result<Vec<String>, String> {
            Ok(vec![])
        }
        fn recorder(&self) -> Result<String, String> {
            Ok("rel/bin/worker-host".into())
        }
    }
}
