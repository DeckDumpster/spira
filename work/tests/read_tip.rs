#[macro_use]
extern crate spira_test_id;

#[test_id(ttwvl25)]
#[test]
fn submit_records_the_bead_branch_tip_when_read_from_a_checkout_of_another_branch() {
    let d = testkit::TempDir::new("read-tip");
    let git = |args: &[&str]| testkit::git(d.path(), args).trim().to_string();
    git(&["init", "-q", "-b", "main"]);
    git(&["commit", "-q", "--allow-empty", "-m", "base"]);
    git(&["checkout", "-q", "-b", "spira/sp-tip1"]);
    git(&["commit", "-q", "--allow-empty", "-m", "the work"]);
    let branch = git(&["rev-parse", "HEAD"]);
    git(&["checkout", "-q", "main"]);
    let head = git(&["rev-parse", "HEAD"]);
    assert_ne!(branch, head);

    assert_eq!(
        work::read_tip("sp-tip1", d.path()),
        Some(branch),
        "HEAD of this checkout is main at {head}"
    );
}
