//! The ruling's commit, built with plumbing so the checkout's own index and worktree are never touched.

use crate::rule::Prepared;
use crate::BRIEF_PATH;
use std::path::PathBuf;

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

    pub fn prepare(&self, ask: &str, brief: &str, message: &str) -> Result<Prepared, String> {
        let branch = format!("{}{ask}", crate::BRANCH_PREFIX);
        let gitdir = self.git(&["rev-parse", "--absolute-git-dir"], &[])?;
        let (index, brief_file, message_file) = (
            format!("{gitdir}/steward-index-{ask}"),
            format!("{gitdir}/steward-brief-{ask}"),
            format!("{gitdir}/steward-message-{ask}"),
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
        let blob = self.git(&["hash-object", "-w", &brief_file], &[])?;
        let env = [
            ("GIT_INDEX_FILE", index.as_str()),
            ("GIT_AUTHOR_NAME", "steward"),
            ("GIT_AUTHOR_EMAIL", "steward@localhost"),
            ("GIT_COMMITTER_NAME", "steward"),
            ("GIT_COMMITTER_EMAIL", "steward@localhost"),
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
            self.git(
                &["update-ref", &format!("refs/heads/{branch}"), &commit, ""],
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
                changed: changed.lines().map(String::from).collect(),
            })
        })();
        for f in [&index, &brief_file, &message_file] {
            let _ = std::fs::remove_file(f);
        }
        built
    }

    pub fn discard(&self, branch: &str) {
        let _ = self.git(&["update-ref", "-d", &format!("refs/heads/{branch}")], &[]);
    }
}
