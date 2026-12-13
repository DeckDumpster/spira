//! `pressure.read`, for `pressure-check`: the temp directory's room and what its tmpfs holds,
//! memory total, io and memory PSI, and the write counters of the host and each unit cgroup.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use deciders::pressure_check::{Asked, Seen, Tmp, UnitWrites, Writes};
use runtime::usage::{self, Roots, UnitCounters};
use watchtower::fsstat::Usage;

use crate::sentinel::Env;

pub const FACT: &str = "pressure.read";
const TMP_FLOOR_MIB: i64 = 6144;

/// Unit classes whose writes are build, gate or landing work whatever they run at the moment of
/// the read.
const WRITER_CLASSES: [&str; 5] = [
    "gate-worker",
    "round",
    "image-build",
    "pass-landing",
    "spira-sccache-server",
];
/// A unit of any other name is a build writer while it hosts one of these.
const BUILD_COMMS: [&str; 3] = ["cargo", "rustc", "rust-lld"];
/// The container `spira/round-image-preflight.sh` names, writer in every phase of its setup.
const PREFLIGHT_CONTAINER: &str = "spira-round-image-preflight-";

/// The `full avg60` of a PSI file.
pub fn psi_full_avg60(text: &str) -> Option<f64> {
    let line = text.lines().find(|l| l.starts_with("full "))?;
    line.split_whitespace()
        .find_map(|w| w.strip_prefix("avg60="))?
        .parse()
        .ok()
}

/// The `full avg60` of `resource` under the PSI directory.
pub fn psi(dir: &Path, resource: &str) -> Option<f64> {
    std::fs::read_to_string(dir.join(resource))
        .ok()
        .and_then(|t| psi_full_avg60(&t))
}

/// The PSI directory the sentinel reads.
pub fn psi_dir(env: &Env) -> PathBuf {
    (env.getenv)("SPIRA_PSI_DIR")
        .unwrap_or_else(|| system_paths::PROC_PRESSURE.into())
        .into()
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
struct TmpEntry {
    name: String,
    mib: u64,
    age_secs: u64,
    unreadable: u64,
}

#[derive(Debug, Default, PartialEq, Eq)]
struct TmpClass {
    name: String,
    count: usize,
    mib: u64,
    oldest_secs: u64,
    live: usize,
    dead: usize,
    unreadable: u64,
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

fn group_tmp(entries: &[TmpEntry], alive: &dyn Fn(u32) -> bool) -> Vec<TmpClass> {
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

/// Allocated bytes under `path` (links are not followed) and the count of entries that could not be read.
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

fn scan_tmp(root: &Path, now: i64) -> Vec<TmpEntry> {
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

fn render_tmp_classes(path: &str, classes: &[TmpClass]) -> String {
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

/// The temp directory's room; its entries are scanned only when its tmpfs holds more than
/// `held_max_pct` of memory.
fn tmp(
    path: &str,
    meminfo: &Path,
    held_max_pct: i64,
    usage: &dyn Fn(&str) -> Option<Usage>,
    alive: &dyn Fn(u32) -> bool,
    now: i64,
) -> Option<Tmp> {
    let u = usage(path)?;
    let mem_total_mib = watchtower::disk_mem::mem_total_mb(meminfo);
    let held = u.size_mib - u.avail_mib;
    let classes = mem_total_mib
        .filter(|t| u.tmpfs && held > t * held_max_pct / 100)
        .map(|_| render_tmp_classes(path, &group_tmp(&scan_tmp(Path::new(path), now), alive)));
    Some(Tmp {
        avail_mib: u.avail_mib,
        size_mib: u.size_mib,
        tmpfs: u.tmpfs,
        mem_total_mib,
        classes,
    })
}

fn is_writer(roots: &Roots, owned: &BTreeSet<String>, u: &UnitCounters) -> bool {
    let name = Path::new(&u.cgroup)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or_default();
    WRITER_CLASSES.contains(&u.class.as_str())
        || runtime::units::is_round_or_gate_scope(name)
        || owned.contains(name)
        || usage::comms(roots, &u.cgroup)
            .iter()
            .any(|c| BUILD_COMMS.contains(&c.as_str()))
}

/// The host's cumulative written bytes and each unit cgroup's; none when the host's cannot be read.
fn writes(roots: &Roots) -> Option<Writes> {
    let host = usage::host_write_bytes(roots)?;
    let owned = usage::container_scopes(roots, PREFLIGHT_CONTAINER);
    let units = usage::units(roots)
        .into_iter()
        .filter(|u| u.class != usage::TOTAL_CLASS)
        .map(|u| UnitWrites {
            writer: is_writer(roots, &owned, &u),
            written: u.io.iter().map(|d| d.write_bytes).sum(),
            cgroup: u.cgroup,
        })
        .collect();
    Some(Writes { host, units })
}

pub fn read(env: &Env, input: &str) -> Result<String, String> {
    let asked: Asked = serde_json::from_str(input).map_err(|e| format!("{FACT} input: {e}"))?;
    let run = PathBuf::from((env.cfg)("SPIRA_RUN")?);
    let tmp_path = (env.getenv)("SPIRA_TMP_PROBE_PATH").unwrap_or_else(|| system_paths::TMP.into());
    let tmp_floor_mib = (env.getenv)("SPIRA_TMPFS_SHED_FREE_MIB")
        .and_then(|v| v.parse().ok())
        .unwrap_or(TMP_FLOOR_MIB);
    let meminfo = watchtower::process::meminfo_path();
    let psi_dir = psi_dir(env);
    let seen = Seen {
        tmp: tmp(
            &tmp_path,
            &meminfo,
            asked.held_max_pct,
            &watchtower::fsstat::usage,
            &pid_alive,
            wall_now(),
        ),
        tmp_path,
        tmp_floor_mib,
        psi_io: psi(&psi_dir, "io"),
        psi_memory: psi(&psi_dir, "memory"),
        writes: writes(&Roots::live(&run)),
    };
    super::said(FACT, &seen)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn usage(tmpfs: bool, avail_mib: i64) -> impl Fn(&str) -> Option<Usage> {
        move |_| {
            Some(Usage {
                avail_mib,
                size_mib: 4000,
                used_pct: 0,
                tmpfs,
            })
        }
    }

    #[test_id(tcbdyic)]
    #[test]
    fn the_tmpfs_is_scanned_by_owner_class_only_when_it_holds_more_than_the_share_asked() {
        let dir = testkit::TempDir::new("source-pressure-tmp");
        let meminfo = dir.path().join("meminfo");
        std::fs::write(&meminfo, "MemTotal:        8192000 kB\nMemFree: 1 kB\n").unwrap();
        let tmp_root = dir.path().join("tmp");
        for name in ["build-41-a", "build-42-b", "tmp.Ab12"] {
            std::fs::create_dir_all(tmp_root.join(name)).unwrap();
        }
        let path = tmp_root.to_string_lossy().into_owned();
        let alive = |pid: u32| pid == 41;
        let over = tmp(&path, &meminfo, 25, &usage(true, 1999), &alive, 0).unwrap();
        assert_eq!(over.mem_total_mib, Some(8000));
        let classes = over.classes.unwrap();
        assert!(
            classes.contains("- build: 0 MiB in 2, oldest 0m, owning pids 1 live / 1 dead\n"),
            "{classes}"
        );
        assert!(classes.contains("- tmp.*: 0 MiB in 1"), "{classes}");
        let at_share = tmp(&path, &meminfo, 25, &usage(true, 2000), &alive, 0).unwrap();
        assert_eq!(at_share.classes, None);
        let disk = tmp(&path, &meminfo, 25, &usage(false, 0), &alive, 0).unwrap();
        assert_eq!(disk.classes, None);
        assert_eq!(tmp(&path, &meminfo, 25, &|_| None, &alive, 0), None);
    }

    #[test_id(t0l32zy)]
    #[test]
    fn psi_reads_the_full_avg60_of_each_resource_and_an_absent_one_is_none() {
        let dir = testkit::TempDir::new("source-pressure-psi");
        std::fs::write(
            dir.path().join("io"),
            "some avg10=1.00 avg60=2.00 avg300=3.00 total=9\nfull avg10=4.00 avg60=12.50 avg300=6.00 total=9\n",
        )
        .unwrap();
        assert_eq!(psi(dir.path(), "io"), Some(12.5));
        assert_eq!(psi(dir.path(), "memory"), None);
    }

    #[test_id(tfmw356)]
    #[test]
    fn the_preflight_container_explains_a_stall_in_a_phase_with_no_build_process() {
        for backend in ["libpod", "docker"] {
            preflight_explains_the_stall(backend);
        }
    }

    fn preflight_explains_the_stall(backend: &str) {
        let dir = testkit::TempDir::new("source-pressure-preflight");
        let root = dir.path();
        let roots = Roots {
            cgroup: root.join("cg"),
            proc_dir: root.join("proc"),
            sys: root.join("sys"),
            run_dir: root.join("run"),
            bases: vec![],
            tmp: root.join("tmp"),
        };
        let put = |p: PathBuf, text: &str| {
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, text).unwrap();
        };
        put(
            roots.proc_dir.join("self/cgroup"),
            "0::/user@1.service/app.slice/spira-runtime-prod.service\n",
        );
        put(roots.proc_dir.join("7/comm"), "apt-get\n");
        let id = "ab".repeat(32);
        let scope = roots
            .cgroup
            .join(format!("user@1.service/user.slice/{backend}-{id}.scope"));
        put(scope.join("cgroup.procs"), "7\n");
        put(roots.tmp.join("spira-round-image-preflight-41.cid"), &id);
        let at = |mib: u64| {
            let line = format!("8:16 rbytes=0 wbytes={} rios=0 wios=1\n", mib << 20);
            put(roots.cgroup.join("io.stat"), &line);
            put(scope.join("io.stat"), &line);
            writes(&roots).unwrap()
        };
        let (_, prior) = deciders::pressure_check::observe(Some(&at(1)), &None, 0, 600);
        let (progress, _) = deciders::pressure_check::observe(Some(&at(1709)), &prior, 60, 600);
        assert!(
            progress.unwrap().explains_stall(),
            "{backend}: {progress:?}"
        );
    }
}
