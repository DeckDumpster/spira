//! Adding a scratch worktree, and clearing the registration a killed `git worktree add` leaves.
//! Only for a tree the caller owns: never a dwarf's worktree, and the caller holds its lock.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::Output;

use crate::proc_table;

/// Runs `git -C <repo> <args>`: its stdout, else git's own words.
pub type Git<'a> = dyn FnMut(&[&OsStr]) -> Result<String, String> + 'a;

/// Whether some process is still adding the tree at this path.
pub type Creating<'a> = dyn Fn(&Path) -> bool + 'a;

/// A finished command as a [`Git`] answer.
pub fn answer(o: std::io::Result<Output>) -> Result<String, String> {
    let o = o.map_err(|e| format!("git: {e}"))?;
    if o.status.success() {
        return Ok(String::from_utf8_lossy(&o.stdout).into_owned());
    }
    let said = String::from_utf8_lossy(&o.stderr).trim().to_string();
    Err(if said.is_empty() {
        format!("git: {}", o.status)
    } else {
        said
    })
}

/// `git worktree add [flags] <tree> <commit>`, made once more if what refused it was a broken
/// registration of `tree`. Err is git's own words.
pub fn add(git: &mut Git, flags: &[&str], tree: &Path, commit: &str) -> Result<(), String> {
    let mut args: Vec<&OsStr> = vec![OsStr::new("worktree"), OsStr::new("add")];
    args.extend(flags.iter().map(OsStr::new));
    args.push(tree.as_os_str());
    args.push(OsStr::new(commit));
    let Err(first) = git(&args) else {
        return Ok(());
    };
    match clear_broken(git, tree) {
        Ok(true) => git(&args).map(drop),
        Ok(false) => Err(first),
        Err(why) => Err(format!("{first}\n{why}")),
    }
}

/// Unlock and remove the registration of `tree` when its directory is missing, or it still says
/// `initializing`, and nothing is adding it. Says whether it removed one.
pub fn clear_broken(git: &mut Git, tree: &Path) -> Result<bool, String> {
    clear_broken_with(git, tree, &being_added)
}

pub fn clear_broken_with(git: &mut Git, tree: &Path, creating: &Creating) -> Result<bool, String> {
    let listed = git(&["worktree", "list", "--porcelain"].map(OsStr::new))?;
    let want = real_path(tree);
    let Some(record) = records(&listed)
        .into_iter()
        .find(|r| real_path(&r.path) == want)
    else {
        return Ok(false);
    };
    if !record.broken() || creating(tree) {
        return Ok(false);
    }
    let at = record.path.as_os_str();
    // Refused when it is not locked, which is as good.
    let _ = git(&[OsStr::new("worktree"), OsStr::new("unlock"), at]);
    if let Err(e) = std::fs::remove_dir_all(&record.path) {
        if e.kind() != std::io::ErrorKind::NotFound {
            return Err(format!("cannot remove {}: {e}", record.path.display()));
        }
    }
    git(&["worktree", "remove", "--force"]
        .map(OsStr::new)
        .into_iter()
        .chain([at])
        .collect::<Vec<_>>())?;
    Ok(true)
}

/// Whether the checkout standing at `tree` never finished being added. Reads files only, so a
/// healthy tree costs no process start.
pub fn half_made(tree: &Path) -> bool {
    let Ok(link) = std::fs::read_to_string(tree.join(".git")) else {
        return false;
    };
    let Some(admin) = link.trim().strip_prefix("gitdir: ") else {
        return false;
    };
    std::fs::read_to_string(tree.join(admin).join("locked"))
        .is_ok_and(|reason| reason.trim() == INITIALIZING)
}

/// The reason git locks a registration with while it is adding it.
const INITIALIZING: &str = "initializing";

/// One entry of `git worktree list --porcelain`.
pub struct Record {
    pub path: PathBuf,
    branch: Option<String>,
    locked: Option<String>,
}

impl Record {
    /// A registration on a branch is somebody's worktree, never a scratch tree.
    pub fn broken(&self) -> bool {
        let on_a_branch = self
            .branch
            .as_deref()
            .is_some_and(|b| b != "refs/heads/.invalid");
        !on_a_branch && (!self.path.exists() || self.locked.as_deref() == Some(INITIALIZING))
    }
}

pub fn records(porcelain: &str) -> Vec<Record> {
    let mut out: Vec<Record> = Vec::new();
    for line in porcelain.lines() {
        let (key, value) = line.split_once(' ').unwrap_or((line, ""));
        if key == "worktree" {
            out.push(Record {
                path: PathBuf::from(value),
                branch: None,
                locked: None,
            });
        } else if let Some(r) = out.last_mut() {
            match key {
                "branch" => r.branch = Some(value.to_string()),
                "locked" => r.locked = Some(value.to_string()),
                _ => {}
            }
        }
    }
    out
}

/// `p` with its links resolved, whether or not it exists.
fn real_path(p: &Path) -> PathBuf {
    if let Ok(real) = std::fs::canonicalize(p) {
        return real;
    }
    match (p.parent(), p.file_name()) {
        (Some(dir), Some(name)) => real_path(dir).join(name),
        _ => p.to_path_buf(),
    }
}

/// A live `git … worktree add … <tree>`.
pub fn being_added(tree: &Path) -> bool {
    let want = real_path(tree);
    proc_table::cmdlines()
        .iter()
        .any(|(_, line)| adds(line, &want))
}

fn adds(cmdline: &[u8], want: &Path) -> bool {
    use std::os::unix::ffi::OsStrExt;
    let args: Vec<&[u8]> = cmdline.split(|b| *b == 0).collect();
    args.windows(2)
        .any(|w| w == [b"worktree".as_slice(), b"add"])
        && args
            .iter()
            .any(|a| real_path(Path::new(OsStr::from_bytes(a))) == want)
}

#[cfg(test)]
mod tests {
    use super::*;
    use spira_test_id::test_id;
    use std::process::Command;

    struct Fx {
        _d: testkit::TempDir,
        repo: PathBuf,
        tree: PathBuf,
    }

    fn fx() -> Fx {
        let d = testkit::TempDir::new("scratch-tree");
        let repo = d.path().join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        testkit::git(&repo, &["init", "-q", "-b", "main"]);
        testkit::git(&repo, &["commit", "-q", "--allow-empty", "-m", "base"]);
        let tree = d.path().join("trees/.scratch");
        Fx { _d: d, repo, tree }
    }

    fn git(repo: &Path) -> impl FnMut(&[&OsStr]) -> Result<String, String> + '_ {
        move |args| answer(Command::new("git").arg("-C").arg(repo).args(args).output())
    }

    fn admin_of(tree: &Path) -> PathBuf {
        let link = std::fs::read_to_string(tree.join(".git")).unwrap();
        PathBuf::from(link.trim().strip_prefix("gitdir: ").unwrap())
    }

    /// What a killed `git worktree add` leaves: the registration locked `initializing`.
    fn killed_add(f: &Fx, keep_dir: bool) {
        add(&mut git(&f.repo), &["-q", "--detach"], &f.tree, "main").unwrap();
        std::fs::write(admin_of(&f.tree).join("locked"), INITIALIZING).unwrap();
        if !keep_dir {
            std::fs::remove_dir_all(&f.tree).unwrap();
        }
    }

    fn listed(f: &Fx) -> String {
        testkit::git(&f.repo, &["worktree", "list", "--porcelain"])
    }

    #[test_id(t4hn2qa)]
    #[test]
    fn a_broken_registration_is_replaced_by_the_next_add() {
        for keep_dir in [false, true] {
            let f = fx();
            killed_add(&f, keep_dir);
            add(&mut git(&f.repo), &["-q", "--detach"], &f.tree, "main").unwrap();
            assert!(f.tree.join(".git").exists());
            assert!(!listed(&f).contains("locked"), "{}", listed(&f));
        }
    }

    #[test_id(t8mz5kd)]
    #[test]
    fn a_registration_something_is_still_adding_stays() {
        let f = fx();
        killed_add(&f, false);
        let cleared = clear_broken_with(&mut git(&f.repo), &f.tree, &|_| true);
        assert_eq!(cleared, Ok(false));
        assert!(listed(&f).contains("locked initializing"));
    }

    #[test_id(tq6w1re)]
    #[test]
    fn a_worktree_on_a_branch_is_never_removed() {
        let f = fx();
        let at = f.tree.to_str().unwrap();
        testkit::git(&f.repo, &["worktree", "add", "-q", "-b", "work", at]);
        std::fs::remove_dir_all(&f.tree).unwrap();
        let said = add(&mut git(&f.repo), &["-q", "--detach"], &f.tree, "main").unwrap_err();
        assert!(said.contains("already registered"), "{said}");
        assert!(listed(&f).contains("refs/heads/work"));
    }

    #[test_id(t2vb9sx)]
    #[test]
    fn only_a_worktree_add_naming_the_tree_counts_as_adding_it() {
        let tree = Path::new("t/.scratch");
        assert!(adds(b"git\0-C\0r\0worktree\0add\0t/.scratch\0main\0", tree));
        assert!(!adds(b"git\0worktree\0add\0t/.other\0main\0", tree));
        assert!(!adds(b"git\0worktree\0remove\0t/.scratch\0", tree));
    }
}
