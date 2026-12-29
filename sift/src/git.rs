use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Stdio;

use crate::{parse_stacked_id, Merge, Probe, INFRA_FAULT};

pub struct GitProbe {
    pub repo: PathBuf,
    /// This repo's registry name, and every registered name (this one included).
    pub name: String,
    pub registered: Vec<String>,
    /// `SPIRA_WIKI`; empty when unset.
    pub wiki: String,
    pub identity_projects: String,
    pub base_ref: String,
    pub work: PathBuf,
    #[allow(clippy::type_complexity)]
    pub state: Box<dyn Fn(&str) -> Result<String, String>>,
    #[allow(clippy::type_complexity)]
    pub shown: Box<dyn Fn(&str) -> Result<String, String>>,
    /// Who the trial merge's commit is by: a machine need have no git identity of its own.
    pub git_name: String,
    pub git_email: String,
    /// Set on every git this probe starts.
    pub git_env: Vec<(String, String)>,
}

/// What git said on stderr, whole: its last line is often advice that does not name the fault.
fn said(what: &str, status: std::process::ExitStatus, stderr: &[u8]) -> String {
    format!(
        "{what} exited {}: {}",
        status.code().unwrap_or(-1),
        String::from_utf8_lossy(stderr).trim()
    )
}

fn out(c: &mut spira_config::bounded::Bounded, what: &str) -> Result<String, String> {
    let o = c.output().map_err(|e| format!("{what}: {e}"))?;
    if !o.status.success() {
        return Err(said(what, o.status, &o.stderr));
    }
    Ok(String::from_utf8_lossy(&o.stdout).into_owned())
}

impl GitProbe {
    fn git(&self) -> spira_config::bounded::Bounded {
        let mut c = spira_config::bounded::bounded("git");
        c.arg("-C").arg(&self.repo);
        for (k, v) in &self.git_env {
            c.env(k, v);
        }
        c
    }
}

impl Probe for GitProbe {
    fn base(&self) -> Result<String, String> {
        out(
            self.git().args([
                "rev-parse",
                "--verify",
                &format!("{}^{{commit}}", self.base_ref),
            ]),
            "git rev-parse",
        )
        .map(|s| s.trim().to_string())
    }

    fn merge(&self, tip: &str) -> Result<Merge, String> {
        let o = self
            .git()
            .args([
                "-c",
                &format!("attr.tree={}", self.base_ref),
                "merge-tree",
                "--write-tree",
                "--name-only",
                "--no-messages",
                &self.base_ref,
                tip,
            ])
            .output()
            .map_err(|e| format!("git merge-tree: {e}"))?;
        let text = String::from_utf8_lossy(&o.stdout).into_owned();
        let mut lines = text.lines();
        let first = lines.next().unwrap_or("").to_string();
        let hex = first.len() >= 40 && first.bytes().all(|b| b.is_ascii_hexdigit());
        match o.status.code() {
            Some(1) if hex => Ok(Merge::Conflict(
                lines
                    .take_while(|l| !l.is_empty())
                    .map(str::to_string)
                    .collect(),
            )),
            Some(0) if hex => {
                let base = self.base()?;
                let c = out(
                    self.git()
                        .env("GIT_AUTHOR_NAME", &self.git_name)
                        .env("GIT_AUTHOR_EMAIL", &self.git_email)
                        .env("GIT_COMMITTER_NAME", &self.git_name)
                        .env("GIT_COMMITTER_EMAIL", &self.git_email)
                        .args([
                            "commit-tree",
                            &first,
                            "-p",
                            &base,
                            "-p",
                            tip,
                            "-m",
                            "sift merge",
                        ]),
                    "git commit-tree",
                )?;
                Ok(Merge::Clean(c.trim().to_string()))
            }
            _ => Err(said("git merge-tree", o.status, &o.stderr)),
        }
    }

    fn patch_id(&self, tip: &str) -> Result<String, String> {
        let diff = self
            .git()
            .args(["diff", &format!("{}...{tip}", self.base_ref)])
            .output()
            .map_err(|e| format!("git diff: {e}"))?;
        if !diff.status.success() {
            return Err(said("git diff", diff.status, &diff.stderr));
        }
        let mut child = self
            .git()
            .args(["patch-id", "--stable"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| format!("git patch-id: {e}"))?;
        child
            .stdin
            .take()
            .ok_or("no stdin")?
            .write_all(&diff.stdout)
            .map_err(|e| format!("git patch-id: {e}"))?;
        let o = child
            .wait_with_output()
            .map_err(|e| format!("git patch-id: {e}"))?;
        if !o.status.success() {
            return Err(said("git patch-id", o.status, &o.stderr));
        }
        Ok(String::from_utf8_lossy(&o.stdout)
            .split_whitespace()
            .next()
            .unwrap_or("")
            .to_string())
    }

    fn stacked_on(&self, id: &str, tip: &str) -> Result<Vec<String>, String> {
        let log = out(
            self.git()
                .args(["log", "--format=%s", &format!("{}..{tip}", self.base_ref)]),
            "git log",
        )?;
        let mut ids: Vec<String> = log
            .lines()
            .filter_map(|s| parse_stacked_id(s, id))
            .collect();
        ids.sort();
        ids.dedup();
        Ok(ids)
    }

    fn state(&self, id: &str) -> Result<String, String> {
        (self.state)(id)
    }

    fn target_gap(&self, id: &str) -> Result<Option<String>, String> {
        (self.shown)(id).map(|text| spira_config::target::gap(&text))
    }

    fn identity_gap(&self, tip: &str) -> Result<Option<String>, String> {
        if !self.registered.iter().any(|r| *r != self.name) {
            return Ok(None);
        }
        let pages = crate::identity::load(&self.wiki, &self.identity_projects, &self.registered)?;
        let diff = out(
            self.git().args([
                "diff",
                "-U0",
                "--no-color",
                "--no-ext-diff",
                &format!("{}...{tip}", self.base_ref),
            ]),
            "git diff",
        )
        .map_err(|e| format!("{INFRA_FAULT}{e}"))?;
        Ok(crate::identity::gap(
            &self.name,
            &pages,
            &Path::new(&self.wiki).join(&self.identity_projects),
            &diff,
        ))
    }
}
