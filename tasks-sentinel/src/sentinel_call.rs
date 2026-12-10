//! `sentinel-call`'s row: its decision is the `sentinel-call` decider's, called on the decider
//! contract; here are the runners that read the world for it and act on what it asks.

use crate::Host;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use decider::Decider;
pub use deciders::sentinel_call::*;
use runtime::event::*;
use runtime::units::{self, UnitRan, UnitSpec};
use spira_config::holds::{self, LiftedBy};
use task_kernel::decide::{Decides, Wiring};

use crate::view_reads;

/// The hold file's write of a [`HOLD_LIFT`], which the host program runs.
pub const HOLD_WRITE: &str = "sentinel-call.hold_write";
/// The environment variable that names a session's attempt; its claim binds the attempt to the claim's fence.
pub const ATTEMPT_ENV: &str = "DWARF_ATTEMPT";
/// The prefix every dwarf unit the binary started carries; still counted while any is live.
pub const DWARF_PREFIX: &str = units::DWARF_PREFIX;

/// The decider on its own stream, the one `call.wanted` is handed to and the watchers read.
pub fn registration(pinned: BTreeMap<String, String>) -> Registration {
    let decide = Decide::default();
    let asks = decide.declares().to_vec();
    let wiring = Wiring {
        stream: STREAM,
        wake: TICK,
        state: STATE,
        heard: "sentinel-call.heard",
        source: None,
    };
    Registration::new(
        NAME,
        Hosted(Decides::new(decide, Config { pinned }, wiring)),
    )
    .with_facts(&asks)
    .with_rows(runtime::row_codec!(STREAM, STATE, ROW_PARTS))
}

pub fn boot() -> (&'static str, &'static str, EventKind) {
    ("sentinel-call/boot", STREAM, EventKind::new(TICK, ""))
}

/// Says the decider's refusal as a note, kept in memory only.
struct Hosted<H>(H);

impl<H: Handler> Handler for Hosted<H> {
    fn interests(&self) -> &[EventKindTag] {
        self.0.interests()
    }

    fn handle(&self, ctx: &Ctx, view: &Projection, ev: &Event) -> Vec<Command> {
        self.0
            .handle(ctx, view, ev)
            .into_iter()
            .map(|c| match c {
                Command::EmitTo { stream, kind } if stream.0 == STREAM && kind.tag == REFUSED => {
                    Command::Note(kind)
                }
                c => c,
            })
            .collect()
    }
}

const ROW_PARTS: &[runtime::rows::Part] = &[
    runtime::rows::Part::Field("state"),
    runtime::rows::Part::Field("refusal"),
    runtime::rows::Part::Field("room_since_ms"),
    runtime::rows::Part::Field("bound"),
    runtime::rows::Part::Field("holds"),
    runtime::rows::Part::Field("task_limit"),
    runtime::rows::Part::Field("slot_refusal"),
    runtime::rows::Part::Field("reading"),
    runtime::rows::Part::Field("last_start"),
    runtime::rows::Part::Field("starting"),
    runtime::rows::Part::Map {
        name: "in_flight",
        drop: &[],
    },
    runtime::rows::Part::Map {
        name: "legs",
        drop: &[],
    },
    runtime::rows::Part::Map {
        name: "uncalled",
        drop: &[],
    },
];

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

fn run_dir<E: Host>(e: &E, pinned: &BTreeMap<String, String>) -> PathBuf {
    pinned
        .get("SPIRA_RUN")
        .filter(|r| !r.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| e.run_dir().to_path_buf())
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

/// Each of `runes` that signs in from its own Claude config directories, with them in list order. A
/// config that cannot be read names none: dwarf refuses the session itself then, so the default
/// pause is all that is left to gate on.
fn own_dirs<'a>(runes: impl IntoIterator<Item = &'a String>) -> BTreeMap<String, Vec<PathBuf>> {
    let Some(doc) = spira_config::process::spec()
        .ok()
        .and_then(|spec| spira_config::load(Path::new(&spec)).ok())
    else {
        return BTreeMap::new();
    };
    runes
        .into_iter()
        .filter_map(|r| {
            Some((r.clone(), doc.persona.get(r)?.claude_config_dirs()))
                .filter(|(_, d)| !d.is_empty())
        })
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
    match own_dirs([&rune.to_string()]).remove(rune) {
        Some(dirs) => capacity_of_dirs(run, rune, &dirs, now_s),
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
}

impl Fleet {
    /// Every live dwarf, on the roster or not: what `SPIRA_MAX_LIVE_DWARVES` bounds.
    pub fn total(&self) -> u32 {
        self.live_by_rune.values().sum::<u32>() + self.other_live
    }
}

/// The live dwarves the unit manager lists, by rune: the units this task started (their key
/// names the rune) and the `spira-dwarf-*` units started by name (`rune_name` gives each rune's
/// `RUNE_NAME`, the name their units carry). The set and the liveness rule are
/// `runtime::units::{dwarf_globs, is_live_dwarf}`, the ones dwarves.sh counts by (sp-bpnmzg:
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
    Ok(fleet)
}

/// Everything an observe reads before the claim answers, and the key of the inputs they turn on.
#[derive(Clone)]
pub(crate) struct Gathered {
    pub run: PathBuf,
    pub roster: Vec<String>,
    pub task: Vec<String>,
    pub express_parts: Vec<(String, sentinel::claim::Outcome)>,
    pub snap: Snapshot,
    pub snap_ms: u64,
    pub local: String,
    /// Whether a stack-conflict marker exists, so one can age out.
    marked: bool,
    /// When the first marker stops blocking, in epoch milliseconds.
    marker_ends_ms: Option<u64>,
}

impl Gathered {
    fn at(&self, now_ms: u64) -> Gathered {
        Gathered {
            snap_ms: now_ms,
            ..self.clone()
        }
    }

    /// Whether the answers stand while no input moves: nothing is live, whose end no file reports,
    /// and no exclusion is full or unread.
    fn stands_unmoved(&self) -> bool {
        let s = &self.snap;
        s.holds.is_empty()
            && s.live_dwarves.is_empty()
            && s.live_units.is_empty()
            && s.live_by_rune.is_empty()
            && s.other_live == 0
            && self
                .express_parts
                .iter()
                .all(|(_, o)| o.code == 0 && !o.out.contains("repo:"))
    }
}

struct HeldGather {
    stamp: u64,
    until_ms: u64,
    gathered: Gathered,
}

static HELD_GATHER: std::sync::Mutex<Option<HeldGather>> = std::sync::Mutex::new(None);
static GATHERS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// How many times the inputs were read in full, for a test to tell a read from a held answer.
pub fn gathers_run() -> u64 {
    GATHERS.load(std::sync::atomic::Ordering::SeqCst)
}

/// The key of everything [`gather_fresh`] reads, taken from stats, directory listings and the
/// unit-move counter, never from a file's content; and whether a holder record exists, whose
/// liveness no file reports.
fn input_stamp<E: Host>(
    e: &E,
    pinned: &BTreeMap<String, String>,
    run: &Path,
    home: &Path,
) -> (u64, bool) {
    use cockpit_collect::probes::inputs::Inputs;
    let mut i = Inputs::bare();
    i.value(
        e.units()
            .map(|u| u as *const dyn runtime::units::Units as *const () as usize),
    );
    i.value(pinned);
    i.value(run);
    for layer in spira_config::process::spec().unwrap_or_default().split(':') {
        i.file(Path::new(layer));
    }
    i.tree(&spira_config::runes::runes_dir(home), 1);
    for name in [
        "world.halted",
        "world.draining",
        "capacity-pause",
        "capacity-pause.d",
        "worktree",
    ] {
        i.tree(&run.join(name), if name == "worktree" { 2 } else { 1 });
    }
    i.tree(&spira_config::scoped_stop::dir(run), 1);
    i.tree(&holds::dir(run), 2);
    i.file(&holds::band_path(run));
    i.tree(&run.join(spira_config::stack_conflict::DIR), 1);
    let mut held: Vec<PathBuf> = std::fs::read_dir(run)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| {
            e.file_name()
                .to_str()
                .is_some_and(|n| n.starts_with("dwarf-") || n.starts_with("hold-"))
        })
        .map(|e| e.path())
        .collect();
    held.sort();
    let holders = held.iter().any(|p| {
        p.file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.starts_with("hold-"))
    });
    for path in held {
        i.file(&path);
    }
    for base in spira_config::build_dir::configured_bases() {
        i.tree(&base, 2);
    }
    i.units(60);
    (i.key(0).digest, holders)
}

fn gather<E: Host>(e: &E, pinned: &BTreeMap<String, String>) -> Result<Gathered, String> {
    let run = run_dir(e, pinned);
    let home = spira_config::resolve::locate_home_for_process()?;
    let (stamp, holders) = input_stamp(e, pinned, &run, &home);
    let now = now_ms();
    if let Some(held) = HELD_GATHER
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .as_ref()
        .filter(|h| h.stamp == stamp && now < h.until_ms)
    {
        return Ok(held.gathered.at(now));
    }
    let gathered = gather_fresh(e, pinned)?;
    let until_ms = [
        gathered.snap.capacity_ends_s.map(|s| (s * 1000) as u64),
        gathered.marker_ends_ms,
    ]
    .into_iter()
    .flatten()
    .min()
    .unwrap_or(u64::MAX);
    *HELD_GATHER.lock().unwrap_or_else(|p| p.into_inner()) =
        (!holders && gathered.stands_unmoved()).then(|| HeldGather {
            stamp,
            until_ms,
            gathered: gathered.clone(),
        });
    Ok(gathered)
}

fn gather_fresh<E: Host>(e: &E, pinned: &BTreeMap<String, String>) -> Result<Gathered, String> {
    GATHERS.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    let run = run_dir(e, pinned);
    let home = spira_config::resolve::locate_home_for_process()?;
    let unitp = e.units().ok_or("no unit manager configured")?;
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
    let dirs = own_dirs(&roster);
    let now_s = (snap_ms / 1000) as i64;
    let capacity_ends_s = std::iter::once(capacity_ends(&run, "", &[], now_s))
        .chain(dirs.iter().map(|(r, d)| capacity_ends(&run, r, d, now_s)))
        .flatten()
        .min();
    let capacity_by_rune = dirs
        .into_iter()
        .map(|(r, d)| (r.clone(), capacity_of_dirs(&run, &r, &d, now_s)))
        .collect();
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
    (snap.live_by_rune, snap.other_live, snap.live_units) =
        (fleet.live_by_rune, fleet.other_live, fleet.live_units);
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
    scan_pidfiles(&run, &mut snap, &rune_name);
    snap.holds = holds::standing(&run)?
        .iter()
        .map(as_decided)
        .collect::<Result<_, _>>()?;
    snap.band = (!snap.holds.is_empty())
        .then(|| as_decided(&holds::read_band(&run)))
        .transpose()?;
    let local = local_inputs(&run, &snap, &express_parts);
    let markers: Vec<u64> = spira_config::stack_conflict::marked(&run)
        .into_iter()
        .filter_map(|id| spira_config::stack_conflict::age(&run, &id))
        .filter_map(|age| spira_config::stack_conflict::MAX_AGE.checked_sub(age))
        .map(|left| left.as_millis() as u64)
        .collect();
    let (marked, marker_ends_ms) = (
        !markers.is_empty(),
        markers.into_iter().min().map(|left| snap_ms + left),
    );
    Ok(Gathered {
        run,
        roster,
        task,
        express_parts,
        snap,
        snap_ms,
        local,
        marked,
        marker_ends_ms,
    })
}

/// The key of the inputs the claim reads turn on that no store change reports.
pub fn local_key<E: Host>(e: &E, pinned: &BTreeMap<String, String>) -> Result<String, String> {
    gather(e, pinned).map(|g| g.local)
}

/// `sentinel-call.observe`: the world, the fleet, the runes and the machine's ready counts.
pub fn observe<E: Host>(e: &E, input: &str) -> Result<String, String> {
    let req: ObserveIn = serde_json::from_str(input).unwrap_or_default();
    if let Some(runes) = &req.recheck {
        return recheck(e, runes);
    }
    if let Some(units) = e.units() {
        let attempts = crate::attempts::LcAttempts::socket(e.lc_socket());
        match crate::attempts::reconcile(&attempts, units, (now_ms() / 1000) as i64) {
            Ok(done) if done.unanswered.is_empty() => {}
            Ok(done) => eprintln!(
                "{NAME}: attempts not answered this pass: {}",
                done.unanswered.join(", ")
            ),
            Err(e) => eprintln!("{NAME}: attempt reconciliation: {e}"),
        }
    }
    let pinned = &req.pinned;
    let Gathered {
        run,
        roster,
        task,
        express_parts,
        mut snap,
        snap_ms,
        local,
        marked,
        ..
    } = gather(e, pinned)?;
    // Taken before the reads, so a change that lands during them is read again.
    let rev = store_view::shared().and_then(|v| v.claim_rev());
    let now_s = (snap_ms / 1000) as i64;
    match req
        .reading
        .as_ref()
        .filter(|r| rev.is_some_and(|rev| reading_holds(r, rev, &local, now_s)))
    {
        Some(r) => {
            (snap.ready_by_rune, snap.urgent, snap.express_ready) =
                (r.ready_by_rune.clone(), r.urgent.clone(), r.express_ready);
            snap.rank_by_rune = r.rank_by_rune.clone();
            snap.read_at = Some(r.at.clone());
        }
        None => {
            // The held view answers only after a store change, which ends what it held. A change
            // in the local inputs alone ends nothing there, so that read goes to the store.
            let moved =
                rev.is_some_and(|rev| req.reading.as_ref().is_some_and(|r| r.at.rev != rev));
            let _held_reads = moved.then(|| view_reads::ClaimFact::begin(req.claimable.clone()));
            let _one_view = sentinel::claim::TickView::begin();
            let published = read_claims(pinned, &roster, &task, express_parts, &mut snap);
            let reusable = answered(published, &snap);
            snap.read_at = rev.filter(|_| reusable).map(|rev| ReadAt {
                rev,
                local,
                until_s: sentinel::claim::TickView::next_due(now_s),
                reader: reader_stamp(),
            });
        }
    }
    snap.throttle = plan::ck7_throttled(
        run.join("queue-throttled").is_file(),
        pinned
            .get("SPIRA_QUEUE_THROTTLE_OVERRIDE")
            .map_or("", String::as_str),
    );
    if marked {
        snap.marker_ends_ms = marker_ends_ms(&run, now_ms());
    }
    serde_json::to_string(&snap).map_err(|e| e.to_string())
}

/// When each stack-conflict marker in `run` stops blocking, in epoch milliseconds.
fn marker_ends_ms(run: &Path, now_ms: u64) -> Vec<u64> {
    spira_config::stack_conflict::marked(run)
        .into_iter()
        .filter_map(|id| spira_config::stack_conflict::age(run, &id))
        .filter_map(|age| spira_config::stack_conflict::MAX_AGE.checked_sub(age))
        .map(|left| now_ms + left.as_millis() as u64)
        .collect()
}

/// A value the store or a file gave in the decider's own shape, which is the same JSON.
fn as_decided<T: serde::Serialize, D: serde::de::DeserializeOwned>(v: &T) -> Result<D, String> {
    serde_json::to_value(v)
        .and_then(serde_json::from_value)
        .map_err(|e| e.to_string())
}

/// Whether every claim read answered; only such a reading is carried to the next tick.
fn answered(published: bool, snap: &Snapshot) -> bool {
    published
        && snap.urgent.is_some()
        && snap.express_ready.is_some()
        && snap.ready_by_rune.values().all(Option::is_some)
}

/// The ready counts, the urgent list and whether express work waits, as spira-claim answers
/// them. `false` when the pass did not publish readiness: the next tick must try again.
fn read_claims(
    pinned: &BTreeMap<String, String>,
    roster: &[String],
    task: &[String],
    express_parts: Vec<(String, sentinel::claim::Outcome)>,
    snap: &mut Snapshot,
) -> bool {
    let bulk = claim(pinned, &["bulk-ready-by-rune".into()]);
    let counts: BTreeMap<String, usize> = if bulk.code == 0 {
        plan::parse_cache(&bulk.out).into_iter().collect()
    } else {
        BTreeMap::new()
    };
    if bulk.code == 0 {
        snap.rank_by_rune = plan::parse_ranks(&bulk.out);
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
        && !bulk.err.contains(sentinel::claim::NOT_PUBLISHED)
        && !sentinel::claim::readiness_publish_refused()
}

/// What the claim reads turn on that no store change reports: the roster and its settings, the
/// live dwarves (whose end frees a build folder), occupied worktrees, each rune's exclusions
/// (rune files, full build folders), the scoped stops and the stack-conflict markers still
/// young enough to block. Snoozes and deferrals are [`ReadAt::until_s`].
fn local_inputs(
    run: &Path,
    snap: &Snapshot,
    express_parts: &[(String, sentinel::claim::Outcome)],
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
    let occupied = sentinel::claim::occupied_worktrees(run);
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
        let Some((rune, unit)) = names
            .iter()
            .find(|(_, u)| stem.starts_with(&format!("{u}-")))
        else {
            continue;
        };
        let bead = stem[unit.len() + 1..].to_string();
        if bead.starts_with("sweep-") || !sentinel::dwarf_alive(&entry.path()) {
            continue;
        }
        let started_ms = entry
            .metadata()
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map_or(0, |d| d.as_millis() as u64);
        let dwarf = LiveUnit {
            unit: format!("dwarf-{stem}"),
            rune: rune.clone(),
            bead,
            started_ms,
        };
        if snap.runes[rune].reactive {
            snap.reactive_dwarves.push(dwarf.clone());
        }
        snap.live_dwarves.push(dwarf);
    }
    snap.live_dwarves.sort_by(|a, b| {
        b.started_ms
            .cmp(&a.started_ms)
            .then_with(|| a.unit.cmp(&b.unit))
    });
}

/// The dwarf call's unit properties, and `stop_post`, the reap of its session's containers, when
/// the unit ends.
fn start_props(
    timeout: &str,
    cpu_weight: u64,
    stop_post: Vec<String>,
) -> Result<units::UnitProps, String> {
    Ok(units::UnitProps {
        exec_stop_post: vec![stop_post],
        ..units::dwarf_props(timeout, cpu_weight)?
    })
}

/// What a start of each of `runes` must still find, read just before it.
fn recheck<E: Host>(e: &E, runes: &[String]) -> Result<String, String> {
    let run = e.run_dir().to_path_buf();
    let runes_dir = spira_config::resolve::locate_home_for_process()
        .map(|home| spira_config::runes::runes_dir(&home))?;
    let now_s = (now_ms() / 1000) as i64;
    let read = Recheck {
        world: world_of(&run),
        skew: skew(),
        capacity: capacity_of(&run, now_s),
        capacity_by_rune: own_dirs(runes)
            .into_iter()
            .map(|(r, dirs)| {
                let capacity = capacity_of_dirs(&run, &r, &dirs, now_s);
                (r, capacity)
            })
            .collect(),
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
        .map_err(|e| format!("{UNIT_START} {}: no attempt reserved: {e} — not calling", start.rune))?;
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
        props: start_props(&timeout, c.cpu_weight()?, c.stop_post()?)?,
    })
    .map_err(|e| e.to_string())?;
    let started = units::effect(unitp, units::UNIT_START, &input)?;
    c.attempts()
        .started(&attempt)
        .map_err(|e| format!("{UNIT_START} {}: attempt {attempt} not marked started: {e}", start.rune))?;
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
pub fn preempt_log<E: Host>(e: &E, input: &str) -> Result<String, String> {
    use std::io::Write;
    let p: Preempt = serde_json::from_str(input).map_err(|e| format!("{PREEMPT_LOG}: {e}"))?;
    let path = e.run_dir().join("lane-preemptions");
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

/// `sentinel-call.hold_lift`: the hold file's write is [`hold_write`], run where the host runs it;
/// the hold's standing is said on its `stop/` topic whatever the write answered.
pub fn hold_lift<E: Host + Needs>(e: &E, key: &str, spec: &EffectSpec) -> Result<String, String> {
    let l: HoldLift = serde_json::from_str(&spec.input).map_err(|e| format!("{HOLD_LIFT}: {e}"))?;
    let lifted = e.hold_write(&EffectSpec::keyed(
        HOLD_WRITE,
        key,
        spec.input.clone(),
        spec.deadline_ms,
    ));
    e.say_stop(spira_pub::standing::hold_now(e.run_dir(), &l.id));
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
pub fn metric<E: Host>(e: &E, input: &str) -> Result<String, String> {
    let v: serde_json::Value = serde_json::from_str(input).map_err(|e| format!("{METRIC}: {e}"))?;
    let fields: Vec<(String, serde_json::Value)> = ["rune", "result"]
        .iter()
        .map(|k| (k.to_string(), v[*k].clone()))
        .collect();
    tsd::store::Pusher::new(e.metrics_endpoint().map(String::from))
        .push("call", &tsd::now_iso(), &fields)
        .map_err(|e| e.to_string())?;
    Ok("call".into())
}

// ---- the task's row ----

/// What this task needs of the host beyond the group's `Host`.
pub trait Needs: 'static {
    /// A stop a task lifted, said on its `stop/` topic.
    fn say_stop(&self, said: (String, Option<serde_json::Value>));
    /// [`HOLD_WRITE`], run by the program that runs it.
    fn hold_write(&self, spec: &EffectSpec) -> Result<String, String>;
}

/// This task's row for a host whose settings are `S` and whose effects are `E`.
pub struct Row<S, E>(std::marker::PhantomData<(S, E)>);

impl<S: task_kernel::Settings + 'static, E: crate::Host + Needs> Row<S, E> {
    pub const TASK: task_kernel::Task<S, E> = task_kernel::Task {
        name: NAME,
        reads: task_kernel::Reads::Looks {
            wakes: &["lifecycle/", "readiness/", "planning/"],
            looks: &["locks/lifecycle/"],
        },
        plane: runtime::Plane::Work,
        signal: &[],
        boot,
        cadence_ms: |_| CADENCE_MS,
        files: sentinel_call_files::<S>,
        units: |_| vec![],
        forge: &[],
        topics: &[
            spira_pub::topics::WORLD_STATE,
            spira_pub::topics::STOPS,
            spira_pub::topics::QUEUE_THROTTLE,
        ],
        period: None,
        effects: EFFECTS,
        runners: &[
            (OBSERVE, |e, _, s| observe(e, &s.input)),
            (PREEMPT_LOG, |e, _, s| preempt_log(e, &s.input)),
            (METRIC, |e, _, s| metric(e, &s.input)),
            (HOLD_LIFT, hold_lift),
        ],
        keys: &[KEYS],
        wake: task_kernel::wake::keep,
        build: |s| registration(task_kernel::shape::pin(s, NAME, KEYS)),
    };
}

/// The class each of this task's effects runs under.
pub const CLASSES: &[(&str, runtime::pools::EffectClass)] = &[
    ("sentinel-call.hold_lift", runtime::pools::EffectClass::Host),
    ("sentinel-call.metric", runtime::pools::EffectClass::Host),
    ("sentinel-call.observe", runtime::pools::EffectClass::Store),
    (
        "sentinel-call.preempt_log",
        runtime::pools::EffectClass::Host,
    ),
    ("sentinel-call.preempt", runtime::pools::EffectClass::Unit),
    (
        "sentinel-call.unit_start",
        runtime::pools::EffectClass::Unit,
    ),
];

fn sentinel_call_files<S: task_kernel::Settings>(s: &S) -> Vec<std::path::PathBuf> {
    let run = &s.run_dir();
    let mut files = task_kernel::dirs::run_files(s);
    files.extend(task_kernel::dirs::release_dirs(s));
    files.extend(
        spira_config::resolve::locate_home_for_process()
            .ok()
            .map(|home| spira_config::runes::runes_dir(&home)),
    );
    files.push(run.join("worktree"));
    files.extend(task_kernel::dirs::dirs_to_depth(&run.join("worktree"), 1));
    for base in spira_config::build_dir::configured_bases() {
        files.extend(task_kernel::dirs::dirs_to_depth(&base, 2));
    }
    files.sort();
    files.dedup();
    files
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(tze8sha)]
    #[test]
    fn the_stream_state_and_call_wanted_tags_are_the_ones_the_shape_routes_and_watchers_read() {
        use task_kernel::shape;
        assert_eq!(
            (STREAM, STATE, CALL_WANTED),
            (
                shape::SENTINEL_CALL_STREAM,
                shape::SENTINEL_CALL_STATE,
                shape::CALL_WANTED
            )
        );
    }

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

    fn band(cpu_over: bool) -> serde_json::Value {
        serde_json::json!({"cpu": 0.5, "io": 0.1, "cpu_over": cpu_over, "io_over": false, "at": 3})
    }

    /// A host that answers the hold write with `wrote` and keeps what it was asked and said.
    struct Lifting {
        wrote: Result<String, String>,
        asked: std::sync::Mutex<Vec<EffectSpec>>,
        said: std::sync::Mutex<Vec<String>>,
    }

    impl Host for Lifting {
        fn run_dir(&self) -> &Path {
            Path::new("run-here")
        }
        fn lc_socket(&self) -> &Path {
            Path::new("sock-here")
        }
        fn metrics_endpoint(&self) -> Option<&str> {
            None
        }
        fn units(&self) -> Option<&dyn units::Units> {
            None
        }
        fn held_registry(&self, _: &Path, _: &Path) -> spira_config::repos::Registry {
            unreachable!("a lift reads no registry")
        }
        fn unit(&self, _: &EffectSpec) -> Result<String, String> {
            unreachable!("a lift starts no unit")
        }
    }

    impl Needs for Lifting {
        fn say_stop(&self, said: (String, Option<serde_json::Value>)) {
            self.said.lock().unwrap().push(said.0);
        }
        fn hold_write(&self, spec: &EffectSpec) -> Result<String, String> {
            self.asked.lock().unwrap().push(spec.clone());
            self.wrote.clone()
        }
    }

    #[test_id(tv0mwof)]
    #[test]
    fn a_lift_asks_for_the_hold_write_with_its_input_and_says_the_stop_whatever_the_write_answered()
    {
        let input = serde_json::json!({ "id": "h1", "band": band(false), "at_ms": 5 }).to_string();
        let spec = EffectSpec::keyed(HOLD_LIFT, "k", input.clone(), 4_000);
        for wrote in [Ok("lifted h1".to_string()), Err("refused".to_string())] {
            let host = Lifting {
                wrote: wrote.clone(),
                asked: Default::default(),
                said: Default::default(),
            };
            assert_eq!(hold_lift(&host, "k", &spec), wrote);
            let asked = host.asked.lock().unwrap().clone();
            assert_eq!(
                asked
                    .iter()
                    .map(|a| (a.name.as_str(), a.input.as_str(), a.deadline_ms))
                    .collect::<Vec<_>>(),
                [(HOLD_WRITE, input.as_str(), 4_000)]
            );
            assert_eq!(*host.said.lock().unwrap(), [spira_pub::topics::stop("h1")]);
        }
    }
}
