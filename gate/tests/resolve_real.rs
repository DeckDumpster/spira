//! The gate's conflict resolver against a real git: it settles a mechanical conflict into a
//! commit and moves no branch.

#[macro_use]
extern crate spira_test_id;

use gate::ports::{Conflict, World};
use gate::real::Real;
use rebase_stale::merge_into::Outcome;
use std::fs;
use std::path::Path;
use testkit::{git, TempDir};

fn branch_appending(d: &Path, name: &str, line: &str) -> String {
    git(d, &["checkout", "-q", "-b", name, "main"]);
    let mut text = fs::read_to_string(d.join(".gitignore")).unwrap();
    text.push_str(line);
    text.push('\n');
    fs::write(d.join(".gitignore"), text).unwrap();
    git(d, &["add", "-A"]);
    git(d, &["commit", "-q", "-m", name]);
    git(d, &["checkout", "-q", "main"]);
    git(d, &["rev-parse", name])
}

#[test_id(t1un6te)]
#[test]
fn two_branches_appending_to_gitignore_resolve_into_one_commit_holding_both_and_no_ref_moves() {
    let root = TempDir::new("gate-resolve");
    let d = root.path().join("repo");
    fs::create_dir_all(&d).unwrap();
    git(&d, &["init", "-q", "-b", "main"]);
    fs::write(d.join(".gitignore"), "target\n").unwrap();
    git(&d, &["add", "-A"]);
    git(&d, &["commit", "-q", "-m", "base"]);
    let tip = branch_appending(&d, "spira/sp-a", "from-a");
    branch_appending(&d, "other", "from-other");
    git(&d, &["checkout", "-q", "-b", "landed", "main"]);
    git(&d, &["merge", "-q", "--no-ff", "-m", "land other", "other"]);
    git(&d, &["checkout", "-q", "main"]);
    git(&d, &["reset", "-q", "--hard", "landed"]);
    let base = git(&d, &["rev-parse", "main"]);
    let refs_before = git(
        &d,
        &[
            "for-each-ref",
            "--format=%(refname) %(objectname)",
            "refs/heads",
        ],
    );

    let scratch = root.path().join("worktree").join(".gate-resolve-repo-1");
    let target = root.path().join("gate-resolve.target");
    let job = Conflict {
        id: "sp-a",
        branch_tip: &tip,
        base_rev: &base,
        base_label: "main",
        scratch: &scratch,
        target: &target,
    };
    let out = Real::new(root.path().into())
        .resolve_conflict(&d, &job)
        .unwrap();

    let Outcome::Resolved(r) = out else {
        panic!("not resolved: {out:?}")
    };
    let merged = git(&d, &["show", &format!("{}:.gitignore", r.tip)]);
    assert!(
        merged.contains("from-a") && merged.contains("from-other") && merged.contains("target"),
        "{merged}"
    );
    assert_eq!(
        git(&d, &["rev-list", "--parents", "-n1", &r.tip]),
        format!("{} {tip} {base}", r.tip)
    );
    assert_eq!(
        git(
            &d,
            &[
                "for-each-ref",
                "--format=%(refname) %(objectname)",
                "refs/heads"
            ]
        ),
        refs_before
    );
    assert!(!scratch.exists());
}

fn two_edits_of_one_line(root: &Path) -> (std::path::PathBuf, String, String) {
    let d = root.join("repo");
    fs::create_dir_all(&d).unwrap();
    git(&d, &["init", "-q", "-b", "main"]);
    fs::write(d.join("a.txt"), "one\n").unwrap();
    git(&d, &["add", "-A"]);
    git(&d, &["commit", "-q", "-m", "base"]);
    let edit = |name: &str, text: &str| {
        git(&d, &["checkout", "-q", "-b", name, "main"]);
        fs::write(d.join("a.txt"), text).unwrap();
        git(&d, &["commit", "-q", "-am", name]);
        git(&d, &["checkout", "-q", "main"]);
        git(&d, &["rev-parse", name])
    };
    let tip = edit("spira/sp-a", "mine\n");
    let base = edit("landed", "theirs\n");
    (d, tip, base)
}

#[test_id(tbcq4dr)]
#[test]
fn a_conflict_the_rules_cannot_settle_stays_unresolved_with_its_path_and_a_missing_tip_is_an_error()
{
    let root = TempDir::new("gate-resolve-bad");
    let (d, tip, base) = two_edits_of_one_line(root.path());
    let scratch = root.path().join("worktree").join(".gate-resolve-repo-1");
    let target = root.path().join("gate-resolve.target");
    let real = Real::new(root.path().into());
    let job = Conflict {
        id: "sp-a",
        branch_tip: &tip,
        base_rev: &base,
        base_label: "main",
        scratch: &scratch,
        target: &target,
    };
    let Ok(Outcome::Unresolved(files)) = real.resolve_conflict(&d, &job) else {
        panic!("expected Ok(Unresolved)")
    };
    assert!(
        files
            .iter()
            .any(|f| f.path == "a.txt" && !f.quoted.is_empty()),
        "{files:?}"
    );

    let gone = Conflict {
        branch_tip: "0000000000000000000000000000000000000001",
        ..job
    };
    assert!(real.resolve_conflict(&d, &gone).is_err());
}
