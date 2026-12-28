//! A gate tree's build output on tmpfs (sp-z61hj; spira-config/DESIGN-build-cache.md §2.3,
//! DESIGN.md "The gate tree's target is on tmpfs").
//!
//! `<tree>/target` stays a real directory — git ignores it in every revision a gate tree can
//! hold (`target/`), so nothing inside it is ever an untracked file to a fence — and each of
//! its build directories ([`LINKED`]) is a symlink to `<root>/<tree basename>/<dir>` on a
//! RAM-backed tmpfs. Every path a step or the tools phase reads (`target/debug/<pkg>`,
//! `target/tree-tools/<id>`) is unchanged; only where the bytes land moves.

use std::fs;
use std::path::{Path, PathBuf};

/// The build directories of a gate tree that live on the tmpfs: the unit/tools profile (`dev`,
/// cargo's `debug` directory), the build fence's `make build` (release), the tree-keyed tools, and
/// the spawn-tally fence's clippy build.
pub const LINKED: [&str; 4] = ["release", "debug", "tree-tools", crate::spawn_tally::TARGET];

/// Directory under the run dir that held sp-nv7btk's warm per-slot targets, **retired**
/// (DESIGN.md "The gate tree's target is on tmpfs", sp-z61hj). A slot sat at a fixed path on the
/// disk while the gate tree it was linked from changed path with every branch, and every file of
/// a fresh gate tree is newer than the slot's outputs, so cargo found nothing in the workspace
/// fresh: each trial still recompiled every workspace crate and relinked every binary (87, all
/// of them, measured 2026-10-14), only now onto the one SATA disk instead of the tmpfs, under
/// the gate's `ionice -c3` — the 300 s cap. Nothing links into it any more; the name is kept so
/// a tree a gate of the previous release left linked there is never cleared through the link.
pub const WARM_DIR: &str = "gate-warm";

/// True when `dest` is `<base>/WARM_DIR/slot.<n>/<dir>`: never removed with a trial.
pub fn is_warm(dest: &Path) -> bool {
    dest.parent()
        .and_then(Path::parent)
        .and_then(Path::file_name)
        .is_some_and(|n| n == WARM_DIR)
}

/// True when `dest` is `<folder>/<dir>` for a folder of the builders' pool, which a gate leases
/// and never removes or donates.
pub fn is_pooled(dest: &Path) -> bool {
    dest.parent().is_some_and(spira_config::build_dir::is_slot)
}

/// Marker inside a kept `release` dir: the binaries are promised to a hand landing, so no
/// eviction or reaping removes them until the landing clears it or [`PIN_MAX_AGE`] passes.
pub const PIN: &str = ".gate-pinned";
pub const PIN_MAX_AGE: std::time::Duration = std::time::Duration::from_secs(6 * 3600);

/// True when `dir` holds a pin younger than [`PIN_MAX_AGE`].
pub fn pinned(dir: &Path) -> bool {
    let age = std::time::SystemTime::now().duration_since(mtime(&dir.join("release").join(PIN)));
    fs::symlink_metadata(dir.join("release").join(PIN)).is_ok()
        && age.is_ok_and(|a| a < PIN_MAX_AGE)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Limits {
    /// Total MiB of every tree's directory under the root before the least recently used
    /// unlocked ones are evicted.
    pub cap_mib: u64,
    /// sp-s8v5r: besides the byte cap, keep evicting LRU unlocked trees while the root's
    /// real free space is below this (`SPIRA_TMPFS_SHED_FREE_MIB`).
    /// law-reduce-the-count-never-throttle-the-job: reduce the count of cached trees here
    /// rather than refuse the trial.
    pub shed_free_mib: u64,
}

impl Limits {
    /// From the operator's variables. The cap has no default: an empty or unparsable one is
    /// refused by name.
    pub fn from_vars(cap: &str, shed: &str) -> Result<Limits, String> {
        let cap_mib = cap
            .trim()
            .parse::<u64>()
            .map_err(|_| format!("SPIRA_GATE_TARGET_CAP_MIB is {cap:?}, not a number of MiB"))?;
        Ok(Limits {
            cap_mib,
            shed_free_mib: shed.trim().parse::<u64>().unwrap_or(6144),
        })
    }
}

pub use spira_config::build::on_tmpfs;

/// Where gate-tree targets live: `explicit` (`$SPIRA_GATE_TARGET_ROOT`) when set, else
/// `/tmp/spira-gate-target-<sha256(run)[..6]>` when `/tmp` is a tmpfs, else None (no tmpfs
/// to offer — the target stays in the tree).
pub fn root(explicit: &str, run: &str, tmp_is_tmpfs: bool) -> Option<PathBuf> {
    if !explicit.trim().is_empty() {
        return Some(PathBuf::from(explicit.trim()));
    }
    if !tmp_is_tmpfs {
        return None;
    }
    use sha2::{Digest, Sha256};
    let h = Sha256::digest(run.as_bytes());
    let hex: String = h.iter().take(3).map(|b| format!("{b:02x}")).collect();
    Some(PathBuf::from(format!(
        "{}/spira-gate-target-{hex}",
        system_paths::TMP
    )))
}

/// Bytes under `p`, not following symlinks.
pub fn size_of(p: &Path) -> u64 {
    let Ok(md) = fs::symlink_metadata(p) else {
        return 0;
    };
    if !md.is_dir() {
        use std::os::unix::fs::MetadataExt;
        return md.blocks() * 512;
    }
    fs::read_dir(p)
        .map(|rd| rd.flatten().map(|e| size_of(&e.path())).sum())
        .unwrap_or(0)
}

fn mtime(p: &Path) -> std::time::SystemTime {
    fs::metadata(p)
        .and_then(|m| m.modified())
        .unwrap_or(std::time::UNIX_EPOCH)
}

/// True when nobody holds `lock` (a non-blocking exclusive `flock` succeeds, and is released).
/// A lock file that does not exist is free.
pub fn lock_free(lock: &Path) -> bool {
    use std::os::unix::io::AsRawFd;
    let Ok(f) = fs::OpenOptions::new().read(true).open(lock) else {
        return true;
    };
    // SAFETY: flock on a descriptor we own; it is closed (and so unlocked) on drop.
    unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) == 0 }
}

/// What [`prepare`] did, for the trial's log.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Prepared {
    pub dir: PathBuf,
    pub orphans: Vec<String>,
    pub evicted: Vec<String>,
    /// MiB freed on the disk by replacing a tree's real build directories.
    pub disk_freed_mib: u64,
    /// `prepare` removed a pooled entry.
    pub pool_shed: bool,
}

/// Put `tree`'s build directories on `root` (DESIGN-build-cache.md §2.3): remove orphans (a
/// directory whose gate tree `trees_dir/<name>` is gone), evict the least recently used
/// unlocked trees' directories while the total is over the cap, and link. `free_mib` is the
/// statvfs probe that drives eviction; room is never a reason to refuse.
pub fn prepare(
    root: &Path,
    trees_dir: &Path,
    tree: &Path,
    lim: &Limits,
    free_mib: &dyn Fn(&Path) -> Option<u64>,
    held: &dyn Fn(&str) -> bool,
) -> Result<Prepared, String> {
    let name = tree
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .ok_or_else(|| format!("gate: {} has no name", tree.display()))?;
    fs::create_dir_all(root).map_err(|e| format!("gate: cannot create {}: {e}", root.display()))?;
    let mut out = Prepared {
        dir: root.join(&name),
        ..Prepared::default()
    };

    // 1. Orphans: their gate tree was swept (gate-sweep.sh removes the worktree, and with it
    //    only the symlinks).
    let mut live: Vec<(PathBuf, String)> = Vec::new();
    for e in fs::read_dir(root)
        .map_err(|e| format!("gate: cannot read {}: {e}", root.display()))?
        .flatten()
    {
        let n = e.file_name().to_string_lossy().into_owned();
        if n == name || n == crate::warm::POOL || n == crate::handoff::DIR {
            continue;
        }
        if !trees_dir.join(&n).is_dir() && !pinned(&e.path()) && !held(&n) {
            let _ = fs::remove_dir_all(e.path());
            out.orphans.push(n);
        } else if trees_dir.join(&n).is_dir() {
            live.push((e.path(), n));
        }
    }

    // 2. The cap, least recently used first; a tree whose lock is held is a running trial.
    //    Besides the byte cap, sp-s8v5r also keeps evicting while the root's actual free
    //    space is short of `shed_free_mib` — the signal that paged "Disk quota exceeded"
    //    twice in one day, which the byte cap alone does not see (another process on the
    //    same tmpfs, like testenv's warm slots, can eat the room this cap never counted).
    let mut sizes: Vec<(PathBuf, String, u64)> = live
        .into_iter()
        .map(|(p, n)| {
            let s = size_of(&p);
            (p, n, s)
        })
        .collect();
    let own = size_of(&out.dir);
    let mut total: u64 = sizes.iter().map(|s| s.2).sum::<u64>() + own + crate::handoff::size(root);
    let cap = lim.cap_mib * 1024 * 1024;
    let short = || free_mib(root).is_some_and(|f| f < lim.shed_free_mib);
    let mut pooled = crate::warm::size(root);
    sizes.sort_by_key(|(p, _, _)| mtime(p));
    for (p, n, s) in sizes {
        if total + pooled <= cap && !short() {
            break;
        }
        if !lock_free(&trees_dir.join(format!("{n}.lock"))) || pinned(&p) || held(&n) {
            continue;
        }
        let _ = fs::remove_dir_all(&p);
        total = total.saturating_sub(s);
        out.evicted.push(n);
    }
    // The pool goes last, one claimable entry at a time, oldest first: an idle tree is rebuilt
    // cold by nobody, a pooled entry is what the next gate adopts.
    while total + pooled > cap || short() {
        let Some(freed) = crate::warm::evict_oldest(root) else {
            break;
        };
        pooled = pooled.saturating_sub(freed);
        out.pool_shed = true;
    }

    // 3. Link. A real directory from before is removed (its disk freed); a dangling or
    //    foreign link is replaced.
    let target = tree.join("target");
    if fs::symlink_metadata(&target)
        .map(|m| m.file_type().is_symlink())
        .unwrap_or(false)
    {
        let _ = fs::remove_file(&target);
    }
    fs::create_dir_all(&target)
        .map_err(|e| format!("gate: cannot create {}: {e}", target.display()))?;
    for d in LINKED {
        let dest = out.dir.join(d);
        fs::create_dir_all(&dest)
            .map_err(|e| format!("gate: cannot create {}: {e}", dest.display()))?;
        let link = target.join(d);
        match fs::symlink_metadata(&link) {
            Ok(m) if m.file_type().is_symlink() => {
                if fs::read_link(&link).ok().as_deref() == Some(dest.as_path()) {
                    continue;
                }
                let _ = fs::remove_file(&link);
            }
            Ok(m) if m.is_dir() => {
                out.disk_freed_mib += size_of(&link) / (1024 * 1024);
                fs::remove_dir_all(&link)
                    .map_err(|e| format!("gate: cannot clear {}: {e}", link.display()))?;
            }
            Ok(_) => {
                let _ = fs::remove_file(&link);
            }
            Err(_) => {}
        }
        std::os::unix::fs::symlink(&dest, &link).map_err(|e| {
            format!(
                "gate: cannot link {} to {}: {e}",
                link.display(),
                dest.display()
            )
        })?;
    }
    // 5. The tree's `spira` beside the build dirs (sp-o05mz). A binary run from the tmpfs
    //    resolves its own path there (current_exe follows the link), and the sentinel and
    //    mail find the harness home by walking up from it (`<exe>/../spira/lib.sh`). Without
    //    this link they die "cannot find lib.sh" in the gate alone, where suites run them
    //    under `env -i` with no SPIRA_HOME.
    let home_link = out.dir.join("spira");
    let home = tree.join("spira");
    if fs::read_link(&home_link).ok().as_deref() != Some(home.as_path()) {
        let _ = fs::remove_file(&home_link);
        std::os::unix::fs::symlink(&home, &home_link).map_err(|e| {
            format!(
                "gate: cannot link {} to {}: {e}",
                home_link.display(),
                home.display()
            )
        })?;
    }
    // Recently used: the eviction order of the next trial.
    let _ = fs::File::open(&out.dir).and_then(|d| d.set_modified(std::time::SystemTime::now()));
    Ok(out)
}

/// Remove the tmpfs directories `tree`'s build links point at (a finished gate's output is
/// read by nobody), sparing `release` when the caller still has to stage it. Returns MiB freed.
pub fn release_tree(tree: &Path, keep_release: bool) -> u64 {
    let mut bytes = 0;
    let mut homes: Vec<PathBuf> = Vec::new();
    for d in LINKED {
        let link = tree.join("target").join(d);
        if keep_release && d == "release" {
            let _ = fs::write(link.join(PIN), "");
            continue;
        }
        let Ok(dest) = fs::read_link(&link) else {
            continue;
        };
        if is_warm(&dest) || is_pooled(&dest) {
            let _ = fs::remove_file(&link);
            continue;
        }
        bytes += size_of(&dest);
        let _ = fs::remove_dir_all(&dest);
        let _ = fs::remove_file(&link);
        if let Some(p) = dest.parent() {
            homes.push(p.to_path_buf());
        }
    }
    homes.sort();
    homes.dedup();
    for h in homes {
        if !keep_release {
            let _ = fs::remove_file(h.join("spira")); // the home link (sp-o05mz), never its target
            for f in crate::warm::RECORD
                .into_iter()
                .chain([".target-clean-report.json"])
            {
                let _ = fs::remove_file(h.join(f));
            }
        }
        let _ = fs::remove_dir(&h); // only when empty
    }
    bytes / (1024 * 1024)
}

/// True when a live gate admission slot names the branch whose gate tree is `name`
/// (`.gate.<repo>.<tree_key(branch)>`). The slot is held for the whole gate, so unlike the
/// tree lock it survives a lock file that was moved or recreated.
pub fn held_by_gate(run: &Path, name: &str) -> bool {
    spira_config::admission::gate_occupancy(run, 0)
        .holders
        .iter()
        .any(|l| name.ends_with(&format!(".{}", crate::parse::tree_key(&l.who))))
}

/// True when every build directory `prepare` linked in `tree` still resolves. A tree with no
/// links (built in place, no tmpfs) is intact.
pub fn intact(tree: &Path) -> bool {
    LINKED.iter().all(|d| {
        let link = tree.join("target").join(d);
        !fs::symlink_metadata(&link).is_ok_and(|m| m.file_type().is_symlink()) || link.exists()
    })
}

/// How many of `stale` entries a `fraction` of the stale set allows: at least one while any is
/// stale, so a bound never stalls a reap.
pub fn bound(stale: usize, fraction: f64) -> usize {
    ((stale as f64) * fraction - 1e-9)
        .ceil()
        .max(if stale > 0 { 1.0 } else { 0.0 }) as usize
}

/// Backstop for crashed gates: remove every `root/<name>` untouched for `max_age` that no
/// gate holds (`trees_dir/<name>.lock` free, no admission slot naming it, `busy` false).
/// With `fraction`, only that share of the stale set by count goes, oldest first. Returns the
/// names removed (or, with `dry`, that would be). A `trees_dir` that is not a directory proves
/// no lock free, so nothing is removed.
pub fn reap_stale(
    root: &Path,
    trees_dir: &Path,
    max_age: std::time::Duration,
    fraction: Option<f64>,
    dry: bool,
    busy: &dyn Fn(&Path) -> bool,
    held: &dyn Fn(&str) -> bool,
) -> Vec<String> {
    let now = std::time::SystemTime::now();
    let mut stale = Vec::new();
    if !trees_dir.is_dir() {
        return Vec::new();
    }
    let Ok(rd) = fs::read_dir(root) else {
        return Vec::new();
    };
    for e in rd.flatten() {
        let n = e.file_name().to_string_lossy().into_owned();
        let p = e.path();
        let modified = mtime(&p);
        if n == crate::warm::POOL
            || n == crate::handoff::DIR
            || !p.is_dir()
            || now.duration_since(modified).unwrap_or_default() < max_age
        {
            continue;
        }
        if !lock_free(&trees_dir.join(format!("{n}.lock")))
            || pinned(&p)
            || busy(&p)
            || busy(&trees_dir.join(&n))
            || held(&n)
        {
            continue;
        }
        stale.push((modified, n, p));
    }
    stale.sort();
    if let Some(f) = fraction {
        stale.truncate(bound(stale.len(), f));
    }
    let mut out = Vec::new();
    for (_, n, p) in stale {
        if !dry {
            let _ = fs::remove_dir_all(&p);
        }
        out.push(n);
    }
    out.sort();
    out
}

/// Remove every `trees_dir/.gate.*.lock` whose tree is gone and that nobody holds, with its
/// `.lock.holder`. The lock is taken before it is unlinked, so a gate that opened it
/// meanwhile finds its descriptor stale and locks again by path. Returns how many (with `dry`,
/// would be).
pub fn reap_orphan_locks(trees_dir: &Path, dry: bool) -> usize {
    use std::os::unix::io::AsRawFd;
    let Ok(rd) = fs::read_dir(trees_dir) else {
        return 0;
    };
    let mut n = 0;
    for e in rd.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        let Some(tree) = name
            .strip_suffix(".lock")
            .filter(|t| t.starts_with(".gate."))
        else {
            continue;
        };
        if fs::symlink_metadata(trees_dir.join(tree)).is_ok() {
            continue;
        }
        let lock = e.path();
        let Ok(f) = fs::OpenOptions::new().read(true).open(&lock) else {
            continue;
        };
        // SAFETY: flock on a descriptor we own; closing it releases the lock.
        if unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
            continue;
        }
        if fs::symlink_metadata(trees_dir.join(tree)).is_ok() {
            continue;
        }
        if !dry {
            let _ = fs::remove_file(&lock);
            let _ = fs::remove_file(trees_dir.join(format!("{name}.holder")));
        }
        n += 1;
    }
    n
}

/// Space this user can still write under `p`: statvfs free or quota headroom, whichever is smaller.
pub fn free_mib(p: &Path) -> Option<u64> {
    spira_config::room::avail_mib(p)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(tb7sphs)]
    #[test]
    fn a_bound_is_a_share_of_the_stale_set_by_count_and_never_zero_while_any_is_stale() {
        assert_eq!(
            [
                bound(20, 0.1),
                bound(5, 0.1),
                bound(1, 0.1),
                bound(0, 0.1),
                bound(10, 1.0)
            ],
            [2, 1, 1, 0, 10]
        );
    }

    #[allow(dead_code)]
    struct Scratch(testkit::TempDir, PathBuf);
    impl Scratch {
        fn new(tag: &str) -> Scratch {
            let t = testkit::TempDir::new(&format!("gate-target-{tag}"));
            let p = t.path().to_path_buf();
            Scratch(t, p)
        }
    }

    fn lim(cap: u64) -> Limits {
        Limits {
            cap_mib: cap,
            shed_free_mib: 0,
        }
    }
    fn roomy(_: &Path) -> Option<u64> {
        Some(1 << 20)
    }
    fn write_mib(p: &Path, mib: usize) {
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, vec![7u8; mib * 1024 * 1024]).unwrap();
    }

    #[test_id(t691zb1)]
    #[test]
    fn links_every_build_dir_and_frees_a_real_one_from_before() {
        let s = Scratch::new("link");
        let (root, trees) = (s.1.join("root"), s.1.join("worktree"));
        let tree = trees.join(".gate.harness.b");
        write_mib(&tree.join("target/debug/deps/libx.rlib"), 2);
        let p = prepare(&root, &trees, &tree, &lim(100), &roomy, &|_| false).unwrap();
        assert_eq!(p.dir, root.join(".gate.harness.b"));
        assert_eq!(p.disk_freed_mib, 2);
        for d in LINKED {
            let l = tree.join("target").join(d);
            assert!(
                fs::symlink_metadata(&l).unwrap().file_type().is_symlink(),
                "{d}"
            );
            assert_eq!(
                fs::read_link(&l).unwrap(),
                root.join(".gate.harness.b").join(d)
            );
        }
        // cargo writes through the link; a second prepare leaves it (and the bytes) alone.
        write_mib(&tree.join("target/debug/deps/liby.rlib"), 1);
        let p2 = prepare(&root, &trees, &tree, &lim(100), &roomy, &|_| false).unwrap();
        assert_eq!(p2.disk_freed_mib, 0);
        assert!(root.join(".gate.harness.b/debug/deps/liby.rlib").is_file());
        // `target` itself stays a real directory: git ignores `target/` in every revision.
        assert!(fs::symlink_metadata(tree.join("target")).unwrap().is_dir());
    }

    #[test_id(tx5ry3x)]
    #[test]
    fn the_warm_pool_is_not_swept_as_an_orphan_and_is_shed_over_the_cap() {
        let s = Scratch::new("pool");
        let (root, trees) = (s.1.join("root"), s.1.join("worktree"));
        let tree = trees.join(".gate.harness.p");
        fs::create_dir_all(&tree).unwrap();
        write_mib(
            &root
                .join(crate::warm::POOL)
                .join("r/e1/debug/deps/libz.rlib"),
            1,
        );
        let under = prepare(&root, &trees, &tree, &lim(100), &roomy, &|_| false).unwrap();
        assert!(!under.pool_shed);
        assert!(root.join(crate::warm::POOL).join("r/e1").is_dir());
        let over = prepare(&root, &trees, &tree, &lim(0), &roomy, &|_| false).unwrap();
        assert!(over.pool_shed);
        assert!(!root.join(crate::warm::POOL).join("r/e1").exists());
    }

    fn held_tree(trees: &Path, name: &str) -> fs::File {
        use std::os::unix::io::AsRawFd;
        let f = fs::File::create(trees.join(format!("{name}.lock"))).unwrap();
        assert_eq!(
            unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) },
            0
        );
        f
    }

    fn aged(p: &Path, secs_ago: u64) {
        let at = std::time::SystemTime::now() - std::time::Duration::from_secs(secs_ago);
        fs::File::open(p).unwrap().set_modified(at).unwrap();
    }

    #[test_id(t0ftqys)]
    #[test]
    fn an_idle_tree_is_evicted_before_a_pooled_entry_when_over_the_cap() {
        let s = Scratch::new("idle-before-pool");
        let (root, trees) = (s.1.join("root"), s.1.join("worktree"));
        for t in ["idle", "busy"] {
            fs::create_dir_all(trees.join(format!(".gate.harness.{t}"))).unwrap();
            write_mib(&root.join(format!(".gate.harness.{t}/debug/x")), 4);
        }
        let _lock = held_tree(&trees, ".gate.harness.busy");
        write_mib(
            &root
                .join(crate::warm::POOL)
                .join("r/e1/debug/deps/libz.rlib"),
            4,
        );
        let tree = trees.join(".gate.harness.new");
        fs::create_dir_all(&tree).unwrap();
        let p = prepare(&root, &trees, &tree, &lim(10), &roomy, &|_| false).unwrap();
        assert_eq!(p.evicted, vec![".gate.harness.idle".to_string()]);
        assert!(!p.pool_shed);
        assert!(root
            .join(crate::warm::POOL)
            .join("r/e1/debug/deps/libz.rlib")
            .is_file());
    }

    #[test_id(tivobcg)]
    #[test]
    fn with_only_locked_trees_the_older_pooled_entry_goes_and_the_newer_stays() {
        let s = Scratch::new("oldest-pool");
        let (root, trees) = (s.1.join("root"), s.1.join("worktree"));
        for t in ["a", "b"] {
            fs::create_dir_all(trees.join(format!(".gate.harness.{t}"))).unwrap();
            write_mib(&root.join(format!(".gate.harness.{t}/debug/x")), 4);
        }
        let _la = held_tree(&trees, ".gate.harness.a");
        let _lb = held_tree(&trees, ".gate.harness.b");
        let pool = root.join(crate::warm::POOL);
        write_mib(&pool.join("r/old/debug/deps/libz.rlib"), 4);
        write_mib(&pool.join("q/new/debug/deps/libz.rlib"), 4);
        aged(&pool.join("r/old"), 600);
        aged(&pool.join("q/new"), 60);
        let tree = trees.join(".gate.harness.new");
        fs::create_dir_all(&tree).unwrap();
        let p = prepare(&root, &trees, &tree, &lim(13), &roomy, &|_| false).unwrap();
        assert!(p.pool_shed && p.evicted.is_empty());
        assert!(!pool.join("r/old").exists());
        assert!(pool.join("q/new").is_dir());
    }

    #[test_id(tv5iuvj)]
    #[test]
    fn an_empty_or_unparsable_cap_is_refused_by_name() {
        for bad in ["", " ", "x"] {
            let e = Limits::from_vars(bad, "6144").unwrap_err();
            assert!(e.contains("SPIRA_GATE_TARGET_CAP_MIB"), "{e}");
        }
    }

    #[test_id(ts24qfb)]
    #[test]
    fn a_binary_built_on_the_tmpfs_finds_the_tree_home_by_walking_up_from_itself() {
        let s = Scratch::new("home");
        let (root, trees) = (s.1.join("root"), s.1.join("worktree"));
        let tree = trees.join(".gate.harness.h");
        fs::create_dir_all(tree.join("spira")).unwrap();
        fs::write(tree.join("spira/lib.sh"), "").unwrap();
        let p = prepare(&root, &trees, &tree, &lim(100), &roomy, &|_| false).unwrap();
        // Where current_exe() lands for a binary run through target/release: the tmpfs side.
        let exe = p.dir.join("release").join("sentinel");
        assert!(
            exe.parent().unwrap().join("../spira/lib.sh").is_file(),
            "<exe>/../spira/lib.sh must resolve"
        );
        assert_eq!(
            fs::read_link(p.dir.join("spira")).unwrap(),
            tree.join("spira")
        );
        // Idempotent: a second prepare leaves the link as it is.
        prepare(&root, &trees, &tree, &lim(100), &roomy, &|_| false).unwrap();
        assert_eq!(
            fs::read_link(p.dir.join("spira")).unwrap(),
            tree.join("spira")
        );
    }

    #[test_id(tyh2iyf)]
    #[test]
    fn a_target_symlink_is_replaced_by_a_directory_and_a_dangling_link_is_restored() {
        let s = Scratch::new("dangle");
        let (root, trees) = (s.1.join("root"), s.1.join("worktree"));
        let tree = trees.join(".gate.harness.b");
        fs::create_dir_all(&tree).unwrap();
        std::os::unix::fs::symlink(system_paths::NONEXISTENT, tree.join("target")).unwrap();
        prepare(&root, &trees, &tree, &lim(100), &roomy, &|_| false).unwrap();
        fs::remove_dir_all(root.join(".gate.harness.b")).unwrap(); // evicted by another trial
        prepare(&root, &trees, &tree, &lim(100), &roomy, &|_| false).unwrap();
        assert!(
            tree.join("target/debug").is_dir(),
            "the link resolves again"
        );
    }

    #[test_id(tkj3yhr)]
    #[test]
    fn orphans_go_and_the_least_recently_used_unlocked_tree_is_evicted_over_the_cap() {
        let s = Scratch::new("cap");
        let (root, trees) = (s.1.join("root"), s.1.join("worktree"));
        for (i, t) in ["old", "mid", "held"].into_iter().enumerate() {
            fs::create_dir_all(trees.join(format!(".gate.harness.{t}"))).unwrap();
            write_mib(&root.join(format!(".gate.harness.{t}/debug/x")), 2);
            let at =
                std::time::SystemTime::now() - std::time::Duration::from_secs(600 - 60 * i as u64);
            fs::File::open(root.join(format!(".gate.harness.{t}")))
                .unwrap()
                .set_modified(at)
                .unwrap();
        }
        // "held" is the oldest now, and a running trial holds its lock.
        let _ = fs::File::open(root.join(".gate.harness.held")).and_then(|d| {
            d.set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(1))
        });
        let lock = trees.join(".gate.harness.held.lock");
        let f = fs::File::create(&lock).unwrap();
        use std::os::unix::io::AsRawFd;
        assert_eq!(
            unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) },
            0
        );
        write_mib(&root.join(".gate.harness.gone/debug/x"), 1); // its tree was swept
        let tree = trees.join(".gate.harness.new");
        fs::create_dir_all(&tree).unwrap();
        let p = prepare(&root, &trees, &tree, &lim(5), &roomy, &|_| false).unwrap();
        assert_eq!(p.orphans, vec![".gate.harness.gone".to_string()]);
        assert_eq!(
            p.evicted,
            vec![".gate.harness.old".to_string()],
            "held is skipped, old goes, then under the cap"
        );
        assert!(root.join(".gate.harness.held/debug/x").is_file());
        assert!(root.join(".gate.harness.mid/debug/x").is_file());
        drop(f);
    }

    #[test_id(tlfmv0n)]
    #[test]
    fn a_trial_starts_on_a_root_reporting_less_free_space_than_the_old_4096_mib_floor() {
        let s = Scratch::new("short");
        let (root, trees) = (s.1.join("root"), s.1.join("worktree"));
        let tree = trees.join(".gate.harness.b");
        fs::create_dir_all(&tree).unwrap();
        let lim = Limits {
            cap_mib: 100,
            shed_free_mib: 0,
        };
        let p = prepare(&root, &trees, &tree, &lim, &|_| Some(100), &|_| false).unwrap();
        assert!(tree.join("target").is_dir(), "linked and building");
        assert_eq!(p.dir, root.join(".gate.harness.b"));
        prepare(&root, &trees, &tree, &lim, &|_| None, &|_| false).unwrap();
    }

    #[test_id(tphk9t2)]
    #[test]
    fn the_root_is_explicit_else_a_run_keyed_tmp_dir_else_none() {
        assert_eq!(root("x/y", "run", false), Some(PathBuf::from("x/y")));
        let a = root("", "srv/a/run", true).unwrap();
        assert!(a
            .to_string_lossy()
            .starts_with(&format!("{}/spira-gate-target-", system_paths::TMP)));
        assert_ne!(
            a,
            root("", "srv/b/run", true).unwrap(),
            "two installs never share a root"
        );
        assert_eq!(root("", "run", false), None);
        assert_eq!(
            Limits::from_vars("1", "x"),
            Ok(Limits {
                cap_mib: 1,
                shed_free_mib: 6144
            })
        );
        assert_eq!(Limits::from_vars("1", "500").unwrap().shed_free_mib, 500);
    }

    /// sp-s8v5r, positive control: the byte cap alone (deliberately huge) would evict
    /// nothing; a fake free-space reading below the shared shed floor does, oldest
    /// unlocked tree first, and a held tree is never touched. The same low reading against
    /// a floor it already clears evicts nothing — proof the floor, not the fake itself,
    /// drives it.
    #[test_id(tjxyfza)]
    #[test]
    fn the_floor_evicts_further_than_the_cap_but_never_a_held_tree() {
        let s = Scratch::new("floor");
        let (root, trees) = (s.1.join("root"), s.1.join("worktree"));
        for (i, t) in ["old", "mid", "held"].into_iter().enumerate() {
            fs::create_dir_all(trees.join(format!(".gate.harness.{t}"))).unwrap();
            write_mib(&root.join(format!(".gate.harness.{t}/debug/x")), 1);
            let at =
                std::time::SystemTime::now() - std::time::Duration::from_secs(600 - 60 * i as u64);
            fs::File::open(root.join(format!(".gate.harness.{t}")))
                .unwrap()
                .set_modified(at)
                .unwrap();
        }
        // "held" is the oldest now, and a running trial holds its lock.
        let _ = fs::File::open(root.join(".gate.harness.held")).and_then(|d| {
            d.set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(1))
        });
        let lock = trees.join(".gate.harness.held.lock");
        let f = fs::File::create(&lock).unwrap();
        use std::os::unix::io::AsRawFd;
        assert_eq!(
            unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) },
            0
        );

        let tree = trees.join(".gate.harness.new");
        fs::create_dir_all(&tree).unwrap();

        // RED FIRST: a huge byte cap would evict nothing on its own; 50 MiB free below a
        // 200 MiB floor makes the eviction continue past the cap check — but stops as soon
        // as the (fake) drop clears the floor, and never touches the held tree.
        let calls = std::cell::Cell::new(0u64);
        let short = move |_: &Path| {
            let n = calls.get();
            calls.set(n + 1);
            Some(if n < 2 { 50 } else { 300 })
        };
        let lim_floor = Limits {
            cap_mib: 1_000_000,
            shed_free_mib: 200,
        };
        let p = prepare(&root, &trees, &tree, &lim_floor, &short, &|_| false).unwrap();
        assert_eq!(
            p.evicted,
            vec![".gate.harness.old".to_string()],
            "held is skipped despite being the LRU; old alone clears the floor"
        );
        assert!(root.join(".gate.harness.held/debug/x").is_file());
        assert!(root.join(".gate.harness.mid/debug/x").is_file());

        // CONTROL: the identical 50 MiB reading, but a floor it already clears — nothing
        // is shed, so the behavior above is the floor's, not an eviction that always runs.
        let tree2 = trees.join(".gate.harness.new2");
        fs::create_dir_all(&tree2).unwrap();
        let lim_ok = Limits {
            cap_mib: 1_000_000,
            shed_free_mib: 10,
        };
        let p2 = prepare(&root, &trees, &tree2, &lim_ok, &|_| Some(50u64), &|_| false).unwrap();
        assert!(
            p2.evicted.is_empty(),
            "50 MiB free already clears a 10 MiB floor — nothing to shed"
        );
        drop(f);
    }
    #[test_id(tfyw8r5)]
    #[test]
    fn a_finished_gate_drops_its_target_but_can_spare_release() {
        let s = Scratch::new("release");
        let (root, trees) = (s.1.join("root"), s.1.join("worktree"));
        let tree = trees.join(".gate.harness.b");
        fs::create_dir_all(&tree).unwrap();
        prepare(&root, &trees, &tree, &lim(100), &roomy, &|_| false).unwrap();
        write_mib(&tree.join("target/debug/x"), 2);
        write_mib(&tree.join("target/release/y"), 1);
        assert_eq!(release_tree(&tree, true), 2);
        assert!(!root.join(".gate.harness.b/debug").exists());
        assert!(
            root.join(".gate.harness.b/release/y").is_file(),
            "release is spared for staging"
        );
        release_tree(&tree, false);
        assert!(
            !root.join(".gate.harness.b").exists(),
            "nothing left: the dir goes too"
        );
    }

    #[test_id(trfhk4o)]
    #[test]
    fn stale_unheld_dirs_are_reaped_and_held_or_fresh_ones_are_not() {
        let s = Scratch::new("stale");
        let (root, trees) = (s.1.join("root"), s.1.join("worktree"));
        fs::create_dir_all(&trees).unwrap();
        let old = std::time::SystemTime::now() - std::time::Duration::from_secs(3 * 3600);
        for n in ["stale", "held", "busy", "fresh"] {
            write_mib(&root.join(n).join("debug/x"), 1);
            if n != "fresh" {
                fs::File::open(root.join(n))
                    .unwrap()
                    .set_modified(old)
                    .unwrap();
            }
        }
        let lock = trees.join("held.lock");
        fs::write(&lock, "").unwrap();
        let _held = {
            use std::os::unix::io::AsRawFd;
            let f = fs::File::open(&lock).unwrap();
            assert_eq!(
                unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) },
                0
            );
            f
        };
        let busy = |p: &Path| p.ends_with("busy");
        let two_h = std::time::Duration::from_secs(2 * 3600);
        assert_eq!(
            reap_stale(&root, &trees, two_h, None, true, &busy, &|_| false),
            vec!["stale".to_string()]
        );
        assert!(root.join("stale").exists(), "dry run removes nothing");
        assert_eq!(
            reap_stale(&root, &trees, two_h, None, false, &busy, &|_| false),
            vec!["stale".to_string()]
        );
        assert!(!root.join("stale").exists());
        write_mib(&root.join(crate::warm::POOL).join("e/debug/x"), 1);
        fs::File::open(root.join(crate::warm::POOL))
            .unwrap()
            .set_modified(old)
            .unwrap();
        assert!(
            reap_stale(&root, &trees, two_h, None, false, &busy, &|_| false).is_empty(),
            "an idle warm pool is not a stale tree"
        );
        let round = root.join(crate::handoff::DIR);
        write_mib(&round.join("debug/x"), 1);
        fs::File::open(&round).unwrap().set_modified(old).unwrap();
        assert!(
            reap_stale(&root, &trees, two_h, None, false, &busy, &|_| false).is_empty(),
            "the round's directory is no stale tree"
        );
        for n in ["held", "busy", "fresh"] {
            assert!(root.join(n).join("debug/x").is_file(), "{n} kept");
        }
    }

    #[test_id(t0mfxr8)]
    #[test]
    fn an_orphaned_tree_lock_is_removed_with_its_holder_and_counted() {
        let s = Scratch::new("orphan");
        fs::write(s.1.join(".gate.h.x.lock"), "").unwrap();
        fs::write(s.1.join(".gate.h.x.lock.holder"), "1 1\n").unwrap();
        assert_eq!(reap_orphan_locks(&s.1, false), 1);
        assert!(
            !s.1.join(".gate.h.x.lock").exists() && !s.1.join(".gate.h.x.lock.holder").exists()
        );
    }

    #[test_id(t18qk87)]
    #[test]
    fn an_orphaned_tree_lock_another_descriptor_holds_stays() {
        use std::os::unix::io::AsRawFd;
        let s = Scratch::new("orphan-held");
        let lock = s.1.join(".gate.h.x.lock");
        fs::write(&lock, "").unwrap();
        let f = fs::File::open(&lock).unwrap();
        assert_eq!(
            unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) },
            0
        );
        assert_eq!(reap_orphan_locks(&s.1, false), 0);
        assert!(lock.exists());
    }

    #[test_id(tcghp7c)]
    #[test]
    fn a_tree_lock_whose_tree_exists_stays() {
        let s = Scratch::new("orphan-tree");
        fs::create_dir(s.1.join(".gate.h.x")).unwrap();
        fs::write(s.1.join(".gate.h.x.lock"), "").unwrap();
        assert_eq!(reap_orphan_locks(&s.1, false), 0);
        assert!(s.1.join(".gate.h.x.lock").exists());
    }

    #[test_id(tatwun6)]
    #[test]
    fn a_dry_orphan_lock_pass_removes_nothing_and_still_counts() {
        let s = Scratch::new("orphan-dry");
        fs::write(s.1.join(".gate.h.x.lock"), "").unwrap();
        assert_eq!(reap_orphan_locks(&s.1, true), 1);
        assert!(s.1.join(".gate.h.x.lock").exists());
    }

    #[test_id(tozc9sq)]
    #[test]
    fn a_target_a_live_gate_slot_names_is_never_reaped_or_evicted_whatever_its_lock_says() {
        use std::os::unix::io::AsRawFd;
        let s = Scratch::new("slot");
        let (run, root, trees) = (s.1.join("run"), s.1.join("root"), s.1.join("worktree"));
        let slots = spira_config::admission::Pool::Gate.dir(&run);
        fs::create_dir_all(&slots).unwrap();
        fs::create_dir_all(&trees).unwrap();
        let f = fs::File::create(slots.join("slot.1.lock")).unwrap();
        assert_eq!(
            unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) },
            0
        );
        fs::write(
            slots.join("slot.1.holder"),
            spira_config::admission::gate_holder_line(std::process::id(), 0, "spira/sp-a1", 1),
        )
        .unwrap();
        assert!(held_by_gate(&run, ".gate.harness.spira-sp-a1"));
        assert!(!held_by_gate(&run, ".gate.harness.spira-sp-b2"));

        let old = std::time::SystemTime::now() - std::time::Duration::from_secs(3 * 3600);
        let held = |n: &str| held_by_gate(&run, n);
        for n in [".gate.harness.spira-sp-a1", ".gate.harness.spira-sp-b2"] {
            write_mib(&root.join(n).join("debug/x"), 1);
            fs::File::open(root.join(n))
                .unwrap()
                .set_modified(old)
                .unwrap();
        }
        let two_h = std::time::Duration::from_secs(2 * 3600);
        assert_eq!(
            reap_stale(&root, &trees, two_h, None, false, &|_| false, &held),
            vec![".gate.harness.spira-sp-b2".to_string()]
        );
        assert!(
            root.join(".gate.harness.spira-sp-a1/debug/x").is_file(),
            "the slot holder's target survives"
        );

        let tree = trees.join(".gate.harness.spira-sp-c3");
        fs::create_dir_all(&tree).unwrap();
        prepare(&root, &trees, &tree, &lim(0), &roomy, &held).unwrap();
        assert!(
            root.join(".gate.harness.spira-sp-a1/debug/x").is_file(),
            "a cap-evicting trial skips it too"
        );
        drop(f);
    }

    #[test_id(t294jls)]
    #[test]
    fn a_sweep_that_cannot_find_the_trees_dir_removes_nothing() {
        let s = Scratch::new("notrees");
        let root = s.1.join("root");
        write_mib(&root.join("stale/debug/x"), 1);
        fs::File::open(root.join("stale"))
            .unwrap()
            .set_modified(std::time::SystemTime::now() - std::time::Duration::from_secs(9 * 3600))
            .unwrap();
        assert!(reap_stale(
            &root,
            &s.1.join("nowhere"),
            std::time::Duration::from_secs(60),
            None,
            false,
            &|_| false,
            &|_| false
        )
        .is_empty());
        assert!(root.join("stale/debug/x").is_file());
    }

    #[test_id(t90zdog)]
    #[test]
    fn intact_sees_a_build_dir_whose_tmpfs_side_was_removed() {
        let s = Scratch::new("intact");
        let (root, trees) = (s.1.join("root"), s.1.join("worktree"));
        let tree = trees.join(".gate.harness.b");
        fs::create_dir_all(&tree).unwrap();
        assert!(intact(&tree), "no links, built in place");
        prepare(&root, &trees, &tree, &lim(100), &roomy, &|_| false).unwrap();
        assert!(intact(&tree));
        fs::remove_dir_all(root.join(".gate.harness.b/debug")).unwrap();
        assert!(!intact(&tree));
    }

    #[test_id(tlky5lv)]
    #[test]
    fn a_pinned_release_survives_eviction_over_the_cap_and_an_unpinned_one_does_not() {
        let s = Scratch::new("pin");
        let (root, trees) = (s.1.join("root"), s.1.join("worktree"));
        for n in [
            ".gate.harness.pin",
            ".gate.harness.plain",
            ".gate.harness.new",
        ] {
            fs::create_dir_all(trees.join(n)).unwrap();
        }
        for n in ["pin", "plain"] {
            let t = trees.join(format!(".gate.harness.{n}"));
            prepare(&root, &trees, &t, &lim(1000), &roomy, &|_| false).unwrap();
            write_mib(&t.join("target/release/y"), 2);
            release_tree(&t, true);
        }
        fs::remove_file(root.join(".gate.harness.plain/release").join(PIN)).unwrap();
        let old = std::time::SystemTime::now() - std::time::Duration::from_secs(60);
        for n in ["pin", "plain"] {
            fs::File::open(root.join(format!(".gate.harness.{n}")))
                .unwrap()
                .set_modified(old)
                .unwrap();
        }
        let p = prepare(
            &root,
            &trees,
            &trees.join(".gate.harness.new"),
            &lim(1),
            &roomy,
            &|_| false,
        )
        .unwrap();
        assert_eq!(p.evicted, vec![".gate.harness.plain".to_string()]);
        assert!(
            root.join(".gate.harness.pin/release/y").is_file(),
            "pinned release kept"
        );
        let two_s = std::time::Duration::from_secs(0);
        assert!(
            reap_stale(&root, &trees, two_s, None, true, &|_| false, &|_| false)
                .iter()
                .all(|n| n != ".gate.harness.pin"),
            "reaper spares a pin"
        );
        let stale = std::time::SystemTime::now() - PIN_MAX_AGE - std::time::Duration::from_secs(60);
        fs::File::open(root.join(".gate.harness.pin/release").join(PIN))
            .unwrap()
            .set_modified(stale)
            .unwrap();
        assert!(
            !pinned(&root.join(".gate.harness.pin")),
            "an old pin expires"
        );
    }

    #[test_id(tip0uj8)]
    #[test]
    fn a_tree_linked_into_a_builders_pool_directory_is_unlinked_never_cleared() {
        let s = Scratch::new("pooled");
        let tree = s.1.join("worktree/.gate.harness.p");
        let pooled = s.1.join("pool/r/7/debug");
        fs::create_dir_all(tree.join("target")).unwrap();
        write_mib(&pooled.join("deps/libz.rlib"), 1);
        fs::write(s.1.join("pool/r/7.lock"), "").unwrap();
        std::os::unix::fs::symlink(&pooled, tree.join("target/debug")).unwrap();
        assert!(is_pooled(&pooled));
        assert!(!is_pooled(&s.1.join("root/.gate.harness.p/debug")));
        assert!(
            crate::warm::donate_tree(&tree, "r", 1 << 20).is_none(),
            "a pool directory is never donated"
        );
        assert!(pooled.join("deps/libz.rlib").is_file());
        release_tree(&tree, false);
        assert!(
            pooled.join("deps/libz.rlib").is_file(),
            "release_tree cleared the builders' directory through the link"
        );
        assert!(
            fs::symlink_metadata(tree.join("target/debug")).is_err(),
            "the link itself is gone"
        );
    }

    #[test_id(tgti9bl)]
    #[test]
    fn a_tree_left_linked_into_a_retired_warm_slot_is_relinked_and_never_clears_the_slot() {
        let s = Scratch::new("retired-warm");
        let (root, trees) = (s.1.join("root"), s.1.join("worktree"));
        let slot = s.1.join("run").join(WARM_DIR).join("slot.1").join("debug");
        let tree = trees.join(".gate.harness.w");
        fs::create_dir_all(tree.join("target")).unwrap();
        write_mib(&slot.join("deps/libz.rlib"), 1);
        std::os::unix::fs::symlink(&slot, tree.join("target/debug")).unwrap();
        release_tree(&tree, false);
        assert!(
            slot.join("deps/libz.rlib").is_file(),
            "release_tree cleared a warm slot through a stale link"
        );
        std::os::unix::fs::symlink(&slot, tree.join("target/debug")).unwrap();
        prepare(&root, &trees, &tree, &lim(100), &roomy, &|_| false).unwrap();
        assert_eq!(
            fs::read_link(tree.join("target/debug")).unwrap(),
            root.join(".gate.harness.w/debug"),
            "relinked to the tmpfs"
        );
        assert!(
            slot.join("deps/libz.rlib").is_file(),
            "prepare cleared a warm slot through a stale link"
        );
    }
}
