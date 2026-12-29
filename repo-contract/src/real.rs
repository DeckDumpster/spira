//! The ports over git, nix and the repo registry.

use crate::ports::{Piece, Ports};
use crate::shell::{self, ShellEnv};
use spira_config::bounded::{answered, failure_words, CALL_TIMEOUT_SECS};
use spira_config::repo_admin::cut_worktree;
use spira_config::repos::{self, Registry};
use std::path::{Path, PathBuf};

type Git<'a> = dyn Fn(&[&str]) -> Result<std::process::Output, String> + 'a;

fn failed(args: &[&str], out: &std::process::Output) -> String {
    let said = failure_words(out.status.code(), &out.stderr, CALL_TIMEOUT_SECS);
    let args: Vec<&str> = args
        .iter()
        .copied()
        .filter(|a| *a != "--name-only")
        .collect();
    format!("git {}: {said}", args.join(" "))
}

fn said(git: &Git, args: &[&str]) -> Result<String, String> {
    let out = git(args)?;
    if !out.status.success() {
        return Err(failed(args, &out));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// The committed file `spec` names; `None` only when git itself answered that it has none.
pub(crate) fn read_committed(spec: &str, git: &Git) -> Result<Option<String>, String> {
    let probe = ["cat-file", "-e", spec];
    let out = git(&probe)?;
    if !out.status.success() {
        if answered(out.status.code()) {
            return Ok(None);
        }
        return Err(failed(&probe, &out));
    }
    said(git, &["show", spec]).map(Some)
}

/// The files of `dir` at `rev`; none when the tree has no such directory.
fn listed(rev: &str, dir: &str, git: &Git) -> Result<Vec<String>, String> {
    Ok(said(git, &["ls-tree", "--name-only", rev, "--", dir])?
        .lines()
        .map(|l| l.rsplit('/').next().unwrap_or(l).to_string())
        .collect())
}

fn piece(p: spira_config::repo_admin::Piece) -> Piece {
    Piece {
        name: p.name.into(),
        detail: p.detail,
        ok: p.ok,
        untold: p.untold,
    }
}

// batch-job: a full checkout grows with the tree and with concurrent checks; it stays inside the
// 300 s a whole check is given.
pub const CUT_TIMEOUT_SECS: &str = "120";

pub struct Real {
    reg: Registry,
    cached_shell: bool,
    cut_secs: &'static str,
}

impl Real {
    pub fn from_env() -> Result<Real, String> {
        let home = spira_config::resolve::locate_home_for_process()?;
        Ok(Real {
            reg: Registry::from_env_checkout(std::env::vars().collect(), &home),
            cached_shell: false,
            cut_secs: CUT_TIMEOUT_SECS,
        })
    }

    /// With `cached_shell`, a landing-ref dev shell that is not already realised is not
    /// realised here: no worktree is cut and nix does not run.
    pub fn cached_shell(self, cached_shell: bool) -> Real {
        Real {
            cached_shell,
            ..self
        }
    }

    /// The deadline of the worktree checkout a dev shell is realised in.
    pub fn cut_deadline(self, cut_secs: &'static str) -> Real {
        Real { cut_secs, ..self }
    }

    pub fn cut_secs(&self) -> &str {
        self.cut_secs
    }

    pub fn root(&self, repo: &str) -> Result<PathBuf, String> {
        self.reg
            .root(repo)
            .map(PathBuf::from)
            .ok_or_else(|| format!("{repo} is not in the repo registry"))
    }

    pub fn land(&self, repo: &str) -> Result<String, String> {
        repos::landref_explained(&self.reg, repo)
            .map_err(|why| format!("{repo}'s landing ref does not resolve: {why}"))
    }

    fn git(&self, repo: &str, args: &[&str]) -> Result<std::process::Output, String> {
        spira_config::bounded::bounded("git")
            .args(args)
            .current_dir(self.root(repo)?)
            .output()
            .map_err(|e| format!("git: {e}"))
    }

    fn in_tree<T>(
        &self,
        repo: &str,
        tree: Option<&Path>,
        f: impl FnOnce(&Path) -> Result<T, String>,
    ) -> Result<T, String> {
        match tree {
            Some(t) => f(t),
            None => {
                let wt = cut_worktree(&self.root(repo)?, &self.land(repo)?, self.cut_secs)?;
                f(&wt.path())
            }
        }
    }
}

impl Ports for Real {
    fn read(&self, repo: &str, tree: Option<&Path>, rel: &str) -> Result<Option<String>, String> {
        if let Some(t) = tree {
            return match std::fs::read_to_string(t.join(rel)) {
                Ok(s) => Ok(Some(s)),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
                Err(e) => Err(format!("{}: {e}", t.join(rel).display())),
            };
        }
        let spec = format!("{}:{rel}", self.land(repo)?);
        read_committed(&spec, &|args| self.git(repo, args))
    }

    fn shell_env(&self, repo: &str, tree: Option<&Path>) -> Result<shell::DevShell, String> {
        let cache = shell::cache_dir()?;
        if tree.is_none() {
            let Some(flake_nix) = self.read(repo, None, "flake.nix")? else {
                return Ok(shell::DevShell::Undeclared);
            };
            if !shell::declares_dev_shell(flake_nix.as_bytes()) {
                return Ok(shell::DevShell::Undeclared);
            }
            let flake_lock = self.read(repo, None, "flake.lock")?.unwrap_or_default();
            let key = shell::cache_key(flake_nix.as_bytes(), flake_lock.as_bytes());
            if let Some(env) = shell::cached_env(&cache, &key) {
                return Ok(shell::DevShell::Entered(env));
            }
            if self.cached_shell {
                return Err(format!("the dev shell for flake {key} is not realised; repo-contract check {repo} realises it"));
            }
        }
        let nix = shell::nix_bin()?;
        self.in_tree(repo, tree, |t| shell::shell_env(t, &nix, &cache))
    }

    fn on_path(&self, env: &ShellEnv, program: &str) -> bool {
        use std::os::unix::fs::PermissionsExt;
        env.path_dirs().iter().any(|d| {
            d.join(program)
                .metadata()
                .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        })
    }

    fn landing_pieces(&self, repo: &str) -> Vec<Piece> {
        spira_config::repo_admin::check(&self.reg, repo)
            .into_iter()
            .map(piece)
            .collect()
    }

    fn policy(&self, repo: &str) -> Result<Option<String>, String> {
        spira_config::check_policy::read(repo).map(|p| p.map(|p| p.identity()))
    }

    fn land_mode(&self, repo: &str) -> String {
        self.reg.land(repo)
    }

    fn publishes_by_pr(&self, repo: &str) -> bool {
        self.reg.land(repo) == "queue.local"
            && !repos::publishes_nowhere(&self.reg, repo, &std::env::vars().collect())
            && repos::publish_mode(&self.reg, repo) == spira_config::PublishMode::Pr
    }

    fn workflow(&self, repo: &str) -> Result<String, String> {
        let default = spira_config::process::cfg("SPIRA_FORGE_WORKFLOW")?;
        let table = spira_config::process::cfg("SPIRA_FORGE_WORKFLOWS")?;
        Ok(forge::cmds::workflow_for(&default, &table, Some(repo)).to_string())
    }

    fn workflow_files(&self, repo: &str) -> Result<Vec<String>, String> {
        let dir = format!("{}/", crate::clause::WORKFLOWS);
        listed(&self.land(repo)?, &dir, &|args| self.git(repo, args))
    }

    fn product_repos(&self) -> Vec<String> {
        crate::clause::without_home(self.reg.all(), self.reg.home_repo())
    }

    fn registered(&self, repo: &str) -> bool {
        self.reg.names().iter().any(|n| n == repo)
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::os::unix::process::ExitStatusExt;

    pub(crate) fn ended(code: i32, stderr: &str) -> std::process::Output {
        std::process::Output {
            status: std::process::ExitStatus::from_raw(code << 8),
            stdout: Vec::new(),
            stderr: stderr.into(),
        }
    }

    #[test_id(t4l1ybu)]
    #[test]
    fn a_registration_piece_keeps_that_it_could_not_be_told() {
        let got = piece(spira_config::repo_admin::Piece {
            name: "gate",
            detail: "why".into(),
            ok: false,
            untold: true,
        });
        assert!(got.untold && !got.ok);
    }

    #[test_id(torny1e)]
    #[test]
    fn a_silent_show_or_ls_tree_says_how_it_ended() {
        let killed_show = |args: &[&str]| Ok(ended(if args[0] == "show" { 124 } else { 0 }, ""));
        assert_eq!(
            read_committed("main:f", &killed_show).unwrap_err(),
            "git show main:f: was killed at its 5s deadline"
        );
        assert_eq!(
            listed("main", "d/", &|_| Ok(ended(124, ""))).unwrap_err(),
            "git ls-tree main -- d/: was killed at its 5s deadline"
        );
        assert_eq!(
            listed("main", "d/", &|_| Ok(ended(128, "fatal: x\n"))).unwrap_err(),
            "git ls-tree main -- d/: fatal: x"
        );
    }
}
