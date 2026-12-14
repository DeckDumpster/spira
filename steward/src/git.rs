//! The ruling's commit, built with plumbing so the checkout's own index and worktree are never touched.

use crate::rule::Prepared;
use crate::{BRANCH_PREFIX, BRIEF_PATH};
use std::path::PathBuf;

const AUTHOR_EMAIL: &str = "steward@localhost";

pub struct GitRepo {
    pub dir: PathBuf,
    pub land_ref: String,
}

impl GitRepo {
    fn git(&self, args: &[&str], envs: &[(&str, &str)]) -> Result<String, String> {
        let out = spira_config::bounded::bounded("git")
            .arg("-C")
            .arg(&self.dir)
            .args(args)
            .envs(envs.iter().copied())
            .output()
            .map_err(|e| format!("git {args:?}: {e}"))?;
        if !out.status.success() {
            return Err(format!(
                "git {args:?}: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            ));
        }
        Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
    }

    pub fn exists_at_land_ref(&self, path: &str) -> bool {
        self.git(
            &["cat-file", "-e", &format!("{}:{path}", self.land_ref)],
            &[],
        )
        .is_ok()
    }

    /// The tip of `refs/heads/<branch>`, or `None` with no such branch.
    pub fn tip(&self, branch: &str) -> Result<Option<String>, String> {
        let name = format!("refs/heads/{branch}");
        let out = self.git(&["for-each-ref", "--format=%(objectname)", &name], &[])?;
        Ok(Some(out).filter(|o| !o.is_empty()))
    }

    pub fn foreign_commits(&self, item: &str) -> Result<usize, String> {
        match self.tip(&format!("{BRANCH_PREFIX}{item}"))? {
            None => Ok(0),
            Some(tip) => self.beyond(&self.land_ref, &tip),
        }
    }

    pub fn checked_out(&self, item: &str) -> Result<Option<String>, String> {
        let branch = format!("{BRANCH_PREFIX}{item}");
        let trees = hel::git::Git(&self.dir)
            .try_worktrees()
            .ok_or("git worktree list failed")?;
        Ok(trees
            .into_iter()
            .find(|(path, on)| on.as_ref() == Some(&branch) && path.exists())
            .map(|(path, _)| path.display().to_string()))
    }

    fn beyond(&self, base: &str, tip: &str) -> Result<usize, String> {
        let n = self.git(&["rev-list", "--count", &format!("{base}..{tip}")], &[])?;
        n.parse().map_err(|e| format!("git rev-list: {n:?}: {e}"))
    }

    /// Deletes `item`'s branch when each commit it has off the landing ref is the steward's own
    /// change to the brief alone and no worktree holds it; any other branch is left as it is.
    pub fn withdraw(&self, item: &str) -> Result<(), String> {
        let branch = format!("{BRANCH_PREFIX}{item}");
        let Some(tip) = self.tip(&branch)? else {
            return Ok(());
        };
        let range = format!("{}..{tip}", self.land_ref);
        let authors = self.git(&["log", "--format=%ae", &range], &[])?;
        let changed = self.git(
            &["log", "--format=", "--name-only", "--no-renames", &range],
            &[],
        )?;
        let ours = authors.lines().all(|a| a == AUTHOR_EMAIL)
            && changed.lines().all(|p| p.is_empty() || p == BRIEF_PATH);
        if !ours || authors.is_empty() || self.checked_out(item)?.is_some() {
            return Ok(());
        }
        let name = format!("refs/heads/{branch}");
        self.git(&["update-ref", "-d", &name, &tip], &[]).map(drop)
    }

    pub fn prepare(&self, item: &str, brief: &str, message: &str) -> Result<Prepared, String> {
        let branch = format!("{BRANCH_PREFIX}{item}");
        let gitdir = self.git(&["rev-parse", "--absolute-git-dir"], &[])?;
        let (index, brief_file, message_file) = (
            format!("{gitdir}/steward-index-{item}"),
            format!("{gitdir}/steward-brief-{item}"),
            format!("{gitdir}/steward-message-{item}"),
        );
        std::fs::write(&brief_file, brief).map_err(|e| format!("{brief_file}: {e}"))?;
        std::fs::write(&message_file, message).map_err(|e| format!("{message_file}: {e}"))?;
        let base = self.git(
            &[
                "rev-parse",
                "--verify",
                &format!("{}^{{commit}}", self.land_ref),
            ],
            &[],
        )?;
        let previous = self.tip(&branch)?;
        if let Some(tip) = &previous {
            if self.beyond(&base, tip)? > 0 {
                return Err(format!("{branch} gained commits since it was checked"));
            }
        }
        let blob = self.git(&["hash-object", "-w", &brief_file], &[])?;
        let env = [
            ("GIT_INDEX_FILE", index.as_str()),
            ("GIT_AUTHOR_NAME", "steward"),
            ("GIT_AUTHOR_EMAIL", AUTHOR_EMAIL),
            ("GIT_COMMITTER_NAME", "steward"),
            ("GIT_COMMITTER_EMAIL", AUTHOR_EMAIL),
        ];
        let built = (|| {
            self.git(&["read-tree", &base], &env)?;
            self.git(
                &[
                    "update-index",
                    "--add",
                    "--cacheinfo",
                    &format!("100644,{blob},{BRIEF_PATH}"),
                ],
                &env,
            )?;
            let tree = self.git(&["write-tree"], &env)?;
            let commit = self.git(
                &["commit-tree", &tree, "-p", &base, "-F", &message_file],
                &env,
            )?;
            let was = previous.as_deref().unwrap_or("");
            self.git(
                &["update-ref", &format!("refs/heads/{branch}"), &commit, was],
                &env,
            )?;
            let changed = self.git(
                &[
                    "diff-tree",
                    "-r",
                    "--no-renames",
                    "--name-only",
                    &base,
                    &commit,
                ],
                &env,
            )?;
            Ok(Prepared {
                branch: branch.clone(),
                commit,
                previous: previous.clone(),
                changed: changed.lines().map(String::from).collect(),
            })
        })();
        for f in [&index, &brief_file, &message_file] {
            let _ = std::fs::remove_file(f);
        }
        built
    }

    pub fn discard(&self, prepared: &Prepared) {
        let name = format!("refs/heads/{}", prepared.branch);
        let _ = match &prepared.previous {
            Some(was) => self.git(&["update-ref", &name, was, &prepared.commit], &[]),
            None => self.git(&["update-ref", "-d", &name, &prepared.commit], &[]),
        };
    }
}
