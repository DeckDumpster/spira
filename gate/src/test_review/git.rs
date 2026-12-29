//! The reads of the repository the pack and the choice of diff make. Each is one git call under a deadline.

use spira_config::bounded::bounded_for;
use std::path::{Path, PathBuf};
use std::process::Stdio;

const READ_SECS: &str = "30";

pub struct Git {
    root: PathBuf,
}

/// One file of a diff: its status letter and its old and new paths.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Changed {
    pub status: char,
    pub old: String,
    pub new: String,
}

impl Git {
    pub fn new(root: &Path) -> Git {
        Git {
            root: root.to_path_buf(),
        }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    fn run(&self, args: &[&str]) -> Result<String, String> {
        // batch-job: a diff or a grep over the whole tree outlasts the default call bound
        let o = bounded_for("git", READ_SECS)
            .arg("-C")
            .arg(&self.root)
            .args(args)
            .stdin(Stdio::null())
            .output()
            .map_err(|e| format!("git: {e}"))?;
        if o.status.success() {
            Ok(String::from_utf8_lossy(&o.stdout).into_owned())
        } else {
            Err(format!(
                "git {} exited {}: {}",
                args.first().copied().unwrap_or(""),
                o.status.code().unwrap_or(-1),
                String::from_utf8_lossy(&o.stderr).trim()
            ))
        }
    }

    pub fn rev_parse(&self, rev: &str) -> Result<String, String> {
        self.run(&["rev-parse", "--verify", "-q", &format!("{rev}^{{commit}}")])
            .map(|s| s.trim().to_string())
            .map_err(|_| format!("{rev} is not a commit in the repository"))
    }

    pub fn merge_base(&self, a: &str, b: &str) -> Result<String, String> {
        self.run(&["merge-base", a, b])
            .map(|s| s.trim().to_string())
    }

    pub fn first_parent(&self, rev: &str) -> Result<String, String> {
        self.rev_parse(&format!("{rev}^1"))
    }

    /// The merge of `item` on the landing ref's first-parent line.
    pub fn landed_commit(&self, landing: &str, item: &str) -> Result<String, String> {
        let want = format!("spira: land {item} ");
        let out = self.run(&[
            "log",
            "--first-parent",
            "--fixed-strings",
            &format!("--grep={want}"),
            "--format=%H %s",
            landing,
        ])?;
        out.lines()
            .find_map(|l| {
                let (sha, subject) = l.split_once(' ')?;
                subject.starts_with(&want).then(|| sha.to_string())
            })
            .ok_or_else(|| format!("no landing of {item} on {landing}"))
    }

    pub fn show(&self, rev: &str, path: &str) -> Option<String> {
        self.run(&["show", &format!("{rev}:{path}")]).ok()
    }

    pub fn files(&self, rev: &str, dir: &str) -> Vec<String> {
        let spec = if dir.is_empty() {
            ".".to_string()
        } else {
            dir.to_string()
        };
        self.run(&["ls-tree", "-r", "--name-only", rev, "--", &spec])
            .map(|s| s.lines().map(str::to_string).collect())
            .unwrap_or_default()
    }

    pub fn changed(&self, base: &str, rev: &str) -> Result<Vec<Changed>, String> {
        let out = self.run(&["diff", "--name-status", "-M", base, rev])?;
        Ok(out
            .lines()
            .filter_map(|l| {
                let mut f = l.split('\t');
                let status = f.next()?.chars().next()?;
                let old = f.next()?.to_string();
                let new = f.next().map_or_else(|| old.clone(), str::to_string);
                Some(Changed { status, old, new })
            })
            .collect())
    }

    /// The diff of `rev` against `base`, with `context` lines around each change.
    pub fn diff(&self, base: &str, rev: &str, context: u32) -> Result<String, String> {
        self.run(&[
            "diff",
            "--no-color",
            "-M",
            &format!("-U{context}"),
            base,
            rev,
        ])
    }

    /// The paths under `dir` at `rev` matching `pattern` (an extended regular expression) from the
    /// start of a word to the end of one; `\b` in a pattern is not known to every host's git.
    pub fn grep_files(&self, rev: &str, pattern: &str, dir: &str) -> Vec<String> {
        let spec = if dir.is_empty() { "." } else { dir };
        self.run(&[
            "grep", "-l", "-I", "-w", "-E", "-e", pattern, rev, "--", spec,
        ])
        .map(|s| {
            s.lines()
                .filter_map(|l| l.split_once(':').map(|(_, p)| p.to_string()))
                .collect()
        })
        .unwrap_or_default()
    }

    /// `path:line:text` for each line at `rev` holding the fixed string `needle`.
    pub fn grep_lines(&self, rev: &str, needle: &str) -> Vec<String> {
        self.run(&["grep", "-n", "-I", "-F", "-e", needle, rev, "--", "."])
            .map(|s| {
                let prefix = format!("{rev}:");
                s.lines()
                    .map(|l| l.strip_prefix(&prefix).unwrap_or(l).to_string())
                    .collect()
            })
            .unwrap_or_default()
    }
}
