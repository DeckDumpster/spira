//! The probe library — one function per `spira/cockpit.sh` `*_keys` function, each producing
//! the exact `KEY=value` lines (unquoted; the supervisor's merge applies the one layer of
//! shell quoting) that function printed. DESIGN.md "Design" names the split: data fetching
//! goes through [`crate::io`] exactly as the bash did (including the `lib.sh` bridge for
//! functions this bead does not own); the sanitizing/dating/sorting that used to be inline
//! `python3 -c` is native Rust here, unit tested against literal fixtures.

mod core_detail;
mod dwarflog;
mod follow;
pub mod goodput;
pub mod inflight;
pub mod inputs;
pub mod lc;
mod ratelim;
pub mod round;
mod unsent;
mod windowed;

pub use windowed::COMPUTED_AT_KEYS;

use crate::io;
use crate::quoting::sanitize_title;
use ports::state::{replace_if_changed, Unchanged};
use serde_json::Value;
use spira_config::nonwork::{self, Kind};
use spira_config::process::metrics_sink;
use spira_config::scheduler_link::Limit;
use spira_otel::metrics::{MetricsSink, Point};
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use runtime::units::Units;

/// The capacity pause file's path (wave 4.26: family K's home is `dwarf::capacity`, read
/// in-process here instead of shelling into lib.sh via `io::lib_call`). `SPIRA_CAPACITY_PAUSE`
/// is a lib.sh literal, never a spira-config registry key, so an operator override is read
/// straight from the environment — the same ad hoc path every other reader of this key uses.
fn capacity_pause_file(run: &Path) -> PathBuf {
    std::env::var("SPIRA_CAPACITY_PAUSE")
        .ok()
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| run.join("capacity-pause"))
}

pub type Kv = Vec<(String, String)>;

fn push(out: &mut Kv, k: &str, v: impl Into<String>) {
    out.push((k.to_string(), v.into()));
}

/// Every registered config key this probe library reads, resolved ONCE through
/// `spira_config::process::cfg`/`cfg_parse` (the one door, per Ryan 2026-10-05: one source of
/// config) and passed down to every `*_keys` function that needs a value — never read a
/// second time via `std::env::var`. Built by [`Cfg::load`], called once per `probe`
/// invocation (`main::cmd_probe`), after `io::bootstrap_config` (which still
/// exports resolved config into this process's own environment, but only so the frozen
/// `lib.sh` bridge's children see it — never as a second path back into this crate's own
/// Rust logic). `Default` exists for tests only: every field defaults to empty/zero, never a
/// value a test should mistake for a resolved one — a test sets exactly the field(s) its
/// assertion is about.
#[derive(Default)]
pub struct Cfg {
    pub trace_lines: i64,
    pub max_live_dwarves: i64,
    pub scope_label: String,
    pub czar_label: String,
    pub queue_batch_wait: i64,
    pub batched_stranded_grace: i64,
    pub cert_window_mins: i64,
    /// `0` is a declared, deliberate value ("set it to 0 to disable the deadline" — conf.d's
    /// own doc), not an absence — `awaiting_ci_section` (core_detail.rs) checks for it
    /// explicitly rather than treating every elapsed second as overdue.
    pub ci_park_max: i64,
    pub repo_map: String,
    pub home_repo: String,
    /// The config layers, colon separated.
    pub spec: String,
}

impl Cfg {
    /// [`Cfg::load`] once per process for a long-lived caller; a refusal is not kept, so it is asked again.
    pub fn pinned() -> Result<&'static Cfg, String> {
        static PINNED: std::sync::OnceLock<Cfg> = std::sync::OnceLock::new();
        match PINNED.get() {
            Some(c) => Ok(c),
            None => Cfg::load().map(|c| PINNED.get_or_init(|| c)),
        }
    }

    pub fn load() -> Result<Cfg, String> {
        use spira_config::process::{cfg, cfg_parse};
        Ok(Cfg {
            trace_lines: cfg_parse::<i64>("COCKPIT_TRACE_LINES")?,
            max_live_dwarves: cfg_parse::<i64>("SPIRA_MAX_LIVE_DWARVES")?,
            scope_label: cfg("SPIRA_SCOPE_LABEL")?,
            czar_label: cfg("SPIRA_CZAR_LABEL")?,
            queue_batch_wait: cfg_parse::<i64>("SPIRA_QUEUE_BATCH_WAIT")?,
            batched_stranded_grace: cfg_parse::<i64>("SPIRA_BATCHED_STRANDED_GRACE_SECS")?,
            cert_window_mins: cert_window_mins(&cfg("SPIRA_CERT_WINDOW_MINS")?)?,
            ci_park_max: cfg_parse::<i64>("SPIRA_CI_PARK_MAX")?,
            repo_map: cfg("SPIRA_REPO_MAP")?,
            home_repo: cfg("SPIRA_HOME_REPO")?,
            spec: spira_config::process::spec().unwrap_or_default(),
        })
    }
}

const CERT_WINDOW_MINS_DEFAULT: i64 = 90;

/// An empty value is "unset": one key read by a single probe must not fail the load for all.
fn cert_window_mins(raw: &str) -> Result<i64, String> {
    let v = raw.trim();
    if v.is_empty() {
        return Ok(CERT_WINDOW_MINS_DEFAULT);
    }
    v.parse::<i64>()
        .map_err(|e| format!("SPIRA_CERT_WINDOW_MINS = {raw:?} does not parse: {e}"))
}

#[cfg(test)]
mod cert_window_tests {
    use super::*;

    #[test_id(t0zvgaz)]
    #[test]
    fn empty_is_the_default_and_a_value_is_parsed() {
        assert_eq!(cert_window_mins("").unwrap(), 90);
        assert_eq!(cert_window_mins("  ").unwrap(), 90);
        assert_eq!(cert_window_mins("45").unwrap(), 45);
        assert!(cert_window_mins("abc").is_err());
    }
}

/// Render a [`Kv`] as the raw `KEY=value` lines a probe subcommand prints on stdout —
/// exactly what `cockpit.sh <subcommand>` echoed, unquoted (the supervisor's fragment/merge
/// layer is the only place that quotes).
pub fn render(kv: &Kv) -> String {
    let mut s = String::new();
    for (k, v) in kv {
        s.push_str(k);
        s.push('=');
        s.push_str(v);
        s.push('\n');
    }
    s
}

/// Dispatch by the same subcommand names `spira/cockpit.sh`'s case statement used.
pub fn run(subcommand: &str, cfg: &Cfg) -> Option<Kv> {
    match subcommand {
        "now" => Some(now_keys(cfg)),
        "core_detail" => Some(core_detail::core_detail_keys(cfg)),
        "slots" => Some(slots_keys(cfg)),
        "unsent" => Some(unsent::unsent_keys(cfg)),
        "inflight" => Some(inflight::inflight_keys(cfg)),
        "goodput" => Some(goodput::goodput_keys()),
        "well" => Some(well_keys(cfg)),
        "repo_labels" => Some(repo_label_keys(cfg)),
        "dup_refs" => Some(dup_refs_keys()),
        "strands" => Some(strand_keys()),
        "ratelim" => Some(ratelim::ratelim_keys()),
        "czar_triggers" => Some(czar_triggers_keys(cfg)),
        "hel" => Some(hel_keys()),
        _ => None,
    }
}

// ---------------------------------------------------------------------------------------
// now_keys — fast tier: /proc and the filesystem only, no bd/git.
// ---------------------------------------------------------------------------------------

/// The key every pass opens with: when it began, so the snapshot's age bounds the oldest reading in it.
fn stamp_keys(start: i64) -> Kv {
    let mut out = Kv::new();
    push(&mut out, "SP_AT", start.to_string());
    out
}

/// The paths in `run` whose names start and end so, from one listing of the whole directory.
fn list_run_files(run: &Path, prefix: &str, suffix: &str) -> Vec<PathBuf> {
    let mut found: Vec<PathBuf> = std::fs::read_dir(run)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| {
            e.file_name()
                .to_str()
                .is_some_and(|n| n.starts_with(prefix) && n.ends_with(suffix))
        })
        .map(|e| e.path())
        .collect();
    found.sort();
    found
}

/// Every `dwarf-*.pid`, for a caller with no unit manager (the CLI, never the tier).
fn list_dwarf_pidfiles(run: &Path) -> Vec<PathBuf> {
    list_run_files(run, "dwarf-", ".pid")
}

static UNITS: Mutex<Option<Arc<dyn Units>>> = std::sync::Mutex::new(None);

/// The unit manager [`set_units`] last gave.
pub fn units() -> Option<Arc<dyn Units>> {
    UNITS.lock().unwrap_or_else(|p| p.into_inner()).clone()
}

/// The unit manager the `now` probe lists the live dwarves from.
pub fn set_units(units: Option<Arc<dyn Units>>) {
    *UNITS.lock().unwrap_or_else(|p| p.into_inner()) = units;
}

type Leases = std::collections::BTreeMap<(String, u32), PathBuf>;

/// Where the matches outlive the process: a submitted dwarf's row names it no longer, so a
/// restarted collector could not match it again.
const LIVE_DWARVES: &str = "cockpit-live-dwarves.json";

fn read_leases(run: &Path) -> Leases {
    let saved: Vec<(String, u32, String)> = std::fs::read_to_string(run.join(LIVE_DWARVES))
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default();
    saved
        .into_iter()
        .map(|(unit, pid, file)| ((unit, pid), run.join(file)))
        .collect()
}

fn write_leases(run: &Path, leases: &Leases) {
    let saved: Vec<_> = leases
        .iter()
        .filter_map(|((unit, pid), lease)| Some((unit, pid, lease.file_name()?.to_str()?)))
        .collect();
    // A lost write costs only the rows of dwarves that submitted before a restart.
    let _ = replace_if_changed(
        &run.join(LIVE_DWARVES),
        &serde_json::json!(saved).to_string(),
        Unchanged::Touch,
    );
}

/// What a `now` pass keeps for the next one: each answer beside what it was read from.
#[derive(Default)]
struct Held {
    /// Each live dwarf's lease file, by unit name and main pid; `None` until read from
    /// [`LIVE_DWARVES`].
    leases: Option<Leases>,
    logs: dwarflog::DwarfLogs,
}

/// The reads a `now` pass is built from.
struct Sources<'a> {
    now: &'a dyn Fn() -> i64,
    units: Option<&'a dyn Units>,
    /// Lists the run directory; asked only when there is no unit manager.
    list: &'a dyn Fn(&Path) -> Vec<PathBuf>,
    /// `(holder pid, bead)` of every WORKING row.
    working: &'a dyn Fn() -> Option<Vec<(u32, String)>>,
    /// The rune ids a unit that names none may have been started for.
    roster: &'a dyn Fn() -> Vec<String>,
}

/// One dwarf a pass may show: a file of its own (the rest of its files differ only by extension)
/// and its pid.
struct DwarfProc {
    record: PathBuf,
    pid: Option<i64>,
}

impl DwarfProc {
    fn of_pidfile(record: PathBuf) -> DwarfProc {
        DwarfProc {
            pid: io::read_trim(&record).and_then(|s| s.trim().parse().ok()),
            record,
        }
    }
}

/// What the unit manager's live dwarves amount to.
struct Live {
    dwarves: Vec<DwarfProc>,
    /// The held matches differ from the last pass's.
    changed: bool,
}

/// The dwarves the unit manager says are live, each found by its lease file's own name. A unit
/// does not name its bead, so one not seen before is matched to the WORKING row its main pid
/// holds. The match is kept: a submit clears the holder while the dwarf still runs.
fn unit_dwarves(
    run: &Path,
    units: &dyn Units,
    held: &mut Option<Leases>,
    working_rows: &dyn Fn() -> Option<Vec<(u32, String)>>,
    roster: &dyn Fn() -> Vec<String>,
) -> Result<Live, String> {
    let mut live = std::collections::BTreeSet::new();
    for glob in runtime::units::dwarf_globs() {
        for d in units.list(&glob).map_err(|e| e.to_string())? {
            if let Some(pid) = d
                .main_pid
                .filter(|p| *p > 0 && runtime::units::is_live_dwarf(&d.name, d.state))
            {
                live.insert((d.name, pid));
            }
        }
    }
    let held = held.get_or_insert_with(|| read_leases(run));
    let before = held.clone();
    held.retain(|key, lease| live.contains(key) && lease.is_file());
    let mut saved = None;
    let mut working = None;
    for key in &live {
        if held.contains_key(key) {
            continue;
        }
        // The saving probe may have matched it while its row still named it.
        if let Some(lease) = saved
            .get_or_insert_with(|| read_leases(run))
            .get(key)
            .filter(|l| l.is_file())
        {
            held.insert(key.clone(), lease.clone());
            continue;
        }
        let (unit, pid) = (&key.0, key.1);
        let runes = runtime::units::dwarf_rune(unit).map_or_else(roster, |r| vec![r]);
        let lease_of = |rune: &str, bead: &str| run.join(format!("dwarf-{rune}-{bead}.lease"));
        let mut found = runes
            .iter()
            .map(|r| lease_of(r, &format!("sweep-{pid}")))
            .find(|p| p.is_file());
        if found.is_none() {
            if let Some(rows) = working.get_or_insert_with(working_rows) {
                let mine = rows.iter().filter(|(holder, _)| *holder == pid);
                found = mine
                    .flat_map(|(_, bead)| runes.iter().map(move |r| lease_of(r, bead)))
                    .find(|p| p.is_file());
            }
        }
        if let Some(lease) = found {
            held.insert(key.clone(), lease);
        }
    }
    let changed = *held != before;
    let mut dwarves: Vec<DwarfProc> = held
        .iter()
        .map(|((_, pid), lease)| DwarfProc {
            record: lease.clone(),
            pid: Some(i64::from(*pid)),
        })
        .collect();
    dwarves.sort_by(|a, b| a.record.cmp(&b.record));
    Ok(Live { dwarves, changed })
}

/// `(holder pid, bead)` of each held row in a `list` reply; `None` for a reply that is not one.
fn holders_of(reply: &str) -> Option<Vec<(u32, String)>> {
    let rows = spira_store::lc_state::parse_rows(reply).ok()?;
    Some(
        rows.into_iter()
            .filter_map(|r| {
                Some((
                    spira_config::session::parse(r.holder.as_deref()?)?.pid,
                    r.bead_id,
                ))
            })
            .collect(),
    )
}

fn working_holders() -> Option<Vec<(u32, String)>> {
    holders_of(&lc::verb_read(&["list", "--state", "WORKING"]) /* BDQ_READ_CONSIDERED="the spira-lc lifecycle door, not a bd read" */ .ok()?)
}

fn roster() -> Vec<String> {
    let home = io::home_dir();
    io::lib_call(&home, "spira_runes", &[])
        .map(|r| r.split_whitespace().map(str::to_string).collect())
        .unwrap_or_default()
}

pub fn now_keys(cfg: &Cfg) -> Kv {
    static HELD: std::sync::Mutex<Option<Held>> = std::sync::Mutex::new(None);
    let units = units();
    let sources = Sources {
        now: &io::now,
        units: units.as_deref(),
        list: &list_dwarf_pidfiles,
        working: &working_holders,
        roster: &roster,
    };
    let mut held = HELD.lock().unwrap_or_else(|p| p.into_inner());
    now_keys_with(
        cfg,
        &io::run_dir(),
        &sources,
        held.get_or_insert_with(Held::default),
    )
}

fn now_keys_with(cfg: &Cfg, run: &Path, src: &Sources, held: &mut Held) -> Kv {
    let start = (src.now)();
    let mut out = stamp_keys(start);

    let run = run.to_path_buf();
    let found = match src.units {
        Some(units) => unit_dwarves(&run, units, &mut held.leases, src.working, src.roster),
        None => Ok(Live {
            dwarves: (src.list)(&run)
                .into_iter()
                .map(DwarfProc::of_pidfile)
                .collect(),
            changed: false,
        }),
    };
    // `now` alone saves its matches: a second writer would drop one it never made.
    if let (Ok(Live { changed: true, .. }), Some(leases)) = (&found, &held.leases) {
        write_leases(&run, leases);
    }
    // SP_DWARF_N counts the rows that follow, so it is `?` only with no list at all.
    match &found {
        Ok(f) => out.extend(dwarf_rows(cfg, &run, &f.dwarves, &mut held.logs)),
        Err(_) => push(&mut out, "SP_DWARF_N", "?"),
    }

    for (key, value) in loop_pulse(scheduler_status()) {
        push(&mut out, key, value);
    }

    let cap_now = (src.now)();
    match dwarf::capacity::pause_state(&capacity_pause_file(&run), cap_now) {
        dwarf::capacity::PauseState::Paused { until, .. } => {
            push(&mut out, "SP_CAPACITY_PAUSED", "1");
            push(&mut out, inputs::DUE, until.to_string());
        }
        dwarf::capacity::PauseState::Unknown => {
            // Fail closed (wave4-decomposition.md (c)3): an unreadable or corrupt pause
            // file must never render as "0"/open on the dashboard — `?`, never a claim
            // this probe cannot back.
            push(&mut out, "SP_CAPACITY_PAUSED", "?");
        }
        _ => {
            push(&mut out, "SP_CAPACITY_PAUSED", "0");
        }
    }

    out
}

/// One `SP_DWARF<i>_*` row per live dwarf among `dwarves`, then `SP_DWARF_N`.
fn dwarf_rows(cfg: &Cfg, run: &Path, dwarves: &[DwarfProc], logs: &mut dwarflog::DwarfLogs) -> Kv {
    let home = io::home_dir();
    let mut out = Kv::new();
    let mut followed: Vec<PathBuf> = Vec::new();
    let mut i = 0usize;
    for DwarfProc { record: pf, pid } in dwarves {
        if !dwarf_alive(pf) {
            continue;
        }
        let base = pf
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("")
            .to_string();
        // base = dwarf-<rune>-<bead>
        let rest = base.strip_prefix("dwarf-").unwrap_or("");
        let (fay, bead) = rest.split_once('-').unwrap_or(("", rest));
        let st = dwarf_static(run, &home, bead, fay, pf);
        let started = pid
            .and_then(io::proc_started)
            .map_or("0".to_string(), |t| t.to_string());

        push(&mut out, &format!("SP_DWARF{i}_PRI"), st.pri.clone());
        push(
            &mut out,
            &format!("SP_DWARF{i}_PARTITION"),
            st.partition.clone(),
        );
        push(&mut out, &format!("SP_DWARF{i}_TITLE"), st.title.clone());
        push(&mut out, &format!("SP_DWARF{i}_NAME"), st.name.clone());
        push(
            &mut out,
            &format!("SP_DWARF{i}_RUNE"),
            if fay.is_empty() {
                "?".into()
            } else {
                fay.to_string()
            },
        );

        let seed = std::fs::read_to_string(home.join("runes").join(format!("{fay}.rune")))
            .ok()
            .and_then(|c| {
                c.lines().find_map(|l| {
                    l.strip_prefix("RUNE_MODEL=")
                        .map(|s| s.trim_matches(|c| c == '"' || c == '\'').to_string())
                })
            });
        let rune_model = st.rune_model.clone();
        let overridden = seed
            .as_deref()
            .is_some_and(|s| !s.is_empty() && s != rune_model)
            && rune_model != "?";
        push(
            &mut out,
            &format!("SP_DWARF{i}_MODEL_OVERRIDE"),
            if overridden { "1" } else { "0" }.to_string(),
        );
        push(&mut out, &format!("SP_DWARF{i}_RUNE_MODEL"), rune_model);
        push(&mut out, &format!("SP_DWARF{i}_BEAD"), bead);
        push(&mut out, &format!("SP_DWARF{i}_MIN"), started);

        let lease = dwarf::trace::dwarf_lease_deadline(bead, run)
            .map_or("?".to_string(), |t| t.to_string());
        push(&mut out, &format!("SP_DWARF{i}_LEASE"), lease);

        let mark = spira_config::process::cfg("SPIRA_TRACE_MARK")
            .ok()
            .filter(|v| !v.is_empty())
            .unwrap_or_else(|| "=== spira attempt".to_string());
        let log_path = run.join(format!("{bead}.saga"));
        let read_at = io::now();
        let tl = usize::try_from(cfg.trace_lines).unwrap_or(0);
        let (stats, tail) = match logs.read(&log_path, &mark, tl) {
            Some((fold, mtime)) => (fold.render_stats(mtime, read_at), fold.render_tail()),
            None => (
                dwarf::trace::unreadable_stats(),
                dwarf::trace::NO_SESSION_LOG.to_string(),
            ),
        };
        followed.push(log_path);
        for line in stats.lines() {
            if let Some((k, v)) = line.split_once('=') {
                // QUIET is `read_at - mtime`; the snapshot stores the mtime.
                let v = v
                    .parse::<i64>()
                    .ok()
                    .filter(|_| k == "QUIET")
                    .map_or_else(|| v.to_string(), |quiet| (read_at - quiet).to_string());
                push(&mut out, &format!("SP_DWARF{i}_{k}"), v);
            }
        }
        if tl > 0 {
            let lines: Vec<&str> = tail.lines().map(sanitize_line).collect();
            let lines: Vec<&str> = lines.into_iter().filter(|l| !l.is_empty()).collect();
            let n = lines.len();
            let start_n = n.saturating_sub(tl);
            for (j, l) in lines[start_n..].iter().enumerate() {
                push(&mut out, &format!("SP_DWARF{i}_ACT{j}"), l.to_string());
            }
        }
        i += 1;
    }
    logs.retain(&followed);
    push(&mut out, "SP_DWARF_N", i.to_string());
    out
}

fn sanitize_line(l: &str) -> &str {
    // trace_tail's own python already sanitizes and truncates each line; this is passed
    // through verbatim. Kept as a named seam in case a caller needs a second clamp.
    l
}

/// Whether each loop task is armed, which the loop's readers consume. A task idle because
/// nothing it reads moved owes no wake and is armed; only an owed wake past due is not. A reader
/// asks the scheduler (`cockpit_ops::health::ages::LOOP_PULSE`) and the snapshot does not store it.
const LOOP_TIMERS: [(&str, &str); 1] = [(
    "SP_SENTINEL_TIMER",
    spira_config::scheduler_link::SENTINEL_TASK,
)];

/// [`LOOP_TIMERS`] from one `scheduler tasks` reply of its task: `1` while the task acts and owes no wake
/// already past the scheduler's last turn, `0` not, `?` when the reply failed, did not parse or
/// lacks the task.
fn loop_pulse(reply: Result<String, String>) -> Vec<(&'static str, String)> {
    let doc = reply
        .ok()
        .and_then(|r| serde_json::from_str::<Value>(&r).ok());
    let at_ms = doc.as_ref().and_then(|d| d["at"].as_u64()).unwrap_or(0);
    LOOP_TIMERS
        .iter()
        .map(|(key, task)| {
            let row = doc
                .as_ref()
                .and_then(|d| d["tasks"].as_array()?.iter().find(|t| t["name"] == *task));
            (
                *key,
                row.map_or("?", |t| {
                    if t["mode"] == "act"
                        && t["next_due_at"].as_u64().is_none_or(|due| due >= at_ms)
                    {
                        "1"
                    } else {
                        "0"
                    }
                })
                .to_string(),
            )
        })
        .collect()
}

fn scheduler_status() -> Result<String, String> {
    let sock = spira_config::process::cfg("SPIRA_RUNTIME_SOCKET")?;
    let names: Vec<&str> = LOOP_TIMERS.iter().map(|(_, task)| *task).collect();
    spira_config::scheduler_link::tasks(std::path::Path::new(sock.trim()), &names)
}

/// `dwarf_alive` (`lib.sh`): the one canonical implementation (`strand::probe::dwarf_alive`,
/// wave 4.23 sp-0ffox — "collapsing the bead/cockpit-collect copies"), called in-process —
/// a Rust-to-Rust call costs nothing extra over this crate's own former copy, unlike the
/// `bash`-bridge round trip per pidfile this probe still avoids for the `lib.sh` helpers
/// that do real work (this one was always three token comparisons).
fn dwarf_alive(pidfile: &Path) -> bool {
    strand::probe::dwarf_alive(pidfile)
}

/// `show <bead>` -> (priority, sanitized title, repo name), `?`/empty on any failure.
const DWARF_STATIC_TTL_S: i64 = 300;

#[derive(Clone)]
struct DwarfStatic {
    name: String,
    pri: String,
    title: String,
    repo: String,
    partition: String,
    rune_model: String,
}

fn dwarf_static_path(run: &std::path::Path, bead: &str) -> std::path::PathBuf {
    run.join(format!("cockpit-dwarf-{bead}.cache"))
}

type Stamp = (u64, u64, i64, i64);

/// A cache file's parse and when it was written, held while the file's stamp is unchanged.
static DWARF_STATIC_HELD: Mutex<BTreeMap<std::path::PathBuf, (Stamp, i64, DwarfStatic)>> =
    Mutex::new(BTreeMap::new());

fn dwarf_static_load(path: &std::path::Path, now: i64) -> Option<DwarfStatic> {
    use std::os::unix::fs::MetadataExt;
    let mut held = DWARF_STATIC_HELD.lock().unwrap_or_else(|p| p.into_inner());
    held.retain(|p, _| p.exists());
    let stamp = std::fs::metadata(path)
        .ok()
        .map(|m| (m.ino(), m.len(), m.mtime(), m.mtime_nsec()))?;
    if let Some((was, at, st)) = held.get(path) {
        if *was == stamp {
            return (now - at <= DWARF_STATIC_TTL_S).then(|| st.clone());
        }
    }
    let v: Value = serde_json::from_str(&std::fs::read_to_string(path).ok()?).ok()?;
    let at = v.get("at")?.as_i64()?;
    let f = |k: &str| v.get(k).and_then(Value::as_str).map(str::to_string);
    let st = DwarfStatic {
        name: f("name")?,
        pri: f("pri")?,
        title: f("title")?,
        repo: f("repo")?,
        partition: f("partition")?,
        rune_model: f("rune_model")?,
    };
    held.insert(path.to_path_buf(), (stamp, at, st.clone()));
    (now - at <= DWARF_STATIC_TTL_S).then_some(st)
}

/// What a running dwarf's row shows that does not change while it runs: read once per
/// `DWARF_STATIC_TTL_S` instead of costing ~4 subprocesses per live dwarf per 5 s tick. A
/// cannot-tell field (`?`) is never cached, so a transient failure heals on the next tick.
fn dwarf_static(
    run: &std::path::Path,
    home: &std::path::Path,
    bead: &str,
    fay: &str,
    pf: &std::path::Path,
) -> DwarfStatic {
    let path = dwarf_static_path(run, bead);
    let now = io::now();
    if let Some(hit) = dwarf_static_load(&path, now) {
        return hit;
    }
    let name = io::lib_call(home, "dwarf_named", &[pf.to_str().unwrap_or("")])
        .unwrap_or_else(|| "?".to_string());
    let (pri, title, repo) = parse_show_meta(io::contentjson(&["show", bead]), bead);
    let partition = io::content(&["state", bead, "rune"])
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "?".to_string());
    let rune_model = io::lib_call(home, "persona_model", &[fay])
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "?".to_string());
    let st = DwarfStatic {
        name,
        pri,
        title,
        repo,
        partition,
        rune_model,
    };
    let whole = [&st.name, &st.pri, &st.title, &st.partition, &st.rune_model]
        .iter()
        .all(|s| s.as_str() != "?");
    if whole {
        let body = serde_json::json!({
            "at": now, "name": st.name, "pri": st.pri, "title": st.title,
            "repo": st.repo, "partition": st.partition, "rune_model": st.rune_model,
        });
        let tmp = path.with_extension(format!("tmp{}", std::process::id()));
        if std::fs::write(&tmp, body.to_string()).is_ok() {
            let _ = std::fs::rename(&tmp, &path);
        }
    }
    st
}

/// Removes the dwarf caches no running dwarf has refreshed. It lists the whole run directory, so
/// it runs on the 600 s tier (with the `hel` probe), never on the `now` pass.
fn sweep_dwarf_static(run: &Path, now: i64) {
    for path in list_run_files(run, "cockpit-dwarf-", ".cache") {
        let age = std::fs::metadata(&path)
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| now - d.as_secs() as i64);
        if age.is_some_and(|a| a > 2 * DWARF_STATIC_TTL_S) {
            let _ = std::fs::remove_file(path);
        }
    }
}

fn parse_show_meta(raw: Option<String>, _bead: &str) -> (String, String, String) {
    let Some(rows) = io::json_rows(raw) else {
        return ("?".to_string(), "?".to_string(), "?".to_string());
    };
    let Some(row) = rows.first() else {
        return ("?".to_string(), "?".to_string(), "?".to_string());
    };
    let pri = row
        .get("priority")
        .map(value_to_plain)
        .unwrap_or_else(|| "?".to_string());
    let title = sanitize_title(row.get("title").and_then(Value::as_str).unwrap_or(""), 80);
    let repo = row
        .get("labels")
        .and_then(Value::as_array)
        .map(|labels| {
            labels
                .iter()
                .filter_map(Value::as_str)
                .find_map(|l| l.strip_prefix("repo:"))
                .unwrap_or("")
                .to_string()
        })
        .unwrap_or_default();
    (pri, title, repo)
}

fn value_to_plain(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Number(n) => n.to_string(),
        _ => "?".to_string(),
    }
}

#[cfg(test)]
mod now_pass_tests {
    use super::*;
    use runtime::units::{ScriptedUnits, UnitDetail, UnitState};
    use std::cell::{Cell, RefCell};

    fn unit_of(pid: u32) -> String {
        format!("spira-run-sentinel_2dcall-builder_2d{pid}_2d0.service")
    }

    /// A run directory, its unit manager, and what each expensive reader was asked.
    struct World {
        _env: testkit::EnvGuard,
        _dir: testkit::TempDir,
        run: PathBuf,
        units: ScriptedUnits,
        clock: Cell<i64>,
        working: RefCell<Option<Vec<(u32, String)>>>,
        lists: Cell<u32>,
        holder_reads: Cell<u32>,
        roster_reads: Cell<u32>,
        held: RefCell<Held>,
        trace_lines: Cell<i64>,
    }

    fn bump(c: &Cell<u32>) {
        c.set(c.get() + 1);
    }

    impl World {
        fn new(name: &str) -> World {
            let dir = testkit::TempDir::new(name);
            let run = dir.path().join("run");
            std::fs::create_dir_all(&run).unwrap();
            let world = spira_config::process::fixture_world_env(dir.path(), &run, &["spira"]);
            let mut edits: Vec<(&str, Option<&str>)> =
                world.iter().map(|(k, v)| (*k, v.as_deref())).collect();
            edits.push(("SPIRA_CAPACITY_PAUSE", None));
            let _env = testkit::env(&edits);
            let units = ScriptedUnits::new(Arc::new(runtime::ports::VirtualClock::new(0)));
            let clock = 1_600_000_000;
            World {
                _env,
                run,
                units,
                clock: Cell::new(clock),
                working: RefCell::new(Some(Vec::new())),
                lists: Cell::default(),
                holder_reads: Cell::default(),
                roster_reads: Cell::default(),
                held: RefCell::default(),
                trace_lines: Cell::default(),
                _dir: dir,
            }
        }

        fn unit(&self, pid: u32, state: UnitState) {
            self.units.install_detail(UnitDetail {
                name: unit_of(pid),
                state,
                main_pid: Some(pid),
                ..Default::default()
            });
        }

        /// A live dwarf: its lease, its unit, the row it holds, and its static row already cached.
        fn dwarf(&self, pid: u32, bead: &str) {
            std::fs::write(
                self.run.join(format!("dwarf-builder-{bead}.lease")),
                (io::now() + 3600).to_string(),
            )
            .unwrap();
            let row = serde_json::json!({"at": io::now(), "name": "n", "pri": "2", "title": "t", "repo": "spira", "partition": "p", "rune_model": "m"});
            std::fs::write(dwarf_static_path(&self.run, bead), row.to_string()).unwrap();
            self.working
                .borrow_mut()
                .get_or_insert_with(Vec::new)
                .push((pid, bead.to_string()));
            self.unit(pid, UnitState::Active);
        }

        fn clear_holders(&self) {
            *self.working.borrow_mut() = Some(Vec::new());
        }

        fn pass(&self) -> HashMap<String, String> {
            self.pass_with(&self.units)
        }

        /// One pass five seconds after the last.
        fn pass_with(&self, units: &dyn Units) -> HashMap<String, String> {
            self.clock.set(self.clock.get() + 5);
            let sources = Sources {
                now: &|| self.clock.get(),
                units: Some(units),
                list: &|r| {
                    bump(&self.lists);
                    list_dwarf_pidfiles(r)
                },
                working: &|| {
                    bump(&self.holder_reads);
                    self.working.borrow().clone()
                },
                roster: &|| {
                    bump(&self.roster_reads);
                    vec!["builder".into()]
                },
            };
            let cfg = Cfg {
                trace_lines: self.trace_lines.get(),
                ..Cfg::default()
            };
            now_keys_with(&cfg, &self.run, &sources, &mut self.held.borrow_mut())
                .into_iter()
                .collect()
        }

        fn expensive_reads(&self) -> [u32; 3] {
            [
                self.lists.get(),
                self.holder_reads.get(),
                self.roster_reads.get(),
            ]
        }
    }

    #[test_id(tdmizln)]
    #[test]
    fn unchanged_passes_read_nothing_twice_and_each_change_shows_on_the_next_pass() {
        let w = World::new("cockpit-now-held");
        w.dwarf(11, "sp-one");
        w.dwarf(12, "sp-two");

        let passes: Vec<_> = (0..5).map(|_| w.pass()).collect();
        assert_eq!(
            w.expensive_reads(),
            [0, 1, 0],
            "[run dir listings, holders, roster]"
        );
        let (first, last) = (&passes[0], &passes[4]);
        for k in [
            "SP_DWARF_N",
            "SP_DWARF0_BEAD",
            "SP_DWARF1_BEAD",
            "SP_CAPACITY_PAUSED",
        ] {
            assert_eq!(first.get(k), last.get(k), "{k}");
        }
        assert_eq!(
            (
                last["SP_DWARF_N"].as_str(),
                last["SP_DWARF0_BEAD"].as_str(),
                last["SP_DWARF0_RUNE"].as_str()
            ),
            ("2", "sp-one", "builder")
        );
        assert_eq!(last["SP_CAPACITY_PAUSED"], "0");
        let num = |kv: &HashMap<String, String>, k: &str| kv[k].parse::<i64>().unwrap();
        assert_eq!(
            num(last, "SP_AT") - num(first, "SP_AT"),
            20,
            "the pass's own time moves"
        );

        // A submit clears the holder while the dwarf runs on: the two keep their rows.
        w.clear_holders();
        w.dwarf(13, "sp-three");
        assert_eq!(w.pass()["SP_DWARF_N"], "3");
        w.unit(13, UnitState::Inactive);
        assert_eq!(
            w.pass()["SP_DWARF_N"],
            "2",
            "an ended dwarf leaves the pane"
        );

        std::fs::write(
            w.run.join("capacity-pause"),
            format!("{} stamp out of capacity\n", w.clock.get() + 600),
        )
        .unwrap();
        assert_eq!(w.pass()["SP_CAPACITY_PAUSED"], "1");
        assert_eq!(w.lists.get(), 0, "no pass lists the run directory");
    }

    #[test_id(t3bnvmn)]
    #[test]
    fn a_pass_names_no_key_the_ops_pane_loom_and_the_sweep_do_not_read() {
        let w = World::new("cockpit-now-keys");
        w.dwarf(11, "sp-one");
        let kv = w.pass();
        let keys: std::collections::BTreeSet<&str> = kv
            .keys()
            .map(|k| k.trim_start_matches("SP_DWARF0_"))
            .collect();
        for gone in [
            "SP_DWARVES",
            "SP_WINDOW_HOURS",
            "SP_HOTFIX_LINE",
            "SP_HOTFIX_ALERT",
            "SP_OVERRIDES_N",
            "SP_LC_STALE_S",
            "SP_HEIMDALL_FIRING",
            "SP_CAPACITY_LEFT",
            "SP_CAPACITY_AT",
            "SP_CAPACITY_WHY",
            "SP_OPS_TIMER",
            "SP_HEIMDALL_TIMER",
            "FUSE",
            "WALL",
        ] {
            assert!(!keys.contains(gone), "{gone} has no reader");
        }
        for kept in [
            "SP_AT",
            "SP_DWARF_N",
            "SP_CAPACITY_PAUSED",
            "SP_SENTINEL_TIMER",
            "BEAD",
            "MIN",
        ] {
            assert!(keys.contains(kept), "{kept} is read: {keys:?}");
        }
    }

    #[test_id(tlwvfs6)]
    #[test]
    fn a_sweep_dwarf_and_one_started_by_its_own_name_are_rows() {
        let w = World::new("cockpit-now-unit-names");
        w.dwarf(21, "sweep-21");
        w.clear_holders();
        w.dwarf(22, "sp-directed");
        w.unit(22, UnitState::Inactive);
        w.units.install_detail(UnitDetail {
            name: "spira-dwarf-builder-directed-1.service".into(),
            state: UnitState::Active,
            main_pid: Some(22),
            ..Default::default()
        });
        let kv = w.pass();
        assert_eq!(
            (
                kv["SP_DWARF_N"].as_str(),
                kv["SP_DWARF0_BEAD"].as_str(),
                kv["SP_DWARF1_BEAD"].as_str()
            ),
            ("2", "sp-directed", "sweep-21")
        );
        assert_eq!(
            w.roster_reads.get(),
            1,
            "only a unit that names no rune asks the roster"
        );
    }

    #[test_id(te2ir9e)]
    #[test]
    fn a_restarted_collector_still_shows_a_dwarf_whose_submit_cleared_its_holder() {
        let w = World::new("cockpit-now-restart");
        w.dwarf(41, "sp-submitted");
        w.pass();
        w.clear_holders();
        *w.held.borrow_mut() = Held::default();
        let kv = w.pass();
        assert_eq!(
            (kv["SP_DWARF_N"].as_str(), kv["SP_DWARF0_BEAD"].as_str()),
            ("1", "sp-submitted")
        );
        assert_eq!(w.holder_reads.get(), 1, "the saved match needs no holder");
    }

    #[test_id(t8mesb2)]
    #[test]
    fn a_dwarf_that_could_not_be_looked_up_is_a_row_once_the_next_pass_finds_it() {
        let w = World::new("cockpit-now-unread");
        w.dwarf(51, "sp-one");
        w.pass();
        w.dwarf(52, "sp-two");
        let rows = w.working.replace(None);
        let kv = w.pass();
        assert_eq!(kv["SP_DWARF_N"], "1");
        *w.working.borrow_mut() = rows;
        assert_eq!(w.pass()["SP_DWARF_N"], "2", "the next pass asks again");
    }

    #[test_id(tmbhsg6)]
    #[test]
    fn a_unit_manager_that_does_not_answer_is_unknown_not_an_empty_fleet() {
        let w = World::new("cockpit-now-no-units");
        let dead = runtime::units::unreachable("no bus");
        let kv = w.pass_with(dead.as_ref());
        assert_eq!(kv["SP_DWARF_N"], "?");
    }

    #[test_id(t1rbljv)]
    #[test]
    fn the_holder_of_a_row_names_the_pid_that_claimed_it() {
        let reply = r#"[{"bead_id":"sp-a","state":"WORKING","holder":"dwarf-eitri@4242.99"},{"bead_id":"sp-b","state":"WORKING","holder":null},{"bead_id":"sp-c","state":"WORKING","holder":"by-name"}]"#;
        assert_eq!(holders_of(reply), Some(vec![(4242, "sp-a".to_string())]));
        assert_eq!(holders_of("cannot tell"), None);
    }

    /// The caches are swept by the `hel` probe on the 600 s tier; a `now` pass leaves them.
    #[test_id(tn6ciu9)]
    #[test]
    fn only_live_dwarves_are_rows_and_the_600s_tiers_sweep_removes_only_expired_caches() {
        let w = World::new("cockpit-now-rows");
        w.dwarf(31, "sp-one");
        w.dwarf(32, "sp-two");
        w.dwarf(33, "sp-dead");
        w.unit(33, UnitState::Failed);
        let expired = dwarf_static_path(&w.run, "sp-old");
        let fresh = dwarf_static_path(&w.run, "sp-new");
        std::fs::write(&expired, "{}").unwrap();
        std::fs::write(&fresh, "{}").unwrap();
        let old = std::time::SystemTime::now()
            - std::time::Duration::from_secs(3 * DWARF_STATIC_TTL_S as u64);
        std::fs::File::options()
            .write(true)
            .open(&expired)
            .unwrap()
            .set_modified(old)
            .unwrap();

        let kv = w.pass();
        assert_eq!(kv["SP_DWARF_N"], "2", "only live dwarves are rows");
        assert!(expired.exists(), "the pass does not sweep");
        sweep_dwarf_static(&w.run, io::now());
        assert!(!expired.exists(), "the expired cache is removed");
        assert!(fresh.exists(), "a fresh cache stays");
    }

    #[test_id(tlaohjh)]
    #[test]
    fn the_hel_probe_removes_an_expired_dwarf_cache_and_keeps_a_fresh_one() {
        let dir = testkit::TempDir::new("hel-sweep");
        let run = dir.path();
        let (expired, fresh) = (
            dwarf_static_path(run, "sp-old"),
            dwarf_static_path(run, "sp-new"),
        );
        std::fs::write(&expired, "{}").unwrap();
        std::fs::write(&fresh, "{}").unwrap();
        let old = std::time::SystemTime::now()
            - std::time::Duration::from_secs(3 * DWARF_STATIC_TTL_S as u64);
        std::fs::File::options()
            .write(true)
            .open(&expired)
            .unwrap()
            .set_modified(old)
            .unwrap();
        let kv = hel_in(&Mutex::new(windowed::Windowed::new()), run, io::now());
        assert!(!expired.exists(), "the expired cache is removed");
        assert!(fresh.exists(), "a fresh cache stays");
        assert_eq!(
            kv.iter().map(|(k, _)| k.as_str()).collect::<Vec<_>>(),
            ["SP_SENT_FAILED"],
            "the probe answers its one key"
        );
    }

    /// One request of the model, and the command it ran.
    fn tool_line(id: &str, command: &str) -> String {
        let request = saga::make::busy().replace(
            r#""request":{"told":"not"}"#,
            &format!(r#""request":{{"told":"full","value":"{id}"}}"#),
        );
        request + &saga::make::call("c", "Bash", serde_json::json!({ "command": command }))
    }

    #[test_id(t32vdza)]
    #[test]
    fn a_pass_over_a_log_that_has_not_grown_reads_none_of_it() {
        let w = World::new("cockpit-now-unread");
        w.dwarf(41, "sp-one");
        let log = w.run.join("sp-one.saga");
        let first = tool_line("m1", "aaaa") + &tool_line("m1", "bbbb");
        let other = tool_line("m1", "cccc") + &tool_line("m2", "dddd");
        assert_eq!(first.len(), other.len());
        std::fs::write(&log, saga::make::opened() + &first).unwrap();
        let read = |kv: &HashMap<String, String>| {
            (kv["SP_DWARF0_TURNS"].clone(), kv["SP_DWARF0_ACT"].clone())
        };
        let held = ("1".to_string(), "Bash bbbb".to_string());
        assert_eq!(read(&w.pass()), held);

        let written = std::fs::metadata(&log).unwrap().modified().unwrap();
        let mut f = std::fs::File::options().write(true).open(&log).unwrap();
        std::io::Write::write_all(&mut f, (saga::make::opened() + &other).as_bytes()).unwrap();
        f.set_modified(written).unwrap();
        assert_eq!(
            read(&w.pass()),
            held,
            "nothing was appended, so nothing is read"
        );

        *w.held.borrow_mut() = Held::default();
        assert_eq!(
            read(&w.pass()),
            ("2".to_string(), "Bash dddd".to_string()),
            "a whole read would have shown the new content"
        );
    }

    #[test_id(tgb8jzo)]
    #[test]
    fn the_tail_lines_follow_appends_and_a_dwarf_no_longer_live_is_forgotten() {
        let w = World::new("cockpit-now-tail");
        w.trace_lines.set(2);
        w.dwarf(42, "sp-one");
        let log = w.run.join("sp-one.saga");
        let unlogged = w.pass();
        assert_eq!(
            (
                unlogged["SP_DWARF0_TURNS"].as_str(),
                unlogged["SP_DWARF0_QUIET"].as_str()
            ),
            ("?", "?")
        );
        assert_eq!(unlogged["SP_DWARF0_ACT0"], "(no session log)");

        std::fs::write(&log, saga::make::opened() + &tool_line("m1", "first")).unwrap();
        assert_eq!(w.pass()["SP_DWARF0_ACT0"], "  $ Bash first");

        let appended = tool_line("m2", "second") + &tool_line("m3", "third");
        std::io::Write::write_all(
            &mut std::fs::File::options().append(true).open(&log).unwrap(),
            appended.as_bytes(),
        )
        .unwrap();
        let kv = w.pass();
        assert_eq!(
            (kv["SP_DWARF0_ACT0"].as_str(), kv["SP_DWARF0_ACT1"].as_str()),
            ("  $ Bash second", "  $ Bash third")
        );
        assert!(!kv.contains_key("SP_DWARF0_ACT2"));
        assert_eq!(kv["SP_DWARF0_TURNS"], "3");
        assert!(w.held.borrow().logs.holds(&log));

        w.unit(42, UnitState::Failed);
        assert_eq!(w.pass()["SP_DWARF_N"], "0");
        assert!(!w.held.borrow().logs.holds(&log));
    }
}

#[cfg(test)]
mod stamp_tests {
    use super::*;

    // covers: UC-cockpit-observability-02
    #[test_id(t9yme5k)]
    #[test]
    fn a_pass_opens_with_its_stamp() {
        assert_eq!(
            stamp_keys(1234),
            vec![("SP_AT".to_string(), "1234".to_string())]
        );
    }
}

// ---------------------------------------------------------------------------------------
// slots_keys
// ---------------------------------------------------------------------------------------

#[cfg(test)]
mod bound_tests {
    use super::{bound_records, free_slots, held_and_free};

    fn value<'a>(kv: &'a [(String, String)], key: &str) -> &'a str {
        kv.iter()
            .find(|(k, _)| k == key)
            .map_or("<absent>", |(_, v)| v.as_str())
    }

    #[test_id(tsno5vj)]
    #[test]
    fn a_scheduler_answer_with_one_hold_yields_the_held_keys_and_one_slot_less_free() {
        let one = r#"[{"id":"h1","placed_by":"ryan","placed_at_ms":1764847080000,"bead":"sp-slain","release":"pressure_clear"}]"#;
        let kv = held_and_free("3", "5", Ok(one.into()));
        assert_eq!(value(&kv, "SP_SLOTS_FREE"), "1");
        assert_eq!(value(&kv, "SP_SLOTS_HELD"), "1");
        assert_eq!(value(&kv, "SP_SLOTS_HELD_SINCE"), "1764847080");
        assert_eq!(value(&kv, "SP_SLOTS_HELD_BEADS"), "sp-slain");
        let none = held_and_free("3", "5", Ok("[]".into()));
        assert_eq!(
            (value(&none, "SP_SLOTS_FREE"), value(&none, "SP_SLOTS_HELD")),
            ("2", "0")
        );
        assert_eq!(free_slots("3", "5", "?"), "?");
    }

    #[test_id(tr4jxk4)]
    #[test]
    fn an_unreadable_hold_answer_yields_question_marks_and_an_unknown_free() {
        for reply in [
            Err("the scheduler is not answering".to_string()),
            Ok("not json".to_string()),
            Ok(r#"[{"id":"x"}]"#.to_string()),
        ] {
            let kv = held_and_free("3", "5", reply);
            assert_eq!(value(&kv, "SP_SLOTS_HELD"), "?");
            assert_eq!(value(&kv, "SP_SLOTS_FREE"), "?");
        }
    }

    #[test_id(trihsxo)]
    #[test]
    fn bound_records_joins_each_class_and_says_question_when_the_scheduler_is_silent() {
        let two = r#"[{"class":"build-disk","limit":7,"held":9,"waiting":3,"over":true},{"class":"memory","limit":4,"held":2,"waiting":1,"over":false}]"#;
        assert_eq!(
            bound_records(Ok(two.into())),
            "build-disk 9 7 3 1;memory 2 4 1 0"
        );
        assert_eq!(bound_records(Ok("[]".into())), "");
        assert_eq!(
            bound_records(Err("the scheduler is not answering".into())),
            "?"
        );
        assert_eq!(bound_records(Ok("not json".into())), "?");
        assert_eq!(bound_records(Ok(r#"[{"class":"x"}]"#.into())), "?");
    }
}

fn scheduler_ask(what: &str) -> Result<String, String> {
    let sock = spira_config::process::cfg("SPIRA_RUNTIME_SOCKET")?;
    spira_config::scheduler_link::call(std::path::Path::new(sock.trim()), &["scheduler", what])
}

/// The standing overload holds as `(count, oldest placed-at in epoch seconds, slain beads)`; `None` when the scheduler did not say.
fn hold_summary(reply: Result<String, String>) -> Option<(usize, Option<u64>, Vec<String>)> {
    let holds: Vec<spira_config::holds::Hold> = serde_json::from_str(&reply.ok()?).ok()?;
    Some((
        holds.len(),
        holds.iter().map(|h| h.placed_at_ms / 1000).min(),
        holds.into_iter().map(|h| h.bead).collect(),
    ))
}

/// `SP_SLOTS_HELD*` for the holds the scheduler reported; `?` when it did not.
fn hold_keys(reply: Result<String, String>) -> Kv {
    let mut out = Kv::new();
    let (held, since, beads) = match hold_summary(reply) {
        Some((n, since, beads)) => (
            n.to_string(),
            since.map(|t| t.to_string()).unwrap_or_default(),
            beads.join(" "),
        ),
        None => ("?".to_string(), String::new(), String::new()),
    };
    push(&mut out, "SP_SLOTS_HELD", held);
    push(&mut out, "SP_SLOTS_HELD_SINCE", since);
    push(&mut out, "SP_SLOTS_HELD_BEADS", beads);
    out
}

/// `SP_SLOTS_FREE` with the held slots left out, and the `SP_SLOTS_HELD*` keys it was computed from.
fn held_and_free(live: &str, ceiling: &str, holds_reply: Result<String, String>) -> Kv {
    let mut out = Kv::new();
    let holds = hold_keys(holds_reply);
    let held = holds
        .iter()
        .find(|(k, _)| k == "SP_SLOTS_HELD")
        .map(|(_, v)| v.as_str())
        .unwrap_or("?");
    push(&mut out, "SP_SLOTS_FREE", free_slots(live, ceiling, held));
    out.extend(holds);
    out
}

/// Ceiling less live less held; `?` when any of the three is unread, never a reassuring count.
fn free_slots(live: &str, ceiling: &str, held: &str) -> String {
    match (
        live.trim().parse::<i64>(),
        ceiling.trim().parse::<i64>(),
        held.trim().parse::<i64>(),
    ) {
        (Ok(l), Ok(c), Ok(h)) => (c - l - h).max(0).to_string(),
        _ => "?".to_string(),
    }
}

/// `class held limit waiting over` records joined by `;`; `?` when the scheduler did not answer.
fn bound_records(reply: Result<String, String>) -> String {
    let Ok(doc) = reply.and_then(|r| {
        serde_json::from_str::<Vec<serde_json::Value>>(&r).map_err(|e| e.to_string())
    }) else {
        return "?".to_string();
    };
    let num = |b: &serde_json::Value, k: &str| b[k].as_i64().map(|n| n.to_string());
    let record = |b: &serde_json::Value| {
        Some(format!(
            "{} {} {} {} {}",
            b["class"].as_str()?,
            num(b, "held")?,
            num(b, "limit")?,
            num(b, "waiting")?,
            u8::from(b["over"].as_bool()?)
        ))
    };
    doc.iter()
        .map(record)
        .collect::<Option<Vec<_>>>()
        .map_or_else(|| "?".to_string(), |r| r.join(";"))
}

pub fn slots_keys(cfg: &Cfg) -> Kv {
    let mut out = Kv::new();
    let home = io::home_dir();
    let live = io::lib_call(&home, "dwarves_live_total", &[]).unwrap_or_else(|| "?".to_string());
    push(&mut out, "SP_SLOTS_LIVE", live.clone());

    let file_pool = io::max_dwarves();
    let pool_limit = Limit::read(
        "SPIRA_MAX_DWARVES",
        Some(file_pool.trim()).filter(|p| !p.is_empty()),
    );
    let ceiling_limit = Limit::read(
        "SPIRA_MAX_LIVE_DWARVES",
        Some(&cfg.max_live_dwarves.to_string()),
    );
    let ceiling = ceiling_limit.shown().unwrap_or("?").to_string();
    push(&mut out, "SP_SLOTS_CEILING", ceiling.clone());
    push(
        &mut out,
        "SP_SLOTS_UNCONFIRMED",
        if ceiling_limit.held().is_some() && pool_limit.held().is_some() {
            ""
        } else {
            "1"
        }
        .to_string(),
    );
    let pending: Vec<(&str, &spira_config::scheduler_link::Pending)> =
        [("ceiling", &ceiling_limit), ("pool", &pool_limit)]
            .into_iter()
            .filter_map(|(n, l)| l.pending().map(|p| (n, p)))
            .collect();
    push(
        &mut out,
        "SP_SLOTS_PENDING",
        pending
            .iter()
            .map(|(n, p)| format!("{n} {}", p.config))
            .collect::<Vec<_>>()
            .join(", "),
    );
    push(
        &mut out,
        "SP_SLOTS_WAITS",
        pending
            .first()
            .map(|(_, p)| p.waits.clone())
            .unwrap_or_default(),
    );
    push(
        &mut out,
        "SP_SLOTS_DIRECTED",
        strand::probe::dwarves_live_directed(&strand_cfg())
            .map(|n| n.to_string())
            .unwrap_or_else(|_| "?".to_string()),
    );

    out.extend(held_and_free(&live, &ceiling, scheduler_ask("holds")));
    push(&mut out, "SP_BOUND", bound_records(scheduler_ask("bound")));

    let run = io::run_dir();
    let cap_now = io::now();
    let capacity_paused = match dwarf::capacity::pause_state(&capacity_pause_file(&run), cap_now) {
        dwarf::capacity::PauseState::Paused { until, .. } => {
            push(&mut out, inputs::DUE, until.to_string());
            "1"
        }
        // Fail closed: never "0"/open on an unreadable file (wave4-decomposition.md (c)3).
        dwarf::capacity::PauseState::Unknown => "?",
        _ => "0",
    };
    push(&mut out, "SP_SLOTS_CAPACITY_PAUSED", capacity_paused);
    out
}

// ---------------------------------------------------------------------------------------
// well_keys
// ---------------------------------------------------------------------------------------

pub fn well_keys(cfg: &Cfg) -> Kv {
    let mut out = Kv::new();
    // A work bead's state is the lifecycle row's (design §3.4); `None` renders `?`.
    push(
        &mut out,
        "SP_POISON",
        lc::held_rows("poison").map_or("?".to_string(), |poison| poison_count(&poison).to_string()),
    );

    let scope = &cfg.scope_label;
    let label = if scope.is_empty() {
        "plan".to_string()
    } else {
        format!("{scope},plan")
    };
    let rows = io::json_rows(io::live_beads(&label));
    let lc_rows = rows.as_deref().and_then(|r| lc::state_index_of(&ids_of(r)));
    match rows.zip(lc_rows) {
        None => {
            push(&mut out, "SP_OPEN", "?");
            push(&mut out, "SP_INPROG", "?");
            push(&mut out, "SP_NEEDSOP", "?");
        }
        Some((rows, lc)) => {
            const WORK: &[&str] = &["task", "bug", "feature", "epic", "chore", "spike"];
            let work: Vec<&Value> = rows
                .iter()
                .filter(|i| {
                    let is_work = i.get("_is_work").and_then(Value::as_i64);
                    match is_work {
                        Some(1) => true,
                        Some(_) => false,
                        None => i
                            .get("issue_type")
                            .and_then(Value::as_str)
                            .map(|t| WORK.contains(&t))
                            .unwrap_or(false),
                    }
                })
                .collect();
            let (open_n, inprog_n, needsop_n) = well_counts(&work, &lc);
            push(&mut out, "SP_OPEN", open_n.to_string());
            push(&mut out, "SP_INPROG", inprog_n.to_string());
            push(&mut out, "SP_NEEDSOP", needsop_n.to_string());
        }
    }
    out
}

// ---------------------------------------------------------------------------------------
// repo_label_keys
// ---------------------------------------------------------------------------------------

/// (unmapped, absent) over a full row set: the answer the server's `plan repo-labels` gives.
fn repo_label_counts(rows: &[Value], valid: &std::collections::HashSet<String>) -> (usize, usize) {
    let (mut unmapped, mut absent) = (0, 0);
    for i in rows {
        let labels: Vec<&str> = i
            .get("labels")
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(Value::as_str).collect())
            .unwrap_or_default();
        let repo_labels: Vec<&str> = labels
            .iter()
            .filter_map(|l| l.strip_prefix("repo:"))
            .collect();
        if repo_labels.is_empty() {
            absent += 1;
        } else if !repo_labels.iter().any(|r| valid.contains(*r)) {
            unmapped += 1;
        }
    }
    (unmapped, absent)
}

fn repo_labels_argv(sorted_names: &[&str]) -> Vec<String> {
    ["plan", "repo-labels", "--valid", &sorted_names.join(",")]
        .map(String::from)
        .to_vec()
}

fn repo_labels_from_server(raw: &str) -> Option<(usize, usize)> {
    let v: Value = serde_json::from_str(raw).ok()?;
    Some((
        v.get("unmapped")?.as_u64()? as usize,
        v.get("absent")?.as_u64()? as usize,
    ))
}

pub fn repo_label_keys(cfg: &Cfg) -> Kv {
    let mut out = Kv::new();
    let Ok(map_content) = std::fs::read_to_string(&cfg.repo_map) else {
        push(&mut out, "SP_REPO_UNMAPPED", "?");
        push(&mut out, "SP_REPO_ABSENT", "?");
        return out;
    };
    let valid: std::collections::HashSet<String> = map_content
        .lines()
        .filter(|l| !l.trim_start().starts_with('#'))
        .filter_map(|l| l.split('|').next())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();

    let counts = if io::fixture_mode() {
        io::json_rows(io::live_beads("")).map(|rows| repo_label_counts(&rows, &valid))
    } else {
        let mut names: Vec<&str> = valid.iter().map(String::as_str).collect();
        names.sort_unstable();
        let argv = repo_labels_argv(&names);
        lc::verb(&argv.iter().map(String::as_str).collect::<Vec<_>>())
            .and_then(|raw| repo_labels_from_server(&raw))
    };
    match counts {
        None => {
            push(&mut out, "SP_REPO_UNMAPPED", "?");
            push(&mut out, "SP_REPO_ABSENT", "?");
        }
        Some((unmapped, absent)) => {
            push(&mut out, "SP_REPO_UNMAPPED", unmapped.to_string());
            push(&mut out, "SP_REPO_ABSENT", absent.to_string());
        }
    }
    out
}

// ---------------------------------------------------------------------------------------
// dup_refs_keys
// ---------------------------------------------------------------------------------------

pub fn dup_refs_keys() -> Kv {
    let rows = io::json_rows(io::live_beads("spira,incident"));
    // An incident bead is a work bead (sp-jgjvh): whether it is over is its lifecycle row's.
    let lc_rows = rows.as_deref().and_then(|r| lc::state_index_of(&ids_of(r)));
    dup_refs_pass(rows.zip(lc_rows), &metrics_sink("cockpit-collect"))
}

/// `read` is the live incident beads and their lifecycle rows, `None` when either went unread.
fn dup_refs_pass(read: Option<(Vec<Value>, HashMap<String, lc::Row>)>, sink: &MetricsSink) -> Kv {
    let mut out = Kv::new();
    let Some((rows, lc)) = read else {
        push(&mut out, "SP_DUP_REFS", "?");
        push(&mut out, "SP_DUP_BEADS", "?");
        return out;
    };
    let by_ref = incidents_by_ref(&rows, &lc);
    let mut dup: Vec<(String, Vec<String>)> = by_ref
        .into_iter()
        .filter(|(_, ids)| ids.len() > 1)
        .collect();
    sink.push(
        &[Point::Gauge {
            name: "spira_duplicate_refs",
            value: dup.len() as f64,
        }],
        &[],
    );
    push(&mut out, "SP_DUP_REFS", dup.len().to_string());
    push(
        &mut out,
        "SP_DUP_BEADS",
        dup.iter()
            .map(|(_, ids)| ids.len() - 1)
            .sum::<usize>()
            .to_string(),
    );
    dup.sort_by_key(|e| std::cmp::Reverse(e.1.len()));
    let rows: Vec<_> = dup.into_iter().take(5).collect();
    for (n, (ref_, ids)) in rows.iter().enumerate() {
        let line = format!(
            "{ref_} +{} {}",
            ids.len() - 1,
            ids.iter().take(5).cloned().collect::<Vec<_>>().join(" ")
        );
        let mut line = line;
        line.truncate(120);
        push(&mut out, &format!("SP_DUP_ROW{n}"), line);
    }
    out
}

/// `strand::config::Config`, resolved fresh per call — a probe call is already a fresh
/// process-equivalent pass (DESIGN.md: data fetching goes through `io` each time), and
/// `groomer`/`mimir-trigger` resolve their own copy the same independent way.
fn strand_cfg() -> strand::config::Config {
    strand::config::Config::resolve(&strand::config::Live::load()).unwrap_or_else(|e| {
        eprintln!("cockpit-collect: {e}");
        std::process::exit(1)
    })
}

// ---------------------------------------------------------------------------------------
// strand_keys
// ---------------------------------------------------------------------------------------

pub fn strand_keys() -> Kv {
    strand_keys_of(
        std::fs::read_to_string(io::run_dir().join("strands.json"))
            .ok()
            .as_deref(),
    )
}

/// The strand keys for a ledger's text: `?` throughout when it is unreadable, otherwise the
/// ghost count (the labelled failure of a claimed bead whose holder is gone) split from every other class.
fn strand_keys_of(ledger: Option<&str>) -> Kv {
    let mut out = Kv::new();
    let Some(Ok(Value::Object(map))) = ledger.map(serde_json::from_str::<Value>) else {
        for k in ["SP_STRAND_GHOST", "SP_STRAND_OTHER"] {
            push(&mut out, k, "?");
        }
        return out;
    };
    let mut counts: std::collections::BTreeMap<String, usize> = std::collections::BTreeMap::new();
    let mut bad = 0usize;
    for k in map.keys() {
        let parts: Vec<&str> = k.rsplitn(3, ':').collect();
        // rsplitn gives reverse order; need the middle field of a 3-part colon split.
        if parts.len() != 3 || parts[1].is_empty() {
            bad += 1;
        } else {
            *counts.entry(parts[1].to_string()).or_insert(0) += 1;
        }
    }
    if bad > 0 {
        push(&mut out, "SP_STRAND_GHOST", "?");
    } else {
        push(
            &mut out,
            "SP_STRAND_GHOST",
            counts.get("ghost").copied().unwrap_or(0).to_string(),
        );
    }
    let mut rest: Vec<String> = counts
        .iter()
        .filter(|(k, _)| k.as_str() != "ghost")
        .map(|(k, v)| format!("{k}={v}"))
        .collect();
    if bad > 0 {
        rest.push(format!("unclassified={bad}"));
    }
    push(
        &mut out,
        "SP_STRAND_OTHER",
        if rest.is_empty() {
            "none".to_string()
        } else {
            rest.join(",")
        },
    );
    out
}

// ---------------------------------------------------------------------------------------
// czar_triggers_keys
// ---------------------------------------------------------------------------------------

const CZAR_CLASSES: &[(&str, &str)] = &[
    ("incident:queue-deadlock-batch-open", "DEADLOCK"),
    ("incident:queue-attribution-failed-requeue", "ATTRIB"),
    ("incident:queue-sort-failed-ranking", "SORT"),
    ("incident:queue-loop-stalled", "STALL"),
];

pub fn czar_triggers_keys(cfg: &Cfg) -> Kv {
    let raw = io::history_beads(cfg.czar_label.as_str(), io::ONLINE_WINDOW_SECS);
    static HELD: Mutex<windowed::Windowed<Option<CzarInput>>> =
        Mutex::new(windowed::Windowed::new());
    czar_held(
        &mut windowed::lock(&HELD),
        raw,
        lc::state_index_of,
        io::now(),
    )
}

/// The czar keys over one history read, held until [`czar_moved`]; `states` reads the lifecycle
/// rows of each class's newest bead.
fn czar_held(
    held: &mut windowed::Windowed<Option<CzarInput>>,
    raw: Option<String>,
    states: impl FnOnce(&[String]) -> Option<HashMap<String, lc::Row>>,
    now: i64,
) -> Kv {
    let rows = io::json_rows(raw).filter(|r| {
        !r.first()
            .and_then(|b| b.get("_refused"))
            .and_then(Value::as_bool)
            .unwrap_or(false)
    });
    let newest_ids = rows.as_deref().map(czar_newest_ids).unwrap_or_default();
    let lc_rows = rows.as_ref().and_then(|_| states(&newest_ids));
    let input = rows
        .as_deref()
        .zip(lc_rows.as_ref())
        .map(|(r, lc)| czar_input(r, lc));
    held.answer(input, czar_moved, Some("SP_CZAR_AT"), now, || {
        czar_report(rows.as_deref(), lc_rows.as_ref())
    })
}

struct CzarInput {
    /// `updated_at`, `closed_at` and `status` of each row, by id.
    rows: BTreeMap<String, [Option<String>; 3]>,
    /// The lifecycle state of each class's newest bead, `None` for one with no row.
    states: BTreeMap<String, Option<String>>,
}

fn czar_input(rows: &[Value], lc: &HashMap<String, lc::Row>) -> CzarInput {
    let text = |b: &Value, k: &str| b.get(k).and_then(Value::as_str).map(str::to_string);
    CzarInput {
        rows: rows
            .iter()
            .filter_map(|b| {
                Some((
                    text(b, "id")?,
                    ["updated_at", "closed_at", "status"].map(|k| text(b, k)),
                ))
            })
            .collect(),
        states: czar_newest_ids(rows)
            .into_iter()
            .map(|id| (id.clone(), lc.get(&id).map(|r| r.state.clone())))
            .collect(),
    }
}

/// A row that only left is no move, and so neither is the older bead that becomes a class's
/// newest by it. A pass that could not read its rows or states is never held.
fn czar_moved(was: &Option<CzarInput>, is: &Option<CzarInput>) -> bool {
    let (Some(was), Some(is)) = (was, is) else {
        return true;
    };
    is.rows
        .iter()
        .any(|(id, fields)| was.rows.get(id) != Some(fields))
        || is
            .states
            .iter()
            .any(|(id, state)| was.states.get(id).is_some_and(|held| held != state))
}

fn czar_by_class(rows: &[Value]) -> BTreeMap<&str, Vec<&Value>> {
    let mut by_ref: BTreeMap<&str, Vec<&Value>> = BTreeMap::new();
    for b in rows {
        by_ref
            .entry(b.get("external_ref").and_then(Value::as_str).unwrap_or(""))
            .or_default()
            .push(b);
    }
    for beads in by_ref.values_mut() {
        beads.sort_by_key(|b| {
            b.get("created_at")
                .and_then(Value::as_str)
                .and_then(crate::quoting::parse_iso8601)
                .unwrap_or(0)
        });
    }
    by_ref
}

fn czar_newest_ids(rows: &[Value]) -> Vec<String> {
    let by_ref = czar_by_class(rows);
    CZAR_CLASSES
        .iter()
        .filter_map(|(r, _)| {
            by_ref
                .get(r)?
                .last()?
                .get("id")?
                .as_str()
                .map(str::to_string)
        })
        .collect()
}

fn czar_report(rows: Option<&[Value]>, lc_rows: Option<&HashMap<String, lc::Row>>) -> Kv {
    let mut out = Kv::new();
    let Some(rows) = rows else {
        for (_, tag) in CZAR_CLASSES {
            for sfx in ["FIRED", "BY", "OUTCOME"] {
                push(&mut out, &format!("SP_CZAR_{tag}_{sfx}"), "?");
            }
        }
        return out;
    };
    let by_ref = czar_by_class(rows);
    for (r, tag) in CZAR_CLASSES {
        let beads: &[&Value] = by_ref.get(r).map_or(&[], Vec::as_slice);
        if beads.is_empty() {
            push(&mut out, &format!("SP_CZAR_{tag}_FIRED"), "-");
            push(&mut out, &format!("SP_CZAR_{tag}_BY"), "-");
            push(&mut out, &format!("SP_CZAR_{tag}_OUTCOME"), "-");
            continue;
        }
        let newest = beads[beads.len() - 1];
        let created = newest
            .get("created_at")
            .and_then(Value::as_str)
            .unwrap_or("");
        let fired = if created.is_empty() {
            "-".to_string()
        } else {
            format!(
                "{}Z",
                created.get(..16).unwrap_or(created).trim_end_matches('T')
            )
        };
        let by = newest
            .get("assignee")
            .and_then(Value::as_str)
            .unwrap_or("-")
            .split_whitespace()
            .next()
            .unwrap_or("-")
            .to_string();
        let outcome = match czar_progress(newest, lc_rows) {
            CzarProgress::Pending => "pending".to_string(),
            CzarProgress::Unknown => "-".to_string(),
            CzarProgress::Finished => {
                let mut outcome = "yes".to_string();
                for (idx, bead) in beads.iter().enumerate().take(beads.len().saturating_sub(1)) {
                    let cla = bead
                        .get("closed_at")
                        .and_then(Value::as_str)
                        .and_then(crate::quoting::parse_iso8601);
                    if let Some(cla) = cla {
                        let recurred = beads[idx + 1..].iter().any(|b2| {
                            b2.get("created_at")
                                .and_then(Value::as_str)
                                .and_then(crate::quoting::parse_iso8601)
                                .map(|ct| ct > cla)
                                .unwrap_or(false)
                        });
                        if recurred {
                            outcome = "no".to_string();
                            break;
                        }
                    }
                }
                outcome
            }
        };
        push(&mut out, &format!("SP_CZAR_{tag}_FIRED"), fired);
        push(&mut out, &format!("SP_CZAR_{tag}_BY"), by);
        push(&mut out, &format!("SP_CZAR_{tag}_OUTCOME"), outcome);
    }
    out
}

/// The failed sends of `reap.log`, and the sweep of the dwarf caches no dwarf refreshes.
pub fn hel_keys() -> Kv {
    static HELD: Mutex<windowed::Windowed<(PathBuf, windowed::FileStamp)>> =
        Mutex::new(windowed::Windowed::new());
    hel_in(&HELD, &io::run_dir(), io::now())
}

fn hel_in(
    held: &Mutex<windowed::Windowed<(PathBuf, windowed::FileStamp)>>,
    run: &Path,
    now: i64,
) -> Kv {
    let reap = run.join("reap.log");
    sweep_dwarf_static(run, now);
    let input = (reap.clone(), windowed::file_stamp(&reap));
    windowed::lock(held).answer(
        input,
        |was, is| was != is,
        None,
        now,
        || {
            crate::metrics::collect(reap.to_str().unwrap_or(""), 24.0, now)
                .into_iter()
                .collect()
        },
    )
}

/// SP_DUP_*: incident bead ids grouped by `external_ref`, over the incidents still live —
/// read from each bead's lifecycle row, never bd status. A terminal bead is a predecessor
/// of a recurrence, never surplus; a bead with no lifecycle row is not live work; a
/// `duplicate-of:` bead is already accounted for.
pub fn ids_of(rows: &[Value]) -> Vec<String> {
    rows.iter()
        .filter_map(|r| r.get("id").and_then(Value::as_str))
        .map(str::to_string)
        .collect()
}

pub fn incidents_by_ref(
    rows: &[Value],
    lc: &HashMap<String, lc::Row>,
) -> std::collections::BTreeMap<String, Vec<String>> {
    let mut grouped: std::collections::BTreeMap<String, Vec<String>> =
        std::collections::BTreeMap::new();
    for i in rows {
        let ref_ = i.get("external_ref").and_then(Value::as_str).unwrap_or("");
        if ref_.is_empty() {
            continue;
        }
        let duplicate = i.get("labels").and_then(Value::as_array).is_some_and(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .any(|l| l.starts_with("duplicate-of:"))
        });
        if duplicate {
            continue;
        }
        let id = i
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        if lc.get(&id).is_some_and(|r| !r.terminal()) {
            grouped.entry(ref_.to_string()).or_default().push(id);
        }
    }
    grouped
}

/// SP_POISON: work beads the machine holds for poison, not yet over (the `spira-poison`
/// label is retired; holds replace it, design §3.4).
pub fn poison_count(lc: &HashMap<String, lc::Row>) -> usize {
    lc.values()
        .filter(|r| r.held("poison") && !r.terminal())
        .count()
}

/// SP_OPEN / SP_INPROG / SP_NEEDSOP over the plan's work items: a work bead's state is its
/// lifecycle row's — open is "not over" (not terminal), in progress is WORKING. An epic has
/// no lifecycle row: it is a coordination bead, whose bd status is its only state
/// (spira_config::nonwork). Any other item with no row is not counted: the machine cannot
/// tell its state, and a rowless bead can never be claimed (CHECK-ROWLESS reports it).
pub fn well_counts(work: &[&Value], lc: &HashMap<String, lc::Row>) -> (usize, usize, usize) {
    let _has = |i: &Value, lab: &str| {
        i.get("labels")
            .and_then(Value::as_array)
            .map(|a| a.iter().any(|l| l.as_str() == Some(lab)))
            .unwrap_or(false)
    };
    let (mut open_n, mut inprog_n, mut needsop_n) = (0, 0, 0);
    for i in work {
        let id = i.get("id").and_then(Value::as_str).unwrap_or("");
        let (open, working) = match lc.get(id) {
            Some(r) => (!r.terminal(), r.working()),
            None if i.get("issue_type").and_then(Value::as_str) == Some("epic") => {
                let st = nonwork::status_of(Kind::Epic, i);
                (
                    !nonwork::is_closed(Kind::Epic, st),
                    nonwork::is_in_progress(Kind::Epic, st),
                )
            }
            None => (false, false),
        };
        open_n += usize::from(open);
        inprog_n += usize::from(working);
        // Needs the operator = the row's ask hold (sp-psztcc), not the label.
        needsop_n += usize::from(open && lc.get(id).is_some_and(|r| r.held("ask")));
    }
    (open_n, inprog_n, needsop_n)
}

#[derive(Debug, PartialEq, Eq)]
pub enum CzarProgress {
    Pending,
    Finished,
    Unknown,
}

/// A czar trigger is a work bead the czar persona claims: pending while it waits for or holds
/// a builder, finished once the builder handed it on (`past_builder`), unknown with no
/// lifecycle row or no machine answer.
pub fn czar_progress(bead: &Value, lc: Option<&HashMap<String, lc::Row>>) -> CzarProgress {
    let id = bead.get("id").and_then(Value::as_str).unwrap_or("");
    match lc.and_then(|m| m.get(id)) {
        Some(r) if r.past_builder() => CzarProgress::Finished,
        Some(r) if !r.state.is_empty() => CzarProgress::Pending,
        _ => CzarProgress::Unknown,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(t36sw7z)]
    #[test]
    fn the_sentinel_timer_is_read_from_the_schedulers_record_and_no_last_fire_is_stored() {
        let doc = r#"{"at":100000,"tasks":[
            {"name":"dead-holder-reclaim","mode":"act","next_due_at":160000,"last_fired_at":95000},
            {"name":"bead-sweep","mode":"act","next_due_at":null,"last_fired_at":40000}]}"#;
        let armed: Vec<String> = loop_pulse(Ok(doc.to_string()))
            .into_iter()
            .map(|(k, v)| format!("{k}={v}"))
            .collect();
        assert_eq!(armed, ["SP_SENTINEL_TIMER=1"]);
        let late = r#"{"at":1000000,"tasks":[{"name":"dead-holder-reclaim","mode":"act","next_due_at":870000}]}"#;
        assert_eq!(
            loop_pulse(Ok(late.to_string())),
            [("SP_SENTINEL_TIMER", "0".to_string())],
            "an owed wake already past due is off"
        );
        let observing = r#"{"at":1,"tasks":[{"name":"dead-holder-reclaim","mode":"observe","next_due_at":null}]}"#;
        assert_eq!(
            loop_pulse(Ok(observing.to_string())),
            [("SP_SENTINEL_TIMER", "0".to_string())],
            "a task not acting is off"
        );
        let lacking = || Ok(r#"{"at":1,"tasks":[]}"#.to_string());
        for reply in [
            lacking as fn() -> Result<String, String>,
            || Err("down".into()),
            || Ok("not json".into()),
        ] {
            assert!(loop_pulse(reply()).iter().all(|(_, v)| v == "?"));
        }
    }

    #[test_id(tl37e5n)]
    #[test]
    fn the_loop_timer_is_the_same_from_a_tasks_reply_of_its_task_as_from_a_full_status() {
        let rows = r#"{"name":"dead-holder-reclaim","mode":"act","next_due_at":870000}"#;
        let full = format!(
            r#"{{"at":1000000,"tasks":[{{"name":"other","mode":"act","next_due_at":1}},{rows}],"classes":[]}}"#
        );
        let named =
            format!(r#"{{"at":1000000,"tasks":[{rows}],"repin":{{"pending":{{}},"waits":""}}}}"#);
        let values = |r: &str| loop_pulse(Ok(r.to_string()));
        assert_eq!(values(&named), values(&full));
        assert_eq!(values(&named), [("SP_SENTINEL_TIMER", "0".to_string())]);
    }

    #[test_id(t5dj2m3)]
    #[test]
    fn dwarf_static_cache_honours_ttl_and_refuses_partial_rows() {
        let t = testkit::TempDir::new("dwarf-static");
        let d = t.path().to_path_buf();
        let p = dwarf_static_path(&d, "sp-x");
        let row = |at: i64| serde_json::json!({"at": at, "name": "n", "pri": "2", "title": "t", "repo": "r", "partition": "p", "rune_model": "m"});
        std::fs::write(&p, row(1000).to_string()).unwrap();
        let hit = dwarf_static_load(&p, 1000 + DWARF_STATIC_TTL_S).expect("fresh row is served");
        assert_eq!((hit.name.as_str(), hit.partition.as_str()), ("n", "p"));
        assert!(
            dwarf_static_load(&p, 1001 + DWARF_STATIC_TTL_S).is_none(),
            "an expired row is re-read"
        );
        std::fs::write(&p, r#"{"at":1000,"name":"n"}"#).unwrap();
        assert!(
            dwarf_static_load(&p, 1000).is_none(),
            "a row missing fields is not served"
        );
    }

    #[test_id(toa8q8m)]
    #[test]
    fn a_dwarf_static_row_is_parsed_once_per_file_stamp_and_dropped_with_its_file() {
        let t = testkit::TempDir::new("dwarf-static-held");
        let p = dwarf_static_path(t.path(), "sp-held");
        let row = |name: &str| {
            serde_json::json!({"at": 1000, "name": name, "pri": "2", "title": "t", "repo": "r", "partition": "p", "rune_model": "m"}).to_string()
        };
        std::fs::write(&p, row("one")).unwrap();
        assert_eq!(dwarf_static_load(&p, 1000).unwrap().name, "one");
        DWARF_STATIC_HELD
            .lock()
            .unwrap()
            .get_mut(&p)
            .unwrap()
            .2
            .name = "held".into();
        assert_eq!(
            dwarf_static_load(&p, 1000).unwrap().name,
            "held",
            "an unmoved stamp answers from memory"
        );
        std::fs::write(&p, row("two")).unwrap();
        assert_eq!(
            dwarf_static_load(&p, 1000).unwrap().name,
            "two",
            "a moved stamp parses the file again"
        );
        std::fs::remove_file(&p).unwrap();
        assert!(dwarf_static_load(&p, 1000).is_none());
        assert!(
            !DWARF_STATIC_HELD.lock().unwrap().contains_key(&p),
            "a row whose file is gone is not kept"
        );
    }

    fn lcmap(rows: &[(&str, &str, &[&str])]) -> HashMap<String, lc::Row> {
        rows.iter()
            .map(|(id, st, holds)| {
                (
                    id.to_string(),
                    lc::Row {
                        bead_id: id.to_string(),
                        state: st.to_string(),
                        holds: holds.iter().map(|h| h.to_string()).collect(),
                        ..Default::default()
                    },
                )
            })
            .collect()
    }

    // covers: UC-cockpit-observability-13
    /// Duplicate incident refs are counted from the lifecycle row: only non-terminal rows
    /// count; terminal, rowless and duplicate-of: never do.
    #[test_id(t9sqx4x)]
    #[test]
    fn dup_refs_count_by_lifecycle_state_not_bd_status() {
        let rows: Vec<Value> = serde_json::from_str(
            r#"[{"id":"a","status":"closed","external_ref":"r1"},
                {"id":"b","status":"open","external_ref":"r1"},
                {"id":"c","status":"open","external_ref":"r1","closed_at":"2026-01-01T00:00:00Z"},
                {"id":"d","status":"open","external_ref":"r1","closed_at":"2026-10-04T00:00:00Z"},
                {"id":"e","status":"open","external_ref":"r1"},
                {"id":"f","status":"open","external_ref":"r1","labels":["duplicate-of:a"]}]"#,
        )
        .unwrap();
        let lc = lcmap(&[
            ("a", "WORKING", &[]),
            ("b", "SUBMITTED", &[]),
            ("c", "LANDED", &[]),
            ("d", "DONE", &[]),
            ("f", "READY", &[]),
        ]);
        let mut got = incidents_by_ref(&rows, &lc).remove("r1").unwrap();
        got.sort();
        assert_eq!(got, vec!["a", "b"]);
    }

    #[test_id(takskxj)]
    #[test]
    fn the_duplicate_ref_pass_pushes_the_count_it_publishes_and_nothing_when_unread() {
        let rows: Vec<Value> = serde_json::from_str(
            r#"[{"id":"a","status":"open","external_ref":"r1"},
                {"id":"b","status":"open","external_ref":"r1"},
                {"id":"c","status":"open","external_ref":"r2"},
                {"id":"d","status":"open","external_ref":"r2"}]"#,
        )
        .unwrap();
        let lc = lcmap(&[
            ("a", "WORKING", &[]),
            ("b", "SUBMITTED", &[]),
            ("c", "READY", &[]),
            ("d", "READY", &[]),
        ]);
        let cap = spira_otel::metrics::fixture::Capture::start();
        let sink = MetricsSink::new(
            Some(&cap.addr),
            "fixture",
            std::time::Duration::from_secs(5),
        );
        dup_refs_pass(None, &sink);
        assert_eq!(cap.samples(0), [], "an unread count is not pushed");

        let out = dup_refs_pass(Some((rows, lc)), &sink);
        let published = out.iter().find(|(k, _)| k == "SP_DUP_REFS").unwrap();
        assert_eq!(published.1, "2");
        assert_eq!(
            cap.samples(0)
                .iter()
                .map(|s| (s.name.as_str(), s.value))
                .collect::<Vec<_>>(),
            [("spira_duplicate_refs", 2.0)]
        );
    }

    // covers: UC-cockpit-observability-13
    #[test_id(tg6sfi5)]
    #[test]
    fn a_terminal_predecessor_and_a_recurrence_is_not_surplus_but_two_live_rows_are() {
        let rows: Vec<Value> = serde_json::from_str(
            r#"[{"id":"p","status":"open","external_ref":"r"},{"id":"q","status":"open","external_ref":"r"}]"#,
        )
        .unwrap();
        for dead in ["DONE", "DROPPED", "SUPERSEDED"] {
            let got = incidents_by_ref(&rows, &lcmap(&[("p", dead, &[]), ("q", "READY", &[])]));
            assert_eq!(got["r"].len(), 1, "{dead}");
        }
        let got = incidents_by_ref(&rows, &lcmap(&[("p", "READY", &[]), ("q", "READY", &[])]));
        assert_eq!(got["r"].len(), 2);
    }

    /// sp-mve9i: the counts follow the lifecycle row, whatever bd's status says.
    #[test_id(t9d3jw3)]
    #[test]
    fn well_counts_read_the_lifecycle_state_not_bd_status() {
        let rows: Vec<Value> = serde_json::from_str(
            r#"[{"id":"a","status":"closed","issue_type":"task","labels":["ask"]},
                {"id":"b","status":"open","issue_type":"task"},
                {"id":"c","status":"in_progress","issue_type":"bug"},
                {"id":"d","status":"open","issue_type":"task"},
                {"id":"e","status":"open","issue_type":"epic"}]"#,
        )
        .unwrap();
        let work: Vec<&Value> = rows.iter().collect();
        let lc = lcmap(&[
            ("a", "REWORK", &[]),
            ("b", "LANDED", &[]),
            ("c", "SUBMITTED", &["ask"]),
        ]);
        // a: open (REWORK), and its ask LABEL is not a hold (sp-psztcc); b: over; c: open, not
        // WORKING, needs-op by its ask hold; d: rowless, not counted; e: an epic, open by bd.
        assert_eq!(well_counts(&work, &lc), (3, 0, 1));
        let lc = lcmap(&[("d", "WORKING", &[])]);
        assert_eq!(well_counts(&work, &lc), (2, 1, 0));
    }

    // covers: UC-cockpit-observability-13
    #[test_id(ttdqp1u)]
    #[test]
    fn poison_counts_live_poison_holds() {
        let lc = lcmap(&[
            ("a", "REWORK", &["poison"]),
            ("b", "LANDED", &["poison"]),
            ("c", "READY", &["wait"]),
        ]);
        assert_eq!(poison_count(&lc), 1);
    }

    #[test_id(tim0rqt)]
    #[test]
    fn czar_outcome_follows_the_lifecycle_row() {
        let bead: Value = serde_json::from_str(r#"{"id":"z","status":"closed"}"#).unwrap();
        assert_eq!(
            czar_progress(&bead, Some(&lcmap(&[("z", "WORKING", &[])]))),
            CzarProgress::Pending
        );
        assert_eq!(
            czar_progress(&bead, Some(&lcmap(&[("z", "DONE", &[])]))),
            CzarProgress::Finished
        );
        assert_eq!(
            czar_progress(&bead, Some(&lcmap(&[]))),
            CzarProgress::Unknown
        );
        assert_eq!(czar_progress(&bead, None), CzarProgress::Unknown);
    }

    // covers: UC-cockpit-observability-13
    #[test_id(tv1eyvg)]
    #[test]
    fn repo_label_meters_count_unmapped_and_absent_and_an_unreadable_map_is_unknown() {
        let rows: Vec<Value> = serde_json::from_str(
            r#"[{"id":"a","labels":["repo:known"]},{"id":"b","labels":["repo:stray"]},{"id":"c","labels":["plan"]},{"id":"d"},{"id":"e","labels":["repo:stray","repo:known"]}]"#,
        )
        .unwrap();
        let valid: std::collections::HashSet<String> = ["known".to_string()].into();
        assert_eq!(repo_label_counts(&rows, &valid), (1, 2));
        let cfg = Cfg {
            repo_map: "nonexistent/registry".into(),
            ..Cfg::default()
        };
        let out = repo_label_keys(&cfg);
        assert_eq!(
            out,
            vec![
                ("SP_REPO_UNMAPPED".to_string(), "?".to_string()),
                ("SP_REPO_ABSENT".to_string(), "?".to_string())
            ]
        );
    }

    #[test_id(tif88pe)]
    #[test]
    fn the_repo_label_probe_asks_plan_with_the_sorted_names_and_reads_the_reply() {
        assert_eq!(
            repo_labels_argv(&["a", "b"]),
            ["plan", "repo-labels", "--valid", "a,b"]
        );
        assert_eq!(
            repo_labels_from_server(r#"{"unmapped":1,"absent":2}"#),
            Some((1, 2))
        );
        assert_eq!(repo_labels_from_server(r#"{"unmapped":1}"#), None);
    }

    #[test_id(tv4mqrd)]
    #[test]
    fn well_reports_zero_not_question_mark_on_empty() {
        // well_keys hits bd for real; this only checks the pure classification helper
        // it shares with the other probes stays honest about refusal vs empty.
        assert_eq!(io::json_rows(Some("[]".to_string())), Some(vec![]));
    }

    #[test_id(tqb2sk9)]
    #[test]
    fn dwarf_alive_delegates_to_strands_canonical_predicate() {
        // Wave 4.23 (sp-0ffox) retired this crate's own cmdline check; the positive/negative
        // controls for the predicate now live with strand's own suite. This just confirms
        // the probe reaches it rather than a local reimplementation.
        let dir = testkit::TempDir::new("cockpit-collect-dwarf-alive");
        let pf = dir.join("x.pid");
        std::fs::write(&pf, "999999999").unwrap();
        assert!(
            !dwarf_alive(&pf),
            "a pid that does not exist is never alive"
        );
    }
}

#[cfg(test)]
mod czar_held_tests {
    use super::*;
    use serde_json::json;

    fn bead(id: &str, class: &str, day: u32, closed_at: Option<&str>) -> Value {
        let at = format!("2026-11-{day:02}T01:00:00Z");
        let mut b = json!({"id": id, "external_ref": class, "created_at": at, "updated_at": at, "status": "open", "assignee": format!("czar-{id}")});
        if let Some(closed) = closed_at {
            b["closed_at"] = json!(closed);
        }
        b
    }

    const DEADLOCK: &str = "incident:queue-deadlock-batch-open";
    const SORT: &str = "incident:queue-sort-failed-ranking";

    /// `sp-a` closed before `sp-b` was filed, so the class's newest reads `no`.
    fn three() -> Vec<Value> {
        vec![
            bead("sp-a", DEADLOCK, 1, Some("2026-11-01T02:00:00Z")),
            bead("sp-b", DEADLOCK, 2, None),
            bead("sp-s", SORT, 3, None),
        ]
    }

    fn pass(
        held: &mut windowed::Windowed<Option<CzarInput>>,
        rows: &[Value],
        states: &[(&str, &str)],
        now: i64,
    ) -> Kv {
        let lc: HashMap<String, lc::Row> = states
            .iter()
            .map(|(id, state)| {
                (
                    id.to_string(),
                    lc::Row {
                        bead_id: id.to_string(),
                        state: state.to_string(),
                        ..Default::default()
                    },
                )
            })
            .collect();
        czar_held(
            held,
            Some(Value::from(rows.to_vec()).to_string()),
            |ids| {
                Some(
                    lc.iter()
                        .filter(|(id, _)| ids.contains(*id))
                        .map(|(k, v)| (k.clone(), v.clone()))
                        .collect(),
                )
            },
            now,
        )
    }

    fn val<'a>(kv: &'a Kv, k: &str) -> &'a str {
        &kv.iter().find(|(n, _)| n == k).unwrap().1
    }

    const STATES: &[(&str, &str)] = &[
        ("sp-a", "SUBMITTED"),
        ("sp-b", "SUBMITTED"),
        ("sp-s", "WORKING"),
    ];

    #[test_id(tnzgjgq)]
    #[test]
    fn a_bead_that_only_leaves_the_rows_leaves_every_czar_key_standing() {
        let mut held = windowed::Windowed::new();
        let all = three();
        let first = pass(&mut held, &all, STATES, 10);
        assert_eq!(
            (
                val(&first, "SP_CZAR_DEADLOCK_BY"),
                val(&first, "SP_CZAR_DEADLOCK_OUTCOME")
            ),
            ("czar-sp-b", "no")
        );
        assert_eq!(val(&first, "SP_CZAR_AT"), "10");
        assert!(
            COMPUTED_AT_KEYS.contains(&"SP_CZAR_AT"),
            "else the stamp alone republishes the tier"
        );
        let newest_left = [all[0].clone(), all[2].clone()];
        assert_eq!(pass(&mut held, &newest_left, STATES, 20), first);
        assert_eq!(
            pass(&mut held, &all[2..], STATES, 30),
            first,
            "the whole class left"
        );
    }

    #[test_id(tfdakol)]
    #[test]
    fn a_new_bead_or_a_changed_row_or_state_recomputes_the_czar_keys() {
        let mut held = windowed::Windowed::new();
        let mut rows = three();
        pass(&mut held, &rows, STATES, 10);

        rows.push(bead("sp-n", SORT, 4, None));
        let new = pass(&mut held, &rows, STATES, 20);
        assert_eq!(
            (val(&new, "SP_CZAR_SORT_BY"), val(&new, "SP_CZAR_AT")),
            ("czar-sp-n", "20")
        );

        rows[0]["closed_at"] = json!("2026-11-02T03:00:00Z");
        let closed = pass(&mut held, &rows, STATES, 30);
        assert_eq!(
            (
                val(&closed, "SP_CZAR_DEADLOCK_OUTCOME"),
                val(&closed, "SP_CZAR_AT")
            ),
            ("yes", "30")
        );

        let reworked = pass(
            &mut held,
            &rows,
            &[("sp-b", "REWORK"), ("sp-n", "READY")],
            40,
        );
        assert_eq!(
            (
                val(&reworked, "SP_CZAR_DEADLOCK_OUTCOME"),
                val(&reworked, "SP_CZAR_AT")
            ),
            ("pending", "40")
        );

        rows[1]["updated_at"] = json!("2026-11-05T00:00:00Z");
        assert_eq!(
            val(
                &pass(
                    &mut held,
                    &rows,
                    &[("sp-b", "REWORK"), ("sp-n", "READY")],
                    50
                ),
                "SP_CZAR_AT"
            ),
            "50"
        );
    }

    #[test_id(t5shsg3)]
    #[test]
    fn a_refused_czar_read_or_state_read_is_never_held() {
        let mut held = windowed::Windowed::new();
        pass(&mut held, &three(), STATES, 10);
        for (raw, at) in [(None, 20), (Some("[{\"_refused\":true}]".to_string()), 30)] {
            let refused = czar_held(&mut held, raw, |_| Some(HashMap::new()), at);
            assert_eq!(val(&refused, "SP_CZAR_DEADLOCK_FIRED"), "?");
        }
        let raw = Value::from(three()).to_string();
        let no_states = czar_held(&mut held, Some(raw), |_| None, 40);
        assert_eq!(val(&no_states, "SP_CZAR_SORT_OUTCOME"), "-");
        let answered = pass(&mut held, &three(), STATES, 50);
        assert_eq!(
            (
                val(&answered, "SP_CZAR_SORT_OUTCOME"),
                val(&answered, "SP_CZAR_AT")
            ),
            ("pending", "50")
        );
    }
}
