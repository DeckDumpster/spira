//! target-reap [--dry-run] [--if-below-floor] [--worktrees DIR] [--fraction F [--scratch]] —
//! remove the target/ of every worktree whose bead the lifecycle record has LANDED (sp-z61hj,
//! sp-x9kbg, sp-2c1n0; testenv::reap, testenv::landed,
//! spira-config/DESIGN-build-cache.md §2.4).
//!
//! `--fraction F` is a bounded reap: only the oldest share F of
//! the idle worktree targets (or, with `--scratch`, of the stale gate scratch) by count, and
//! nothing else.
//!
//! SPIRA_RUN (worktrees default to $SPIRA_RUN/worktree) is read through
//! `spira_config::process::cfg`; spira-lc and the child PATH come from `$SPIRA_RELEASE`.
//! Exit 0 on a completed pass (even one that reaped nothing), 1 when a removal failed
//! (nothing else is fatal — a worktree whose landed-ness cannot be told, or that is busy,
//! is simply kept), 2 on usage or when a declared value cannot be resolved.

use std::io::Write;
use std::path::{Path, PathBuf};

use crate::{landed, reap};

const USAGE: &str = "usage: target-reap [--dry-run] [--if-below-floor] [--worktrees DIR] [--fraction F [--scratch]]";

#[derive(Debug, Default, PartialEq)]
pub struct Args {
    pub dry: bool,
    pub if_below_floor: bool,
    pub dir: Option<PathBuf>,
    pub fraction: Option<f64>,
    pub scratch: bool,
}

pub fn parse(args: &[String]) -> Result<Args, String> {
    let mut out = Args::default();
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--dry-run" => out.dry = true,
            "--if-below-floor" => out.if_below_floor = true,
            "--scratch" => out.scratch = true,
            "--worktrees" => out.dir = Some(it.next().map(PathBuf::from).ok_or(USAGE)?),
            "--fraction" => {
                let f: f64 = it.next().and_then(|v| v.parse().ok()).ok_or(USAGE)?;
                if !(f > 0.0 && f <= 1.0) {
                    return Err(format!("--fraction must be in (0, 1], not {f}"));
                }
                out.fraction = Some(f);
            }
            _ => return Err(USAGE.into()),
        }
    }
    if out.scratch && out.fraction.is_none() {
        return Err("--scratch bounds a reap, so it needs --fraction".into());
    }
    Ok(out)
}

fn var(k: &str) -> Option<String> {
    std::env::var(k).ok().filter(|v| !v.is_empty())
}

fn gate_target_root() -> Option<String> {
    var("SPIRA_GATE_TARGET_ROOT").or_else(|| {
        spira_config::process::cfg("SPIRA_GATE_TARGET_ROOT")
            .ok()
            .filter(|v| !v.is_empty())
    })
}

fn report(out: &mut dyn Write, label: &str, r: Result<reap::Reaped, String>, dry: bool) -> bool {
    match r {
        Ok(r) => {
            let _ = writeln!(out, "{label}{}", reap::describe(&r, dry));
            true
        }
        Err(e) => {
            let _ = writeln!(out, "target-reap: {e}");
            false
        }
    }
}

/// Where the bead worktrees sit: `subdir` of the run directory, the same one the host section measures.
pub fn worktrees_under(run: &str, subdir: &str) -> PathBuf {
    PathBuf::from(run).join(subdir)
}

/// The second guard against reaping a worktree still in flight: its bead has a live holder
/// record (a `hold-<id>.pid` naming a live pid, or a `dwarf-*-<id>.pid` whose lease runs). The
/// landed-ness check is the gate of record; this is a net under it, read from records, never
/// from the process table. A directory name that is no bead id has no records, so landed-ness
/// alone decides for it.
pub fn holder_busy(run_dir: &Path, wt: &Path) -> bool {
    wt.file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|id| hel::reap::holder_alive(run_dir, id))
}

/// The entry both the binary and its tests call; returns the process exit code.
pub fn run(args: &[String], out: &mut dyn Write, err: &mut dyn Write) -> u8 {
    let a = match parse(args) {
        Ok(a) => a,
        Err(e) => {
            let _ = writeln!(err, "{e}");
            return 2;
        }
    };
    let dry = a.dry;
    let mut run_dir = None;
    let dir = match a.dir.clone() {
        Some(d) => d,
        None => match spira_config::process::cfg("SPIRA_RUN") {
            Ok(r) => match spira_config::process::cfg("SPIRA_HOST_WORKTREE_SUBDIR") {
                Ok(sub) => {
                    run_dir = Some(PathBuf::from(&r));
                    worktrees_under(&r, &sub)
                }
                Err(e) => {
                    let _ = writeln!(err, "target-reap: {e}");
                    return 2;
                }
            },
            Err(e) => {
                let _ = writeln!(err, "target-reap: {e}");
                return 2;
            }
        },
    };
    let run_dir = run_dir
        .or_else(|| dir.parent().map(Path::to_path_buf))
        .unwrap_or_default();
    let busy_fn = |wt: &Path| holder_busy(&run_dir, wt);

    let doc = spira_config::discover(None).and_then(|p| spira_config::load(&p).ok());
    let num = |k: &str, path: &str, default: u64| -> u64 {
        var(k)
            .or_else(|| {
                doc.as_ref()
                    .and_then(|d| spira_config::get_path(d, path))
                    .filter(|v| !v.is_empty())
            })
            .and_then(|v| v.trim().parse().ok())
            .unwrap_or(default)
    };
    let idle_secs = num("SPIRA_REAP_IDLE_SECS", "spira.reap_idle_secs", 6 * 3600);

    if let Some(fraction) = a.fraction {
        let ok = if a.scratch {
            reap_scratch(&dir, fraction, dry, &busy_fn, out, err)
        } else {
            report(
                out,
                "idle: ",
                reap::reap_idle(
                    &dir,
                    dry,
                    idle_secs,
                    &reap::idle_age_secs,
                    &busy_fn,
                    Some(fraction),
                    None,
                ),
                dry,
            )
        };
        return if ok { 0 } else { 1 };
    }

    let floor_gib = num("SPIRA_REAP_DISK_FLOOR_GIB", "spira.reap_disk_floor_gib", 50);
    let floor_bytes = floor_gib * 1024 * 1024 * 1024;
    let free = || reap::free_bytes(&dir);
    // Landed-ness is the lifecycle record's: `spira-lc state <id>` = LANDED.
    let (lc_bin, path_env) = match spira_store::lifecycle_row::lc_bin()
        .and_then(|b| Ok((b, spira_config::release_env::child_path_env_for_process()?)))
    {
        Ok(v) => v,
        Err(e) => {
            let _ = writeln!(err, "target-reap: {e}");
            return 2;
        }
    };
    let landed_fn = |id: &str, _wt: &Path| landed::lc_landed(&lc_bin, &path_env, id);

    let foreign_root = PathBuf::from(spira_config::process::cfg("SPIRA_RUN").unwrap_or_default())
        .join("foreign-cache");
    let remover = match crate::runtime::declared_tree_remover() {
        Ok(r) => r,
        Err(e) => {
            let _ = writeln!(err, "target-reap: {e}");
            return 2;
        }
    };
    let gone = crate::foreign::reap_stale_runs_with(
        &foreign_root,
        crate::foreign::STALE_RUN_AGE,
        dry,
        &busy_fn,
        &*remover,
    );
    let _ = writeln!(
        out,
        "target-reap: {} {} stale foreign-cache run dir(s), {} MiB",
        if dry { "would remove" } else { "removed" },
        gone.len(),
        gone.iter().map(|(_, b)| b).sum::<u64>() / (1024 * 1024)
    );

    if !dry {
        let max_gib =
            match spira_config::process::cfg_parse::<u64>("SPIRA_TESTENV_FOREIGN_TARGET_MAX_GIB") {
                Ok(n) => n,
                Err(e) => {
                    let _ = writeln!(err, "target-reap: {e}");
                    return 2;
                }
            };
        for (target, bytes) in crate::foreign::enforce_cutoffs(&foreign_root, max_gib << 30) {
            let _ = writeln!(
                out,
                "target-reap: removed {} ({} MiB), over the {max_gib} GiB cutoff",
                target.display(),
                bytes / (1024 * 1024)
            );
        }
    }

    if a.if_below_floor {
        match free() {
            Some(f) if f >= floor_bytes => return 0,
            None => {
                let _ = writeln!(
                    err,
                    "target-reap: cannot read free space under {} — reclaiming nothing",
                    dir.display()
                );
                return 1;
            }
            Some(f) => {
                let _ = writeln!(err, "target-reap: {} MiB free is below the {floor_gib} GiB floor — reclaiming idle build output", f / (1024 * 1024));
            }
        }
        let r = reap::reap_idle(
            &dir,
            dry,
            idle_secs,
            &reap::idle_age_secs,
            &busy_fn,
            None,
            Some((&free, floor_bytes)),
        );
        return if report(out, "", r, dry) { 0 } else { 1 };
    }

    let landed_ok = report(out, "", reap::reap(&dir, dry, &landed_fn, &busy_fn), dry);
    let idle_ok = report(
        out,
        "idle: ",
        reap::reap_idle(
            &dir,
            dry,
            idle_secs,
            &reap::idle_age_secs,
            &busy_fn,
            None,
            None,
        ),
        dry,
    );
    let state_fn = |id: &str| landed::lc_state(&lc_bin, &path_env, id);
    let tmp_ok = report(
        out,
        "tmp: ",
        reap::reap_tmp_targets(Path::new(system_paths::TMP), dry, &state_fn, &busy_fn),
        dry,
    );
    let _ = reap_scratch_report(
        &dir,
        None,
        dry,
        gate::target::on_tmpfs(Path::new(system_paths::TMP)),
        &busy_fn,
        out,
    );
    if landed_ok && idle_ok && tmp_ok {
        0
    } else {
        1
    }
}

fn reap_scratch(
    dir: &Path,
    fraction: f64,
    dry: bool,
    busy_fn: &dyn Fn(&Path) -> bool,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> bool {
    if spira_config::process::cfg("SPIRA_RUN").is_err() && gate_target_root().is_none() {
        let _ = writeln!(
            err,
            "target-reap: no SPIRA_RUN and no SPIRA_GATE_TARGET_ROOT — no gate scratch to find"
        );
        return false;
    }
    if !reap_scratch_report(
        dir,
        Some(fraction),
        dry,
        gate::target::on_tmpfs(Path::new(system_paths::TMP)),
        busy_fn,
        out,
    ) {
        let locks = gate::target::reap_orphan_locks(dir, dry);
        let _ = writeln!(out, "target-reap: {} 0 stale gate target dir(s): this box keeps no gate scratch, {locks} orphaned tree lock(s)", if dry { "would remove" } else { "removed" });
    }
    true
}

/// Reaps (or counts) the stale gate scratch; `false` when this box keeps none (`tmpfs`: whether
/// the temp dir is a tmpfs, which is where it lives unless a root is named).
pub fn reap_scratch_report(
    dir: &Path,
    fraction: Option<f64>,
    dry: bool,
    tmpfs: bool,
    busy_fn: &dyn Fn(&Path) -> bool,
    out: &mut dyn Write,
) -> bool {
    let run = spira_config::process::cfg("SPIRA_RUN").unwrap_or_default();
    let explicit = gate_target_root().unwrap_or_default();
    let max_age = var("SPIRA_GATE_TARGET_MAX_AGE_MIN")
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(120);
    let held_fn = |name: &str| gate::target::held_by_gate(Path::new(&run), name);
    let Some(root) = gate::target::root(&explicit, &run, tmpfs) else {
        return false;
    };
    let gone = gate::target::reap_stale(
        &root,
        dir,
        std::time::Duration::from_secs(max_age * 60),
        fraction,
        dry,
        busy_fn,
        &held_fn,
    );
    let locks = gate::target::reap_orphan_locks(dir, dry);
    let _ = writeln!(
        out,
        "target-reap: {} {} stale gate target dir(s) under {}{}, {locks} orphaned tree lock(s)",
        if dry { "would remove" } else { "removed" },
        gone.len(),
        root.display(),
        if gone.is_empty() {
            String::new()
        } else {
            format!(" ({})", gone.join(" "))
        }
    );
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(td84vks)]
    #[test]
    fn a_worktree_is_busy_for_a_hold_or_a_live_lease_and_not_otherwise() {
        let t = testkit::TempDir::new("holder-busy");
        let run = t.path();
        for id in ["sp-a", "sp-b", "sp-c"] {
            std::fs::create_dir_all(run.join("worktree").join(id)).unwrap();
        }
        let a = run.join("dwarf-builder-sp-a.pid");
        std::fs::write(&a, "1").unwrap();
        std::fs::write(hel::reap::lease_file(&a), "99999999999").unwrap();
        std::fs::write(run.join("hold-sp-b.pid"), std::process::id().to_string()).unwrap();
        let busy = |id: &str| holder_busy(run, &run.join("worktree").join(id));
        assert!(busy("sp-a"));
        assert!(busy("sp-b"));
        assert!(!busy("sp-c"));
    }

    #[test_id(t96m0tw)]
    #[test]
    fn a_worktree_with_no_holder_reads_only_the_run_directory() {
        let t = testkit::TempDir::new("holder-busy-reads");
        let wt = t.path().join("worktree/sp-c");
        std::fs::create_dir_all(&wt).unwrap();
        let before = ports::thread_read_calls().unwrap();
        assert!(!holder_busy(t.path(), &wt));
        let reads = ports::read_calls_since(before).unwrap();
        assert!(
            reads <= 2,
            "a missing hold file and one run-directory listing: {reads}"
        );
    }
}
