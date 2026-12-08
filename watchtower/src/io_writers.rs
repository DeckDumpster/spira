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

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, SystemTime, UNIX_EPOCH};

    const MANAGER: &str = "user.slice/user-1000.slice/user@1000.service";

    fn stat(dir: &Path, bytes: u64) {
        std::fs::create_dir_all(dir).unwrap();
        std::fs::write(
            dir.join("io.stat"),
            format!("8:32 rbytes=0 wbytes={bytes} rios=0 wios=1\n"),
        )
        .unwrap();
    }

    fn host(d: &Path) -> Roots {
        let roots = Roots {
            cgroup: d.join("cg"),
            proc_dir: d.join("proc"),
            sys: d.join("sys"),
            run_dir: d.to_path_buf(),
            bases: vec![d.join("bases")],
            tmp: d.join("tmp"),
        };
        std::fs::create_dir_all(roots.proc_dir.join("self")).unwrap();
        std::fs::write(
            roots.proc_dir.join("self/cgroup"),
            format!("0::/{MANAGER}/app.slice/spira-runtime-prod.service\n"),
        )
        .unwrap();
        roots
    }

    fn write(roots: &Roots, unit: &str, unit_bytes: u64, host_bytes: u64) {
        stat(
            &roots.cgroup.join(MANAGER).join("app.slice").join(unit),
            unit_bytes,
        );
        stat(&roots.cgroup, host_bytes);
    }

    fn pinned(path: &Path) -> (Vec<u8>, SystemTime) {
        let past = UNIX_EPOCH + Duration::from_secs(1_000_000);
        std::fs::OpenOptions::new()
            .write(true)
            .open(path)
            .unwrap()
            .set_modified(past)
            .unwrap();
        (std::fs::read(path).unwrap(), past)
    }

    fn read(path: &Path) -> (Vec<u8>, SystemTime) {
        (
            std::fs::read(path).unwrap(),
            std::fs::metadata(path).unwrap().modified().unwrap(),
        )
    }

    #[test_id(tzv883d)]
    #[test]
    fn the_baseline_file_is_rewritten_only_when_the_cgroup_set_changes_or_a_counter_starts_over() {
        let d = testkit::TempDir::new("wt-io-idle");
        let (roots, state) = (host(&d), d.join("conditions/io-writers.state"));
        let mut carry = Carry::default();
        write(&roots, "a.service", 10, 100);
        observe(&roots, &state, &mut carry, 1000, 300);
        let before = pinned(&state);
        observe(&roots, &state, &mut carry, 1060, 300);
        write(&roots, "a.service", 20, 200);
        let moved = observe(&roots, &state, &mut carry, 1120, 300);
        assert_eq!(
            read(&state),
            before,
            "counters that advanced are carried in memory"
        );
        assert_eq!(
            moved.map(|p| p.host_bytes),
            Some(100),
            "measured against the last pass, not the file"
        );

        write(&roots, "b.service", 1, 201);
        observe(&roots, &state, &mut carry, 1180, 300);
        assert!(
            std::fs::read_to_string(&state)
                .unwrap()
                .starts_with("1180 201\n"),
            "a unit came"
        );
        write(&roots, "b.service", 0, 202);
        observe(&roots, &state, &mut carry, 1240, 300);
        assert!(
            std::fs::read_to_string(&state)
                .unwrap()
                .starts_with("1240 202\n"),
            "a counter started over"
        );
    }

    #[test_id(tal3v7y)]
    #[test]
    fn after_a_restart_the_file_seeds_the_baseline() {
        let d = testkit::TempDir::new("wt-io-seed");
        let (roots, state) = (host(&d), d.join("io-writers.state"));
        write(&roots, "a.service", 10, 100);
        observe(&roots, &state, &mut Carry::default(), 1000, 300);
        write(&roots, "a.service", 20, 150);
        let seen = observe(&roots, &state, &mut Carry::default(), 1060, 300);
        assert_eq!(seen.map(|p| p.host_bytes), Some(50));
    }
}
