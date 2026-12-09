//! Who is writing while io pressure stands: each unit cgroup's cumulative write bytes against
//! the host's, one pass against the last.

use ports::state::{replace_if_changed, Unchanged};

use runtime::usage::{self, Roots, UnitCounters};
use std::collections::BTreeMap;
use std::path::Path;

/// Unit classes ([`usage::unit_class`]) whose writes are build, gate or landing work whatever
/// they run at the moment of the read.
const WRITER_CLASSES: [&str; 5] = [
    "gate-worker",
    "round",
    "image-build",
    "pass-landing",
    "spira-sccache-server",
];
/// A unit of any other name is a build writer while it hosts one of these.
const BUILD_COMMS: [&str; 3] = ["cargo", "rustc", "rust-lld"];
/// Less than this since the last pass is a log trickle, not a build that is progressing.
const MIN_PROGRESS_BYTES: u64 = 1 << 20;

/// What was written between two passes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Progress {
    pub writers_bytes: u64,
    pub host_bytes: u64,
}

impl Progress {
    /// Stuck writers advance nothing, and a stall someone else causes leaves them the minority.
    pub fn explains_stall(&self) -> bool {
        self.writers_bytes >= MIN_PROGRESS_BYTES
            && self.writers_bytes.saturating_mul(2) > self.host_bytes
    }
}

/// Every unit is kept, writer or not: one that starts building counts only what it adds, and
/// only a unit absent from the last pass counts whole.
struct Snapshot {
    at: i64,
    host: u64,
    units: BTreeMap<String, u64>,
}

impl Snapshot {
    /// A unit came or went, or a counter started over: the file's baseline no longer fits.
    fn reshapes(&self, prior: &Snapshot) -> bool {
        self.host < prior.host
            || !self.units.keys().eq(prior.units.keys())
            || self
                .units
                .iter()
                .any(|(cg, n)| prior.units.get(cg).is_some_and(|p| n < p))
    }
}

/// The last pass's sample; the state file is read only to seed it after a start.
#[derive(Default)]
pub struct Carry(Option<Snapshot>);

fn written(u: &UnitCounters) -> u64 {
    u.io.iter().map(|d| d.write_bytes).sum()
}

fn is_writer(roots: &Roots, u: &UnitCounters) -> bool {
    let name = Path::new(&u.cgroup)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or_default();
    WRITER_CLASSES.contains(&u.class.as_str())
        || runtime::units::is_round_or_gate_scope(name)
        || usage::comms(roots, &u.cgroup)
            .iter()
            .any(|c| BUILD_COMMS.contains(&c.as_str()))
}

fn load(path: &Path) -> Option<Snapshot> {
    let text = std::fs::read_to_string(path).ok()?;
    let mut lines = text.lines();
    let (at, host) = lines.next()?.split_once(' ')?;
    let units = lines
        .filter_map(|l| l.split_once(' '))
        .filter_map(|(n, cg)| Some((cg.to_string(), n.parse().ok()?)))
        .collect();
    Some(Snapshot {
        at: at.parse().ok()?,
        host: host.parse().ok()?,
        units,
    })
}

fn save(path: &Path, s: &Snapshot) {
    let text: String = std::iter::once(format!("{} {}\n", s.at, s.host))
        .chain(s.units.iter().map(|(cg, n)| format!("{n} {cg}\n")))
        .collect();
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let _ = replace_if_changed(path, &text, Unchanged::Leave);
}

/// What was written since the last pass, which `carry` holds and, after a start, `state` seeds.
/// `None`, which explains nothing, when either end cannot be read or the last pass is older
/// than `max_age_secs`.
pub fn observe(
    roots: &Roots,
    state: &Path,
    carry: &mut Carry,
    now: i64,
    max_age_secs: i64,
) -> Option<Progress> {
    let host = usage::host_write_bytes(roots)?;
    let units: Vec<UnitCounters> = usage::units(roots)
        .into_iter()
        .filter(|u| u.class != usage::TOTAL_CLASS)
        .collect();
    let prior = carry.0.take().or_else(|| load(state));
    let next = Snapshot {
        at: now,
        host,
        units: units
            .iter()
            .map(|u| (u.cgroup.clone(), written(u)))
            .collect(),
    };
    if prior.as_ref().is_none_or(|p| next.reshapes(p)) {
        save(state, &next);
    }
    carry.0 = Some(next);
    let prior = prior.filter(|p| (0..=max_age_secs).contains(&(now - p.at)))?;
    let writers_bytes = units
        .iter()
        .filter(|u| is_writer(roots, u))
        .map(|u| usage::increase(written(u), prior.units.get(&u.cgroup).copied().unwrap_or(0)))
        .sum();
    Some(Progress {
        writers_bytes,
        host_bytes: host.saturating_sub(prior.host),
    })
}
