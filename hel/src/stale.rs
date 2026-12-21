//! The worktree reaper: a worktree under `$SPIRA_RUN/worktree` is removed when its bead is
//! finished, its branch is already in the land ref, or nothing has touched it for the idle
//! window. Removal is always `World::destroy_worktree` — the holder witnesses, the salvage and
//! the path fence apply — and a worktree with a holder record is never a candidate.

use std::path::{Path, PathBuf};
use std::time::SystemTime;

use crate::git::Git;
use crate::ports::{Repo, World};

pub use deciders::hel_reap_stale::rules::{
    decide, reason, verdict, Verdict, DEFAULT_IDLE_SECS, MERGED_GRACE_SECS, UNBEADED_IDLE_SECS,
};

#[derive(Debug, Clone, Copy)]
pub struct Opts {
    pub dry: bool,
    pub idle_secs: u64,
}

/// The newest mtime among the tree's directory and its admin dir's HEAD and index.
pub fn last_activity(w: &Path) -> Option<SystemTime> {
    let mtime = |p: &Path| std::fs::metadata(p).and_then(|m| m.modified()).ok();
    let mut newest = mtime(w)?;
    if let Ok(dotgit) = std::fs::read_to_string(w.join(".git")) {
        if let Some(admin) = dotgit.trim().strip_prefix("gitdir:") {
            let admin = PathBuf::from(admin.trim());
            for f in ["HEAD", "index"] {
                if let Some(t) = mtime(&admin.join(f)) {
                    newest = newest.max(t);
                }
            }
        }
    }
    Some(newest)
}

/// Who keeps `w` in use, from the records written where its work started: a live dwarf lease
/// or hold pidfile under `run`, or a keep marker in the tree. Never the process table.
pub fn holder(run: &Path, id: &str, w: &Path) -> Option<String> {
    if std::fs::symlink_metadata(w.join(crate::terminal::KEEP_MARKER)).is_ok() {
        Some("keep marker".to_string())
    } else if crate::reap::holder_alive(run, id) {
        Some("a live holder record".to_string())
    } else if crate::reap::holder_names(run).is_none() {
        Some(crate::reap::HOLDERS_UNREADABLE.to_string())
    } else {
        None
    }
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Tally {
    pub removed: u32,
    pub kept: u32,
    pub failed: u32,
}

/// One worktree as a pass sees it, before any verdict.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TreeScan {
    pub id: String,
    pub path: PathBuf,
    pub branch: Option<String>,
    /// What keeps the tree in use (see [`holder`]): it is never a candidate.
    pub holder: Option<String>,
    pub state: Option<String>,
    pub merged_into: Option<String>,
    pub idle_secs: u64,
}

/// One repository's worktrees under the run's worktree directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepoScan {
    pub name: String,
    pub root: PathBuf,
    pub landrefs: Vec<String>,
    pub trees: Vec<TreeScan>,
}

/// Each worktree of the repository `g` that lives directly under `root_dir`, dot-names skipped:
/// its id, its path and its branch.
fn listed(g: &Git, key: Option<&str>, root_dir: &Path) -> Vec<(String, PathBuf, Option<String>)> {
    g.held_under(key, "worktree list", || g.try_worktrees())
        .unwrap_or_default()
        .into_iter()
        .filter(|(path, _)| path.starts_with(root_dir) && *path != root_dir)
        .filter_map(|(path, branch)| {
            Some((
                path.file_name()?.to_string_lossy().into_owned(),
                path,
                branch,
            ))
        })
        .filter(|(id, _, _)| !id.starts_with('.'))
        .collect()
}

/// The ids of the trees a pass will read a state for: those no holder keeps, in each repository's order.
pub fn candidate_ids(w: &dyn World, repos: &[Repo]) -> Vec<String> {
    let root_dir = w.worktrees();
    let run = root_dir.parent().map(Path::to_path_buf).unwrap_or_default();
    let mut ids = vec![];
    for root in repos.iter().filter_map(|r| r.root.as_deref()) {
        let g = Git(root);
        let key = spira_config::git_refs::repository_key(root);
        ids.extend(
            listed(&g, key.as_deref(), &root_dir)
                .into_iter()
                .filter(|(id, path, _)| holder(&run, id, path).is_none())
                .map(|(id, _, _)| id),
        );
    }
    ids
}

/// The reads of a pass, in-process: each configured repository's worktrees under
/// `w.worktrees()` (dot-names skipped), with its [`holder`], the state
/// `state_of` gives and the idle age. `merged_into`, the land ref the branch is merged into,
/// is asked of git only where [`decide`] can read it: an unfinished tree on a branch, idle for
/// at least [`MERGED_GRACE_SECS`]. A repository with no such tree has no merge read, and one with no
/// tree at all has no land refs either.
pub fn scan(
    w: &dyn World,
    repos: &[Repo],
    state_of: &dyn Fn(&str) -> Option<String>,
) -> Vec<RepoScan> {
    let root_dir = w.worktrees();
    let run = root_dir.parent().map(Path::to_path_buf).unwrap_or_default();
    let mut out = vec![];
    for r in repos {
        let Some(root) = r.root.as_deref() else {
            continue;
        };
        let g = Git(root);
        let key = spira_config::git_refs::repository_key(root);
        let mine = listed(&g, key.as_deref(), &root_dir);
        let mut trees: Vec<TreeScan> = mine
            .into_iter()
            .map(|(id, path, branch)| {
                let holder = holder(&run, &id, &path);
                let (state, idle_secs) = if holder.is_some() {
                    (None, 0)
                } else {
                    let state = state_of(&id);
                    let idle = last_activity(&path)
                        .and_then(|m| SystemTime::now().duration_since(m).ok())
                        .unwrap_or_default();
                    (state, idle.as_secs())
                };
                TreeScan {
                    id,
                    path,
                    branch,
                    holder,
                    state,
                    merged_into: None,
                    idle_secs,
                }
            })
            .collect();
        let landrefs = if trees.is_empty() {
            vec![]
        } else {
            merged_reads(w, &g, root, key.as_deref(), &mut trees)
        };
        out.push(RepoScan {
            name: r.name.clone(),
            root: root.to_path_buf(),
            landrefs,
            trees,
        });
    }
    out
}

fn undecided(t: &TreeScan) -> bool {
    let finished = t
        .state
        .as_deref()
        .is_some_and(|s| s == "closed" || spira_store::lc_state::is_terminal(s));
    t.branch.is_some() && t.holder.is_none() && !finished && t.idle_secs >= MERGED_GRACE_SECS
}

/// Fills `merged_into` of the undecided trees from one merged read per land ref, and answers
/// the land refs: empty, and no git asked, when nothing is undecided.
fn merged_reads(
    w: &dyn World,
    g: &Git,
    root: &Path,
    key: Option<&str>,
    trees: &mut [TreeScan],
) -> Vec<String> {
    if !trees.iter().any(undecided) {
        return vec![];
    }
    let landrefs = w.base(root).map(|b| b.landrefs).unwrap_or_default();
    let merged: Vec<_> = landrefs
        .iter()
        .map(|lr| {
            (
                lr,
                g.held_under(key, &format!("merged {lr}"), || {
                    g.try_merged_under(lr, "refs/heads")
                })
                .unwrap_or_default(),
            )
        })
        .collect();
    for t in trees.iter_mut().filter(|t| undecided(t)) {
        t.merged_into = t
            .branch
            .as_ref()
            .and_then(|b| merged.iter().find(|(_, set)| set.contains(b)))
            .map(|(lr, _)| (*lr).clone());
    }
    landrefs
}

/// The names of the entries under the run's worktree directory, dot-names skipped.
fn tree_ids(w: &dyn World) -> Vec<String> {
    let Ok(rd) = std::fs::read_dir(w.worktrees()) else {
        return vec![];
    };
    let mut ids: Vec<String> = rd
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| !n.starts_with('.'))
        .collect();
    ids.sort();
    ids
}

pub fn run(w: &dyn World, repos: &[Repo], opts: Opts) -> Tally {
    let mut t = Tally::default();
    let ids = tree_ids(w);
    if let Err(e) = w.prefetch(&ids) {
        w.emit(&format!("SKIP   store unreadable: {e}"));
        return t;
    }
    let state_of = |id: &str| {
        w.bead(id).map(|b| {
            let s = b
                .get("status")
                .and_then(|s| s.as_str())
                .unwrap_or_default()
                .to_string();
            crate::reap::lc_state(id)
                .filter(|l| matches!(l.as_str(), "LANDED" | "DROPPED"))
                .unwrap_or(s)
        })
    };
    for rs in scan(w, repos, &state_of) {
        for tr in &rs.trees {
            let id = &tr.id;
            if let Some(h) = &tr.holder {
                w.emit(&format!("KEEP   {id}  {h} for {}", tr.path.display()));
                t.kept += 1;
                continue;
            }
            let Some(why) = reason(&verdict(
                tr.state.as_deref(),
                tr.merged_into.as_deref(),
                tr.idle_secs,
                false,
                opts.idle_secs,
            )) else {
                t.kept += 1;
                continue;
            };
            if opts.dry {
                w.emit(&format!("WOULD  {id}  {why}"));
                t.removed += 1;
            } else {
                match w.destroy_worktree(id, &tr.path, &rs.root, &format!("reaper: {why}")) {
                    Ok(()) => {
                        w.emit(&format!("REAPED {id}  {why}"));
                        t.removed += 1;
                    }
                    Err(err) => {
                        w.emit(&format!("FAILED {id}  {why}; {err} (see {})", w.reaplog()));
                        t.failed += 1;
                    }
                }
            }
        }
        if !opts.dry {
            w.prune(&rs.root);
        }
    }
    t
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    const H: u64 = 3600;

    #[test_id(thld002)]
    #[test]
    fn a_worktree_whose_holder_records_cannot_be_read_has_a_holder() {
        let root = testkit::TempDir::new("hel-holder");
        let tree = root.path().join("sp-a");
        std::fs::create_dir_all(&tree).unwrap();
        assert_eq!(
            holder(&root.path().join("no-such-run"), "sp-a", &tree).as_deref(),
            Some(crate::reap::HOLDERS_UNREADABLE)
        );
        assert_eq!(holder(root.path(), "sp-a", &tree), None);
    }

    #[test_id(t123wo6)]
    #[test]
    fn finished_bead_goes_whatever_its_age() {
        for s in ["closed", "LANDED", "DROPPED"] {
            assert_eq!(
                decide(Some(s), None, Duration::from_secs(0), 48 * H),
                Verdict::BeadFinished(s.into())
            );
        }
    }

    #[test_id(trcy6j4)]
    #[test]
    fn open_bead_young_tree_stays() {
        assert_eq!(
            decide(Some("open"), None, Duration::from_secs(47 * H), 48 * H),
            Verdict::Keep
        );
        assert_eq!(
            decide(None, None, Duration::from_secs(1), 48 * H),
            Verdict::Keep
        );
    }

    #[test_id(t83vldd)]
    #[test]
    fn merged_branch_waits_out_the_grace() {
        assert_eq!(
            decide(
                Some("in_progress"),
                Some("main"),
                Duration::from_secs(60),
                48 * H
            ),
            Verdict::Keep
        );
        assert_eq!(
            decide(
                Some("in_progress"),
                Some("main"),
                Duration::from_secs(2 * H),
                48 * H
            ),
            Verdict::BranchMerged("main".into())
        );
    }

    #[test_id(tav4zol)]
    #[test]
    fn idle_window_is_the_configured_one() {
        assert_eq!(
            decide(Some("open"), None, Duration::from_secs(48 * H), 48 * H),
            Verdict::Idle(48 * H)
        );
        assert_eq!(
            decide(Some("open"), None, Duration::from_secs(5 * H), 4 * H),
            Verdict::Idle(5 * H)
        );
    }
}
