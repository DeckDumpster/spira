use std::os::unix::net::UnixListener;
use std::process::{Command, Output};

fn work(dir: &testkit::TempDir, env: &[(&str, &std::path::Path)], args: &[&str]) -> Output {
    let mut c = Command::new(testkit::bin_exe("work"));
    c.args(args).current_dir(dir.path()).env_clear();
    for (k, v) in env {
        c.env(k, v);
    }
    c.output().unwrap()
}

#[test_id(t3hemos)]
#[test]
fn a_help_flag_prints_the_entry_and_never_reaches_the_socket() {
    let d = testkit::TempDir::new("work-help");
    let sock = d.path().join("lc.sock");
    let listener = UnixListener::bind(&sock).unwrap();
    listener.set_nonblocking(true).unwrap();
    let o = work(&d, &[("SPIRA_LC_SOCKET", &sock)], &["submit", "--help"]);
    assert_eq!(o.status.code(), Some(0));
    assert!(String::from_utf8_lossy(&o.stdout).starts_with("### work submit"));
    assert_eq!(
        listener.accept().map(|_| ()).map_err(|e| e.kind()),
        Err(std::io::ErrorKind::WouldBlock)
    );
}

#[test_id(tngb234)]
#[test]
fn no_verb_exits_cannot_tell_with_the_usage() {
    let d = testkit::TempDir::new("work-usage");
    let o = work(&d, &[], &[]);
    assert_eq!(o.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&o.stderr).contains("usage: work <verb>"));
}

#[test_id(tkwyil9)]
#[test]
fn checks_list_names_the_testenv_image_fence_of_this_trees_gate_steps() {
    let d = testkit::TempDir::new("work-checks-list");
    let steps = std::fs::read_to_string(testkit::manifest_dir().join("../gate.steps")).unwrap();
    std::fs::write(d.path().join("gate.steps"), steps).unwrap();
    let git = Command::new("git")
        .args(["init", "-q"])
        .current_dir(d.path())
        .status()
        .unwrap();
    assert!(git.success());
    let o = work(&d, &[], &["checks", "--list"]);
    let said = String::from_utf8_lossy(&o.stdout);
    assert_eq!(
        o.status.code(),
        Some(0),
        "{said} {}",
        String::from_utf8_lossy(&o.stderr)
    );
    assert!(said.contains("fence-testenv-image"), "{said}");
}

#[test_id(tc7d2wn)]
#[test]
fn what_a_failed_row_ended_on_is_restated_after_every_other_row() {
    let d = testkit::TempDir::new("work-checks-said");
    testkit::git(d.path(), &["init", "-q", "-b", "main"]);
    std::fs::create_dir(d.path().join(".spira")).unwrap();
    std::fs::write(
        d.path().join(".spira/checks.toml"),
        "[[check]]\nname = \"lint\"\nrun = \"sh lint.sh\"\n[[check]]\nname = \"later\"\nrun = \"seq 2000\"\n",
    )
    .unwrap();
    std::fs::write(
        d.path().join("lint.sh"),
        "echo 'deps-lint: error: cannot read it' >&2\nexit 3\n",
    )
    .unwrap();
    testkit::git(d.path(), &["add", "-A"]);
    testkit::git(d.path(), &["commit", "-qm", "base"]);
    let path = std::path::PathBuf::from(system_paths::SYSTEM_PATH_MIN);
    let o = work(&d, &[("PATH", &path), ("HOME", d.path())], &["checks"]);
    let err = String::from_utf8_lossy(&o.stderr);
    assert_ne!(o.status.code(), Some(0), "{err}");
    assert_eq!(
        err.lines().last(),
        Some("  lint: deps-lint: error: cannot read it"),
        "{err}"
    );
}

#[test_id(t5vr2ha)]
#[test]
fn a_submit_that_changes_the_brief_is_told_to_drop_the_change_and_submit() {
    let d = testkit::TempDir::new("work-brief");
    let repo = d.path().join("spira");
    std::fs::create_dir(&repo).unwrap();
    testkit::git(&repo, &["init", "-q", "-b", "work"]);
    testkit::git(&repo, &["commit", "-q", "--allow-empty", "-m", "base"]);
    testkit::git(&repo, &["update-ref", "refs/remotes/origin/main", "HEAD"]);
    let head = "refs/remotes/origin/HEAD";
    testkit::git(&repo, &["symbolic-ref", head, "refs/remotes/origin/main"]);
    testkit::git(&repo, &["checkout", "-q", "-b", "spira/sp-x"]);
    std::fs::create_dir(repo.join(".spira")).unwrap();
    std::fs::write(repo.join(".spira/product.md"), "## Purpose\nx\n").unwrap();
    testkit::git(&repo, &["add", "-A"]);
    testkit::git(&repo, &["commit", "-qm", "sp-x: the brief"]);
    let toml = spira_config::process::fixture_toml(d.path(), &[]);
    let home = spira_config::process::spira_home();
    let path = std::path::PathBuf::from(std::env::var_os("PATH").unwrap());
    let env = [
        ("PATH", path.as_path()),
        ("SPIRA_HOME", home.as_path()),
        ("SPIRA_TOML", toml.as_path()),
        ("SPIRA_WORK_BEAD_ID", std::path::Path::new("sp-x")),
    ];
    let mut c = Command::new(testkit::bin_exe("work"));
    c.arg("submit").current_dir(&repo).env_clear().envs(env);
    let o = c.output().unwrap();
    let err = String::from_utf8_lossy(&o.stderr);
    assert_eq!(o.status.code(), Some(3), "{err}");
    assert!(
        err.contains("drop the change to `.spira/product.md` from the branch and submit"),
        "{err}"
    );
    assert!(!err.contains("in an ask"), "{err}");
}
