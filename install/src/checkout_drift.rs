//! Untracked or modified paths in a production checkout, answered in-process and held on the
//! worktree digest, so the sentinel pass and the cockpit probe run git only when the tree moved.

#[derive(Debug, PartialEq, Eq)]
pub enum Probe {
    Clean,
    Drift(String),
    Unreadable,
    /// git never finished: it says nothing about the checkout.
    NoAnswer,
}

pub fn classify(code: Option<i32>, out: &str, repo: &str) -> Probe {
    match code {
        Some(0) if out.trim().is_empty() => Probe::Clean,
        Some(0) => Probe::Drift(out.lines().map(|l| format!("DIRTY {l} ({repo})\n")).collect()),
        _ => failed(code),
    }
}

/// `bounded` reports its deadline as 124, a git it could not start as 125..=127 and a signal as
/// 128+N; 128 alone is git's own fatal exit.
fn failed(code: Option<i32>) -> Probe {
    match code {
        None | Some(124..=127 | 129..=192) => Probe::NoAnswer,
        Some(_) => Probe::Unreadable,
    }
}

pub fn checkout(repo: &str) -> Probe {
    let path = std::path::Path::new(repo);
    if !path.join(".git").exists() {
        return Probe::Unreadable;
    }
    let mut failure = Probe::NoAnswer;
    let mut read = || -> Result<String, String> {
        let o = spira_config::bounded::bounded("git")
            .args(["--no-optional-locks", "-C", repo, "status", "--porcelain"])
            .output()
            .map_err(|e| format!("git status: {e}"))?;
        let out = String::from_utf8_lossy(&o.stdout).into_owned();
        match classify(o.status.code(), &out, repo) {
            Probe::Clean | Probe::Drift(_) => Ok(out),
            failed => {
                failure = failed;
                Err(format!("git status exited {:?}", o.status.code()))
            }
        }
    };
    let held = match spira_config::git_refs::worktree_digest(path) {
        Some(digest) => spira_config::git_refs::held(path, "drift-status", &digest.to_string(), read),
        None => read(),
    };
    match held {
        Ok(out) => classify(Some(0), &out, repo),
        Err(_) => failure,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(tb2febk)]
    #[test]
    fn git_status_output_is_clean_drift_or_unreadable() {
        assert!(matches!(classify(Some(0), "", "repo"), Probe::Clean));
        assert!(matches!(classify(Some(0), "?? x\n", "repo"), Probe::Drift(s) if s == "DIRTY ?? x (repo)\n"));
        assert!(matches!(classify(Some(128), "", "repo"), Probe::Unreadable));
    }

    #[test_id(tkhkq2q)]
    #[test]
    fn a_status_git_never_finished_is_no_answer_and_gits_own_failure_is_unreadable() {
        // 124 the deadline, 127 and 126 a git that never started, 128+N a signal.
        for code in [None, Some(124), Some(126), Some(127), Some(137), Some(143)] {
            assert_eq!(classify(code, "", "repo"), Probe::NoAnswer, "{code:?}");
        }
        for code in [1, 128, 255] {
            assert_eq!(classify(Some(code), "", "repo"), Probe::Unreadable, "{code}");
        }
    }

    #[test_id(tbl7ijn)]
    #[test]
    fn a_directory_with_no_git_is_unreadable() {
        let d = testkit::TempDir::new("no-git");
        assert!(matches!(checkout(&d.path().display().to_string()), Probe::Unreadable));
    }
}
