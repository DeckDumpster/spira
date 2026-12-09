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
