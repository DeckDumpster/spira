// A release tarball is `git archive` of the tree plus the workspace's binaries, so a script a
// unit execs ships only if git tracks it, with the executable bit.

use install::values::{render_file, HostValues};

#[test_id(tigycqe)]
#[test]
fn the_test_daemon_unit_execs_an_executable_the_release_tarball_ships() {
    let root = spira_config::resolve::checkout_root_for_process().unwrap();
    let host = HostValues {
        prod: "rel/spira".into(),
        ..HostValues::default()
    };
    let unit = render_file(&root.join("systemd/spira-test-docker.service"), &host, None).unwrap();
    let program = release::units::exec_start_program(&unit).unwrap();
    let path = program
        .strip_prefix("rel/")
        .filter(|p| p.starts_with("spira/"))
        .unwrap_or_else(|| panic!("{program} is not a script of the release's spira/"));
    let entry = testkit::git(&root, &["ls-files", "--stage", "--", path]);
    assert!(
        entry.starts_with("100755 "),
        "{path} is not a tracked executable: {entry:?}"
    );
}
