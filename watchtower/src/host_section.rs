//! The `Host` section: what the watchtower publishes about the box's room and IO. The status
//! core is pure; the store, the config and the stale counts are ports.

use reconciler_engine::lc::Lc;
use serde_json::{json, Value};
use spira_desired_state::section::{parse_rfc3339, parse_section, ConditionStatus, Section};
use spira_desired_state::sections::host;
use spira_desired_state::store::format_rfc3339;

/// A section unchanged is still published this often, inside its 15 m `max_age`.
pub const KEEPALIVE_SECS: u64 = 300;

/// The paths each role is measured at, from configuration.
#[derive(Clone, Debug)]
pub struct Cfg {
    pub scratch: String,
    pub worktrees: String,
    pub root: String,
    pub psi_dir: String,
    /// The build-directory bases, each as (its mount's role, its path).
    pub bases: Vec<(String, String)>,
    pub loadavg: String,
    pub cpu_online: String,
}

/// What the box looked like this pass in absolute terms, for the metrics store: each reading is
/// `None` or absent where it could not be taken, never a zero.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Gauges {
    /// (role, free bytes, total bytes)
    pub fs: Vec<(String, u64, u64)>,
    pub io_full_avg60: Option<f64>,
    pub load1: Option<f64>,
    pub cores: Option<u64>,
}

const MIB: u64 = 1 << 20;

/// The role of the deepest mount of `mountinfo` that holds `path`: its basename, `root` for `/`.
pub fn mount_role(mountinfo: &str, path: &str) -> Option<String> {
    let path = std::path::Path::new(path);
    let mount = mountinfo
        .lines()
        .filter_map(|l| l.split_whitespace().nth(4))
        .filter(|m| path.starts_with(m))
        .max_by_key(|m| m.len())?;
    Some(if mount == "/" {
        "root".to_string()
    } else {
        std::path::Path::new(mount)
            .file_name()?
            .to_string_lossy()
            .into_owned()
    })
}

/// The count of cpus a `/sys/devices/system/cpu/online` list (`0-3,5`) names.
pub fn online_cores(list: &str) -> Option<u64> {
    list.trim()
        .split(',')
        .map(|r| match r.split_once('-') {
            Some((a, b)) => Some(b.parse::<u64>().ok()?.checked_sub(a.parse().ok()?)? + 1),
            None => r.parse::<u64>().ok().map(|_| 1),
        })
        .sum()
}

/// The absolute readings of the box at the roles' paths and the bases.
pub fn gauges(
    cfg: &Cfg,
    usage: &dyn Fn(&str) -> Option<crate::fsstat::Usage>,
    read: &dyn Fn(&str) -> Option<String>,
) -> Gauges {
    let mut fs: Vec<(String, u64, u64)> = Vec::new();
    let roles = [
        ("root", &cfg.root),
        ("scratch", &cfg.scratch),
        ("worktrees", &cfg.worktrees),
    ]
    .into_iter()
    .map(|(r, p)| (r.to_string(), p.clone()))
    .chain(cfg.bases.iter().cloned());
    for (role, path) in roles {
        let Some(u) = usage(&path).filter(|u| u.size_mib > 0) else {
            continue;
        };
        if fs.iter().all(|(r, ..)| *r != role) {
            fs.push((
                role,
                u.avail_mib.max(0) as u64 * MIB,
                u.size_mib as u64 * MIB,
            ));
        }
    }
    Gauges {
        fs,
        io_full_avg60: read(&format!("{}/io", cfg.psi_dir))
            .and_then(|t| pressure_topic::psi::psi_full_avg60(&t)),
        load1: read(&cfg.loadavg).and_then(|t| t.split_whitespace().next()?.parse().ok()),
        cores: read(&cfg.cpu_online).and_then(|t| online_cores(&t)),
    }
}

/// What the box looked like this pass: each free share and the io `full avg300`, `None` where
/// it could not be read.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Sample {
    pub scratch: Option<f64>,
    pub worktrees: Option<f64>,
    pub root: Option<f64>,
    pub io: Option<f64>,
}

pub fn free_share(avail_mib: i64, size_mib: i64) -> Option<f64> {
    (size_mib > 0).then(|| (avail_mib.max(0) as f64 / size_mib as f64).min(1.0))
}

/// The box as `usage` and `read` (a file's text) show it, at the roles' configured paths.
pub fn sample(
    cfg: &Cfg,
    usage: &dyn Fn(&str) -> Option<crate::fsstat::Usage>,
    read: &dyn Fn(&str) -> Option<String>,
) -> Sample {
    let share = |path: &str| usage(path).and_then(|u| free_share(u.avail_mib, u.size_mib));
    Sample {
        scratch: share(&cfg.scratch),
        worktrees: share(&cfg.worktrees),
        root: share(&cfg.root),
        io: read(&format!("{}/io", cfg.psi_dir))
            .and_then(|t| pressure_topic::psi::psi_full_avg300(&t)),
    }
}

/// `s` with each reading that sits within its resolution of `prev`'s stored one replaced by
/// that stored value, so a still host reads as still.
pub fn held(prev: Option<&Section>, s: &Sample) -> Sample {
    let hold = |name: &str, new: Option<f64>, resolution: f64| {
        let new = new?;
        let stored = prev.and_then(|p| p.status.fields.get(name)?.get("value")?.as_f64());
        Some(
            stored
                .filter(|old| (new - old).abs() < resolution)
                .unwrap_or(new),
        )
    };
    Sample {
        scratch: hold(host::SCRATCH, s.scratch, host::SHARE_RESOLUTION),
        worktrees: hold(host::WORKTREES, s.worktrees, host::SHARE_RESOLUTION),
        root: hold(host::ROOT, s.root, host::SHARE_RESOLUTION),
        io: hold(host::IO, s.io, host::IO_RESOLUTION),
    }
}

/// The spec's three targets as the store holds them.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Targets {
    pub scratch: f64,
    pub worktrees: f64,
    pub io: f64,
}

pub fn targets_of(prev: Option<&Section>) -> Option<Targets> {
    let spec = &prev?.spec;
    let of = |k: &str| spec.get(k)?.value.as_f64();
    Some(Targets {
        scratch: of(host::SCRATCH_SPEC)?,
        worktrees: of(host::WORKTREES_SPEC)?,
        io: of(host::IO_SPEC)?,
    })
}

/// The section's whole state for one pass.
#[derive(Clone, Debug, PartialEq)]
pub struct Host {
    pub sample: Sample,
    pub certify_par: u64,
    /// `certify_par` before the first shed of the one in force.
    pub shed_from: Option<u64>,
    pub stale_scratch: u64,
    pub stale_targets: u64,
}

/// The sum of each term's excess over its spec, normalised by the spec; `None` while a term
/// cannot be read, since a distance over a guess is no distance.
pub fn distance(s: &Sample, t: &Targets) -> Option<f64> {
    let short = |have: f64, want: f64| (want - have).max(0.0) / want;
    Some(
        short(s.scratch?, t.scratch)
            + short(s.worktrees?, t.worktrees)
            + (s.io? - t.io).max(0.0) / t.io,
    )
}

fn level(v: f64) -> Value {
    json!({ "value": v, "window": "level" })
}

fn condition(prev: Option<&Section>, type_: &str, on: bool, reason: &str, now: u64) -> Value {
    let want = if on {
        ConditionStatus::True
    } else {
        ConditionStatus::False
    };
    let since = prev
        .and_then(|s| {
            s.status
                .conditions
                .iter()
                .find(|c| c.type_ == type_ && c.status == want)
        })
        .map_or_else(|| format_rfc3339(now), |c| c.last_transition_time.clone());
    json!({ "type": type_, "status": if on { "True" } else { "False" }, "reason": reason, "lastTransitionTime": since })
}

/// The status for this pass, and whether `prev` already says the same inside the keepalive.
pub fn status_of(prev: Option<&Section>, h: &Host, now: u64) -> (Value, bool) {
    let t = targets_of(prev);
    let s = &h.sample;
    let below =
        |have: Option<f64>, want: Option<f64>| matches!((have, want), (Some(a), Some(b)) if a < b);
    let scratch_short = below(s.scratch, t.map(|t| t.scratch));
    let disk_short = below(s.worktrees, t.map(|t| t.worktrees));
    let io_pressure = matches!((s.io, t), (Some(io), Some(t)) if io > t.io);
    let shedding = h.shed_from.is_some_and(|from| h.certify_par < from);
    let shed = shedding
        && t.and_then(|t| distance(s, &t))
            .is_some_and(|d| d < host::CLOSE);
    let mut status = json!({
        "observedGeneration": prev.and_then(|s| s.metadata.generation).unwrap_or(0),
        "conditions": [
            condition(prev, host::SCRATCH_SHORT, scratch_short, "scratch is under its free share", now),
            condition(prev, host::DISK_SHORT, disk_short, "the worktree disk is under its free share", now),
            condition(prev, host::IO_PRESSURE, io_pressure, "io full avg300 is over its spec", now),
            condition(prev, host::HOST_SHEDDING, shedding, "a gate slot is shed", now),
            condition(prev, host::SHED, shed, "a shed is in force and the host is inside its spec", now),
        ],
        host::CERTIFY_PAR: level(h.certify_par as f64),
        host::STALE_SCRATCH: level(h.stale_scratch as f64),
        host::STALE_TARGETS: level(h.stale_targets as f64),
    });
    let fields = status.as_object_mut().expect("a status is an object");
    for (name, v) in [
        (host::SCRATCH, s.scratch),
        (host::WORKTREES, s.worktrees),
        (host::ROOT, s.root),
    ] {
        if let Some(v) = v {
            fields.insert(name.into(), level(v));
        }
    }
    if let Some(io) = s.io {
        fields.insert(host::IO.into(), json!({ "value": io, "window": "5m" }));
    }
    if let Some(from) = h.shed_from {
        fields.insert(host::SHED_FROM.into(), level(from as f64));
    }
    let unchanged = prev.is_some_and(|p| {
        let kept = p
            .metadata
            .observed_at
            .as_deref()
            .and_then(parse_rfc3339)
            .is_some_and(|t| now.saturating_sub(t) < KEEPALIVE_SECS);
        kept && serde_json::to_value(&p.status).ok().as_ref() == Some(&status)
    });
    (status, unchanged)
}

pub fn section_body(status: &Value, now: u64) -> Value {
    json!({
        "apiVersion": "spira/v1",
        "kind": host::NAME,
        "metadata": { "name": host::SECTION, "owner": host::OWNER, "observedAt": format_rfc3339(now), "target_latency": "5m", "max_age": "15m" },
        "status": status,
        "flow": { "consumes": [], "produces": ["host/scratch", "host/io"] },
        "distance": { "fn": host::DISTANCE, "open": host::OPEN, "close": host::CLOSE },
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stale {
    Scratch,
    Targets,
}

/// `spira-config` for `certify_par`.
pub trait Config {
    fn get(&self, key: &str) -> Result<u64, String>;
}

/// What is stale on the box.
pub trait Reaper {
    fn stale(&self, what: Stale) -> Result<u64, String>;
}

pub struct Ports<'a> {
    pub lc: &'a dyn Lc,
    pub config: &'a dyn Config,
    pub reaper: &'a dyn Reaper,
}

#[derive(Debug, Default, PartialEq)]
pub struct Report {
    pub published: bool,
    /// Terms the sample could not read: the distance names them, so nothing is published and
    /// the section ages into `Stale` rather than carry a guess.
    pub unreadable: Vec<&'static str>,
}

/// The terms of the distance the sample could not read.
pub fn unreadable(s: &Sample) -> Vec<&'static str> {
    [
        (host::SCRATCH, s.scratch),
        (host::WORKTREES, s.worktrees),
        (host::IO, s.io),
    ]
    .into_iter()
    .filter(|(_, v)| v.is_none())
    .map(|(n, _)| n)
    .collect()
}

fn argv(parts: &[&str]) -> Vec<String> {
    parts.iter().map(|s| s.to_string()).collect()
}

fn lc_ok(p: &Ports, what: &str, args: &[String]) -> Result<Value, String> {
    match p.lc.call(args) {
        (0, v) => Ok(v),
        (code, v) => Err(format!("{what}: exit {code}: {v}")),
    }
}

fn previous(snap: &Value) -> Option<Section> {
    snap.get("sections")?
        .as_array()?
        .iter()
        .filter_map(|i| parse_section(i.get("section")?).ok())
        .find(|s| s.kind == host::NAME && s.metadata.name == host::SECTION)
}

fn shed_from_of(prev: Option<&Section>) -> Option<u64> {
    let v = prev?
        .status
        .fields
        .get(host::SHED_FROM)?
        .get("value")?
        .as_f64()?;
    Some(v as u64)
}

/// One watchtower pass's turn on the section: publish what the host looks like now. `Err` when
/// the store, the config or a stale count cannot answer, so the pass reports it.
pub fn run(p: &Ports, now: u64, sample: &Sample) -> Result<Report, String> {
    let snap = lc_ok(p, "section snapshot", &argv(&["section", "snapshot"]))?;
    let prev = previous(&snap);
    let par = p.config.get(host::CERTIFY_PAR_KEY)?;
    // Nothing here sheds: a shed already published is reported until `certify_par` is back.
    let shed_from = shed_from_of(prev.as_ref()).filter(|from| par < *from);
    let (stale_scratch, stale_targets) = (
        p.reaper.stale(Stale::Scratch)?,
        p.reaper.stale(Stale::Targets)?,
    );
    let h = Host {
        sample: held(prev.as_ref(), sample),
        certify_par: par,
        shed_from,
        stale_scratch,
        stale_targets,
    };
    let mut report = Report {
        published: false,
        unreadable: unreadable(sample),
    };
    if !report.unreadable.is_empty() {
        return Ok(report);
    }
    let (status, unchanged) = status_of(prev.as_ref(), &h, now);
    if unchanged {
        return Ok(report);
    }
    let rev = prev
        .and_then(|s| s.metadata.resource_version)
        .unwrap_or_else(|| "0".into());
    let body = section_body(&status, now).to_string();
    lc_ok(
        p,
        "publish Host/host",
        &argv(&[
            "section",
            "publish-status",
            "--actor",
            host::OWNER,
            "--expect-rev",
            &rev,
            "--json",
            &body,
        ]),
    )?;
    report.published = true;
    Ok(report)
}
