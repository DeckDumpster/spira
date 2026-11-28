//! `RealGit` hands what git answered to the error text.

#[macro_use]
extern crate spira_test_id;

use release::git::{Git, RealGit};

#[test_id(tkzuibs)]
#[test]
fn a_broken_repository_is_reported_with_gits_status_and_stderr() {
    let dir = testkit::TempDir::new("git-errors");
    // A gitdir that is not there, so git cannot discover a repository above the fixture.
    std::fs::write(dir.join(".git"), "gitdir: missing\n").unwrap();
    let sha = "0123456789abcdef0123456789abcdef01234567";
    let said = [
        RealGit.resolve(&dir, sha).unwrap_err(),
        RealGit.tree(&dir, sha).unwrap_err(),
        RealGit.is_ancestor(&dir, sha, sha).unwrap_err(),
    ];
    for m in said {
        assert!(m.contains("exit status: 128") && m.contains("fatal: not a git repository"), "{m}");
    }
}
