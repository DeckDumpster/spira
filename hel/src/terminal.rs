//! The reaper for `$SPIRA_RUN/worktree`: a terminal bead's worktree and unclaimed scratch
//! are removed, and nothing else. State comes from the lifecycle machine, never bd status.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use crate::git::Git;
use crate::ports::World;

pub use deciders::hel_reap_terminal::rules::{decide, Decision, Unsaved, Why};

/// HEAD's commits that neither a land ref nor any branch or archive ref reaches. A worktree
/// attached to its own branch holds nothing unsaved: the branch keeps the commits.
pub fn unsaved(wt: &Path, landrefs: &[String]) -> Unsaved {
    let mut args: Vec<&str> = vec!["rev-list", "-n1", "HEAD", "--not"];
    args.extend(landrefs.iter().map(String::as_str));
    args.extend(["--branches", "--glob=refs/archive/*"]);
    match Git(wt).out(&args) {
        Some(s) if s.trim().is_empty() => Unsaved::No,
        Some(_) => Unsaved::Yes,
        None => Unsaved::Unknown,
    }
}

/// The repository a linked worktree belongs to: the parent of its common `.git`.
pub fn repo_of(wt: &Path) -> Option<PathBuf> {
    let common = Git(wt).git_common_dir()?;
    (common.file_name()? == ".git").then(|| common.parent().map(Path::to_path_buf))?
}

pub const KEEP_MARKER: &str = ".spira-keep";
const WALK_CAP: usize = 200_000;

fn newest_mtime(p: &Path, budget: &mut usize) -> Option<SystemTime> {
    let m = std::fs::symlink_metadata(p).ok()?;
    let mut newest = m.modified().ok();
    if m.is_dir() {
        for e in std::fs::read_dir(p).ok()?.filter_map(|e| e.ok()) {
            if *budget == 0 {
                return Some(SystemTime::now());
            }
            *budget -= 1;
            newest = newest.max(newest_mtime(&e.path(), budget));
        }
    }
    newest
}

/// Time since the newest mtime anywhere beneath `p`; a tree too large to walk counts as fresh.
fn age_of(p: &Path) -> Duration {
    newest_mtime(p, &mut WALK_CAP.clone())
        .and_then(|t| SystemTime::now().duration_since(t).ok())
        .unwrap_or_default()
}

fn held_by(run: &Path, name: &str, p: &Path) -> Option<&'static str> {
    if std::fs::symlink_metadata(p.join(KEEP_MARKER)).is_ok() {
        Some("keep marker")
    } else if crate::reap::holder_alive(run, name) {
        Some("a live holder record")
    } else if crate::reap::holder_names(run).is_none() {
        Some(crate::reap::HOLDERS_UNREADABLE)
    } else {
        None
    }
}

/// One entry directly under the worktree root, as a pass reads it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EntryScan {
    pub name: String,
    pub path: PathBuf,
    pub is_dir: bool,
    pub is_git: bool,
    /// The repository a linked worktree belongs to.
    /// Not asked for an entry kept on name, holder or live row.
    pub repo: Option<PathBuf>,
    pub unsaved: Unsaved,
    pub age: Duration,
    pub held: Option<&'static str>,
}

/// The names of the entries under `w.worktrees()`, sorted; `Err` when the root cannot be read.
pub fn names(w: &dyn World) -> Result<Vec<String>, String> {
    let root = w.worktrees();
    let rd =
        std::fs::read_dir(&root).map_err(|e| format!("cannot read {}: {e}", root.display()))?;
    let mut names: Vec<String> = rd
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    Ok(names)
}

/// Every entry under `w.worktrees()`, sorted by name, with what [`decide`] needs; `Err` when
/// the root cannot be read. `states`: bead id -> lifecycle state. An entry kept on its name, a
/// holder or a live row is not asked about git: `repo` is None, `unsaved` Unknown, `age` zero.
pub fn scan(w: &dyn World, states: &HashMap<String, String>) -> Result<Vec<EntryScan>, String> {
    let root = w.worktrees();
    let run = root.parent().map(Path::to_path_buf).unwrap_or_default();
    // One read of each repository's key, shared by every worktree of it.
    let mut keys: HashMap<PathBuf, Option<String>> = HashMap::new();
    Ok(names(w)?
        .into_iter()
        .map(|name| {
            let path = root.join(&name);
            let is_dir = std::fs::symlink_metadata(&path)
                .map(|m| m.is_dir())
                .unwrap_or(false);
            let is_git = path.join(".git").exists();
            let kept = |held, age| EntryScan {
                name: name.clone(),
                path: path.clone(),
                is_dir,
                is_git,
                repo: None,
                unsaved: Unsaved::Unknown,
                age,
                held,
            };
            if name.starts_with('.') {
                return kept(None, Duration::ZERO);
            }
            let held = held_by(&run, &name, &path);
            if held.is_some() {
                return kept(held, Duration::ZERO);
            }
            if states
                .get(&name)
                .is_some_and(|s| !spira_store::lc_state::is_terminal(s))
            {
                return kept(None, Duration::ZERO);
            }
            let age = age_of(&path);
            let g = Git(&path);
            let key = if is_dir && is_git {
                keys.entry(spira_config::git_refs::owning_checkout(&path))
                    .or_insert_with_key(|c| spira_config::git_refs::repository_key(c))
                    .clone()
            } else {
                None
            };
            let repo = if is_dir && is_git {
                g.held_under(key.as_deref(), "repository", || repo_of(&path))
            } else {
                None
            };
            let uns = match &repo {
                Some(r) => w.base(r).map_or(Unsaved::Unknown, |b| {
                    g.held_under(
                        key.as_deref(),
                        &format!("unsaved {}", b.landrefs.join(" ")),
                        || Some(unsaved(&path, &b.landrefs)).filter(|u| *u != Unsaved::Unknown),
                    )
                    .unwrap_or(Unsaved::Unknown)
                }),
                None => Unsaved::Unknown,
            };
            let unsaved = if is_git { uns } else { Unsaved::No };
            EntryScan {
                name,
                path,
                is_dir,
                is_git,
                repo,
                unsaved,
                age,
                held,
            }
        })
        .collect())
}

/// One pass. `states`: bead id -> lifecycle state, from one `spira-lc list`. Exit 1 when a
/// removal failed.
pub fn run(w: &dyn World, states: &HashMap<String, String>, max_age: Duration, dry: bool) -> i32 {
    let root = w.worktrees();
    let scanned = match scan(w, states) {
        Ok(e) => e,
        Err(e) => {
            w.log(&format!("hel: reap-terminal: {e}"));
            return 1;
        }
    };
    let (mut removed, mut failed) = (0u32, 0u32);
    let mut repos: Vec<PathBuf> = Vec::new();
    for EntryScan {
        name,
        path,
        is_git,
        repo,
        unsaved,
        age,
        held,
        ..
    } in scanned
    {
        let state = states.get(&name).map(String::as_str);
        let decision = decide(&name, state, is_git, unsaved, age, max_age, held);
        match decision {
            Decision::Keep(why) => w.emit(&format!("KEEP    {name}  {why}")),
            Decision::Remove(why) => {
                let tag = if why == Why::Terminal {
                    "terminal"
                } else {
                    "scratch"
                };
                if dry {
                    w.emit(&format!("WOULD   remove {name}  {tag}"));
                    continue;
                }
                let res = match &repo {
                    Some(r) => {
                        let res =
                            w.destroy_worktree(&name, &path, r, &format!("reap-terminal: {tag}"));
                        if res.is_ok() && !repos.contains(r) {
                            repos.push(r.clone());
                        }
                        res
                    }
                    None if is_git => Err("git checkout whose repository does not resolve".into()),
                    None => remove_scratch(&root, &path),
                };
                match res {
                    Ok(()) => {
                        removed += 1;
                        w.emit(&format!("REAPED  {name}  {tag}"));
                    }
                    Err(why) => {
                        failed += 1;
                        w.emit(&format!("FAILED  {name}  {tag}: {why}"));
                    }
                }
            }
        }
    }
    for r in &repos {
        w.prune(r);
    }
    if !dry {
        w.log(&format!(
            "hel: reap-terminal: {removed} removed, {failed} failed"
        ));
    }
    i32::from(failed != 0)
}

/// A non-git entry, removed only when it sits directly under the worktree root; a symlink is
/// unlinked, never followed.
pub fn remove_scratch(root: &Path, path: &Path) -> Result<(), String> {
    if path.parent() != Some(root) {
        return Err(format!(
            "{} is not directly under {}",
            path.display(),
            root.display()
        ));
    }
    let Ok(m) = std::fs::symlink_metadata(path) else {
        return Ok(());
    };
    let r = if m.is_dir() {
        std::fs::remove_dir_all(path)
    } else {
        std::fs::remove_file(path)
    };
    if let Err(e) = r {
        return Err(format!("cannot remove {}: {e}", path.display()));
    }
    if path.exists() {
        return Err(format!("{} survived removal", path.display()));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(thld001)]
    #[test]
    fn a_checkout_whose_holder_records_cannot_be_read_is_held() {
        let root = testkit::TempDir::new("hel-held-by");
        let checkout = root.path().join("sp-a");
        std::fs::create_dir_all(&checkout).unwrap();
        let unreadable = root.path().join("no-such-run");
        assert_eq!(
            held_by(&unreadable, "sp-a", &checkout),
            Some(crate::reap::HOLDERS_UNREADABLE)
        );
        assert_eq!(held_by(root.path(), "sp-a", &checkout), None);
    }
}
