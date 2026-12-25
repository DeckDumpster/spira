//! What each dwarf uses, read from its unit's cgroup: cumulative CPU, read and write bytes per
//! disk, memory now and at peak, and the size of its worktree and build directory. It reads
//! `/sys/fs/cgroup`, `/proc`, `/sys/dev/block` and the lease bases, and writes no content: a lease is
//! probed with a lock it takes and drops.
//!
//! A dwarf is a transient unit (`spira-run-sentinel_2dcall-<rune>_2d<at>_2d<n>.service`, or a
//! `spira-dwarf-*` unit started by name) in a slice of the user manager spira-runtime runs
//! under. Its bead, worktree and build directory are those of the build-directory lease its
//! dwarf holds ([`spira_config::build_dir::held`]), found by the lease's cgroup being the unit's.
//! The rest of its identity is on disk where the dwarf put it: the rune in its unit name, its
//! name in `<run>/dwarf-<rune name>-<bead>.name`, and the repo its worktree belongs to (the
//! checkout its `.git` file points into, by directory name).
//!
//! A hand build is a held lease taken by `spira-build-dir lease`. Its row is the cgroup the
//! lease records for its holder, so the row is that whole scope's load. A container is named
//! from the id file its launcher has the client write when it creates it.
//!
//! No row is found through `/proc/<pid>`: where work started, it left a record.
//!
//! Disks are mapped at read time: an `io.stat` line names a whole disk by `MAJ:MIN`; the mount
//! of that disk's filesystem root (from mountinfo, the partition walked up to its disk through
//! sysfs) names it, and the mount's basename is its role (`/srv/ssd-b` is `ssd-b`; `/` is `root`).

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::units;

/// The series `watch.dwarf_usage` pushes and `dwarves.sh usage bead` reads back, one name each.
pub mod metric {
    pub const CPU_SECONDS: &str = "spira_dwarf_cpu_seconds";
    pub const IO_READ_BYTES: &str = "spira_dwarf_io_read_bytes";
    pub const IO_WRITE_BYTES: &str = "spira_dwarf_io_write_bytes";
    pub const MEMORY_BYTES: &str = "spira_dwarf_memory_bytes";
    pub const MEMORY_PEAK_BYTES: &str = "spira_dwarf_memory_peak_bytes";
    pub const WORKTREE_BYTES: &str = "spira_dwarf_worktree_bytes";
    pub const BUILD_DIR_BYTES: &str = "spira_dwarf_build_dir_bytes";
    pub const WALL_SECONDS: &str = "spira_dwarf_wall_seconds";
    /// Every name above shares this prefix, so one selector reads them all.
    pub const PREFIX: &str = "spira_dwarf_";
}

/// Where the sampler reads. [`Roots::live`] is the host; a test points each at a fixture tree.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Roots {
    /// The cgroup2 mount, `/sys/fs/cgroup`.
    pub cgroup: PathBuf,
    /// `/proc`.
    pub proc_dir: PathBuf,
    /// `/sys`.
    pub sys: PathBuf,
    /// The harness run directory, where a dwarf leaves its name file and its worktree.
    pub run_dir: PathBuf,
    /// The build-directory lease bases.
    pub bases: Vec<PathBuf>,
    /// Where a container's `<name>.cid` is written (`testenv`, the round image preflight).
    pub tmp: PathBuf,
}

impl Roots {
    pub fn live(run_dir: &Path) -> Roots {
        Roots {
            cgroup: system_paths::SYS_FS_CGROUP.into(),
            proc_dir: system_paths::PROC.into(),
            sys: system_paths::SYS.into(),
            run_dir: run_dir.to_path_buf(),
            bases: spira_config::build_dir::configured_bases(),
            tmp: system_paths::TMP.into(),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    #[default]
    Dwarf,
    Hand,
    Container,
}

impl Kind {
    pub fn word(self) -> &'static str {
        match self {
            Kind::Dwarf => "dwarf",
            Kind::Hand => "hand",
            Kind::Container => "container",
        }
    }
}

/// One disk's cumulative bytes for one cgroup.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceIo {
    /// The kernel's name for the whole disk (`sdc`).
    pub device: String,
    /// The mount of the disk's filesystem root (`/srv/ssd-b`), empty when none is mounted.
    pub mount: String,
    /// The mount's basename (`ssd-b`); `root` for `/`; the device name when nothing is mounted.
    pub role: String,
    pub read_bytes: u64,
    pub write_bytes: u64,
}

/// One dwarf's (or one hand scope's) usage at one instant. Counters are cumulative over the
/// cgroup's life.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Sample {
    pub kind: Kind,
    /// The unit (or scope) the cgroup is.
    pub unit: String,
    /// The cgroup's path under the cgroup2 mount.
    pub cgroup: String,
    pub rune: String,
    pub name: String,
    /// For a hand row, every hand bead its scope builds, comma-joined.
    pub bead: String,
    pub repo: String,
    /// The unit's start in ms since the epoch, from a `sentinel-call` unit key; `None` otherwise.
    pub started_ms: Option<u64>,
    pub cpu_usec: u64,
    pub io: Vec<DeviceIo>,
    pub memory_current: u64,
    pub memory_peak: u64,
    pub worktree: String,
    pub worktree_bytes: Option<u64>,
    pub build_dir: String,
    pub build_dir_bytes: Option<u64>,
}

impl Sample {
    pub fn cpu_seconds(&self) -> f64 {
        self.cpu_usec as f64 / 1e6
    }
}

/// A whole disk the mounts name.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Disk {
    pub device: String,
    pub mount: String,
    pub role: String,
}

pub use spira_otel::cgroup::{cpu_usage_usec, io_stat, scalar};

fn read(p: &Path) -> String {
    std::fs::read_to_string(p).unwrap_or_default()
}

fn basename(p: &Path) -> String {
    p.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// The whole disk `MAJ:MIN` belongs to, as (its `MAJ:MIN`, its kernel name), from sysfs: a
/// partition is walked up to its disk; a device-mapper device is its own disk for naming only
/// ([`mounted_disks`] counts what is under it).
pub fn whole_disk(sys: &Path, majmin: &str) -> Option<(String, String)> {
    let dev = std::fs::canonicalize(sys.join("dev/block").join(majmin)).ok()?;
    let disk = if dev.join("partition").is_file() {
        dev.parent()?.to_path_buf()
    } else {
        dev
    };
    let mm = read(&disk.join("dev")).trim().to_string();
    (!mm.is_empty()).then(|| (mm, basename(&disk)))
}

/// Every whole disk a filesystem root is mounted from, by the disk's `MAJ:MIN`, named by that
/// mount. `whole` maps a mount's `MAJ:MIN` to its disk ([`whole_disk`]).
pub fn disks(
    mountinfo: &str,
    whole: impl Fn(&str) -> Option<(String, String)>,
) -> BTreeMap<String, Disk> {
    let mut out = BTreeMap::new();
    for line in mountinfo.lines() {
        let f: Vec<&str> = line.split_whitespace().collect();
        let (Some(mm), Some(&"/"), Some(mount)) = (f.get(2), f.get(3), f.get(4)) else {
            continue;
        };
        let Some((disk, device)) = whole(mm) else {
            continue;
        };
        let role = if *mount == "/" {
            "root".to_string()
        } else {
            basename(Path::new(mount))
        };
        out.entry(disk).or_insert(Disk {
            device,
            mount: mount.to_string(),
            role,
        });
    }
    out
}

/// Filesystems mountinfo gives an anonymous `0:N` device, which hides their disks.
const DISK_HIDING_FS: [&str; 3] = ["btrfs", "zfs", "bcachefs"];

/// The kernel names of the physical disks under `MAJ:MIN`: those under each of its disk's
/// `slaves/` (dm, md), else that [`whole_disk`] itself.
fn physical_disks(sys: &Path, majmin: &str) -> Result<BTreeSet<String>, String> {
    let unreadable = |p: &Path, e: std::io::Error| format!("cannot read {}: {e}", p.display());
    let Some((disk, name)) = whole_disk(sys, majmin) else {
        return Err(format!(
            "cannot read the disk at {}",
            sys.join("dev/block").join(majmin).display()
        ));
    };
    let link = sys.join("dev/block").join(disk);
    let slaves = std::fs::canonicalize(&link)
        .map_err(|e| unreadable(&link, e))?
        .join("slaves");
    let entries = match std::fs::read_dir(&slaves) {
        Ok(entries) => entries
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| unreadable(&slaves, e))?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Err(e) => return Err(unreadable(&slaves, e)),
    };
    if entries.is_empty() {
        return Ok(BTreeSet::from([name]));
    }
    let mut out = BTreeSet::new();
    for slave in entries {
        let dev = slave.path().join("dev");
        let mm = std::fs::read_to_string(&dev).map_err(|e| unreadable(&dev, e))?;
        out.extend(physical_disks(sys, mm.trim())?);
    }
    Ok(out)
}

/// The kernel names of the physical disks under the filesystems the machine mounts ([`disks`],
/// [`physical_disks`]), those under `/` among them. Err when any of them could go uncounted.
pub fn mounted_disks(mountinfo: &Path, sys: &Path) -> Result<Vec<String>, String> {
    let table = std::fs::read_to_string(mountinfo)
        .map_err(|e| format!("cannot read {}: {e}", mountinfo.display()))?;
    let mut under_root = None;
    for line in table.lines() {
        let f: Vec<&str> = line.split_whitespace().collect();
        let (Some(mm), Some(&mount)) = (f.get(2), f.get(4)) else {
            continue;
        };
        if let Some(fs) = f
            .iter()
            .skip_while(|w| **w != "-")
            .nth(1)
            .filter(|fs| DISK_HIDING_FS.contains(fs))
        {
            return Err(format!(
                "{} does not say which disk the {fs} mount at {mount} is on",
                mountinfo.display()
            ));
        }
        let disk = whole_disk(sys, mm);
        if disk.is_none() && !mm.starts_with("0:") {
            return Err(format!(
                "cannot read the disk of the mount at {mount} from {}",
                sys.join("dev/block").join(mm).display()
            ));
        }
        if mount == system_paths::ROOT {
            under_root = disk;
        }
    }
    let Some((root, _)) = under_root else {
        return Err(format!("{} names no disk under /", mountinfo.display()));
    };
    let mut out = BTreeSet::new();
    for mm in disks(&table, |mm| whole_disk(sys, mm)).keys() {
        out.extend(physical_disks(sys, mm)?);
    }
    // A mounted image (a loop device) is not a disk a root could move to.
    out.retain(|d| !d.starts_with("loop"));
    out.extend(physical_disks(sys, &root)?);
    Ok(out.into_iter().collect())
}

/// Bytes allocated on disk under `path` (what `du` counts), symlinks not followed; 0 for a
/// path that does not exist.
pub fn dir_bytes(path: &Path) -> u64 {
    use std::os::unix::fs::MetadataExt;
    let mut total = 0;
    let mut stack = vec![path.to_path_buf()];
    while let Some(p) = stack.pop() {
        let Ok(m) = std::fs::symlink_metadata(&p) else {
            continue;
        };
        total += m.blocks() * 512;
        if m.is_dir() {
            if let Ok(rd) = std::fs::read_dir(&p) {
                stack.extend(rd.flatten().map(|e| e.path()));
            }
        }
    }
    total
}

/// The cgroup a `/proc/<pid>/cgroup` names (the v2 `0::` line), without its leading `/`.
fn cgroup_of(text: &str) -> Option<String> {
    text.lines()
        .find_map(|l| l.strip_prefix("0::"))
        .map(|p| p.trim().trim_start_matches('/').to_string())
}

/// The user manager's cgroup spira-runtime (or the CLI) runs under: its own cgroup up to the
/// `user@<uid>.service` component, else that cgroup's parent. A process stays in one cgroup, so
/// each `proc_dir`'s answer is read once.
fn manager(roots: &Roots) -> Option<PathBuf> {
    static KNOWN: std::sync::Mutex<BTreeMap<PathBuf, String>> =
        std::sync::Mutex::new(BTreeMap::new());
    let mut known = KNOWN
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(rel) = known.get(&roots.proc_dir) {
        return Some(roots.cgroup.join(rel));
    }
    let own = cgroup_of(&read(&roots.proc_dir.join("self/cgroup")))?;
    let parts: Vec<&str> = own.split('/').collect();
    let rel = match parts
        .iter()
        .position(|c| c.starts_with("user@") && c.ends_with(".service"))
    {
        Some(i) => parts[..=i].join("/"),
        None => parts[..parts.len().saturating_sub(1)].join("/"),
    };
    let path = roots.cgroup.join(&rel);
    known.insert(roots.proc_dir.clone(), rel);
    Some(path)
}

/// What a cumulative counter gained since `before`. One that went down was reset under a reused
/// cgroup path, so all it holds is new.
pub fn increase(now: u64, before: u64) -> u64 {
    if now < before {
        now
    } else {
        now - before
    }
}

/// The cgroup's own counters, its disks named through `named`.
fn counters(dir: &Path, named: &dyn Fn(&str) -> (String, String, String), s: &mut Sample) {
    s.cpu_usec = cpu_usage_usec(&read(&dir.join("cpu.stat"))).unwrap_or(0);
    s.memory_current = scalar(&read(&dir.join("memory.current"))).unwrap_or(0);
    s.memory_peak = scalar(&read(&dir.join("memory.peak"))).unwrap_or(0);
    s.io = io_stat(&read(&dir.join("io.stat")))
        .into_iter()
        .filter(|(_, r, w)| r + w > 0)
        .map(|(mm, r, w)| {
            let (device, mount, role) = named(&mm);
            DeviceIo {
                device,
                mount,
                role,
                read_bytes: r,
                write_bytes: w,
            }
        })
        .collect();
    s.io.sort_by(|a, b| a.device.cmp(&b.device));
}

/// The name the dwarf on `bead` wrote beside its pidfile (`<run>/dwarf-<rune name>-<bead>.name`).
fn dwarf_name(run_dir: &Path, bead: &str) -> String {
    if bead.is_empty() {
        return String::new();
    }
    let tail = format!("-{bead}.name");
    let Ok(rd) = std::fs::read_dir(run_dir) else {
        return String::new();
    };
    let mut files: Vec<PathBuf> = rd
        .flatten()
        .map(|e| e.path())
        .filter(|p| basename(p).starts_with("dwarf-") && basename(p).ends_with(&tail))
        .collect();
    files.sort();
    files
        .first()
        .map(|p| read(p).trim().to_string())
        .unwrap_or_default()
}

/// The checkout a worktree belongs to, by directory name: its `.git` file reads
/// `gitdir: <checkout>/.git/worktrees/<name>`.
fn repo_of(worktree: &Path) -> String {
    let text = read(&worktree.join(".git"));
    let Some(gitdir) = text.trim().strip_prefix("gitdir:").map(str::trim) else {
        return String::new();
    };
    gitdir
        .split_once("/.git/")
        .map(|(checkout, _)| basename(Path::new(checkout)))
        .unwrap_or_default()
}

/// The bytes under each comma-separated path that exists; `None` when none does.
fn sized(paths: &str) -> Option<u64> {
    let there: Vec<&Path> = paths
        .split(',')
        .filter(|p| !p.is_empty())
        .map(Path::new)
        .filter(|p| p.exists())
        .collect();
    (!there.is_empty()).then(|| there.iter().map(|p| dir_bytes(p)).sum())
}

const LIBPOD_PREFIX: &str = "libpod-";

fn is_libpod_scope(name: &str) -> bool {
    name.starts_with(LIBPOD_PREFIX) && name.ends_with(".scope")
}

/// Every `libpod-<id>.scope` directory below `dir`, not descending into one.
fn libpod_scopes(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    let mut subs: Vec<PathBuf> = rd
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_dir())
        .collect();
    subs.sort();
    for p in subs {
        if is_libpod_scope(&basename(&p)) {
            out.push(p);
        } else {
            libpod_scopes(&p, out);
        }
    }
}

const CID_SUFFIX: &str = ".cid";

/// Container id to name, from each `<name>.cid` in `dir`.
fn cid_names(dir: &Path) -> BTreeMap<String, String> {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return BTreeMap::new();
    };
    rd.flatten()
        .filter_map(|e| {
            let name = e
                .file_name()
                .into_string()
                .ok()?
                .strip_suffix(CID_SUFFIX)?
                .to_string();
            let id = read(&e.path()).trim().to_string();
            (!name.is_empty() && !id.is_empty()).then_some((id, name))
        })
        .collect()
}

/// Whether `dir` holds a container id file: the cue that a container may sit below a unit.
fn has_cid_file(dir: &Path) -> bool {
    std::fs::read_dir(dir).is_ok_and(|rd| {
        rd.flatten()
            .any(|e| e.file_name().to_string_lossy().ends_with(CID_SUFFIX))
    })
}

/// A hand scope's beads, worktrees and build directories, from the leases held in it.
type HandRow = (BTreeSet<String>, BTreeSet<String>, BTreeSet<String>);

fn under(cgroup: &str, parent: &str) -> bool {
    cgroup == parent
        || cgroup
            .strip_prefix(parent)
            .is_some_and(|r| r.starts_with('/'))
}

/// Every live dwarf, hand scope and podman container scope, sampled now. At idle (no dwarf
/// unit, no held lease, no libpod scope) it reads no file and no directory below a slice. A
/// libpod scope below a unit is looked for only while a dwarf, a hand lease or a container id
/// file exists; one directly in a slice is always found.
pub fn sample(roots: &Roots) -> Vec<Sample> {
    use spira_config::build_dir as bd;
    let Some(manager) = manager(roots) else {
        return vec![];
    };
    let rel = |p: &Path| {
        p.strip_prefix(&roots.cgroup)
            .map_or_else(|_| p.display().to_string(), |r| r.display().to_string())
    };

    let mut slices: Vec<PathBuf> = std::fs::read_dir(&manager)
        .map(|rd| {
            rd.flatten()
                .map(|e| e.path())
                .filter(|p| p.is_dir() && basename(p).ends_with(".slice"))
                .collect()
        })
        .unwrap_or_default();
    slices.sort();
    let mut dwarf_dirs = vec![];
    let mut scopes = vec![];
    let mut unit_dirs = vec![];
    for slice in &slices {
        let Ok(rd) = std::fs::read_dir(slice) else {
            continue;
        };
        for p in rd.flatten().map(|e| e.path()).filter(|p| p.is_dir()) {
            let name = basename(&p);
            if units::is_dwarf_unit(&name) {
                dwarf_dirs.push(p);
            } else if is_libpod_scope(&name) {
                scopes.push(p);
            } else {
                unit_dirs.push(p);
            }
        }
    }
    dwarf_dirs.sort();
    let leases: Vec<bd::HeldLease> = bd::held(&roots.bases);
    let dwarf_cgroups: Vec<String> = dwarf_dirs.iter().map(|d| rel(d)).collect();
    let mut hands: BTreeMap<String, HandRow> = BTreeMap::new();
    for l in leases.iter().filter(|l| {
        l.kind == bd::HolderKind::Hand
            && !l.cgroup.is_empty()
            && !dwarf_cgroups.iter().any(|d| under(&l.cgroup, d))
    }) {
        if roots.cgroup.join(&l.cgroup).is_dir() {
            let row = hands.entry(l.cgroup.clone()).or_default();
            row.0.insert(l.who.clone());
            row.1.extend(Some(l.tree.clone()).filter(|t| !t.is_empty()));
            row.2.insert(l.dir.display().to_string());
        }
    }
    if !dwarf_dirs.is_empty() || !hands.is_empty() || has_cid_file(&roots.tmp) {
        unit_dirs.sort();
        for dir in &unit_dirs {
            libpod_scopes(dir, &mut scopes);
        }
        scopes.sort();
    }
    if dwarf_dirs.is_empty() && hands.is_empty() && scopes.is_empty() {
        return vec![];
    }

    let mounted = disks(&read(&roots.proc_dir.join("self/mountinfo")), |mm| {
        whole_disk(&roots.sys, mm)
    });
    let named = |mm: &str| -> (String, String, String) {
        match mounted.get(mm) {
            Some(d) => (d.device.clone(), d.mount.clone(), d.role.clone()),
            None => {
                let device = whole_disk(&roots.sys, mm).map_or(mm.to_string(), |(_, n)| n);
                (device.clone(), String::new(), device)
            }
        }
    };

    let mut out = vec![];
    for dir in dwarf_dirs {
        let unit = basename(&dir);
        let cgroup = rel(&dir);
        let lease = leases
            .iter()
            .find(|l| l.kind == bd::HolderKind::Dwarf && under(&l.cgroup, &cgroup));
        let bead = lease.map(|l| l.who.clone()).unwrap_or_default();
        let worktree = lease.map(|l| l.tree.clone()).unwrap_or_default();
        let build_dir = lease
            .map(|l| l.dir.display().to_string())
            .unwrap_or_default();
        let started_ms = units::parse_unit_name(&unit)
            .filter(|(t, _)| t == units::DWARF_TASK)
            .and_then(|(_, key)| key.rsplit('-').nth(1).and_then(|at| at.parse().ok()));
        let mut s = Sample {
            kind: Kind::Dwarf,
            cgroup,
            rune: units::dwarf_rune(&unit).unwrap_or_default(),
            name: dwarf_name(&roots.run_dir, &bead),
            repo: repo_of(Path::new(&worktree)),
            bead,
            started_ms,
            worktree_bytes: sized(&worktree),
            build_dir_bytes: sized(&build_dir),
            worktree,
            build_dir,
            unit,
            ..Sample::default()
        };
        counters(&dir, &named, &mut s);
        out.push(s);
    }
    for (cg, (beads, trees, dirs)) in hands {
        let dir = roots.cgroup.join(&cg);
        let join = |set: &BTreeSet<String>| set.iter().cloned().collect::<Vec<_>>().join(",");
        let (worktree, build_dir) = (join(&trees), join(&dirs));
        let mut s = Sample {
            kind: Kind::Hand,
            unit: basename(&dir),
            cgroup: cg,
            rune: "hand".into(),
            name: "hand".into(),
            bead: join(&beads),
            worktree_bytes: sized(&worktree),
            build_dir_bytes: sized(&build_dir),
            worktree,
            build_dir,
            ..Sample::default()
        };
        counters(&dir, &named, &mut s);
        out.push(s);
    }
    let owned: Vec<String> = out.iter().map(|s| s.cgroup.clone()).collect();
    if !scopes.is_empty() {
        let names = cid_names(&roots.tmp);
        for dir in scopes {
            let cg = rel(&dir);
            if owned.iter().any(|o| under(&cg, o)) {
                continue;
            }
            let unit = basename(&dir);
            let name = names
                .iter()
                .find(|(id, _)| unit == format!("{LIBPOD_PREFIX}{id}.scope"))
                .map_or_else(
                    || unit.chars().skip(LIBPOD_PREFIX.len()).take(12).collect(),
                    |(_, n)| n.clone(),
                );
            let mut s = Sample {
                kind: Kind::Container,
                cgroup: cg,
                rune: "container".into(),
                name,
                unit,
                ..Sample::default()
            };
            counters(&dir, &named, &mut s);
            out.push(s);
        }
    }
    out
}

/// The class every unit's counts fold into for the manager cgroup itself.
pub const TOTAL_CLASS: &str = "_total";

/// One disk's cumulative I/O for one cgroup, the disk named by [`disks`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct UnitDisk {
    pub device: String,
    pub role: String,
    /// The disks a device-mapper or md disk sits on; the kernel counts its I/O on them too.
    pub on: Vec<String>,
    pub read_bytes: u64,
    pub write_bytes: u64,
    pub write_ios: u64,
}

/// One unit cgroup's kernel counters, labelled by the class its name folds to.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct UnitCounters {
    pub class: String,
    pub unit: String,
    /// A unit of the system manager, not the user's: only its I/O is counted.
    pub system: bool,
    /// The cgroup's path under the cgroup2 mount.
    pub cgroup: String,
    pub cpu_usec: u64,
    pub io: Vec<UnitDisk>,
    pub pids_current: u64,
    pub pids_peak: u64,
    pub memory: UnitMemory,
}

/// A cgroup's memory, in bytes: `file` includes `shmem`, the pages of files held in RAM.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UnitMemory {
    pub anon: u64,
    pub file: u64,
    pub shmem: u64,
    /// `memory.max`; `None` for no limit.
    pub max: Option<u64>,
}

fn unit_memory(dir: &Path) -> UnitMemory {
    let stat = read(&dir.join("memory.stat"));
    let of = |key: &str| {
        stat.lines()
            .find_map(|l| l.strip_prefix(key)?.strip_prefix(' ')?.trim().parse().ok())
            .unwrap_or(0)
    };
    UnitMemory {
        anon: of("anon"),
        file: of("file"),
        shmem: of("shmem"),
        max: scalar(&read(&dir.join("memory.max"))),
    }
}

fn stem(name: &str) -> &str {
    Path::new(name)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or(name)
}

fn is_scope(name: &str) -> bool {
    Path::new(name).extension().is_some_and(|e| e == "scope")
}

fn is_run_scope(stem: &str) -> bool {
    let digits = |s: &str, p: char| {
        s.strip_prefix(p)
            .is_some_and(|d| !d.is_empty() && d.bytes().all(|b| b.is_ascii_digit()))
    };
    stem.strip_prefix("run-")
        .and_then(|r| r.split_once('-'))
        .is_some_and(|(p, i)| digits(p, 'p') && digits(i, 'i'))
}

/// The (class, unit) label pair a unit name folds to, so the label set stays bounded while
/// transient units come and go.
pub fn unit_class(name: &str) -> (String, String) {
    let same = |c: String| (c.clone(), c);
    if let Some((task, key)) = units::parse_unit_name(name) {
        return same(match task.as_str() {
            units::DWARF_TASK => units::dwarf_rune(name).unwrap_or(task),
            "landing-start" | "reflect-judge" => format!("pass-{key}"),
            "batcher" => "round".into(),
            "batcher.local" if key.contains(".image-") => "image-build".into(),
            t if t.starts_with("batcher.") => "round".into(),
            "gate.worker" => "gate-worker".into(),
            _ => task,
        });
    }
    if let Some(rest) = name
        .strip_prefix(units::DWARF_PREFIX)
        .filter(|_| name.ends_with(".service"))
    {
        if let Some(rune) = rest.split('-').next().filter(|r| !r.is_empty()) {
            return same(rune.to_string());
        }
    }
    if is_run_scope(stem(name)) {
        return same("run".into());
    }
    if is_scope(name) {
        let kept: Vec<&str> = stem(name)
            .split('-')
            .take_while(|p| !p.chars().any(|c| c.is_ascii_digit()))
            .collect();
        return same(format!("{}.scope", kept.join("-")));
    }
    let s = stem(name);
    (
        s.strip_suffix("-prod").unwrap_or(s).to_string(),
        name.to_string(),
    )
}

/// The kernel names of the whole disks directly under `MAJ:MIN`, from its `slaves/`.
fn disks_below(sys: &Path, majmin: &str) -> Vec<String> {
    let Ok(rd) = std::fs::read_dir(sys.join("dev/block").join(majmin).join("slaves")) else {
        return vec![];
    };
    let below: BTreeSet<String> = rd
        .flatten()
        .filter_map(|e| whole_disk(sys, read(&e.path().join("dev")).trim()))
        .map(|(_, name)| name)
        .collect();
    below.into_iter().collect()
}

/// The class of every unit of the system manager.
pub const SYSTEM_CLASS: &str = "system";

const SYSTEM_SLICE: &str = "system.slice";

/// The (class, unit) pair of a system unit: transient units and template instances fold.
fn system_unit_class(name: &str) -> (String, String) {
    let unit = match name.split_once('@') {
        Some((template, instance)) => {
            let kind = instance.rsplit_once('.').map_or("", |(_, k)| k);
            format!("{template}@.{kind}")
        }
        None if name.starts_with("run-") => "run".into(),
        None => unit_class(name).1,
    };
    (SYSTEM_CLASS.into(), unit)
}

/// Whether the io controller is on below `system.slice`, without which no system service has
/// an `io.stat`; `None` where there is no `system.slice`.
pub fn system_io_accounted(roots: &Roots) -> Option<bool> {
    let on = roots
        .cgroup
        .join(SYSTEM_SLICE)
        .join("cgroup.subtree_control");
    #[cfg(target_os = "linux")]
    return on.is_file().then(|| unit_run::io_controller_available(&on));
    #[cfg(not(target_os = "linux"))]
    on.is_file().then_some(false)
}

/// The kernel's id for this boot; empty where it cannot be read.
#[cfg(target_os = "macos")]
pub fn boot_id(_: &Roots) -> String {
    spira_config::proc_table::boot_id().unwrap_or_default()
}

/// The kernel's id for this boot; empty where it cannot be read.
#[cfg(not(target_os = "macos"))]
pub fn boot_id(roots: &Roots) -> String {
    read(&roots.proc_dir.join("sys/kernel/random/boot_id"))
        .trim()
        .to_string()
}

/// Every service and scope directory below `dir`, through any slices.
fn units_below(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    for p in rd.flatten().map(|e| e.path()).filter(|p| p.is_dir()) {
        let name = basename(&p);
        if name.ends_with(".slice") {
            units_below(&p, out);
        } else if name.ends_with(".service") || name.ends_with(".scope") {
            out.push(p);
        }
    }
}

/// Every unit directory in each slice of the user manager, the manager itself as
/// [`TOTAL_CLASS`], and every unit under `system.slice`, with the counters the kernel keeps
/// for each. Reads only the cgroup files and sysfs.
pub fn units(roots: &Roots) -> Vec<UnitCounters> {
    let Some(manager) = manager(roots) else {
        return vec![];
    };
    let mounted = disks(&read(&roots.proc_dir.join("self/mountinfo")), |mm| {
        whole_disk(&roots.sys, mm)
    });
    let rel = |p: &Path| {
        p.strip_prefix(&roots.cgroup)
            .map_or_else(|_| p.display().to_string(), |r| r.display().to_string())
    };
    let one = |dir: &Path, class: String, unit: String| {
        let c = spira_otel::cgroup::read(dir);
        let mut io: Vec<UnitDisk> = vec![];
        for d in c.io {
            let whole = whole_disk(&roots.sys, &d.majmin);
            let on = whole
                .as_ref()
                .map_or(vec![], |(mm, _)| disks_below(&roots.sys, mm));
            let (device, role) = match whole.as_ref().and_then(|(mm, _)| mounted.get(mm)) {
                Some(m) => (m.device.clone(), m.role.clone()),
                None => {
                    let device = whole.map_or(d.majmin.clone(), |(_, n)| n);
                    (device.clone(), device)
                }
            };
            match io.iter_mut().find(|u| u.device == device) {
                Some(u) => {
                    u.read_bytes += d.read_bytes;
                    u.write_bytes += d.write_bytes;
                    u.write_ios += d.write_ios;
                }
                None => io.push(UnitDisk {
                    device,
                    role,
                    on,
                    read_bytes: d.read_bytes,
                    write_bytes: d.write_bytes,
                    write_ios: d.write_ios,
                }),
            }
        }
        io.sort_by(|a, b| a.device.cmp(&b.device));
        UnitCounters {
            class,
            unit,
            system: false,
            cgroup: rel(dir),
            cpu_usec: c.cpu_usec,
            io,
            pids_current: c.pids_current,
            pids_peak: c.pids_peak,
            memory: unit_memory(dir),
        }
    };
    let mut out = vec![one(&manager, TOTAL_CLASS.into(), TOTAL_CLASS.into())];
    let mut slices: Vec<PathBuf> = std::fs::read_dir(&manager)
        .map(|rd| {
            rd.flatten()
                .map(|e| e.path())
                .filter(|p| p.is_dir() && basename(p).ends_with(".slice"))
                .collect()
        })
        .unwrap_or_default();
    slices.sort();
    for slice in slices {
        let Ok(rd) = std::fs::read_dir(&slice) else {
            continue;
        };
        let mut found: Vec<PathBuf> = rd
            .flatten()
            .map(|e| e.path())
            .filter(|p| {
                p.is_dir() && (basename(p).ends_with(".service") || basename(p).ends_with(".scope"))
            })
            .collect();
        found.sort();
        for dir in found {
            let name = basename(&dir);
            let (class, unit) = unit_class(&name);
            out.push(one(&dir, class, unit));
        }
    }
    let mut system = vec![];
    units_below(&roots.cgroup.join(SYSTEM_SLICE), &mut system);
    system.sort();
    for dir in system {
        let (class, unit) = system_unit_class(&basename(&dir));
        out.push(UnitCounters {
            system: true,
            ..one(&dir, class, unit)
        });
    }
    out
}

#[cfg(test)]
mod tests;
