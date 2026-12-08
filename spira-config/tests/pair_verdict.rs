//! `rebase_check::pair` against real git: the verdict two waiting tips make of each other.

#[macro_use]
extern crate spira_test_id;
use std::path::Path;

use spira_config::rebase_check::{pair, Pair};

fn lines(from: u32, to: u32, edit: &[(u32, &str)]) -> String {
    (from..=to)
        .map(|i| {
            edit.iter()
                .find(|(n, _)| *n == i)
                .map_or(format!("line {i}\n"), |(_, t)| format!("{t}\n"))
        })
        .collect()
}

fn write(d: &Path, files: &[(&str, String)]) {
    for (p, t) in files {
        std::fs::write(d.join(p), t).unwrap();
    }
}

fn commit(d: &Path, msg: &str) -> String {
    testkit::git(d, &["add", "-A"]);
    testkit::git(d, &["commit", "-q", "-m", msg]);
    testkit::git(d, &["rev-parse", "HEAD"])
}

fn fixture(tag: &str) -> (testkit::TempDir, String) {
    let t = testkit::TempDir::new(tag);
    testkit::git(t.path(), &["init", "-q", "-b", "main"]);
    write(
        t.path(),
        &[("f", lines(1, 30, &[])), ("g", lines(1, 30, &[]))],
    );
    let base = commit(t.path(), "base");
    (t, base)
}

fn branch(d: &Path, name: &str, from: &str, files: &[(&str, String)]) -> String {
    testkit::git(d, &["checkout", "-q", "-b", name, from]);
    write(d, files);
    let tip = commit(d, name);
    testkit::git(d, &["checkout", "-q", "main"]);
    tip
}

fn verdict(d: &Path, base: &str, a: &str, b: &str) -> Pair {
    let git = |args: &[&str]| {
        #[allow(
            clippy::disallowed_methods,
            reason = "test scaffolding: no scheduler task starts it"
        )]
        let o = std::process::Command::new("git")
            .arg("-C")
            .arg(d)
            .args(args)
            .output()
            .unwrap();
        let mut out = String::from_utf8_lossy(&o.stdout).to_string();
        if o.status.code() != Some(0) && o.status.code() != Some(1) {
            out.push_str(&String::from_utf8_lossy(&o.stderr));
        }
        (o.status.code().unwrap_or(-1), out)
    };
    pair(&git, base, a, b)
}

#[test_id(t5bdrrr)]
#[test]
fn two_branches_that_change_the_same_line_differently_conflict_on_that_file() {
    let (t, base) = fixture("pair-conflict");
    let a = branch(
        t.path(),
        "a",
        "main",
        &[("f", lines(1, 30, &[(5, "from a")]))],
    );
    let b = branch(
        t.path(),
        "b",
        "main",
        &[("f", lines(1, 30, &[(5, "from b")]))],
    );
    assert_eq!(
        verdict(t.path(), &base, &a, &b),
        Pair::Conflict {
            paths: vec!["f".into()]
        }
    );
}

#[test_id(tz7bbjv)]
#[test]
fn two_branches_that_change_different_files_are_disjoint() {
    let (t, base) = fixture("pair-disjoint");
    let a = branch(
        t.path(),
        "a",
        "main",
        &[("f", lines(1, 30, &[(5, "from a")]))],
    );
    let b = branch(
        t.path(),
        "b",
        "main",
        &[("g", lines(1, 30, &[(5, "from b")]))],
    );
    assert_eq!(verdict(t.path(), &base, &a, &b), Pair::Disjoint);
}

#[test_id(tinh1oq)]
#[test]
fn two_branches_that_change_different_lines_of_one_file_merge() {
    let (t, base) = fixture("pair-merge");
    let a = branch(
        t.path(),
        "a",
        "main",
        &[("f", lines(1, 30, &[(2, "from a")]))],
    );
    let b = branch(
        t.path(),
        "b",
        "main",
        &[("f", lines(1, 30, &[(28, "from b")]))],
    );
    assert_eq!(verdict(t.path(), &base, &a, &b), Pair::Merge);
}

#[test_id(t7v0xln)]
#[test]
fn a_branch_built_on_another_branchs_tip_is_contained_by_it() {
    let (t, base) = fixture("pair-contains");
    let a = branch(
        t.path(),
        "a",
        "main",
        &[("f", lines(1, 30, &[(2, "from a")]))],
    );
    let b = branch(
        t.path(),
        "b",
        "a",
        &[("f", lines(1, 30, &[(2, "from a"), (20, "from b")]))],
    );
    assert_eq!(
        verdict(t.path(), &base, &a, &b),
        Pair::Contains {
            outer: b.clone(),
            inner: a.clone()
        }
    );
    assert_eq!(
        verdict(t.path(), &base, &b, &a),
        Pair::Contains { outer: b, inner: a }
    );
}

#[test_id(tgundcx)]
#[test]
fn a_conflict_with_the_landing_ref_alone_is_never_a_pair_conflict() {
    let (t, _) = fixture("pair-landing");
    let a = branch(
        t.path(),
        "a",
        "main",
        &[("f", lines(1, 30, &[(5, "from a")]))],
    );
    write(t.path(), &[("f", lines(1, 30, &[(5, "landed")]))]);
    let base = commit(t.path(), "landed");
    let clean = branch(
        t.path(),
        "clean",
        "main",
        &[("f", lines(1, 30, &[(5, "landed"), (28, "tail")]))],
    );
    let other = branch(
        t.path(),
        "other",
        "main",
        &[("g", lines(1, 30, &[(5, "from other")]))],
    );
    assert_eq!(verdict(t.path(), &base, &a, &other), Pair::Disjoint);
    assert_eq!(verdict(t.path(), &base, &a, &clean), Pair::Merge);
    assert_eq!(verdict(t.path(), &base, &clean, &a), Pair::Merge);
}

#[test_id(tsbp0u2)]
#[test]
fn a_git_failure_is_unknown_never_a_merge() {
    let (t, base) = fixture("pair-unknown");
    let a = branch(
        t.path(),
        "a",
        "main",
        &[("f", lines(1, 30, &[(5, "from a")]))],
    );
    assert!(matches!(
        verdict(
            t.path(),
            &base,
            &a,
            "0000000000000000000000000000000000000001"
        ),
        Pair::Unknown(_)
    ));
}
