//! `spira/release-notes.sh`, run for real under `bash` against a fixture git repo.
//! Exception to `law-a-unit-test-calls-no-binary`: the defect is in the script's output length,
//! and only running it shows that.

#[macro_use]
extern crate spira_test_id;

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const FORGE_LIMIT: usize = 125_000;
const TRAILER: usize = 72;
const COMPARE: &str = "https://github.com/o/r/compare/spira-0.1.1...spira-0.1.2";

fn git(dir: &Path, args: &[&str]) {
    let st = Command::new("git")
        .args(["-c", "commit.gpgsign=false", "-c", "tag.gpgsign=false"])
        .args(args)
        .current_dir(dir)
        .env("GIT_AUTHOR_NAME", "t")
        .env("GIT_AUTHOR_EMAIL", "t@example.invalid")
        .env("GIT_COMMITTER_NAME", "t")
        .env("GIT_COMMITTER_EMAIL", "t@example.invalid")
        .env("GIT_AUTHOR_DATE", "2026-01-02T03:04:05Z")
        .env("GIT_COMMITTER_DATE", "2026-01-02T03:04:05Z")
        .status()
        .unwrap();
    assert!(st.success(), "git {args:?}");
}

fn fixture(dir: &testkit::TempDir, titles: &[String]) -> PathBuf {
    let repo = dir.join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "-q"]);
    git(&repo, &["commit", "-q", "--allow-empty", "-m", "base"]);
    git(&repo, &["tag", "spira-0.1.1"]);
    for (i, t) in titles.iter().enumerate() {
        git(
            &repo,
            &[
                "commit",
                "-q",
                "--allow-empty",
                "-m",
                &format!("spira: land sp-t{} — {t}", i + 1),
            ],
        );
    }
    repo
}

fn notes(repo: &Path, compare: Option<&str>) -> Output {
    let script = testkit::manifest_dir()
        .parent()
        .unwrap()
        .join("spira/release-notes.sh");
    let mut c = Command::new("bash");
    c.arg(script)
        .args([
            "--prev",
            "spira-0.1.1",
            "--this",
            "HEAD",
            "--tag",
            "spira-0.1.2",
            "--prev-tag",
            "spira-0.1.1",
            "--repo",
        ])
        .arg(repo);
    if let Some(u) = compare {
        c.args(["--compare-url", u]);
    }
    c.output().unwrap()
}

fn big_titles() -> Vec<String> {
    (1..=130)
        .map(|k| {
            format!(
                "{}{}",
                "é".repeat(499),
                "x".repeat(501 - k.to_string().len()) + &k.to_string()
            )
        })
        .collect()
}

fn run_big(compare: Option<&str>) -> (String, Vec<String>) {
    let dir = testkit::TempDir::new("rn-cap");
    let titles = big_titles();
    let repo = fixture(&dir, &titles);
    let o = notes(&repo, compare);
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    assert!(
        o.stdout.len() + TRAILER <= FORGE_LIMIT,
        "{} bytes",
        o.stdout.len()
    );
    (String::from_utf8(o.stdout).unwrap(), titles)
}

#[test_id(tzedt7z)]
#[test]
fn oversize_notes_fit_the_forge_limit_cut_at_a_whole_line() {
    let (out, titles) = run_big(None);
    let kept: Vec<&str> = out.lines().filter(|l| l.starts_with("- sp-t")).collect();
    assert!(!kept.is_empty() && kept.len() < 130);
    let mut expect_ids: Vec<usize> = (1..=130).rev().collect();
    expect_ids.truncate(kept.len());
    for (line, id) in kept.iter().zip(&expect_ids) {
        assert_eq!(*line, format!("- sp-t{id} — {}", titles[id - 1]));
    }
    assert!(out.ends_with('\n'));
    assert_eq!(
        out.lines().last().unwrap(),
        format!("{} more items left out.", 130 - kept.len())
    );
}

#[test_id(tznqwvo)]
#[test]
fn a_cut_body_names_the_compare_url() {
    let (out, _) = run_big(Some(COMPARE));
    let last = out.lines().last().unwrap();
    assert!(
        last.ends_with(&format!("; the full list is at {COMPARE}")),
        "{last}"
    );
}

#[test_id(tqya9ay)]
#[test]
fn notes_that_fit_are_unchanged() {
    let dir = testkit::TempDir::new("rn-fit");
    let titles: Vec<String> = ["Add a thing", "Fix a bug", "Docs — tidy"]
        .iter()
        .map(|s| s.to_string())
        .collect();
    let repo = fixture(&dir, &titles);
    let o = notes(&repo, Some(COMPARE));
    assert!(o.status.success());
    assert_eq!(String::from_utf8(o.stdout).unwrap(), GOLDEN);
}

const GOLDEN: &str = r#"# spira-0.1.2

Commit 4cdaab6, 2026-01-02. 3 changes since spira-0.1.1.

## What changed

### Other

- sp-t3 — Docs — tidy
- sp-t2 — Fix a bug (fix)
- sp-t1 — Add a thing

## Upgrade notes

No config key, unit or migration changes.

## Verification

Landed through the batch rounds; commit range `fc409dc..4cdaab6`.
"#;
