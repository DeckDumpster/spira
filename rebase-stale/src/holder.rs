//! Who holds `spira/<id>`: nobody, a finished session's leftover worktree, or a LIVE holder.
//!
//! The defect this module exists for (sp-x1c6k): "checked out in some worktree" was read as
//! "live", and a finished dwarf never removes its own worktree, so every submitted bead read as
//! busy forever. Liveness is decided by recorded witnesses, never by the registration alone: a
//! `hold-<id>.pid` naming a live pid, a `dwarf-*-<id>.pid` with a running identity lease, a WORKING
//! lifecycle row, or an unreachable lifecycle, for the bead or the bead the path is named after.
//! A hand session that must keep its worktree writes `hold-<id>.pid`; nothing walks the process table.

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

use crate::git::{path_is_under, worktree_of, Git};
use crate::seam::{BeadStatus, Seam};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "holder", rename_all = "kebab-case")]
pub enum Holder {
    /// No worktree holds the branch (or its registered directory is gone).
    None,
    /// A finished session's worktree: no witness, clean, under the sanctioned root.
    Leftover { path: PathBuf },
    /// Somebody is home. Never touched.
    Live { path: PathBuf, witness: String },
    /// A leftover that cannot be touched losslessly.
    Dirty { path: PathBuf, why: String },
    /// Held outside `$SPIRA_RUN/worktree/` — not the harness's to touch.
    Foreign { path: PathBuf },
}

/// The pid recorded in a pidfile, if that process is alive.
fn live_pid(pidfile: &Path) -> Option<u32> {
    let pid: u32 = std::fs::read_to_string(pidfile).ok()?.trim().parse().ok()?;
    Path::new(&format!("{}/{pid}", system_paths::PROC))
        .is_dir()
        .then_some(pid)
}

/// Witnesses that somebody is working bead `id`; Some(why) when any says so.
pub fn witness(run: &Path, id: &str, seam: &dyn Seam) -> Option<String> {
    witness_with(run, id, &|b| seam.bead_status(b))
}

/// [`witness`] for a caller that has the lifecycle machine's answer but no [`Seam`].
pub fn witness_with(run: &Path, id: &str, status: &dyn Fn(&str) -> BeadStatus) -> Option<String> {
    // 1. an operator/tool hold pidfile: any live pid.
    if let Some(pid) = live_pid(&run.join(format!("hold-{id}.pid"))) {
        return Some(format!("hold-{id}.pid names live pid {pid}"));
    }
    // 2. the bead's dwarf: dwarf-<rune>-<id>.pid whose identity lease is still running.
    if let Ok(rd) = std::fs::read_dir(run) {
        let suffix = format!("-{id}.pid");
        for e in rd.flatten() {
            let n = e.file_name().to_string_lossy().into_owned();
            if n.starts_with("dwarf-") && n.ends_with(&suffix) && hel::reap::dwarf_alive(&e.path())
            {
                return Some(format!("{n} holds a running identity lease"));
            }
        }
    }
    // 3/4. the lease: a WORKING row, or a machine that cannot prove otherwise.
    match status(id) {
        BeadStatus::Unreachable => {
            Some("the lifecycle machine did not answer, so the claim witness proves nothing".into())
        }
        BeadStatus::Known(s) if spira_store::lc_state::is_working(&s) => {
            Some("WORKING — the lease has not been released".into())
        }
        BeadStatus::Known(_) => None,
    }
}

/// Classifies the holder of `refs/heads/<branch>` for bead `id`.
pub fn classify(repo: &Git, branch: &str, id: &str, run: &Path, seam: &dyn Seam) -> Holder {
    classify_with(repo, branch, id, run, &|b| seam.bead_status(b))
}

/// [`classify`] for a caller that has the lifecycle machine's answer but no [`Seam`].
pub fn classify_with(
    repo: &Git,
    branch: &str,
    id: &str,
    run: &Path,
    status: &dyn Fn(&str) -> BeadStatus,
) -> Holder {
    let Some(path) = worktree_of(repo, branch) else {
        return Holder::None;
    };
    if !path.exists() {
        // A dangling registration: nothing on disk to protect, and every operation here is on
        // a detached scratch tree plus a ref update, which a dangling entry does not block.
        return Holder::None;
    }
    let sanctioned = run.join("worktree");
    if !path_is_under(&path, &sanctioned) {
        return Holder::Foreign { path };
    }
    if let Some(w) = witness_with(run, id, status) {
        return Holder::Live { path, witness: w };
    }
    // sp-87csm: a child bead's directory can hold its parent's branch — the path's own bead
    // is asked too.
    if let Some(pid_name) = path.file_name().and_then(|n| n.to_str()).map(String::from) {
        if pid_name != id {
            if let Some(w) = witness_with(run, &pid_name, status) {
                return Holder::Live {
                    path,
                    witness: format!("{w} (as {pid_name})"),
                };
            }
        }
    }
    let wt = Git::new(&path, &repo.name, &repo.email);
    if wt.mid_rebase() || wt.mid_merge() {
        return Holder::Dirty {
            path,
            why: "a rebase or merge is in progress there".into(),
        };
    }
    match wt.porcelain() {
        None => Holder::Dirty {
            path,
            why: "its status cannot be read".into(),
        },
        Some(s) if !s.trim().is_empty() && !is_behind_its_branch(&wt, branch, &s) => {
            Holder::Dirty {
                path,
                why: "it has uncommitted changes".into(),
            }
        }
        Some(_) => Holder::Leftover { path },
    }
}

/// True when the worktree holds nothing but a checkout of a commit already on `branch`: no
/// untracked files, files equal to the index, and an index tree equal to that of a commit
/// reachable from the branch tip. Anything it cannot settle is false.
fn is_behind_its_branch(wt: &Git, branch: &str, porcelain: &str) -> bool {
    if porcelain
        .lines()
        .any(|l| l.starts_with("??") || l.starts_with("!!"))
    {
        return false;
    }
    if !wt.ok(["diff", "--quiet"]) {
        return false;
    }
    let Some(index_tree) = wt.out(["write-tree"]) else {
        return false;
    };
    let Some(trees) = wt.out(["log", "--format=%T", &format!("refs/heads/{branch}")]) else {
        return false;
    };
    trees.lines().any(|t| t == index_tree.trim())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::seam::{Gate, RepoInfo};

    struct Fixed(BeadStatus);

    impl Seam for Fixed {
        fn home_repo(&self) -> Result<String, String> {
            Err("unused".into())
        }
        fn repo(&self, _: &str) -> Result<RepoInfo, String> {
            Err("unused".into())
        }
        fn bead_status(&self, _: &str) -> BeadStatus {
            self.0.clone()
        }
        fn reopen(&self, _: &str, _: &str, _: &str) {}
        fn bump_requeue(&self, _: &str, _: &str) {}
        fn note(&self, _: &str, _: &str) {}
        fn submit(&self, _: &str, _: &str) -> (Gate, String) {
            (Gate::NoVerdict, String::new())
        }
    }

    #[test_id(t12zotr)]
    #[test]
    fn a_hold_pidfile_naming_a_live_pid_is_a_witness_and_no_record_is_none() {
        let tmp = testkit::TempDir::new("rebase-stale-holder");
        let seam = Fixed(BeadStatus::Known("DONE".into()));
        assert_eq!(witness(tmp.path(), "sp-x", &seam), None);
        std::fs::write(
            tmp.path().join("hold-sp-x.pid"),
            std::process::id().to_string(),
        )
        .unwrap();
        let w = witness(tmp.path(), "sp-x", &seam).expect("a hold pidfile is a witness");
        assert!(w.contains("hold-sp-x.pid"), "{w}");
    }
}
