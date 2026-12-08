//! `--conditions-check` — the four standing conditions someone used to watch by hand:
//! a prod unit off the current release, a unit failing run after run, the box short of
//! room or under sustained pressure, and a release store grown past its keep. Each probe
//! gathers, decides purely, and hands [`conditions`](crate::conditions) what stands.

use crate::conditions::{Cond, Reading};
use ports::state::{replace_if_changed, Unchanged};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use runtime::units::{Exit, UnitDetail, UnitHandle, UnitState, Units};

pub struct Cfg {
    pub units: Arc<dyn Units>,
    pub releases: Option<String>,
    pub keep: usize,
    pub store_slack: usize,
    pub unit_glob: String,
    pub stale_release_secs: i64,
    pub failed_runs: i64,
    pub oom_glob: String,
    pub oom_hold_secs: i64,
    pub tmp_path: String,
    pub tmp_floor_mib: i64,
    pub tmp_held_max_pct: i64,
    pub meminfo_path: String,
    pub disk_floor_pct: i64,
    pub disk_fill_hours: i64,
    pub disk_watch_paths: Vec<String>,
    pub disk_state: std::path::PathBuf,
    pub psi_dir: String,
    pub psi_full_avg60: f64,
    pub psi_sustain_secs: i64,
    pub cgroups: runtime::usage::Roots,
    pub io_state: std::path::PathBuf,
}

/// What one pass hands the next in the process that runs them; the default is a fresh start,
/// which seeds itself from the state files.
#[derive(Default)]
pub struct Carry {
    pub disk: DiskCarry,
    pub rowless: RowlessCarry,
    pub io: crate::io_writers::Carry,
    pub sccache: crate::sccache_wedge::Seen,
}

/// Writes a state file only when its bytes would change; answers whether it now holds `text`.
fn save_state(path: &Path, text: &str) -> bool {
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    replace_if_changed(path, text, Unchanged::Leave).is_ok()
}

fn sha_of(path: &str) -> &str {
    path.trim_end_matches('/')
        .rsplit('/')
        .next()
        .unwrap_or(path)
}

// ---- (a) units whose rendered release is not current -------------------------------

/// A process's executable: the path `/proc/<pid>/exe` links to, which names its release, and
/// a path its bytes can be read through, which outlasts a pruned release.
pub struct Exe {
    pub shown: PathBuf,
    pub image: PathBuf,
}

pub fn units_off_current(
    units: &[UnitDetail],
    releases: &str,
    current: &str,
    running: &dyn Fn(u32) -> Option<Exe>,
) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for u in units {
        let Some(release) = u
            .environment
            .iter()
            .find_map(|e| e.strip_prefix("SPIRA_RELEASE="))
        else {
            continue;
        };
        let sha = sha_of(release);
        let started = if sha == "current" {
            u.main_pid
                .and_then(running)
                .and_then(|exe| outlived_release(releases, current, &exe))
        } else {
            Some(sha.to_string())
        };
        if let Some(started) = started.filter(|s| s != current) {
            out.push((u.name.clone(), started));
        }
    }
    out
}

/// The release `exe` runs from, unless its bytes are still what `current` ships: activation
/// leaves such a process running, by the same test.
fn outlived_release(releases: &str, current: &str, exe: &Exe) -> Option<String> {
    let shown = exe.shown.to_string_lossy();
    let shown = Path::new(shown.strip_suffix(" (deleted)").unwrap_or(&shown));
    let canon_root = std::fs::canonicalize(releases).ok();
    let rest = canon_root
        .and_then(|c| shown.strip_prefix(c).ok())
        .or_else(|| shown.strip_prefix(releases).ok())?;
    let mut parts = rest.components();
    let started = parts.next()?.as_os_str().to_string_lossy().into_owned();
    if started != current {
        release::units::outlived(
            &exe.image,
            &Path::new(releases).join(current).join(parts.as_path()),
        )?;
    }
    Some(started)
}

fn process_exe(pid: u32) -> Option<Exe> {
    let image = release::systemctl::main_pid_exe(&pid.to_string())?;
    Some(Exe {
        shown: std::fs::read_link(&image).ok()?,
        image,
    })
}

pub fn release_currency(cfg: &Cfg) -> Reading {
    let Some(rel) = &cfg.releases else {
        return Reading::Unknown;
    };
    let Some(current) = std::fs::read_link(Path::new(rel).join("current"))
        .ok()
        .map(|t| sha_of(&t.to_string_lossy()).to_string())
    else {
        return Reading::Unknown;
    };
    let Ok(listed) = cfg.units.list(&cfg.unit_glob) else {
        return Reading::Unknown;
    };
    Reading::Standing(
        units_off_current(&listed, rel, &current, &process_exe)
            .into_iter()
            .map(|(unit, sha)| Cond {
                key: unit.clone(),
                reference: format!("incident:release-stale-{unit}"),
                title: format!("STALE RELEASE: {unit} renders {sha}, current is {current}"),
                body: format!("{unit} has rendered release {sha} for over {}s; the current release is {current}.\n\nLanded fixes are not in force in this unit. Re-render and restart it (`release status`, then `release activate {current}`).\n", cfg.stale_release_secs),
                priority: 1,
                sustain_secs: cfg.stale_release_secs,
            })
            .collect(),
    )
}

// ---- (b) a unit failed for N consecutive runs ---------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Run {
    pub active_state: String,
    pub invocation: String,
    pub result: String,
    pub exit: Option<Exit>,
}

const SIGTERM: i32 = 15;

/// `Some((invocation, count))` is the new tally; `None` drops the unit.
pub fn tally(prev: Option<(&str, i64)>, run: &Run) -> Option<(String, i64)> {
    match run.active_state.as_str() {
        "failed" if run.result == "signal" && run.exit == Some(Exit::Signal(SIGTERM)) => None,
        "failed" => match prev {
            Some((inv, n)) if inv == run.invocation => Some((inv.to_string(), n)),
            Some((_, n)) => Some((run.invocation.clone(), n + 1)),
            None => Some((run.invocation.clone(), 1)),
        },
        "activating" | "deactivating" | "reloading" => prev.map(|(i, n)| (i.to_string(), n)),
        _ => None,
    }
}

fn parse_tally(text: &str) -> BTreeMap<String, (String, i64)> {
    text.lines()
        .filter_map(|l| {
            let p: Vec<&str> = l.split_whitespace().collect();
            if p.len() != 3 {
                return None;
            }
            Some((p[0].to_string(), (p[1].to_string(), p[2].parse().ok()?)))
        })
        .collect()
}

fn render_tally(m: &BTreeMap<String, (String, i64)>) -> String {
    m.iter().fold(String::new(), |mut acc, (u, (i, n))| {
        acc.push_str(&format!("{u} {i} {n}\n"));
        acc
    })
}

fn unit_run(cfg: &Cfg, unit: &str) -> Option<Run> {
    let d = cfg.units.detail(&UnitHandle::named(unit)).ok()?;
    Some(Run {
        active_state: d.active_state.unwrap_or_default(),
        invocation: d.invocation_id.unwrap_or_default(),
        result: d.result.unwrap_or_default(),
        exit: d.exit,
    })
}

pub fn failing_units(cfg: &Cfg, run_dir: &Path) -> Reading {
    let Some(failed) = crate::failed_units::gather(&*cfg.units) else {
        return Reading::Unknown;
    };
    let path = run_dir.join("conditions").join("failed-runs.tally");
    let prev = parse_tally(&std::fs::read_to_string(&path).unwrap_or_default());
    let mut units: Vec<String> = failed;
    for u in prev.keys() {
        if !units.contains(u) {
            units.push(u.clone());
        }
    }
    let units = crate::ctrl_gate::without_suspended(units);
    let mut next = BTreeMap::new();
    let mut standing = Vec::new();
    for unit in units {
        let Some(run) = unit_run(cfg, &unit) else {
            if let Some(p) = prev.get(&unit) {
                next.insert(unit, p.clone());
            }
            continue;
        };
        let Some((inv, n)) = tally(prev.get(&unit).map(|(i, n)| (i.as_str(), *n)), &run) else {
            continue;
        };
        if n >= cfg.failed_runs {
            standing.push(Cond {
                key: unit.clone(),
                reference: format!("incident:failed-unit-{unit}"),
                title: format!("FAILED UNIT: {unit} failed {n} consecutive runs"),
                body: format!("{unit} has failed {n} consecutive runs.\n\nCheck: systemctl --user status {unit}\n"),
                priority: 1,
                sustain_secs: 0,
            });
        }
        next.insert(unit, (inv, n));
    }
    save_state(&path, &render_tally(&next));
    Reading::Standing(standing)
}

// ---- (b2) a Restart= unit killed by the OOM killer ------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OomRow {
    pub restarts: i64,
    pub last_oom: i64,
}

/// What the manager reports for one unit: a restart counter that survives the restart
/// and the result of its latest stop, which the restart itself erases.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OomShow {
    pub unit: String,
    pub restarts: i64,
    pub result: String,
}

/// Only units that count restarts (services) can be caught restarting repeatedly.
pub fn oom_reads(units: &[UnitDetail]) -> Vec<OomShow> {
    units
        .iter()
        .filter(|u| u.state != UnitState::Absent)
        .filter_map(|u| {
            Some(OomShow {
                unit: u.name.clone(),
                restarts: i64::from(u.n_restarts?),
                result: u.result.clone().unwrap_or_default(),
            })
        })
        .collect()
}

pub fn oom_decide(now: i64, prev: Option<&OomRow>, s: &OomShow) -> OomRow {
    let last = prev.map_or(0, |p| p.last_oom);
    let hit = s.result == "oom-kill";
    OomRow {
        restarts: s.restarts,
        last_oom: if hit { now } else { last },
    }
}

fn parse_oom_state(text: &str) -> BTreeMap<String, OomRow> {
    text.lines()
        .filter_map(|l| {
            let p: Vec<&str> = l.split_whitespace().collect();
            if p.len() != 3 {
                return None;
            }
            Some((
                p[0].to_string(),
                OomRow {
                    restarts: p[1].parse().ok()?,
                    last_oom: p[2].parse().ok()?,
                },
            ))
        })
        .collect()
}

pub fn oom_restarts(cfg: &Cfg, now: i64, run_dir: &Path) -> Reading {
    let Ok(listed) = cfg.units.list(&cfg.oom_glob) else {
        return Reading::Unknown;
    };
    let path = run_dir.join("conditions").join("oom-restarts.state");
    let prev = parse_oom_state(&std::fs::read_to_string(&path).unwrap_or_default());
    let mut next = BTreeMap::new();
    let mut standing = Vec::new();
    for s in oom_reads(&listed) {
        let row = oom_decide(now, prev.get(&s.unit), &s);
        if row.last_oom > 0 && now - row.last_oom < cfg.oom_hold_secs {
            standing.push(Cond {
                key: s.unit.clone(),
                reference: format!("incident:oom-killed-{}", s.unit),
                title: format!("OOM KILLED: {} was killed for memory and restarted ({} restarts)", s.unit, s.restarts),
                body: format!(
                    "{} was last OOM-killed {}s ago and has restarted {} times; Restart= hides this from the failed-unit list.\n\nIts MemoryMax is too low for what it does: `systemctl --user show {} -p MemoryMax -p MemoryPeak`.\n",
                    s.unit, now - row.last_oom, s.restarts, s.unit
                ),
                priority: 2,
                sustain_secs: 0,
            });
        }
        next.insert(s.unit, row);
    }
    save_state(
        &path,
        &next.iter().fold(String::new(), |mut a, (u, r)| {
            a.push_str(&format!("{u} {} {}\n", r.restarts, r.last_oom));
            a
        }),
    );
    Reading::Standing(standing)
}

// ---- (c) room and pressure ----------------------------------------------------------

/// The `full avg60` of a `/proc/pressure/<resource>` file.
pub fn psi_full_avg60(text: &str) -> Option<f64> {
    let line = text.lines().find(|l| l.starts_with("full "))?;
    line.split_whitespace()
        .find_map(|w| w.strip_prefix("avg60="))?
        .parse()
        .ok()
}

/// The `full avg300` of a `/proc/pressure/<resource>` file.
pub fn psi_full_avg300(text: &str) -> Option<f64> {
    let line = text.lines().find(|l| l.starts_with("full "))?;
    line.split_whitespace()
        .find_map(|w| w.strip_prefix("avg300="))?
        .parse()
        .ok()
}

/// The `some avg300` of a `/proc/pressure/<resource>` file.
pub fn psi_some_avg300(text: &str) -> Option<f64> {
    let line = text.lines().find(|l| l.starts_with("some "))?;
    line.split_whitespace()
        .find_map(|w| w.strip_prefix("avg300="))?
        .parse()
        .ok()
}

fn cond(key: &str, title: String, body: String, sustain: i64) -> Cond {
    Cond {
        key: key.into(),
        reference: format!("incident:pressure-{key}"),
        title,
        body,
        priority: 1,
        sustain_secs: sustain,
    }
}

pub fn pressure(cfg: &Cfg, now: i64, io: &mut crate::io_writers::Carry) -> Reading {
    pressure_with(cfg, now, io, &crate::fsstat::usage, &pid_alive)
}

fn wall_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

fn pid_alive(pid: u32) -> bool {
    Path::new(system_paths::PROC).join(pid.to_string()).exists()
}

/// One top-level entry of the tmpfs, sized by allocated blocks.
pub struct TmpEntry {
    pub name: String,
    pub mib: u64,
    pub age_secs: u64,
    pub unreadable: u64,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct TmpClass {
    pub name: String,
    pub count: usize,
    pub mib: u64,
    pub oldest_secs: u64,
    pub live: usize,
    pub dead: usize,
    pub unreadable: u64,
}

fn random_suffix(s: &str) -> bool {
    !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric())
}

/// The class an entry name belongs to, and the owning pid when the name carries one.
fn class_of(name: &str) -> (String, Option<u32>) {
    if name.strip_prefix("tmp.").is_some_and(random_suffix) {
        return ("tmp.*".into(), None);
    }
    if name.strip_prefix(".tmp").is_some_and(random_suffix) {
        return (".tmp*".into(), None);
    }
    let parts: Vec<&str> = name.split('-').collect();
    for i in 1..parts.len().saturating_sub(1) {
        if let Ok(pid) = parts[i].parse::<u32>() {
            return (parts[..i].join("-"), Some(pid));
        }
    }
    (name.to_string(), None)
}

pub fn group_tmp(entries: &[TmpEntry], alive: &dyn Fn(u32) -> bool) -> Vec<TmpClass> {
    let mut by: BTreeMap<String, TmpClass> = BTreeMap::new();
    for e in entries {
        let (name, pid) = class_of(&e.name);
        let c = by.entry(name.clone()).or_insert_with(|| TmpClass {
            name,
            ..Default::default()
        });
        c.count += 1;
        c.mib += e.mib;
        c.oldest_secs = c.oldest_secs.max(e.age_secs);
        c.unreadable += e.unreadable;
        match pid.map(alive) {
            Some(true) => c.live += 1,
            Some(false) => c.dead += 1,
            None => {}
        }
    }
    let mut out: Vec<TmpClass> = by.into_values().collect();
    out.sort_by(|a, b| b.mib.cmp(&a.mib).then_with(|| a.name.cmp(&b.name)));
    out
}

/// Allocated MiB under `path` (lstat; links are not followed) and the count of entries that could not be read.
fn tree_size(path: &Path) -> (u64, u64) {
    use std::os::unix::fs::MetadataExt;
    let Ok(md) = std::fs::symlink_metadata(path) else {
        return (0, 1);
    };
    let mut bytes = md.blocks() * 512;
    let mut bad = 0;
    if md.is_dir() {
        match std::fs::read_dir(path) {
            Ok(rd) => {
                for child in rd {
                    match child {
                        Ok(c) => {
                            let (b, u) = tree_size(&c.path());
                            bytes += b;
                            bad += u;
                        }
                        Err(_) => bad += 1,
                    }
                }
            }
            Err(_) => bad += 1,
        }
    }
    (bytes, bad)
}

pub fn scan_tmp(root: &str, now: i64) -> Vec<TmpEntry> {
    let Ok(rd) = std::fs::read_dir(root) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for ent in rd {
        let Ok(ent) = ent else { continue };
        let name = ent.file_name().to_string_lossy().into_owned();
        let md = std::fs::symlink_metadata(ent.path());
        let age_secs = md
            .as_ref()
            .ok()
            .and_then(|m| m.modified().ok())
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map_or(0, |d| (now - d.as_secs() as i64).max(0) as u64);
        let is_link = md.as_ref().is_ok_and(|m| m.file_type().is_symlink());
        let (bytes, unreadable) = if is_link {
            (0, 1)
        } else {
            tree_size(&ent.path())
        };
        out.push(TmpEntry {
            name,
            mib: bytes >> 20,
            age_secs,
            unreadable,
        });
    }
    out
}

fn age(secs: u64) -> String {
    match secs {
        s if s >= 86_400 => format!("{}d", s / 86_400),
        s if s >= 3_600 => format!("{}h", s / 3_600),
        s => format!("{}m", s / 60),
    }
}

pub fn render_tmp_classes(path: &str, classes: &[TmpClass]) -> String {
    let mut out = format!("Top-level entries of {path} by owner class (largest first):\n\n");
    for c in classes.iter().take(10) {
        let pids = if c.live + c.dead > 0 {
            format!(", owning pids {} live / {} dead", c.live, c.dead)
        } else {
            String::new()
        };
        let bad = if c.unreadable > 0 {
            format!(", {} unreadable", c.unreadable)
        } else {
            String::new()
        };
        out.push_str(&format!(
            "- {}: {} MiB in {}, oldest {}{pids}{bad}\n",
            c.name,
            c.mib,
            c.count,
            age(c.oldest_secs)
        ));
    }
    if classes.len() > 10 {
        out.push_str(&format!(
            "- ... and {} smaller classes\n",
            classes.len() - 10
        ));
    }
    out.push_str(&format!("\nFix the tool that wrote the largest class; a class whose owning pids are all dead is a leftover. Re-measure with `du -xsh {path}/* | sort -h | tail`.\n"));
    out
}

pub fn pressure_with(
    cfg: &Cfg,
    now: i64,
    io: &mut crate::io_writers::Carry,
    usage: &dyn Fn(&str) -> Option<crate::fsstat::Usage>,
    alive: &dyn Fn(u32) -> bool,
) -> Reading {
    let mut standing = Vec::new();
    let mut held = Vec::new();
    let mut readable = false;
    if let Some(u) = usage(&cfg.tmp_path) {
        let (avail, size) = (u.avail_mib, Some(u.size_mib));
        readable = true;
        let total = crate::disk_mem::mem_total_mb(Path::new(&cfg.meminfo_path));
        let held = u.size_mib - u.avail_mib;
        if let Some(total) = total.filter(|t| u.tmpfs && held > t * cfg.tmp_held_max_pct / 100) {
            let classes = group_tmp(&scan_tmp(&cfg.tmp_path, wall_now()), alive);
            standing.push(cond(
                "tmp-held",
                format!(
                    "TMPFS HOLDS RAM: {} holds {held} MiB, {}% of {total} MiB memory",
                    cfg.tmp_path,
                    held * 100 / total
                ),
                render_tmp_classes(&cfg.tmp_path, &classes),
                0,
            ));
        }
        // A filesystem smaller than the floor can never satisfy it: that is a prerequisite
        // for install-time checking, not a condition a tick can clear.
        let unsatisfiable = size.is_some_and(|sz| sz < cfg.tmp_floor_mib);
        if avail < cfg.tmp_floor_mib && !unsatisfiable {
            standing.push(cond(
                "tmp-free",
                format!("LOW SPACE: {} has {avail} MiB free, below the {} MiB testenv slots need", cfg.tmp_path, cfg.tmp_floor_mib),
                format!("{} has {avail} MiB free; warm testenv slots shed below {} MiB and suites fault on quota.\n\nFind what is holding it: `du -xsh {}/* | sort -h | tail`.\n", cfg.tmp_path, cfg.tmp_floor_mib, cfg.tmp_path),
                0,
            ));
        }
    }
    // Read on every pass, pressed or not, so a stall's first pass has a baseline.
    let writers =
        crate::io_writers::observe(&cfg.cgroups, &cfg.io_state, io, now, cfg.psi_sustain_secs);
    for res in ["io", "memory"] {
        if let Some(v) = std::fs::read_to_string(Path::new(&cfg.psi_dir).join(res))
            .ok()
            .and_then(|t| psi_full_avg60(&t))
        {
            readable = true;
            let explained = res == "io" && writers.is_some_and(|w| w.explains_stall());
            if v >= cfg.psi_full_avg60 && explained {
                held.push(format!("psi-{res}"));
            } else if v >= cfg.psi_full_avg60 {
                let share = writers.filter(|_| res == "io").map_or(String::new(), |w| {
                    format!("\nProgressing build, gate and landing units wrote {} of the host's {} MiB since the last pass, too little to explain it.\n", w.writers_bytes >> 20, w.host_bytes >> 20)
                });
                standing.push(cond(
                    &format!("psi-{res}"),
                    format!("PRESSURE: {res} full avg60 {v} for over {}s", cfg.psi_sustain_secs),
                    format!("{res} pressure (PSI full avg60) is {v}, at or above {}, and has been for over {}s.\n\nSee what is running: `systemd-cgtop`, `cat /proc/pressure/{res}`.\n{share}", cfg.psi_full_avg60, cfg.psi_sustain_secs),
                    cfg.psi_sustain_secs,
                ));
            }
        }
    }
    if !readable {
        Reading::Unknown
    } else if held.is_empty() {
        Reading::Standing(standing)
    } else {
        Reading::Holding { standing, held }
    }
}

// ---- (c2) room on every watched filesystem -------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FsReading {
    pub dev: u64,
    pub avail_mib: i64,
    pub size_mib: i64,
    pub used_pct: i64,
}

pub fn read_fs(path: &str) -> Option<FsReading> {
    use std::os::unix::fs::MetadataExt;
    let dev = std::fs::metadata(path).ok()?.dev();
    let u = crate::fsstat::usage(path)?;
    Some(FsReading {
        dev,
        avail_mib: u.avail_mib,
        size_mib: u.size_mib,
        used_pct: u.used_pct,
    })
}

const MIN_SPAN_SECS: i64 = 600;

/// Seconds the window's loss would take to consume what is left, when the samples cover the whole
/// `window` and free space never recovered across it. Any recovery (an eviction) beyond `noise_mib`
/// means the series is a sawtooth, not a fill, so there is nothing to report.
pub fn secs_to_empty(
    samples: &[(i64, i64)],
    now: i64,
    avail_mib: i64,
    window: i64,
    noise_mib: i64,
) -> Option<i64> {
    let points: Vec<(i64, i64)> = samples
        .iter()
        .copied()
        .filter(|(t, _)| now - t <= window)
        .chain([(now, avail_mib)])
        .collect();
    let (start, first) = *points.first()?;
    if now - start < window - MIN_SPAN_SECS
        || points.windows(2).any(|w| w[1].1 - w[0].1 > noise_mib)
    {
        return None;
    }
    let lost = first - avail_mib;
    (lost > 0 && lost >= avail_mib).then(|| {
        i64::try_from(i128::from(avail_mib) * i128::from(now - start) / i128::from(lost))
            .unwrap_or(i64::MAX)
    })
}

fn load_samples(path: &Path) -> BTreeMap<u64, Vec<(i64, i64)>> {
    let mut m: BTreeMap<u64, Vec<(i64, i64)>> = BTreeMap::new();
    for l in std::fs::read_to_string(path).unwrap_or_default().lines() {
        let f: Vec<&str> = l.split_whitespace().collect();
        if let [d, t, a] = f[..] {
            if let (Ok(d), Ok(t), Ok(a)) = (d.parse(), t.parse(), a.parse()) {
                m.entry(d).or_default().push((t, a));
            }
        }
    }
    m
}

/// The seed file's longest age, so a restart loses less than this much of the trend.
const DISK_SEED_SECS: i64 = 3600;

struct DiskHistory {
    samples: BTreeMap<u64, Vec<(i64, i64)>>,
    saved_at: Option<i64>,
}

impl DiskHistory {
    /// The newest sample in the seed is the pass that wrote it.
    fn seeded(path: &Path) -> Self {
        let samples = load_samples(path);
        let saved_at = samples.values().flatten().map(|(t, _)| *t).max();
        DiskHistory { samples, saved_at }
    }
}

/// Free-space samples per device; the state file only seeds them after a start.
#[derive(Default)]
pub struct DiskCarry(Option<DiskHistory>);

fn path_key(path: &str) -> String {
    path.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '.' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

pub const ROOT_PATH: &str = "/";
pub const DEFAULT_TMP_PATH: &str = system_paths::TMP;
pub const DEFAULT_PSI_DIR: &str = system_paths::PROC_PRESSURE;

/// Root, the run directory, the build pool, the roots hand builds leave targets under and the
/// store's data directory (empty when the store is managed independently), then the operator's
/// extra paths.
pub fn watch_paths(
    run: &Path,
    extra: &str,
    build_base: &str,
    hand_roots: &str,
    store_data: &str,
) -> Vec<String> {
    [ROOT_PATH, &run.to_string_lossy()]
        .into_iter()
        .chain(build_base.split_whitespace())
        .chain(hand_roots.split_whitespace())
        .chain(store_data.split_whitespace())
        .chain(extra.split_whitespace())
        .map(String::from)
        .collect()
}

fn secs_to_gib_per_hour(avail_mib: i64, secs: i64) -> f64 {
    avail_mib as f64 / secs.max(1) as f64 * 3600.0 / 1024.0
}

pub fn disk_room(
    cfg: &Cfg,
    now: i64,
    carry: &mut DiskCarry,
    read: &dyn Fn(&str) -> Option<FsReading>,
) -> Reading {
    let window = cfg.disk_fill_hours.max(1) * 3600;
    let mut seen = BTreeMap::new();
    for p in &cfg.disk_watch_paths {
        if let Some(r) = read(p) {
            seen.entry(r.dev).or_insert((p.as_str(), r));
        }
    }
    if seen.is_empty() {
        return Reading::Unknown;
    }
    let held = carry
        .0
        .get_or_insert_with(|| DiskHistory::seeded(&cfg.disk_state));
    let mut standing = Vec::new();
    for (dev, (path, r)) in &seen {
        let free = 100 - r.used_pct;
        let key = path_key(path);
        if free < cfg.disk_floor_pct {
            standing.push(cond(
                &format!("disk-free-{key}"),
                format!("LOW DISK: {path} has {free}% free ({} MiB), below the {}% floor", r.avail_mib, cfg.disk_floor_pct),
                format!("The filesystem holding {path} has {free}% free ({} of {} MiB; floor {}%).\n\nFind what holds it: `du -xh --max-depth=2 {path} | sort -h | tail -30`.\n", r.avail_mib, r.size_mib, cfg.disk_floor_pct),
                0,
            ));
        }
        let samples = held.samples.entry(*dev).or_default();
        if let Some(secs) = secs_to_empty(samples, now, r.avail_mib, window, r.size_mib / 100) {
            let gib_per_hour = secs_to_gib_per_hour(r.avail_mib, secs);
            standing.push(cond(
                &format!("disk-fill-{key}"),
                format!("FILLING: {path} empties in about {}h at its {}h loss, with no recovery in the window", secs / 3600, cfg.disk_fill_hours),
                format!("The filesystem holding {path} has {} MiB free of {} MiB and is losing {gib_per_hour:.1} GiB/h over a window with no recovery, fast enough to be empty in about {}m.\n\nFind what is growing: `du -xh --max-depth=2 {path} | sort -h | tail -30`.\n", r.avail_mib, r.size_mib, secs / 60),
                0,
            ));
        }
        samples.push((now, r.avail_mib));
        samples.retain(|(t, _)| now - t <= window);
    }
    held.samples.retain(|d, _| seen.contains_key(d));
    if held
        .saved_at
        .is_none_or(|at| !(0..DISK_SEED_SECS).contains(&(now - at)))
    {
        let text: String = held
            .samples
            .iter()
            .flat_map(|(d, v)| v.iter().map(move |(t, a)| format!("{d} {t} {a}\n")))
            .collect();
        if save_state(&cfg.disk_state, &text) {
            held.saved_at = Some(now);
        }
    }
    Reading::Standing(standing)
}

/// Two or more cold builds running while the host's io `full avg60` is at the threshold: the
/// admission that serialises cold builds has been bypassed or raised past what the box bears.
pub fn cold_overlap(cfg: &Cfg, run: &Path) -> Reading {
    use spira_config::admission as adm;
    let io = std::fs::read_to_string(Path::new(&cfg.psi_dir).join("io"))
        .ok()
        .and_then(|t| psi_full_avg60(&t));
    let held = adm::read_occupancy(
        run,
        adm::Pool::Cold,
        adm::size_configured(adm::Pool::Cold),
        &adm::RealProcs,
    )
    .map(|o| o.used());
    cold_overlap_reading(io, held, cfg)
}

pub fn cold_overlap_reading(io: Option<f64>, held: Option<u64>, cfg: &Cfg) -> Reading {
    let (Some(io), Some(held)) = (io, held) else {
        return Reading::Unknown;
    };
    if held < 2 || io < cfg.psi_full_avg60 {
        return Reading::Standing(Vec::new());
    }
    Reading::Standing(vec![cond(
        "cold-overlap",
        format!("COLD BUILDS: {held} running at once with io full avg60 {io}"),
        format!("{held} cold builds hold the cold-build pool while io pressure (PSI full avg60) is {io}, at or above {}.\n\nSee the pool: `spira-admit status`; the cold-build slot is meant to admit one.\n", cfg.psi_full_avg60),
        cfg.psi_sustain_secs,
    )])
}

// ---- (d) the release store ----------------------------------------------------------

pub fn store_count(releases: &Path) -> Option<usize> {
    let rd = std::fs::read_dir(releases).ok()?;
    Some(
        rd.flatten()
            .filter(|e| {
                let n = e.file_name().to_string_lossy().into_owned();
                n.len() == 40
                    && n.bytes()
                        .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
                    && e.file_type().map(|t| t.is_dir()).unwrap_or(false)
            })
            .count(),
    )
}

pub fn release_store(cfg: &Cfg) -> Reading {
    let Some(count) = cfg
        .releases
        .as_deref()
        .and_then(|r| store_count(Path::new(r)))
    else {
        return Reading::Unknown;
    };
    let limit = cfg.keep + cfg.store_slack;
    Reading::Standing(if count > limit {
        vec![Cond {
            key: "release-store".into(),
            reference: "incident:release-store-growth".into(),
            title: format!("RELEASE STORE: {count} trees held, keep is {} (+{} slack)", cfg.keep, cfg.store_slack),
            body: format!("The release store holds {count} release trees; prune keeps {} and the alarm allows {} more.\n\nPrune is not keeping up: run `release prune` and read why it failed.\n", cfg.keep, cfg.store_slack),
            priority: 2,
            sustain_secs: 0,
        }]
    } else {
        Vec::new()
    })
}

// ---- (e) open beads with no lifecycle row -------------------------------------------

pub const ROWLESS_REFERENCE: &str = "incident:lifecycle-rowless-beads";

pub struct RowlessCfg {
    pub lc: spira_store::lc_call::LcClient,
    pub cap: usize,
    pub sustain_secs: i64,
    pub state: std::path::PathBuf,
    pub full_secs: i64,
}

pub fn rowless(open: &[String], rows: &[String]) -> Vec<String> {
    let have: std::collections::BTreeSet<&str> = rows.iter().map(String::as_str).collect();
    let mut missing: Vec<String> = open
        .iter()
        .filter(|id| !have.contains(id.as_str()))
        .cloned()
        .collect();
    missing.sort();
    missing.dedup();
    missing
}

pub fn rowless_cond(missing: &[String], cap: usize, sustain_secs: i64) -> Option<Cond> {
    if missing.is_empty() {
        return None;
    }
    let shown: Vec<&str> = missing
        .iter()
        .take(cap.max(1))
        .map(String::as_str)
        .collect();
    let more = missing.len() - shown.len();
    Some(Cond {
        key: "rowless-beads".into(),
        reference: ROWLESS_REFERENCE.into(),
        title: "LIFECYCLE: open beads have no lifecycle row and can never be claimed".into(),
        body: format!(
            "{} open bead(s) have no lifecycle record so no builder can claim them: {}{}.\n\nA creation path did not run `spira-lc create-bead`. Create the rows (`spira-lc create-bead <id>`) and find the path that filed them.\n",
            missing.len(),
            shown.join(", "),
            if more > 0 { format!(" (+{more} more)") } else { String::new() }
        ),
        priority: 0,
        sustain_secs,
    })
}

/// The bead ids among `ids` that have a lifecycle row (`list --ids`); `None` when it did not answer.
pub fn lifecycle_ids(lc: &spira_store::lc_call::LcClient, ids: &[String]) -> Option<Vec<String>> {
    let mut found = Vec::new();
    for chunk in ids.chunks(100) {
        found.extend(ids_of(
            lc.answer(&["list", "--ids", &chunk.join(",")])
                .ok()?
                .as_bytes(),
            "bead_id",
        )?);
    }
    Some(found)
}

fn ids_of(stdout: &[u8], key: &str) -> Option<Vec<String>> {
    let rows: Vec<serde_json::Value> = serde_json::from_slice(stdout).ok()?;
    Some(
        rows.iter()
            .filter_map(|r| r.get(key).and_then(|v| v.as_str()).map(String::from))
            .collect(),
    )
}

/// NAMED EXCEPTION to lifecycle-guard's bd-status-read rule (lifecycle-guard/README.md,
/// "The rowless controls"; the Concierge's ruling on sp-mve9i): this is the positive control
/// for "no bead is rowless". A bead with no lifecycle row has no state but bd's, so the only
/// way to find one is to ask bd which beads it considers live and look for each in the
/// machine; reading bd status here audits the machine's coverage and decides nothing about a
/// bead the machine holds. The rule names this function; nothing else may do this.
pub fn rowless_beads(cfg: &RowlessCfg, now: i64, carry: &mut RowlessCarry) -> Reading {
    let prior = carry.0.clone().or_else(|| load_rowless_state(&cfg.state));
    let plan = rowless_plan(prior.as_ref(), now, cfg.full_secs);
    // Read before the rows it stamps. No bead is created without moving it, so between full
    // sweeps an unmoved watermark leaves nothing new to read.
    let watermark = planning_watermark(&cfg.lc);
    let unmoved = prior.as_ref().filter(|p| {
        plan.created_after.is_some() && watermark.is_some() && p.watermark == watermark
    });
    let mut args: Vec<String> = [
        "--status",
        "open,in_progress,blocked,deferred",
        "--exclude-type",
        &spira_config::nonwork::no_row_types_arg(),
        "--json",
        "--limit",
        "0",
        "--brief",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    if let Some(since) = plan.created_after {
        args.extend([
            "--created-after".to_string(),
            crate::log::fmt_iso(crate::lc::held_bound(since)),
        ]);
    }
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let open = match unmoved {
        Some(_) => Some(Vec::new()),
        None => crate::lc::content_list(&cfg.lc, &args).and_then(|o| ids_of(o.as_bytes(), "id")),
    };
    let Some(mut candidates) = open else {
        return Reading::Unknown;
    };
    candidates.extend(plan.carried);
    candidates.sort();
    candidates.dedup();
    let missing = if candidates.is_empty() {
        Vec::new()
    } else {
        let Some(rows) = lifecycle_ids(&cfg.lc, &candidates) else {
            return Reading::Unknown;
        };
        rowless(&candidates, &rows)
    };
    let last_check = unmoved.map_or(now, |p| p.last_check);
    let next = RowlessState {
        last_full: if plan.created_after.is_none() {
            now
        } else {
            prior.as_ref().map_or(now, |p| p.last_full)
        },
        last_check,
        watermark,
        missing: missing.clone(),
    };
    // `last_check` alone is not written: a restart that reads an older one only looks further back.
    if prior.is_none_or(|p| {
        (p.last_full, p.watermark, &p.missing) != (next.last_full, next.watermark, &next.missing)
    }) {
        save_rowless_state(&cfg.state, &next);
    }
    carry.0 = Some(next);
    Reading::Standing(
        rowless_cond(&missing, cfg.cap, cfg.sustain_secs)
            .into_iter()
            .collect(),
    )
}

fn planning_watermark(lc: &spira_store::lc_call::LcClient) -> Option<u64> {
    serde_json::from_str::<serde_json::Value>(&lc.answer(&["plan", "watermark"]).ok()?).ok()?
        ["watermark"]
        .as_u64()
}

/// The last sweep; the state file only seeds it after a start.
#[derive(Default)]
pub struct RowlessCarry(Option<RowlessState>);

#[derive(Debug, Clone, PartialEq)]
pub struct RowlessState {
    pub last_full: i64,
    pub last_check: i64,
    pub watermark: Option<u64>,
    pub missing: Vec<String>,
}

pub struct RowlessPlan {
    /// `None`: a full sweep of every live bead; `Some(t)`: only beads created after `t`.
    pub created_after: Option<i64>,
    pub carried: Vec<String>,
}

/// A rowless bead is a creation-path miss, so between full sweeps only beads created since
/// the last check (with an overlap for clock skew) plus those already flagged need a look.
const ROWLESS_OVERLAP_SECS: i64 = 120;

pub fn rowless_plan(prior: Option<&RowlessState>, now: i64, full_secs: i64) -> RowlessPlan {
    match prior {
        Some(p) if now >= p.last_full && now - p.last_full < full_secs && now >= p.last_check => {
            RowlessPlan {
                created_after: Some(p.last_check - ROWLESS_OVERLAP_SECS),
                carried: p.missing.clone(),
            }
        }
        _ => RowlessPlan {
            created_after: None,
            carried: Vec::new(),
        },
    }
}

const WATERMARK_LINE: &str = "watermark ";

fn load_rowless_state(path: &Path) -> Option<RowlessState> {
    let text = std::fs::read_to_string(path).ok()?;
    let mut lines = text.lines();
    let last_full = lines.next()?.parse().ok()?;
    let last_check = lines.next()?.parse().ok()?;
    let mut lines = lines.peekable();
    let watermark = lines
        .next_if(|l| l.starts_with(WATERMARK_LINE))
        .and_then(|l| l[WATERMARK_LINE.len()..].parse().ok());
    Some(RowlessState {
        last_full,
        last_check,
        watermark,
        missing: lines.filter(|l| !l.is_empty()).map(String::from).collect(),
    })
}

fn save_rowless_state(path: &Path, st: &RowlessState) {
    let mut text = format!("{}\n{}\n", st.last_full, st.last_check);
    if let Some(w) = st.watermark {
        text.push_str(&format!("{WATERMARK_LINE}{w}\n"));
    }
    for id in &st.missing {
        text.push_str(id);
        text.push('\n');
    }
    save_state(path, &text);
}

// ---- (f) content store open beads outrun the lifecycle's live rows ---------------------

pub const CONTENT_DRIFT_REFERENCE: &str = "incident:lifecycle-content-drift";

pub struct ContentDriftCfg {
    pub lc: spira_store::lc_call::LcClient,
    pub slack: usize,
    pub sustain_secs: i64,
    pub state: std::path::PathBuf,
}

pub fn content_drift_cond(drifted: usize, slack: usize, sustain_secs: i64) -> Option<Cond> {
    if drifted <= slack {
        return None;
    }
    Some(Cond {
        key: "content-drift".into(),
        reference: CONTENT_DRIFT_REFERENCE.into(),
        title: "LIFECYCLE: the content store holds open beads whose lifecycle row is terminal".into(),
        body: format!(
            "`spira-lc reconcile-content` (dry run) would close {drifted} bead(s) the store still holds open though their lifecycle row is terminal (allowed excess {slack}). Every reader of content status sees a backlog that is not there.\n\nRun `spira-lc reconcile-content --apply`; find the terminal path that did not close its content bead.\n"
        ),
        priority: 1,
        sustain_secs,
    })
}

/// What a `reconcile-content --since-seq` dry run said: the newest event seq it read through
/// and the beads it would close.
#[derive(Debug, PartialEq)]
pub struct DriftRead {
    pub through: u64,
    pub drifted: Vec<String>,
}

fn drift_read(stdout: &[u8]) -> Option<DriftRead> {
    let text = String::from_utf8_lossy(stdout);
    text.lines()
        .rev()
        .find(|l| !l.trim().is_empty())?
        .strip_prefix("reconcile-content: ")?;
    let through = text
        .lines()
        .find_map(|l| l.strip_prefix("through-seq: "))?
        .trim()
        .parse()
        .ok()?;
    let drifted = text
        .lines()
        .filter_map(|l| {
            l.strip_prefix("would close ")?
                .split_whitespace()
                .next()
                .map(String::from)
        })
        .collect();
    Some(DriftRead { through, drifted })
}

fn load_drift_state(path: &Path) -> Option<(u64, Vec<String>)> {
    let text = std::fs::read_to_string(path).ok()?;
    let mut lines = text.lines();
    Some((
        lines.next()?.parse().ok()?,
        lines.filter(|l| !l.is_empty()).map(String::from).collect(),
    ))
}

fn save_drift_state(path: &Path, read: &DriftRead) {
    let mut text = format!("{}\n", read.through);
    for id in &read.drifted {
        text.push_str(id);
        text.push('\n');
    }
    save_state(path, &text);
}

/// Reads content rows only for beads with a lifecycle event since the last pass plus those
/// still drifted then; a pass over an unchanged store reads none.
pub fn content_drift(cfg: &ContentDriftCfg) -> Reading {
    let (since, carried) = load_drift_state(&cfg.state).unwrap_or((0, Vec::new()));
    let since = since.to_string();
    let argv: Vec<&str> = ["reconcile-content", "--since-seq", &since]
        .into_iter()
        .chain(carried.iter().map(String::as_str))
        .collect();
    let read = cfg
        .lc
        .answer(&argv)
        .ok()
        .and_then(|o| drift_read(o.as_bytes()));
    let Some(read) = read else {
        return Reading::Unknown;
    };
    save_drift_state(&cfg.state, &read);
    Reading::Standing(
        content_drift_cond(read.drifted.len(), cfg.slack, cfg.sustain_secs)
            .into_iter()
            .collect(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(tf8ayj1)]
    #[test]
    fn rowless_reads_bd_through_the_content_door_and_finds_the_bead_with_no_row() {
        let d = testkit::TempDir::new("wt-rowless-lc");
        let (t, lc) = crate::lc::scripted::scripted_by(&[
            ("content list", 0, r#"[{"id":"sp-a"},{"id":"sp-b"}]"#),
            ("list", 0, r#"[{"bead_id":"sp-a"}]"#),
        ]);
        let cfg = RowlessCfg {
            lc,
            cap: 5,
            sustain_secs: 0,
            state: d.join("rowless.state"),
            full_secs: 3600,
        };
        let conds = standing(rowless_beads(
            &cfg,
            1_700_000_000,
            &mut RowlessCarry::default(),
        ));
        assert_eq!(conds.len(), 1);
        assert!(
            conds[0].body.contains("sp-b") && !conds[0].body.contains("sp-a,"),
            "{}",
            conds[0].body
        );
        let seen = t.seen.lock().unwrap();
        let content = seen
            .iter()
            .find(|a| a[0] == "content")
            .expect("a content read");
        assert_eq!(&content[..3], &["content", "list", "--status"]);
        let (_, down) = crate::lc::scripted::scripted(2, "cannot tell");
        let cfg = RowlessCfg {
            lc: down,
            cap: 5,
            sustain_secs: 0,
            state: d.join("rowless2.state"),
            full_secs: 3600,
        };
        assert!(
            matches!(
                rowless_beads(&cfg, 1_700_000_000, &mut RowlessCarry::default()),
                Reading::Unknown
            ),
            "no answer is unknown, never no rowless beads"
        );
    }

    #[test_id(tlhoe7z)]
    #[test]
    fn content_drift_is_the_store_reconcile_content_dry_run() {
        let d = testkit::TempDir::new("wt-drift-lc");
        let out = "through-seq: 42\nwould close sp-x (closed in bd)\nwould close sp-y (closed in bd)\nreconcile-content: 2 would close\n";
        let (t, lc) = crate::lc::scripted::scripted(0, out);
        let cfg = ContentDriftCfg {
            lc,
            slack: 1,
            sustain_secs: 0,
            state: d.join("drift.state"),
        };
        assert_eq!(
            standing(content_drift(&cfg)).len(),
            1,
            "two drifted is past a slack of one"
        );
        assert_eq!(
            t.seen.lock().unwrap()[0],
            vec!["reconcile-content", "--since-seq", "0"]
        );
        assert!(std::fs::read_to_string(d.join("drift.state"))
            .unwrap()
            .starts_with("42\n"));
        let cfg = ContentDriftCfg {
            lc: crate::lc::scripted::scripted(2, "cannot tell").1,
            slack: 1,
            sustain_secs: 0,
            state: d.join("drift2.state"),
        };
        assert!(matches!(content_drift(&cfg), Reading::Unknown));
    }

    #[test_id(t99rlnc)]
    #[test]
    fn lifecycle_ids_come_from_the_store_client() {
        let (t, c) = crate::lc::scripted::scripted(0, r#"[{"bead_id":"sp-a"},{"bead_id":"sp-b"}]"#);
        let ids = vec!["sp-a".to_string(), "sp-b".to_string()];
        assert_eq!(lifecycle_ids(&c, &ids), Some(ids.clone()));
        assert_eq!(
            t.seen.lock().unwrap().as_slice(),
            &[vec![
                "list".to_string(),
                "--ids".to_string(),
                "sp-a,sp-b".to_string()
            ]]
        );
        assert_eq!(
            lifecycle_ids(&crate::lc::scripted::scripted(2, "cannot tell").1, &ids),
            None,
            "no answer is unknown, never no rows"
        );
    }

    fn restarted(name: &str, n: u32, result: &str) -> UnitDetail {
        UnitDetail {
            n_restarts: Some(n),
            result: Some(result.into()),
            load_state: Some("loaded".into()),
            state: UnitState::Active,
            ..UnitDetail::absent(name)
        }
    }

    fn rendering(name: &str, env: &[&str], pid: Option<u32>) -> UnitDetail {
        UnitDetail {
            environment: env.iter().map(|e| e.to_string()).collect(),
            main_pid: pid,
            state: UnitState::Active,
            ..UnitDetail::absent(name)
        }
    }

    #[test_id(tpeslxe)]
    #[test]
    fn the_probes_read_the_unit_manager_the_cfg_names_and_no_manager_is_unknown() {
        let d = testkit::TempDir::new("probes-units");
        let mut c = cfg(d.path());
        let scripted =
            runtime::units::ScriptedUnits::new(Arc::new(runtime::ports::VirtualClock::new(0)));
        scripted.install_detail(UnitDetail {
            exit: Some(Exit::Code(1)),
            active_state: Some("failed".into()),
            invocation_id: Some("i1".into()),
            result: Some("exit-code".into()),
            ..UnitDetail {
                state: UnitState::Failed,
                load_state: Some("loaded".into()),
                ..UnitDetail::absent("spira-bad.service")
            }
        });
        scripted.install_detail(UnitDetail {
            n_restarts: Some(2),
            result: Some("oom-kill".into()),
            ..restarted("spira-hog.service", 2, "oom-kill")
        });
        c.units = Arc::new(scripted);
        c.failed_runs = 1;
        match failing_units(&c, d.path()) {
            Reading::Standing(s) => assert_eq!(
                s.iter().map(|x| x.key.as_str()).collect::<Vec<_>>(),
                ["spira-bad.service"]
            ),
            _ => panic!("not standing"),
        }
        match oom_restarts(&c, 100, d.path()) {
            Reading::Standing(s) => assert_eq!(
                s.iter().map(|x| x.key.as_str()).collect::<Vec<_>>(),
                ["spira-hog.service"]
            ),
            _ => panic!("not standing"),
        }
        c.units = runtime::units::unreachable("no manager");
        assert!(matches!(failing_units(&c, d.path()), Reading::Unknown));
        assert!(matches!(oom_restarts(&c, 100, d.path()), Reading::Unknown));
        assert!(matches!(release_currency(&c), Reading::Unknown));
    }

    #[test_id(t4pjizw)]
    #[test]
    fn a_unit_without_a_restart_counter_is_not_an_oom_candidate() {
        let timer = UnitDetail {
            state: UnitState::Active,
            ..UnitDetail::absent("spira-t.timer")
        };
        assert_eq!(
            oom_reads(&[timer, UnitDetail::absent("spira-gone.service")]),
            vec![]
        );
    }

    #[test_id(tucupet)]
    #[test]
    fn an_oom_kill_is_read_from_the_unit_result_and_held() {
        let rows = oom_reads(&[
            restarted("spira-a.service", 4, "success"),
            restarted("spira-b.service", 0, "oom-kill"),
        ]);
        assert_eq!(rows.len(), 2);
        let prev = OomRow {
            restarts: 3,
            last_oom: 0,
        };
        assert_eq!(
            oom_decide(100, Some(&prev), &rows[0]),
            OomRow {
                restarts: 4,
                last_oom: 0
            },
            "a restart alone is not an OOM kill"
        );
        assert_eq!(
            oom_decide(100, None, &rows[1]).last_oom,
            100,
            "Result=oom-kill is evidence"
        );
        assert_eq!(
            oom_decide(
                200,
                Some(&OomRow {
                    restarts: 4,
                    last_oom: 100
                }),
                &rows[0]
            )
            .last_oom,
            100,
            "a past hit is held"
        );
    }

    #[test_id(tjkm9cy)]
    #[test]
    fn a_sigterm_stop_is_not_a_failed_run() {
        let term = Run {
            result: "signal".into(),
            exit: Some(Exit::Signal(15)),
            ..run("failed", "i2")
        };
        assert_eq!(tally(Some(("i1", 2)), &term), None);
        let kill = Run {
            exit: Some(Exit::Signal(9)),
            ..term
        };
        assert_eq!(tally(Some(("i1", 2)), &kill), Some(("i2".into(), 3)));
    }

    #[test_id(tsk81ti)]
    #[test]
    fn a_pass_over_an_unmoved_planning_watermark_reads_no_content_rows_and_a_moved_one_does() {
        let d = testkit::TempDir::new("wt-rowless-watermark");
        let carry = std::cell::RefCell::new(RowlessCarry::default());
        let sweep = |watermark: &str, now: i64| {
            let (t, lc) = crate::lc::scripted::scripted_by(&[
                ("plan watermark", 0, watermark),
                ("content list", 0, "[]"),
            ]);
            let cfg = RowlessCfg {
                lc,
                cap: 5,
                sustain_secs: 0,
                state: d.join("rowless.state"),
                full_secs: 3600,
            };
            assert!(matches!(
                rowless_beads(&cfg, now, &mut carry.borrow_mut()),
                Reading::Standing(_)
            ));
            let seen = t
                .seen
                .lock()
                .unwrap()
                .iter()
                .filter(|a| a[0] == "content")
                .count();
            seen
        };
        let now = 1_700_000_000;
        assert_eq!(
            sweep(r#"{"watermark":7}"#, now),
            1,
            "the first sweep is full"
        );
        assert_eq!(
            sweep(r#"{"watermark":7}"#, now + 120),
            0,
            "no bead was created since"
        );
        assert_eq!(
            sweep(r#"{"watermark":8}"#, now + 240),
            1,
            "a planning write"
        );
        assert_eq!(
            sweep(r#"{"watermark":8}"#, now + 3600),
            1,
            "the hourly full sweep asks its client whatever the watermark says"
        );
    }

    #[test_id(taoe892)]
    #[test]
    fn rowless_plan_is_incremental_between_full_sweeps_and_full_after() {
        let st = RowlessState {
            last_full: 1000,
            last_check: 1500,
            watermark: None,
            missing: vec!["sp-m".into()],
        };
        let p = rowless_plan(Some(&st), 1600, 3600);
        assert_eq!(p.created_after, Some(1500 - ROWLESS_OVERLAP_SECS));
        assert_eq!(p.carried, vec!["sp-m".to_string()]);
        assert_eq!(
            rowless_plan(Some(&st), 1000 + 3600, 3600).created_after,
            None,
            "an hour on: full sweep"
        );
        assert_eq!(rowless_plan(None, 1600, 3600).created_after, None);
        assert_eq!(
            rowless_plan(Some(&st), 900, 3600).created_after,
            None,
            "a clock gone backwards: full sweep"
        );
    }

    #[test_id(t7flrw1)]
    #[test]
    fn rowless_state_round_trips() {
        let t = testkit::TempDir::new("rowless-state");
        let f = t.path().join("sub").join("rowless.state");
        let st = RowlessState {
            last_full: 5,
            last_check: 9,
            watermark: Some(4),
            missing: vec!["sp-a".into(), "sp-b".into()],
        };
        save_rowless_state(&f, &st);
        assert_eq!(load_rowless_state(&f), Some(st));
    }

    #[test_id(tzcgi7l)]
    #[test]
    fn rowless_finds_an_injected_rowless_bead_and_caps_the_list() {
        let open: Vec<String> = ["sp-a", "sp-b", "sp-c"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        let rows: Vec<String> = ["sp-a", "sp-c", "sp-gone"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        assert_eq!(rowless(&open, &rows), vec!["sp-b".to_string()]);
        assert_eq!(rowless(&open, &open), Vec::<String>::new());
        assert!(
            rowless_cond(&[], 5, 0).is_none(),
            "a fully rowed store stands nothing"
        );
        let many: Vec<String> = (0..30).map(|i| format!("sp-{i:02}")).collect();
        let c = rowless_cond(&many, 5, 300).unwrap();
        assert_eq!(
            c.reference, ROWLESS_REFERENCE,
            "one reference de-duplicates every filing"
        );
        assert!(
            c.body.contains("30 open bead(s)")
                && c.body.contains("(+25 more)")
                && !c.body.contains("sp-05"),
            "{}",
            c.body
        );
        assert_eq!(c.sustain_secs, 300);
    }

    #[test_id(tiaia6t)]
    #[test]
    fn a_dry_run_reads_through_its_seq_and_the_beads_it_would_close() {
        let out = b"would close sp-a (lifecycle LANDED)\nthrough-seq: 9\nreconcile-content: 1 would close (dry run; --apply to write)\n";
        assert_eq!(
            drift_read(out),
            Some(DriftRead {
                through: 9,
                drifted: vec!["sp-a".into()]
            })
        );
        assert_eq!(
            drift_read(b"reconcile-content: 0 would close (dry run; --apply to write)\n"),
            None,
            "no seq, no state to advance"
        );
    }

    #[test_id(trlirdl)]
    #[test]
    fn units_off_current_names_only_units_rendering_another_release() {
        let show = [
            rendering(
                "spira-a-prod.service",
                &["SPIRA_RELEASE=/r/aaa", "PATH=/x"],
                None,
            ),
            rendering("spira-b-prod.service", &["SPIRA_RELEASE=/r/bbb"], None),
            rendering("spira-c-prod.service", &[], None),
        ];
        assert_eq!(
            units_off_current(&show, "r", "bbb", &|_| None),
            vec![("spira-a-prod.service".to_string(), "aaa".to_string())]
        );
        assert!(units_off_current(&show, "r", "aaa", &|_| None)
            .iter()
            .any(|(u, _)| u == "spira-b-prod.service"));
    }

    #[test_id(tj646id)]
    #[test]
    fn units_rendering_the_current_symlink_are_current() {
        let show = [
            rendering("spira-a-prod.service", &["SPIRA_RELEASE=/r/current"], None),
            rendering("spira-b-prod.service", &["SPIRA_RELEASE=/r/current/"], None),
            rendering("spira-c-prod.service", &["SPIRA_RELEASE=/r/aaa"], None),
        ];
        assert_eq!(
            units_off_current(&show, "r", "bbb", &|_| None),
            vec![("spira-c-prod.service".to_string(), "aaa".to_string())]
        );
    }

    #[test_id(t12q49h)]
    #[test]
    fn a_unit_rendering_current_is_stale_only_when_its_process_started_from_another_release() {
        let cur = ["SPIRA_RELEASE=/r/current"];
        let show = [
            rendering("spira-a-prod.service", &cur, Some(11)),
            rendering("spira-b-prod.service", &cur, Some(22)),
            rendering("spira-c-prod.service", &cur, None),
            rendering("spira-d-prod.service", &cur, Some(33)),
        ];
        let exe = |p: &str| {
            Some(Exe {
                shown: p.into(),
                image: p.into(),
            })
        };
        let running = |pid: u32| match pid {
            11 => exe("r/old/bin/x"),
            22 => exe("r/new/bin/x"),
            _ => None,
        };
        assert_eq!(
            units_off_current(&show, "r", "new", &running),
            vec![("spira-a-prod.service".to_string(), "old".to_string())]
        );
    }

    fn off_current_with(new_bytes: Option<&[u8]>) -> Vec<(String, String)> {
        let d = testkit::TempDir::new("wt-stale-bytes");
        for (r, bytes) in [("old", Some(&b"same"[..])), ("new", new_bytes)] {
            std::fs::create_dir_all(d.join(r).join("bin")).unwrap();
            if let Some(bytes) = bytes {
                std::fs::write(d.join(r).join("bin/x"), bytes).unwrap();
            }
        }
        let root = d.path().to_str().unwrap();
        let env = format!("SPIRA_RELEASE={root}/current");
        let show = [rendering("spira-a-prod.service", &[&env], Some(11))];
        units_off_current(&show, root, "new", &|_| {
            Some(Exe {
                shown: d.join("old/bin/x"),
                image: d.join("old/bin/x"),
            })
        })
    }

    /// `old/` is pruned: only the process's own image still holds its bytes.
    fn off_current_after_prune(running_bytes: &[u8]) -> Vec<(String, String)> {
        let d = testkit::TempDir::new("wt-stale-pruned");
        std::fs::create_dir_all(d.join("new/bin")).unwrap();
        std::fs::write(d.join("new/bin/x"), b"same").unwrap();
        std::fs::write(d.join("image"), running_bytes).unwrap();
        let root = d.path().to_str().unwrap();
        let env = format!("SPIRA_RELEASE={root}/current");
        let show = [rendering("spira-a-prod.service", &[&env], Some(11))];
        units_off_current(&show, root, "new", &|_| {
            Some(Exe {
                shown: format!("{root}/old/bin/x (deleted)").into(),
                image: d.join("image"),
            })
        })
    }

    #[test_id(tfn0uhv)]
    #[test]
    fn a_pruned_release_is_judged_by_the_bytes_the_process_still_runs() {
        assert_eq!(off_current_after_prune(b"same"), vec![]);
        assert_eq!(
            off_current_after_prune(b"other"),
            vec![("spira-a-prod.service".to_string(), "old".to_string())]
        );
    }

    #[test_id(td68zv9)]
    #[test]
    fn a_unit_on_an_older_release_whose_executable_current_ships_unchanged_is_not_stale() {
        assert_eq!(off_current_with(Some(b"same")), vec![]);
    }

    #[test_id(tcq48n2)]
    #[test]
    fn a_unit_whose_executable_differs_or_cannot_be_compared_is_stale() {
        let stale = vec![("spira-a-prod.service".to_string(), "old".to_string())];
        assert_eq!(off_current_with(Some(b"other")), stale, "different bytes");
        assert_eq!(off_current_with(None), stale, "no counterpart in current");
    }

    fn run(state: &str, inv: &str) -> Run {
        Run {
            active_state: state.into(),
            invocation: inv.into(),
            result: "exit-code".into(),
            exit: Some(Exit::Code(1)),
        }
    }

    #[test_id(tlukubf)]
    #[test]
    fn tally_counts_each_new_failed_invocation_once() {
        assert_eq!(tally(None, &run("failed", "i1")), Some(("i1".into(), 1)));
        assert_eq!(
            tally(Some(("i1", 1)), &run("failed", "i1")),
            Some(("i1".into(), 1)),
            "the same failed run seen twice is one run"
        );
        assert_eq!(
            tally(Some(("i1", 1)), &run("failed", "i2")),
            Some(("i2".into(), 2))
        );
    }

    #[test_id(t3yw681)]
    #[test]
    fn tally_survives_a_restart_in_flight_and_resets_on_success() {
        assert_eq!(
            tally(Some(("i1", 2)), &run("activating", "i2")),
            Some(("i1".into(), 2))
        );
        assert_eq!(tally(Some(("i1", 2)), &run("inactive", "i2")), None);
        assert_eq!(tally(Some(("i1", 2)), &run("active", "i2")), None);
    }

    #[test_id(tgq60lp)]
    #[test]
    fn tally_file_round_trips() {
        let mut m = BTreeMap::new();
        m.insert("u.service".to_string(), ("abc".to_string(), 3));
        assert_eq!(parse_tally(&render_tally(&m)), m);
    }

    #[test_id(ti3f63h)]
    #[test]
    fn df_and_psi_parse_the_real_shapes() {
        let psi = "some avg10=1.00 avg60=2.00 avg300=0.50 total=1\nfull avg10=0.00 avg60=12.34 avg300=1.00 total=1\n";
        assert_eq!(psi_full_avg60(psi), Some(12.34));
        assert_eq!(psi_full_avg60("some avg60=9.0\n"), None);
        let both = "some avg10=1.00 avg60=2.00 avg300=3.00 total=4\nfull avg10=5.00 avg60=6.00 avg300=52.50 total=7\n";
        assert_eq!(
            psi_full_avg300(both),
            Some(52.5),
            "the full line's avg300, not some's"
        );
        assert_eq!(psi_full_avg300("some avg300=9.0\n"), None);
        assert_eq!(psi_full_avg300("full avg10=1.0 avg60=2.0\n"), None);
    }

    #[test_id(t5sb3n8)]
    #[test]
    fn psi_some_avg300_reads_the_some_line() {
        let both = "some avg10=1.00 avg60=2.00 avg300=3.00 total=4\nfull avg10=5.00 avg60=6.00 avg300=52.50 total=7\n";
        assert_eq!(psi_some_avg300(both), Some(3.0));
        assert_eq!(psi_some_avg300("full avg300=9.0\n"), None);
    }

    fn cfg(dir: &Path) -> Cfg {
        Cfg {
            units: Arc::new(runtime::units::ScriptedUnits::new(Arc::new(
                runtime::ports::VirtualClock::new(0),
            ))),
            releases: Some(dir.join("releases").to_string_lossy().into_owned()),
            keep: 2,
            store_slack: 1,
            unit_glob: "spira-*-prod.service".into(),
            stale_release_secs: 3600,
            failed_runs: 3,
            oom_glob: "spira-*".into(),
            oom_hold_secs: 21600,
            tmp_path: system_paths::TMP.into(),
            tmp_floor_mib: 100,
            tmp_held_max_pct: 20,
            meminfo_path: dir.join("meminfo").to_string_lossy().into_owned(),
            disk_floor_pct: 15,
            disk_fill_hours: 6,
            disk_watch_paths: vec!["run-dir".into(), "nix-store".into(), "build-pool".into()],
            disk_state: dir.join("disk-fill.state"),
            psi_dir: dir.join("psi").to_string_lossy().into_owned(),
            psi_full_avg60: 10.0,
            psi_sustain_secs: 300,
            cgroups: runtime::usage::Roots {
                cgroup: dir.join("cg"),
                proc_dir: dir.join("proc"),
                sys: dir.join("sys"),
                run_dir: dir.to_path_buf(),
                bases: vec![dir.join("bases")],
                tmp: dir.join("tmp"),
            },
            io_state: dir.join("io-writers.state"),
        }
    }

    fn usage_held(held_mib: i64) -> impl Fn(&str) -> Option<crate::fsstat::Usage> {
        usage_on(true, held_mib)
    }

    fn usage_on(tmpfs: bool, held_mib: i64) -> impl Fn(&str) -> Option<crate::fsstat::Usage> {
        move |_| {
            Some(crate::fsstat::Usage {
                avail_mib: 4096 - held_mib,
                size_mib: 4096,
                used_pct: 0,
                tmpfs,
            })
        }
    }

    fn tmp_cfg(d: &Path) -> Cfg {
        let mut c = cfg(d);
        c.tmp_path = d.join("tmp").to_string_lossy().into_owned();
        std::fs::create_dir_all(&c.tmp_path).unwrap();
        std::fs::write(
            &c.meminfo_path,
            "MemTotal:  1024000 kB\nMemAvailable: 512000 kB\n",
        )
        .unwrap();
        c
    }

    const MIB: u64 = 1 << 20;
    const MANAGER: &str = "user.slice/user-1000.slice/user@1000.service";
    const GATE: &str = "spira-run-gate.worker-0_2fgate_2f1.service";
    const BUILDER: &str = "spira-run-sentinel_2dcall-builder_2d1762500000000_2d0.service";
    const SESSION: &str = "tmux-spawn-abc.scope";
    const OTHER: &str = "backup.service";

    struct Host {
        d: testkit::TempDir,
        c: Cfg,
        carry: std::cell::RefCell<crate::io_writers::Carry>,
    }

    impl Host {
        fn new(name: &str) -> Host {
            let d = testkit::TempDir::new(name);
            let mut c = tmp_cfg(&d);
            c.tmp_path = d.join("absent").to_string_lossy().into_owned();
            std::fs::create_dir_all(&c.psi_dir).unwrap();
            std::fs::create_dir_all(c.cgroups.proc_dir.join("self")).unwrap();
            std::fs::write(
                c.cgroups.proc_dir.join("self/cgroup"),
                format!("0::/{MANAGER}/app.slice/spira-runtime-prod.service\n"),
            )
            .unwrap();
            let h = Host {
                d,
                c,
                carry: Default::default(),
            };
            h.io_full(28.7);
            h
        }

        fn io_full(&self, avg60: f64) {
            std::fs::write(
                Path::new(&self.c.psi_dir).join("io"),
                format!("full avg10=0.00 avg60={avg60} avg300=0.00 total=1\n"),
            )
            .unwrap();
        }

        /// A unit running `comms`, having written `mib` over its life.
        fn unit(&self, name: &str, comms: &[&str], mib: u64) {
            let dir = self
                .c
                .cgroups
                .cgroup
                .join(MANAGER)
                .join("app.slice")
                .join(name);
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(
                dir.join("io.stat"),
                format!("8:32 rbytes=0 wbytes={} rios=0 wios=1\n", mib * MIB),
            )
            .unwrap();
            let mut pids = String::new();
            for (i, comm) in comms.iter().enumerate() {
                let pid = format!("{}{i}", name.bytes().map(u32::from).sum::<u32>());
                std::fs::create_dir_all(self.c.cgroups.proc_dir.join(&pid)).unwrap();
                std::fs::write(
                    self.c.cgroups.proc_dir.join(&pid).join("comm"),
                    format!("{comm}\n"),
                )
                .unwrap();
                pids.push_str(&format!("{pid}\n"));
            }
            std::fs::write(dir.join("cgroup.procs"), pids).unwrap();
        }

        fn wrote(&self, mib: u64) {
            self.wrote_bytes(mib * MIB);
        }

        fn wrote_bytes(&self, bytes: u64) {
            std::fs::create_dir_all(&self.c.cgroups.cgroup).unwrap();
            std::fs::write(
                self.c.cgroups.cgroup.join("io.stat"),
                format!("8:32 rbytes=0 wbytes={bytes} rios=0 wios=1\n"),
            )
            .unwrap();
        }

        fn unit_bytes(&self, name: &str, comms: &[&str], bytes: u64) {
            self.unit(name, comms, 0);
            std::fs::write(
                self.c
                    .cgroups
                    .cgroup
                    .join(MANAGER)
                    .join("app.slice")
                    .join(name)
                    .join("io.stat"),
                format!("8:32 rbytes=0 wbytes={bytes} rios=0 wios=1\n"),
            )
            .unwrap();
        }

        fn pass(&self, now: i64) -> Vec<String> {
            keys(pressure_with(
                &self.c,
                now,
                &mut self.carry.borrow_mut(),
                &|_| None,
                &|_| false,
            ))
        }
    }

    #[test_id(tpdf9n3)]
    #[test]
    fn io_pressure_from_progressing_build_gate_and_landing_writers_does_not_stand() {
        let round = format!(
            "{}.scope",
            runtime::units::round_scope_unit("spira", "spira-A", "7-1")
        );
        let quota = format!("{}.scope", runtime::units::gate_quota_scope_unit(4242));
        for (unit, comms) in [
            (GATE, &["git"][..]),
            ("spira-run-sentinel_2dpass-landing.service", &["git"][..]),
            (
                "spira-run-batcher.local-spira.49b8ff96a071.certify1.service",
                &["bash"][..],
            ),
            ("spira-sccache-server.service", &["sccache"][..]),
            (round.as_str(), &["git"][..]),
            (quota.as_str(), &["git"][..]),
            (BUILDER, &["claude", "cargo"][..]),
            (SESSION, &["rustc"][..]),
            ("run-p13533-i29036.scope", &["rust-lld"][..]),
        ] {
            let h = Host::new("wt-io-explained");
            h.unit(unit, comms, 1000);
            h.wrote(5000);
            h.pass(1000);
            h.unit(unit, comms, 1900);
            h.wrote(6000);
            assert!(
                h.pass(1060).is_empty(),
                "{unit} wrote 900 of the host's 1000 MiB"
            );
        }
    }

    #[test_id(t2xoeca)]
    #[test]
    fn io_pressure_stands_when_no_progressing_build_writers_carry_the_host_writes() {
        let case = |label: &str, unit: &str, comms: &[&str], unit_after: u64, host_after: u64| {
            let h = Host::new("wt-io-unexplained");
            h.unit(unit, comms, 1000);
            h.wrote(5000);
            assert_eq!(
                h.pass(1000),
                ["psi-io"],
                "{label}: no earlier pass, so nothing explains it"
            );
            h.unit(unit, comms, unit_after);
            h.wrote(host_after);
            assert_eq!(h.pass(1060), ["psi-io"], "{label}");
        };
        case(
            "builds that stopped writing",
            GATE,
            &["cargo", "rust-lld"],
            1000,
            5000,
        );
        case(
            "builds that stopped while another writes",
            GATE,
            &["cargo"],
            1000,
            6000,
        );
        case(
            "another writer carries the host",
            GATE,
            &["cargo"],
            1100,
            7000,
        );
        case("a unit that is no build", OTHER, &["rsync"], 1900, 6000);
        case(
            "a dwarf that builds nothing",
            BUILDER,
            &["claude", "grep"],
            1900,
            6000,
        );
        let h = Host::new("wt-io-trickle");
        h.unit_bytes(GATE, &["cargo"], 1000);
        h.wrote_bytes(5000);
        h.pass(1000);
        h.unit_bytes(GATE, &["cargo"], 1000 + MIB - 1);
        h.wrote_bytes(5000 + MIB);
        assert_eq!(
            h.pass(1060),
            ["psi-io"],
            "most of the host's writes, but less than progress"
        );
        let h = Host::new("wt-io-blind");
        h.unit(GATE, &["cargo"], 1000);
        h.pass(1000);
        h.unit(GATE, &["cargo"], 1900);
        assert_eq!(
            h.pass(1060),
            ["psi-io"],
            "the host's own counter cannot be read"
        );
    }

    #[test_id(tuc4rxe)]
    #[test]
    fn a_unit_born_since_the_last_pass_counts_whole_and_an_old_one_only_what_it_added() {
        let h = Host::new("wt-io-born");
        h.unit(SESSION, &["bash"], 50_000);
        h.wrote(60_000);
        h.pass(1000);
        h.unit(SESSION, &["cargo"], 50_010);
        h.wrote(61_000);
        assert_eq!(
            h.pass(1060),
            ["psi-io"],
            "the session's earlier writes are not this interval's"
        );
        h.unit(GATE, &["cargo"], 900);
        h.wrote(62_000);
        assert!(h.pass(1120).is_empty());
    }

    #[test_id(te1syq1)]
    #[test]
    fn a_baseline_older_than_the_sustain_window_explains_nothing() {
        let h = Host::new("wt-io-stale");
        h.unit(GATE, &["cargo"], 1000);
        h.wrote(5000);
        h.pass(1000);
        h.unit(GATE, &["cargo"], 1900);
        h.wrote(6000);
        assert_eq!(h.pass(1301), ["psi-io"]);
    }

    #[test_id(txwu8xr)]
    #[test]
    fn a_counter_that_reset_under_a_reused_unit_name_counts_what_the_new_run_wrote() {
        let h = Host::new("wt-io-reset");
        h.unit("spira-run-sentinel_2dpass-landing.service", &["git"], 5000);
        h.wrote(9000);
        h.pass(1000);
        h.unit("spira-run-sentinel_2dpass-landing.service", &["git"], 900);
        h.wrote(10_000);
        assert!(h.pass(1060).is_empty());
    }

    #[test_id(tgwd029)]
    #[test]
    fn an_explained_pass_leaves_a_filed_incident_open_and_the_stall_ending_clears_it() {
        let h = Host::new("wt-io-filed");
        let lc =
            crate::lc::scripted::scripted_by(&[("content ref", 0, "[]"), ("list --ids", 0, "[]")])
                .1;
        let alarm = |_: &crate::incident::Finding| crate::incident::AlarmOutcome::Noted;
        let cleared = std::cell::Cell::new(0);
        let clear = |_: &Path, _: &str| {
            cleared.set(cleared.get() + 1);
            true
        };
        let ctx = crate::conditions::Ctx {
            alarm: &alarm,
            clear: &clear,
            ..crate::conditions::Ctx::new(h.d.path(), "db", "spira", &lc, "bin", 5)
        };
        let pass = |now| {
            crate::conditions::reconcile(
                now,
                &ctx,
                "pressure",
                pressure_with(&h.c, now, &mut h.carry.borrow_mut(), &|_| None, &|_| false),
            )
        };
        let filed = h.d.join("conditions/filed/pressure/psi-io");
        h.unit(GATE, &["cargo"], 1000);
        h.wrote(5000);
        pass(0);
        pass(300);
        assert!(filed.exists(), "a stall nothing explains is filed");
        h.unit(GATE, &["cargo"], 1900);
        h.wrote(6000);
        pass(360);
        assert_eq!(
            (cleared.get(), filed.exists()),
            (0, true),
            "the pressure still stands, so nothing is resolved"
        );
        h.io_full(0.0);
        pass(420);
        assert_eq!((cleared.get(), filed.exists()), (1, false));
    }

    #[test_id(t6006r6)]
    #[test]
    fn a_restart_onto_an_old_io_seed_files_nothing_while_builds_still_explain_the_stall() {
        let h = Host::new("wt-io-old-seed");
        let lc = crate::lc::scripted::scripted(0, "[]").1;
        let raised = std::cell::Cell::new(0);
        let alarm = |_: &crate::incident::Finding| {
            raised.set(raised.get() + 1);
            crate::incident::AlarmOutcome::Noted
        };
        let ctx = crate::conditions::Ctx {
            alarm: &alarm,
            ..crate::conditions::Ctx::new(h.d.path(), "db", "spira", &lc, "bin", 5)
        };
        let pass = |minute: i64| {
            h.unit(GATE, &["cargo"], 1000 + 900 * minute as u64);
            h.wrote(5000 + 1000 * minute as u64);
            let reading = pressure_with(
                &h.c,
                minute * 60,
                &mut h.carry.borrow_mut(),
                &|_| None,
                &|_| false,
            );
            let standing = matches!(&reading, Reading::Standing(s) if !s.is_empty());
            crate::conditions::reconcile(minute * 60, &ctx, "pressure", reading);
            standing
        };
        for minute in 0..=10 {
            pass(minute);
        }
        h.carry.take();
        let after: Vec<bool> = (11..=20).map(pass).collect();
        assert_eq!(
            after,
            [[true].as_slice(), &[false; 9]].concat(),
            "only the first pass after the restart goes unexplained"
        );
        assert_eq!(raised.get(), 0);
        assert!(!h.d.join("conditions/pending/pressure/psi-io").exists());
    }

    #[test_id(tv8jpna)]
    #[test]
    fn progressing_builds_do_not_explain_memory_pressure() {
        let h = Host::new("wt-io-memory");
        std::fs::write(
            Path::new(&h.c.psi_dir).join("memory"),
            "full avg10=0.00 avg60=40.00 avg300=0.00 total=1\n",
        )
        .unwrap();
        h.unit(GATE, &["cargo"], 1000);
        h.wrote(5000);
        h.pass(1000);
        h.unit(GATE, &["cargo"], 1900);
        h.wrote(6000);
        assert_eq!(h.pass(1060), ["psi-memory"]);
    }

    #[test_id(t0xarde)]
    #[test]
    fn a_build_storm_files_no_incident_until_its_writers_stall_for_the_sustain_window() {
        let h = Host::new("wt-io-reconcile");
        let lc = crate::lc::scripted::scripted(0, "[]").1;
        let raised = std::cell::RefCell::new(Vec::new());
        let at = std::cell::Cell::new(0);
        let alarm = |f: &crate::incident::Finding| {
            raised
                .borrow_mut()
                .push((at.get(), f.reference.clone().unwrap_or_default()));
            crate::incident::AlarmOutcome::Noted
        };
        let ctx = crate::conditions::Ctx {
            alarm: &alarm,
            ..crate::conditions::Ctx::new(h.d.path(), "db", "spira", &lc, "bin", 5)
        };
        let mut written = 1000;
        for minute in 0..=20 {
            if minute <= 10 {
                written += 900;
            }
            h.unit(GATE, &["cargo"], written);
            h.wrote(written + 4000);
            at.set(minute * 60);
            crate::conditions::reconcile(
                minute * 60,
                &ctx,
                "pressure",
                pressure_with(
                    &h.c,
                    minute * 60,
                    &mut h.carry.borrow_mut(),
                    &|_| None,
                    &|_| false,
                ),
            );
        }
        assert_eq!(
            raised.borrow().first(),
            Some(&(960, "incident:pressure-psi-io".to_string())),
            "stalled from minute 11, filed 300s later"
        );
    }

    #[test_id(tnbxom7)]
    #[test]
    fn tmp_held_pages_above_the_share_of_memory_and_not_below() {
        let d = testkit::TempDir::new("wt-tmp-held");
        let c = tmp_cfg(&d);
        let none = |_: u32| false;
        let at = |mib| {
            keys(pressure_with(
                &c,
                0,
                &mut Default::default(),
                &usage_held(mib),
                &none,
            ))
        };
        assert!(at(150).is_empty());
        assert!(at(200).is_empty(), "exactly the share is not over it");
        assert_eq!(at(250), vec!["tmp-held"]);
        std::fs::create_dir_all(Path::new(&c.tmp_path).join("repo-check-4242-1")).unwrap();
        let s = standing(pressure_with(
            &c,
            0,
            &mut Default::default(),
            &usage_held(250),
            &none,
        ));
        assert!(
            s[0].body.contains("- repo-check:") && s[0].body.contains("0 live / 1 dead"),
            "{}",
            s[0].body
        );
        assert!(
            s[0].title.starts_with("TMPFS HOLDS RAM:")
                && s[0].title.contains("250 MiB, 25% of 1000 MiB"),
            "{}",
            s[0].title
        );
    }

    #[test_id(tw9d8ty)]
    #[test]
    fn space_used_on_a_filesystem_that_is_not_a_tmpfs_is_not_held_memory() {
        let d = testkit::TempDir::new("wt-tmp-held-disk");
        let c = tmp_cfg(&d);
        let at = |mib| {
            keys(pressure_with(
                &c,
                0,
                &mut Default::default(),
                &usage_on(false, mib),
                &|_| false,
            ))
        };
        assert!(at(3000).is_empty());
        assert_eq!(at(4000), vec!["tmp-free"], "low space still stands on disk");
    }

    #[test_id(tuf3tsz)]
    #[test]
    fn tmp_held_stays_silent_when_memory_cannot_be_read() {
        let d = testkit::TempDir::new("wt-tmp-held-nomem");
        let mut c = tmp_cfg(&d);
        c.meminfo_path = d.join("absent").to_string_lossy().into_owned();
        assert!(keys(pressure_with(
            &c,
            0,
            &mut Default::default(),
            &usage_held(3000),
            &|_| false
        ))
        .is_empty());
    }

    #[test_id(t57tp57)]
    #[test]
    fn tmp_entries_group_by_owner_class_and_mark_pid_state() {
        let e = |n: &str| TmpEntry {
            name: n.into(),
            mib: 10,
            age_secs: 5,
            unreadable: 0,
        };
        let entries = [
            e("tmp.aaaaaaaaaa"),
            e("tmp.bbbbbbbbbb"),
            e(".tmpXyZ123"),
            e("repo-check-4242-1"),
            e("base-dk-target"),
        ];
        let classes = group_tmp(&entries, &|_| false);
        assert_eq!(classes.len(), 4);
        let by = |n: &str| {
            classes
                .iter()
                .find(|c| c.name == n)
                .unwrap_or_else(|| panic!("no class {n}"))
        };
        assert_eq!(by("tmp.*").count, 2);
        assert_eq!((by("repo-check").dead, by("repo-check").live), (1, 0));
        assert_eq!(by("base-dk-target").count, 1);
        let live = group_tmp(&entries, &|p| p == 4242);
        assert_eq!(
            live.iter().find(|c| c.name == "repo-check").unwrap().live,
            1
        );
    }

    #[test_id(tuim7zd)]
    #[test]
    fn tmp_scan_counts_a_symlink_as_unreadable_and_sizes_a_directory() {
        let d = testkit::TempDir::new("wt-tmp-scan");
        let c = tmp_cfg(&d);
        let root = Path::new(&c.tmp_path);
        std::fs::create_dir_all(root.join("tmp.abcdefghij")).unwrap();
        std::fs::write(root.join("tmp.abcdefghij/f"), vec![1u8; 3 << 20]).unwrap();
        std::os::unix::fs::symlink("/", root.join("link")).unwrap();
        let got = scan_tmp(&c.tmp_path, wall_now());
        let dir = got.iter().find(|e| e.name == "tmp.abcdefghij").unwrap();
        assert!(dir.mib >= 3);
        assert_eq!(got.iter().find(|e| e.name == "link").unwrap().unreadable, 1);
        let body = render_tmp_classes(&c.tmp_path, &group_tmp(&got, &|_| false));
        assert!(
            body.contains("- tmp.*:") && body.contains("1 unreadable"),
            "{body}"
        );
    }

    fn standing(r: Reading) -> Vec<Cond> {
        match r {
            Reading::Standing(c) | Reading::Holding { standing: c, .. } => c,
            Reading::Unknown => panic!("probe read as unknown"),
        }
    }

    #[test_id(t1tjdfk)]
    #[test]
    fn release_store_crosses_only_past_keep_plus_slack() {
        let d = testkit::TempDir::new("wt-store");
        let c = cfg(&d);
        for i in 0..3 {
            std::fs::create_dir_all(d.join(format!("releases/{:040x}", i))).unwrap();
        }
        std::fs::create_dir_all(d.join("releases/not-a-sha")).unwrap();
        assert!(
            standing(release_store(&c)).is_empty(),
            "3 trees is keep 2 + slack 1"
        );
        std::fs::create_dir_all(d.join(format!("releases/{:040x}", 9))).unwrap();
        let s = standing(release_store(&c));
        assert_eq!(s.len(), 1);
        assert!(s[0].title.contains("4 trees"));
    }

    #[test_id(t8s6nlu)]
    #[test]
    fn release_store_is_unknown_when_the_directory_cannot_be_read() {
        let d = testkit::TempDir::new("wt-store-missing");
        assert!(matches!(release_store(&cfg(&d)), Reading::Unknown));
    }

    #[test_id(tpfnkuo)]
    #[test]
    fn cold_overlap_stands_only_with_two_cold_builds_and_io_pressure() {
        let d = testkit::TempDir::new("wt-cold");
        let c = cfg(&d);
        let keys = |io, held| {
            standing(cold_overlap_reading(io, held, &c))
                .into_iter()
                .map(|c| c.key)
                .collect::<Vec<_>>()
        };
        assert_eq!(keys(Some(91.0), Some(2)), vec!["cold-overlap"]);
        assert!(keys(Some(91.0), Some(1)).is_empty());
        assert!(keys(Some(1.0), Some(3)).is_empty());
        assert!(matches!(
            cold_overlap_reading(None, Some(2), &c),
            Reading::Unknown
        ));
    }

    fn fs(dev: u64, avail_gib: i64, used_pct: i64) -> Option<FsReading> {
        Some(FsReading {
            dev,
            avail_mib: avail_gib * 1024,
            size_mib: 540 * 1024,
            used_pct,
        })
    }

    fn keys(r: Reading) -> Vec<String> {
        standing(r).into_iter().map(|c| c.key).collect()
    }

    #[test_id(tqsxorv)]
    #[test]
    fn disk_room_pages_a_filesystem_at_95_percent_used() {
        let d = testkit::TempDir::new("wt-disk-full");
        let c = cfg(&d);
        let read = |p: &str| {
            if p == "run-dir" {
                fs(1, 28, 95)
            } else {
                fs(2, 400, 20)
            }
        };
        let s = standing(disk_room(&c, 1_000, &mut DiskCarry::default(), &read));
        assert_eq!(s.len(), 1);
        assert_eq!(s[0].key, "disk-free-run-dir");
        assert!(s[0].title.contains("5% free"), "{}", s[0].title);
    }

    #[test_id(tjupigb)]
    #[test]
    fn disk_room_pages_a_fill_rate_that_empties_the_disk_inside_the_bound() {
        let d = testkit::TempDir::new("wt-disk-rate");
        let c = cfg(&d);
        let t0 = 1_000_000;
        let mut carry = DiskCarry::default();
        assert!(
            keys(disk_room(&c, t0, &mut carry, &|_| fs(1, 192, 64))).is_empty(),
            "the first sample spans no window"
        );
        let five_hours = t0 + 6 * 3600;
        let s = standing(disk_room(&c, five_hours, &mut carry, &|_| {
            fs(1, 29, 95 - 10)
        }));
        assert_eq!(
            s.iter().map(|c| c.key.as_str()).collect::<Vec<_>>(),
            vec!["disk-fill-run-dir"]
        );
        assert!(s[0].title.contains("FILLING"), "{}", s[0].title);
    }

    #[test_id(t88ps7z)]
    #[test]
    fn a_cleanup_inside_the_window_does_not_read_as_a_fill() {
        let h = 3600;
        let samples = [(0, 20 * 1024), (h, 200 * 1024), (2 * h, 150 * 1024)];
        assert_eq!(
            secs_to_empty(&samples, 3 * h, 100 * 1024, 3 * h, 1024),
            None,
            "the window recovered"
        );
        assert_eq!(
            secs_to_empty(&[(0, 50), (h, 90)], 2 * h, 100, 2 * h, 1),
            None,
            "a disk gaining space is not filling"
        );
    }

    #[test_id(tnejwh1)]
    #[test]
    fn a_window_the_samples_do_not_span_is_not_a_fill() {
        assert_eq!(secs_to_empty(&[(0, 200)], 3600, 100, 6 * 3600, 1), None);
        assert_eq!(
            secs_to_empty(&[(0, 200)], 6 * 3600, 100, 6 * 3600, 1),
            Some(6 * 3600)
        );
    }

    #[test_id(th11hxh)]
    #[test]
    fn a_rise_within_the_noise_does_not_hide_a_fill() {
        assert_eq!(
            secs_to_empty(
                &[(0, 200), (3600, 150), (7200, 151)],
                7200 + 3600,
                100,
                7200 + 3600,
                2
            ),
            Some(3600 * 3 / 2 * 2)
        );
    }

    /// Feeds every `(time, MiB free)` point through `disk_room`, one pass each, and returns what stands on the last.
    fn replay(c: &Cfg, series: &[(i64, i64)]) -> Vec<Cond> {
        let mut carry = DiskCarry::default();
        let pass = |&(t, avail_mib): &(i64, i64)| {
            standing(disk_room(c, t, &mut carry, &|_| {
                Some(FsReading {
                    dev: 1,
                    avail_mib,
                    size_mib: 540 * 1024,
                    used_pct: 50,
                })
            }))
        };
        series
            .iter()
            .map(pass)
            .fold(Vec::new(), |_, standing| standing)
    }

    #[test_id(thmks8d)]
    #[test]
    fn a_pool_that_frees_and_refills_flat_on_average_is_not_filling() {
        let d = testkit::TempDir::new("wt-disk-sawtooth");
        // Trough to trough over 6h: 10 min rising 135 to 140 GiB, 10 min falling back.
        let series: Vec<(i64, i64)> = (0..=360)
            .map(|m: i64| (m * 60, 135 * 1024 + (10 - (m % 20 - 10).abs()) * 512))
            .collect();
        let (&(now, avail), samples) = series.split_last().unwrap();
        assert_eq!(avail, 135 * 1024, "the series ends on a trough");
        assert_eq!(
            samples[samples.len() - 10],
            (now - 600, 140 * 1024),
            "right after a fall"
        );
        assert_eq!(secs_to_empty(samples, now, avail, 6 * 3600, 0), None);
        let keys: Vec<String> = replay(&cfg(&d), &series)
            .into_iter()
            .map(|c| c.key)
            .collect();
        assert!(
            !keys.iter().any(|k| k.starts_with("disk-fill-")),
            "{keys:?}"
        );
    }

    #[test_id(th01905)]
    #[test]
    fn the_incident_sawtooth_with_its_net_loss_is_not_a_fill() {
        let g = |gib: i64| gib * 1024;
        let h = 3600;
        let samples = [
            (0, g(200)),
            (h, g(128)),
            (2 * h, g(124)),
            (3 * h, g(148)),
            (4 * h, g(169)),
            (5 * h, g(163)),
        ];
        assert_eq!(secs_to_empty(&samples, 6 * h, g(156), 6 * h, g(5)), None);
    }

    #[test_id(t0xorqp)]
    #[test]
    fn a_rise_past_one_percent_of_the_filesystem_clears_a_fill_and_a_smaller_one_does_not() {
        let d = testkit::TempDir::new("wt-disk-rise");
        let gib = |m: i64, rise: i64| 1024 * (90 - m / 6 + if m >= 180 { rise } else { 0 });
        let fires = |rise: i64| {
            let series: Vec<(i64, i64)> = (0..=360).map(|m| (m * 60, gib(m, rise))).collect();
            replay(&cfg(&d), &series)
                .iter()
                .any(|c| c.key.starts_with("disk-fill-"))
        };
        assert!(fires(3), "a 3 GiB recovery on a 540 GiB disk is noise");
        assert!(!fires(10), "a 10 GiB recovery is an eviction");
    }

    #[test_id(tm0ro39)]
    #[test]
    fn a_steady_decline_pages_with_the_hours_the_trend_leaves() {
        let d = testkit::TempDir::new("wt-disk-decline");
        // 10 GiB/h from 90 GiB for the whole 6h window, to the nearest MiB.
        let series: Vec<(i64, i64)> = (0..=360)
            .map(|m: i64| (m * 60, 90 * 1024 - (m * 10 * 1024 + 30) / 60))
            .collect();
        let (&(now, avail), samples) = series.split_last().unwrap();
        assert_eq!(avail, 30 * 1024);
        assert_eq!(
            secs_to_empty(samples, now, avail, 6 * 3600, 0).map(|s| s / 3600),
            Some(3)
        );
        let s = replay(&cfg(&d), &series);
        assert_eq!(
            s.iter().map(|c| c.key.as_str()).collect::<Vec<_>>(),
            vec!["disk-fill-run-dir"]
        );
        assert!(
            s[0].title.contains("about 3h at its 6h loss"),
            "{}",
            s[0].title
        );
        assert!(s[0].body.contains("10.0 GiB/h"), "{}", s[0].body);
    }

    #[test_id(tsfoypz)]
    #[test]
    fn disk_room_is_quiet_when_the_fill_rate_outlasts_the_bound() {
        let d = testkit::TempDir::new("wt-disk-slow");
        let c = cfg(&d);
        let t0 = 1_000_000;
        let mut carry = DiskCarry::default();
        disk_room(&c, t0, &mut carry, &|_| fs(1, 200, 60));
        assert!(keys(disk_room(&c, t0 + 5 * 3600, &mut carry, &|_| fs(
            1, 190, 62
        )))
        .is_empty());
    }

    #[test_id(t5x8evx)]
    #[test]
    fn disk_room_reads_a_shared_filesystem_once_and_every_distinct_one() {
        let d = testkit::TempDir::new("wt-disk-dev");
        let c = cfg(&d);
        let read = |p: &str| match p {
            "run-dir" | "nix-store" => fs(1, 10, 98),
            _ => fs(2, 10, 98),
        };
        assert_eq!(
            keys(disk_room(&c, 1_000, &mut DiskCarry::default(), &read)),
            vec!["disk-free-run-dir", "disk-free-build-pool"]
        );
    }

    #[test_id(tmkxny2)]
    #[test]
    fn a_hand_build_root_on_its_own_disk_pages_at_the_floor_and_names_it() {
        let d = testkit::TempDir::new("wt-disk-hand");
        let mut c = cfg(&d);
        c.disk_watch_paths = watch_paths(Path::new("run-dir"), "", "", "srv/scratch", "");
        let read = |p: &str| {
            if p == "srv/scratch" {
                fs(3, 6, 99)
            } else {
                fs(1, 400, 20)
            }
        };
        let s = standing(disk_room(&c, 1_000, &mut DiskCarry::default(), &read));
        assert_eq!(s.len(), 1, "{s:?}");
        assert_eq!(s[0].key, "disk-free-srv_scratch");
        assert!(
            s[0].title.contains("srv/scratch") && s[0].title.contains("1% free"),
            "{}",
            s[0].title
        );
    }

    #[test_id(t787ivk)]
    #[test]
    fn the_store_data_directory_on_its_own_disk_pages_at_the_floor_and_names_it() {
        let d = testkit::TempDir::new("wt-disk-store");
        let mut c = cfg(&d);
        c.disk_watch_paths = watch_paths(Path::new("run-dir"), "", "", "", "srv/spira-dolt");
        let read = |p: &str| {
            if p == "srv/spira-dolt" {
                fs(3, 6, 99)
            } else {
                fs(1, 400, 20)
            }
        };
        let s = standing(disk_room(&c, 1_000, &mut DiskCarry::default(), &read));
        assert_eq!(s.len(), 1, "{s:?}");
        assert_eq!(s[0].key, "disk-free-srv_spira-dolt");
        assert!(s[0].title.contains("srv/spira-dolt"), "{}", s[0].title);
    }

    #[test_id(tntnmy9)]
    #[test]
    fn an_unmanaged_store_with_no_data_directory_adds_no_watched_path() {
        assert_eq!(watch_paths(Path::new("r"), "", "", "", ""), ["/", "r"]);
    }

    #[test_id(tzk3rip)]
    #[test]
    fn watch_paths_always_name_root_run_build_pool_hand_roots_and_store_data_before_the_extras() {
        assert_eq!(
            watch_paths(Path::new("r"), "nix/store x", "b c", "h i", "s/data"),
            ["/", "r", "b", "c", "h", "i", "s/data", "nix/store", "x"]
        );
    }

    #[test_id(tjrtv0m)]
    #[test]
    fn disk_room_is_unknown_when_nothing_reads() {
        let d = testkit::TempDir::new("wt-disk-unk");
        assert!(matches!(
            disk_room(&cfg(&d), 1, &mut DiskCarry::default(), &|_| None),
            Reading::Unknown
        ));
    }

    /// The file's mtime pinned to a stamp of the test's own, so any later write shows.
    fn pinned(path: &Path) -> (Vec<u8>, std::time::SystemTime) {
        let past = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000);
        std::fs::OpenOptions::new()
            .write(true)
            .open(path)
            .unwrap()
            .set_modified(past)
            .unwrap();
        (std::fs::read(path).unwrap(), past)
    }

    fn untouched(path: &Path, (bytes, mtime): &(Vec<u8>, std::time::SystemTime)) {
        assert_eq!(&std::fs::read(path).unwrap(), bytes, "{}", path.display());
        assert_eq!(
            std::fs::metadata(path).unwrap().modified().unwrap(),
            *mtime,
            "{} was rewritten",
            path.display()
        );
    }

    fn scripted_units(c: &mut Cfg, details: Vec<UnitDetail>) {
        let units =
            runtime::units::ScriptedUnits::new(Arc::new(runtime::ports::VirtualClock::new(0)));
        details.into_iter().for_each(|d| units.install_detail(d));
        c.units = Arc::new(units);
    }

    #[test_id(t28qn9m)]
    #[test]
    fn an_unchanged_failed_run_tally_is_not_rewritten() {
        let d = testkit::TempDir::new("wt-idle-tally");
        let c = cfg(&d);
        let path = d.join("conditions/failed-runs.tally");
        failing_units(&c, d.path());
        let before = pinned(&path);
        failing_units(&c, d.path());
        untouched(&path, &before);
    }

    #[test_id(tcd9isu)]
    #[test]
    fn an_unchanged_oom_state_is_not_rewritten() {
        let d = testkit::TempDir::new("wt-idle-oom");
        let mut c = cfg(&d);
        scripted_units(&mut c, vec![restarted("spira-a.service", 4, "success")]);
        let path = d.join("conditions/oom-restarts.state");
        oom_restarts(&c, 100, d.path());
        let before = pinned(&path);
        oom_restarts(&c, 160, d.path());
        untouched(&path, &before);
    }

    #[test_id(tkiqgjl)]
    #[test]
    fn a_rising_restart_count_with_an_oom_kill_raises_and_is_held_across_a_restart() {
        let d = testkit::TempDir::new("wt-oom-rising");
        let mut c = cfg(&d);
        scripted_units(&mut c, vec![restarted("spira-hog.service", 2, "success")]);
        assert!(standing(oom_restarts(&c, 100, d.path())).is_empty());
        scripted_units(&mut c, vec![restarted("spira-hog.service", 3, "oom-kill")]);
        assert_eq!(
            standing(oom_restarts(&c, 160, d.path()))[0].reference,
            "incident:oom-killed-spira-hog.service"
        );
        scripted_units(&mut c, vec![restarted("spira-hog.service", 4, "success")]);
        assert_eq!(
            standing(oom_restarts(&c, 220, d.path()))[0].reference,
            "incident:oom-killed-spira-hog.service"
        );
    }

    #[test_id(tau1ivy)]
    #[test]
    fn the_disk_seed_is_not_rewritten_by_a_pass_within_the_hour() {
        let d = testkit::TempDir::new("wt-idle-disk");
        let c = cfg(&d);
        let mut carry = DiskCarry::default();
        let read = |_: &str| fs(1, 200, 60);
        disk_room(&c, 10_000, &mut carry, &read);
        let before = pinned(&c.disk_state);
        disk_room(&c, 10_060, &mut carry, &read);
        disk_room(&c, 10_000 + DISK_SEED_SECS - 1, &mut carry, &read);
        untouched(&c.disk_state, &before);
        disk_room(&c, 10_000 + DISK_SEED_SECS, &mut carry, &read);
        assert_eq!(
            load_samples(&c.disk_state)[&1].len(),
            4,
            "the hourly write holds every pass since"
        );
    }

    #[test_id(trpi6u0)]
    #[test]
    fn a_restart_carries_the_fill_window_on_from_the_seed_file_and_does_not_rewrite_it_early() {
        let d = testkit::TempDir::new("wt-disk-restart");
        let c = cfg(&d);
        let t0 = 1_000_000;
        let window = 6 * 3600;
        std::fs::write(
            &c.disk_state,
            format!(
                "1 {t0} {}\n1 {} {}\n",
                50 * 1024,
                t0 + window - 1800,
                25 * 1024
            ),
        )
        .unwrap();
        let before = pinned(&c.disk_state);
        let s = standing(disk_room(
            &c,
            t0 + window,
            &mut DiskCarry::default(),
            &|_| fs(1, 20, 50),
        ));
        assert_eq!(
            s.iter().map(|c| c.key.as_str()).collect::<Vec<_>>(),
            ["disk-fill-run-dir"]
        );
        untouched(&c.disk_state, &before);
    }

    #[test_id(tllce1p)]
    #[test]
    fn an_unmoved_rowless_sweep_is_not_rewritten_and_a_restart_still_carries_the_flagged_bead() {
        let d = testkit::TempDir::new("wt-idle-rowless");
        let path = d.join("rowless.state");
        let sweep = |carry: &mut RowlessCarry, now: i64| {
            let (_, lc) = crate::lc::scripted::scripted_by(&[
                ("plan watermark", 0, r#"{"watermark":7}"#),
                ("content list", 0, r#"[{"id":"sp-m"}]"#),
                ("list", 0, "[]"),
            ]);
            let cfg = RowlessCfg {
                lc,
                cap: 5,
                sustain_secs: 0,
                state: path.clone(),
                full_secs: 3600,
            };
            standing(rowless_beads(&cfg, now, carry))
        };
        let mut carry = RowlessCarry::default();
        let now = 1_700_000_000;
        sweep(&mut carry, now);
        let before = pinned(&path);
        sweep(&mut carry, now + 120);
        sweep(&mut carry, now + 240);
        untouched(&path, &before);
        assert!(sweep(&mut RowlessCarry::default(), now + 360)[0]
            .body
            .contains("sp-m"));
        untouched(&path, &before);
    }

    #[test_id(tnah43g)]
    #[test]
    fn an_unchanged_content_drift_read_is_not_rewritten() {
        let d = testkit::TempDir::new("wt-idle-drift");
        let path = d.join("content-drift.state");
        let pass = || {
            let lc = crate::lc::scripted::scripted(
                0,
                "through-seq: 42\nreconcile-content: 0 would close\n",
            )
            .1;
            assert!(matches!(
                content_drift(&ContentDriftCfg {
                    lc,
                    slack: 1,
                    sustain_secs: 0,
                    state: path.clone()
                }),
                Reading::Standing(_)
            ));
        };
        pass();
        let before = pinned(&path);
        pass();
        untouched(&path, &before);
    }
}
