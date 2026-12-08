#[macro_use]
extern crate spira_test_id;

/// A repository with `main`, the bead's branch carrying `own.txt`, and a sibling tip carrying `sib.txt`
/// (or a conflicting `own.txt`); the checkout is left on the bead's branch.
fn repo(conflicting: bool) -> (testkit::TempDir, String) {
    let d = testkit::TempDir::new("stack-merge");
    let git = |args: &[&str]| testkit::git(d.path(), args).trim().to_string();
    git(&["init", "-q", "-b", "main"]);
    git(&["commit", "-q", "--allow-empty", "-m", "base"]);
    git(&["checkout", "-q", "-b", "spira/sp-sib1"]);
    let (file, body) = if conflicting {
        ("own.txt", "theirs\n")
    } else {
        ("sib.txt", "sibling\n")
    };
    std::fs::write(d.join(file), body).unwrap();
    git(&["add", "."]);
    git(&["commit", "-q", "-m", "sp-sib1: the sibling"]);
    let tip = git(&["rev-parse", "HEAD"]);
    git(&["checkout", "-q", "main"]);
    git(&["checkout", "-q", "-b", "spira/sp-own1"]);
    std::fs::write(d.join("own.txt"), "mine\n").unwrap();
    git(&["add", "."]);
    git(&["commit", "-q", "-m", "sp-own1: my work"]);
    (d, tip)
}

#[test_id(tnbcejm)]
#[test]
fn a_siblings_tip_is_merged_into_the_beads_own_branch_and_nothing_else_moves() {
    let (d, tip) = repo(false);
    let git = |args: &[&str]| testkit::git(d.path(), args).trim().to_string();
    let sibling_before = git(&["rev-parse", "spira/sp-sib1"]);
    work::merge_sibling_tip("sp-own1", "sp-sib1", &tip, d.path()).unwrap();
    assert_eq!(
        git(&["merge-base", "--is-ancestor", &tip, "spira/sp-own1"]),
        ""
    );
    assert!(git(&["log", "-1", "--format=%s", "spira/sp-own1"])
        .starts_with("sp-own1: stack on sp-sib1"));
    assert_eq!(git(&["rev-parse", "spira/sp-sib1"]), sibling_before);
    work::merge_sibling_tip("sp-own1", "sp-sib1", &tip, d.path())
        .expect("merging a tip already held is a no-op");
}

#[test_id(t11q07q)]
#[test]
fn a_tip_that_conflicts_is_refused_and_the_tree_is_left_as_it_was() {
    let (d, tip) = repo(true);
    let git = |args: &[&str]| testkit::git(d.path(), args).trim().to_string();
    let before = git(&["rev-parse", "HEAD"]);
    let err = work::merge_sibling_tip("sp-own1", "sp-sib1", &tip, d.path()).unwrap_err();
    assert!(
        err.contains("does not merge") && err.contains("aborted"),
        "{err}"
    );
    assert_eq!(
        (git(&["rev-parse", "HEAD"]), git(&["status", "--porcelain"])),
        (before, String::new())
    );
}

#[test_id(tnzz2i2)]
#[test]
fn a_checkout_of_another_branch_is_never_merged_into() {
    let (d, tip) = repo(false);
    let git = |args: &[&str]| testkit::git(d.path(), args).trim().to_string();
    git(&["checkout", "-q", "main"]);
    let before = git(&["rev-parse", "main"]);
    let err = work::merge_sibling_tip("sp-own1", "sp-sib1", &tip, d.path()).unwrap_err();
    assert!(err.contains("not spira/sp-own1"), "{err}");
    assert_eq!(git(&["rev-parse", "main"]), before);
}
