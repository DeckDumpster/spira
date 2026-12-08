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
        Some(0) => Probe::Drift(
            out.lines()
                .map(|l| format!("DIRTY {l} ({repo})\n"))
                .collect(),
        ),
        _ => failed(code),
    }
}

/// `bounded` reports its deadline as 124, a git it could not start as 125..=127 and a signal as
/// 128+N. git itself exits 128 (fatal) and 129 (usage), so 129 is not read as a SIGHUP.
fn failed(code: Option<i32>) -> Probe {
    match code {
        None | Some(124..=127 | 130..=192) => Probe::NoAnswer,
        Some(_) => Probe::Unreadable,
    }
}

pub fn checkout(repo: &str) -> Probe {
    checkout_with(repo, || {
        let o = spira_config::bounded::bounded("git")
            .args(["--no-optional-locks", "-C", repo, "status", "--porcelain"])
            .output()?;
        Ok((
            o.status.code(),
            String::from_utf8_lossy(&o.stdout).into_owned(),
        ))
    })
}

fn checkout_with(
    repo: &str,
    status: impl FnOnce() -> std::io::Result<(Option<i32>, String)>,
) -> Probe {
    let path = std::path::Path::new(repo);
    if !path.join(".git").exists() {
        return Probe::Unreadable;
    }
    let mut failure = Probe::NoAnswer;
    let read = || -> Result<String, String> {
        let (code, out) = status().map_err(|e| format!("git status: {e}"))?;
        match classify(code, &out, repo) {
            Probe::Clean | Probe::Drift(_) => Ok(out),
            failed => {
                failure = failed;
                Err(format!("git status exited {code:?}"))
            }
        }
    };
    let held = match spira_config::git_refs::worktree_digest(path) {
        Some(digest) => {
            spira_config::git_refs::held(path, "drift-status", &digest.to_string(), read)
        }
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
        assert!(
            matches!(classify(Some(0), "?? x\n", "repo"), Probe::Drift(s) if s == "DIRTY ?? x (repo)\n")
        );
        assert!(matches!(classify(Some(128), "", "repo"), Probe::Unreadable));
    }

    #[test_id(tkhkq2q)]
    #[test]
    fn a_status_git_never_finished_is_no_answer_and_gits_own_failure_is_unreadable() {
        // 124 the deadline, 127 and 126 a git that never started, 128+N a signal.
        for code in [None, Some(124), Some(126), Some(127), Some(137), Some(143)] {
            assert_eq!(classify(code, "", "repo"), Probe::NoAnswer, "{code:?}");
        }
        for code in [1, 128, 129, 255] {
            assert_eq!(
                classify(Some(code), "", "repo"),
                Probe::Unreadable,
                "{code}"
            );
        }
    }

    #[test_id(toeclpn)]
    #[test]
    fn a_failed_status_reaches_the_caller_as_its_own_case_and_is_never_held() {
        let d = testkit::TempDir::new("drift-held");
        std::fs::create_dir_all(d.join(".git")).unwrap();
        let repo = d.path().display().to_string();
        assert_eq!(
            checkout_with(&repo, || Ok((Some(124), String::new()))),
            Probe::NoAnswer
        );
        assert_eq!(
            checkout_with(&repo, || Err(std::io::ErrorKind::OutOfMemory.into())),
            Probe::NoAnswer
        );
        assert_eq!(
            checkout_with(&repo, || Ok((Some(128), String::new()))),
            Probe::Unreadable
        );
        assert_eq!(
            checkout_with(&repo, || Ok((Some(0), String::new()))),
            Probe::Clean
        );
    }

    #[test_id(tbl7ijn)]
    #[test]
    fn a_directory_with_no_git_is_unreadable() {
        let d = testkit::TempDir::new("no-git");
        assert!(matches!(
            checkout(&d.path().display().to_string()),
            Probe::Unreadable
        ));
    }
}
