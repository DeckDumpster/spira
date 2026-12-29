//! What keeps a dependent of an unlanded prerequisite out of the claim, read by both claim rules.
//! A claim whose stacked base cannot be built leaves a [`Wait`], which ends only when one of its
//! causes changes. A session whose rebase conflicts with its blocker leaves a marker that lapses.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, SystemTime};

use serde::{Deserialize, Serialize};

pub const DIR: &str = "stack-conflict";

fn marker(run: &Path, prereq: &str) -> PathBuf {
    run.join(DIR).join(prereq)
}

pub fn record(run: &Path, prereq: &str, tip: &str) {
    if std::fs::create_dir_all(run.join(DIR)).is_ok() {
        let _ = std::fs::write(marker(run, prereq), format!("{tip}\n"));
    }
}

/// A marker blocks for one round cadence; the next attempt re-records it if the conflict stands.
pub const MAX_AGE: Duration = Duration::from_secs(45 * 60);

/// Markers older than this that still match a live prerequisite are reported by the sentinel.
pub const REPORT_AGE: Duration = Duration::from_secs(3600);

pub fn age(run: &Path, prereq: &str) -> Option<Duration> {
    let m = std::fs::metadata(marker(run, prereq)).ok()?;
    Some(
        SystemTime::now()
            .duration_since(m.modified().ok()?)
            .unwrap_or_default(),
    )
}

/// When a marker stops blocking.
pub fn ends(run: &Path, prereq: &str) -> Option<SystemTime> {
    let m = std::fs::metadata(marker(run, prereq)).ok()?;
    Some(m.modified().ok()? + MAX_AGE)
}

/// The tip a marker was recorded against, and how old it is.
pub fn recorded(run: &Path, prereq: &str) -> Option<(String, Duration)> {
    let tip = std::fs::read_to_string(marker(run, prereq)).ok()?;
    Some((tip.trim().to_string(), age(run, prereq)?))
}

const WAIT: &str = "wait@";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Cause {
    /// The tips would not merge onto the landing ref as it then was.
    Conflict {
        landing_ref: String,
        landing_tip: String,
    },
    /// The prerequisite's commit is not in the repository.
    Missing,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Wait {
    /// Each prerequisite in the merge that failed, at the tip it had.
    pub parties: BTreeMap<String, String>,
    pub repo: PathBuf,
    pub cause: Cause,
}

fn git(repo: &Path, args: &[&str]) -> Option<String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(args)
        .output()
        .ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
}

impl Wait {
    /// Whether the repository is still as the wait found it. An unreadable one keeps it waiting.
    fn stands(&self) -> bool {
        match &self.cause {
            Cause::Conflict {
                landing_ref,
                landing_tip,
            } => git(
                &self.repo,
                &[
                    "rev-parse",
                    "--verify",
                    &format!("{landing_ref}^{{commit}}"),
                ],
            )
            .is_none_or(|now| now == *landing_tip),
            Cause::Missing => self.parties.values().all(|tip| {
                git(
                    &self.repo,
                    &["cat-file", "-e", &format!("{tip}^{{commit}}")],
                )
                .is_none()
            }),
        }
    }

    /// Whether a claim stacked on `stack` would fail the same way. A prerequisite that has a new
    /// tip, or has landed and so left the stack, ends it.
    pub fn blocks(&self, stack: &BTreeMap<String, String>) -> bool {
        self.parties
            .iter()
            .all(|(id, tip)| stack.get(id) == Some(tip))
    }

    /// The prerequisites, their tips and what ends the wait.
    pub fn describe(&self) -> String {
        let on = self
            .parties
            .iter()
            .map(|(id, tip)| format!("{id} at {tip}"))
            .collect::<Vec<_>>()
            .join(" and ");
        let ids = self
            .parties
            .keys()
            .cloned()
            .collect::<Vec<_>>()
            .join(" or ");
        match &self.cause {
            Cause::Conflict { landing_ref, .. } => format!(
                "stack conflict on {on}; ends when {ids} has a new tip or lands, or {landing_ref} moves"
            ),
            Cause::Missing => format!(
                "stack commit missing on {on}; ends when the commit is present, or {ids} has a new tip or lands"
            ),
        }
    }
}

pub fn record_wait(run: &Path, wait: &Wait) -> std::io::Result<()> {
    let dir = run.join(DIR);
    std::fs::create_dir_all(&dir)?;
    let ids = wait.parties.keys().cloned().collect::<Vec<_>>().join("+");
    let path = dir.join(format!("{WAIT}{ids}"));
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, serde_json::to_vec(wait)?)?;
    std::fs::rename(tmp, path)
}

/// Every wait whose repository still is as it found it.
pub fn waits(run: &Path) -> Vec<Wait> {
    let Ok(rd) = std::fs::read_dir(run.join(DIR)) else {
        return Vec::new();
    };
    let mut names: Vec<PathBuf> = rd
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().starts_with(WAIT))
        .map(|e| e.path())
        .collect();
    names.sort();
    names
        .iter()
        .filter_map(|p| serde_json::from_slice::<Wait>(&std::fs::read(p).ok()?).ok())
        .filter(Wait::stands)
        .collect()
}

fn reported(run: &Path, prereq: &str, tip: &str) -> PathBuf {
    run.join(DIR).join(format!("reported@{prereq}@{tip}"))
}

/// True for the one caller that is to report `prereq`'s missing commit `tip`.
pub fn take_report(run: &Path, prereq: &str, tip: &str) -> bool {
    std::fs::create_dir_all(run.join(DIR)).is_ok()
        && std::fs::File::create_new(reported(run, prereq, tip)).is_ok()
}

/// The report did not go out; the next refusal sends it.
pub fn untake_report(run: &Path, prereq: &str, tip: &str) {
    let _ = std::fs::remove_file(reported(run, prereq, tip));
}

/// Every prerequisite with a marker.
pub fn marked(run: &Path) -> Vec<String> {
    let Ok(rd) = std::fs::read_dir(run.join(DIR)) else {
        return Vec::new();
    };
    rd.flatten()
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|n| !n.contains('@'))
        .collect()
}

/// True only while `tip` is the tip the conflict was recorded against and the marker is
/// younger than [`MAX_AGE`].
pub fn holds(run: &Path, prereq: &str, tip: &str) -> bool {
    recorded(run, prereq).is_some_and(|(t, a)| t == tip && a < MAX_AGE)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(tukhhm0)]
    #[test]
    fn a_marker_holds_for_its_tip_and_lapses_when_the_tip_moves() {
        let d = testkit::TempDir::new("stack-conflict");
        assert!(!holds(d.path(), "sp-a", "t1"), "no marker, no conflict");
        record(d.path(), "sp-a", "t1");
        assert!(holds(d.path(), "sp-a", "t1"));
        assert!(
            !holds(d.path(), "sp-a", "t2"),
            "a rebased prerequisite is free again"
        );
    }

    #[test_id(t6uxm76)]
    #[test]
    fn an_old_marker_lapses_though_its_tip_never_moved() {
        let d = testkit::TempDir::new("stack-conflict-old");
        record(d.path(), "sp-a", "t1");
        let f = std::fs::File::options()
            .write(true)
            .open(d.path().join(DIR).join("sp-a"))
            .unwrap();
        f.set_modified(SystemTime::now() - MAX_AGE - Duration::from_secs(60))
            .unwrap();
        assert!(!holds(d.path(), "sp-a", "t1"));
        assert_eq!(marked(d.path()), vec!["sp-a".to_string()]);
        record(d.path(), "sp-a", "t1");
        assert!(
            holds(d.path(), "sp-a", "t1"),
            "a re-recorded conflict blocks again"
        );
    }

    fn commit(repo: &Path, file: &str, body: &str) -> String {
        std::fs::write(repo.join(file), body).unwrap();
        testkit::git(repo, &["add", file]);
        testkit::git(repo, &["commit", "-qm", body]);
        testkit::git(repo, &["rev-parse", "HEAD"])
            .trim()
            .to_string()
    }

    fn repo() -> (testkit::TempDir, PathBuf) {
        let d = testkit::TempDir::new("stack-wait");
        let repo = d.path().join("repo");
        std::fs::create_dir(&repo).unwrap();
        testkit::git(&repo, &["init", "-q", "-b", "main"]);
        commit(&repo, "a", "one");
        (d, repo)
    }

    fn wait(repo: &Path, tip: &str, cause: Cause) -> Wait {
        Wait {
            parties: [("sp-pre".to_string(), tip.to_string())].into(),
            repo: repo.to_path_buf(),
            cause,
        }
    }

    #[test_id(tneobr1)]
    #[test]
    fn a_conflict_wait_stands_over_many_reads_until_the_landing_ref_or_the_tip_moves() {
        let (d, repo) = repo();
        let landing_tip = testkit::git(&repo, &["rev-parse", "main"])
            .trim()
            .to_string();
        let w = wait(
            &repo,
            "t1",
            Cause::Conflict {
                landing_ref: "main".into(),
                landing_tip,
            },
        );
        record_wait(d.path(), &w).unwrap();
        for _ in 0..3 {
            assert_eq!(waits(d.path()), vec![w.clone()]);
        }
        assert!(
            marked(d.path()).is_empty(),
            "a wait is not a lapsing marker"
        );
        assert!(w.blocks(&[("sp-pre".to_string(), "t1".to_string())].into()));
        assert!(!w.blocks(&[("sp-pre".to_string(), "t2".to_string())].into()));
        assert!(
            !w.blocks(&BTreeMap::new()),
            "a landed prerequisite leaves the stack"
        );
        commit(&repo, "a", "two");
        assert!(waits(d.path()).is_empty(), "the landing ref moved");
    }

    #[test_id(tft3mzj)]
    #[test]
    fn a_missing_commit_wait_outlasts_the_landing_ref_and_ends_when_the_commit_is_present() {
        let (d, repo) = repo();
        let other = d.path().join("other");
        testkit::git(d.path(), &["clone", "-q", "repo", "other"]);
        let tip = commit(&other, "b", "elsewhere");
        let w = wait(&repo, &tip, Cause::Missing);
        record_wait(d.path(), &w).unwrap();
        commit(&repo, "a", "two");
        for _ in 0..3 {
            assert_eq!(waits(d.path()), vec![w.clone()]);
        }
        testkit::git(&repo, &["fetch", "-q", other.to_str().unwrap(), "HEAD"]);
        assert!(waits(d.path()).is_empty());
    }

    #[test_id(ti0rybg)]
    #[test]
    fn a_missing_commit_is_reported_by_one_caller_until_it_is_handed_back() {
        let d = testkit::TempDir::new("stack-wait-report");
        assert!(take_report(d.path(), "sp-pre", "t1"));
        assert!(!take_report(d.path(), "sp-pre", "t1"));
        assert!(take_report(d.path(), "sp-pre", "t2"));
        untake_report(d.path(), "sp-pre", "t1");
        assert!(take_report(d.path(), "sp-pre", "t1"));
    }
}
