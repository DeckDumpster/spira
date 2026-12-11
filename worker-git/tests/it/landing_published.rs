// The landing observe's read of the head the remote holds for a branch, against a real
// repository and a bare remote.

use worker_git::landing::published_head;

#[test_id(t5pub04)]
#[test]
fn a_branch_ahead_of_its_remote_reads_the_remote_head_and_the_tip_once_pushed() {
    let root = testkit::TempDir::new("git-landing-published");
    let remote = root.path().join("remote.git");
    let work = root.path().join("work");
    testkit::git(
        root.path(),
        &["init", "-q", "--bare", "-b", "main", "remote.git"],
    );
    testkit::git(
        root.path(),
        &["clone", "-q", &remote.to_string_lossy(), "work"],
    );
    let commit = |file: &str| {
        std::fs::write(work.join(file), file).unwrap();
        testkit::git(&work, &["add", file]);
        testkit::git(&work, &["commit", "-q", "-m", file]);
        testkit::git(&work, &["rev-parse", "HEAD"])
    };
    testkit::git(&work, &["checkout", "-q", "-b", "spira/sp-x"]);
    let first = commit("a");
    testkit::git(&work, &["push", "-q", "origin", "spira/sp-x"]);
    let path = work.to_string_lossy().to_string();
    let read = || published_head(&path, "origin/main", "spira/sp-x");

    let tip = commit("b");
    assert_eq!(read(), Some(first));
    testkit::git(&work, &["push", "-q", "origin", "spira/sp-x"]);
    assert_eq!(read(), Some(tip));
    assert_eq!(published_head(&path, "origin/main", "spira/none"), None);
    assert_eq!(published_head(&path, "nowhere/main", "spira/sp-x"), None);
}
