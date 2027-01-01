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

/// `leave.sh <name> <mode>` leaves a child that never ends by itself and is running once the
/// script goes on; `<name>.pid` holds its pid. Mode `apart` gives the child a session of its own
/// and none of the output; mode `hang` never ends the script either.
pub(crate) const LEAVE: &str = r#"mkfifo "$1.up" "$1.never"
child="echo up > $1.up; read x < $1.never"
if [ "$2" = apart ]; then
    setsid sh -c "$child" left-behind >/dev/null 2>&1 &
else
    sh -c "$child" left-behind &
fi
echo $! > "$1.pid"
read x < "$1.up"
echo "said by $1"
echo "erred by $1" >&2
if [ "$2" = hang ]; then read x < "$1.never"; fi
"#;

/// `work checks` of `rows`, in a repository where `cargo <mode>` runs [`LEAVE`] as `cargo-<mode>`.
fn checks_leaving(d: &testkit::TempDir, rows: &str) -> Output {
    testkit::git(d.path(), &["init", "-q", "-b", "main"]);
    std::fs::create_dir(d.path().join(".spira")).unwrap();
    std::fs::create_dir(d.path().join("tools")).unwrap();
    std::fs::write(d.path().join(".spira/checks.toml"), rows).unwrap();
    std::fs::write(d.path().join("leave.sh"), LEAVE).unwrap();
    testkit::write_exe(
        d.path().join("tools/cargo"),
        "#!/bin/sh\nsh leave.sh \"cargo-$1\" \"$1\" || exit\n[ \"$1\" != build ] || { mkdir -p \"$CARGO_TARGET_DIR/debug\" && cp tool.sh \"$CARGO_TARGET_DIR/debug/tool\"; }\n",
    );
    testkit::write_exe(
        d.path().join("tool.sh"),
        "#!/bin/sh\nsh leave.sh tool held\n",
    );
    testkit::git(d.path(), &["add", "-A"]);
    testkit::git(d.path(), &["commit", "-qm", "base"]);
    let path = std::path::PathBuf::from(format!(
        "{}:{}",
        d.path().join("tools").display(),
        system_paths::SYSTEM_PATH_MIN
    ));
    work(d, &[("PATH", &path), ("HOME", d.path())], &["checks"])
}

/// The child `name` left is gone, and `said` names it as row `row`'s.
fn assert_ended_and_named(d: &testkit::TempDir, said: &str, row: &str, name: &str) {
    let pid = std::fs::read_to_string(d.path().join(format!("{name}.pid"))).unwrap();
    let pid: u32 = pid.trim().parse().unwrap();
    let notice = format!(
        "-- {row}: left a process running, now ended: pid {pid}: sh -c echo up > {name}.up; read x < {name}.never left-behind\n"
    );
    assert!(said.contains(&notice), "{notice}{said}");
    assert!(testkit::gone(pid), "{pid} outlived the checks");
}

/// The `hang` rows never end, so each is cut however loaded the host is; how far it got is not
/// asserted.
#[test_id(tbn4k7r)]
#[test]
fn a_check_ends_with_its_program_and_what_it_left_running_is_ended_and_named() {
    let d = testkit::TempDir::new("work-checks-left");
    let o = checks_leaving(
        &d,
        "[[check]]\nname = \"plain\"\nrun = \"sh leave.sh plain held\"\n\
         [[check]]\nname = \"apart\"\nrun = \"sh leave.sh apart apart\"\n\
         [[check]]\nname = \"unit\"\nrun = \"cargo test\"\n\
         [[check]]\nname = \"built\"\nrun = \"tool\"\nbuild = \"tool\"\n\
         [[check]]\nname = \"cut\"\nrun = \"sh leave.sh cut hang\"\nbudget_ms = 100\n\
         [[check]]\nname = \"later\"\nrun = \"cargo hang\"\nbudget_ms = 100\ndeferred_to = \"round\"\n",
    );
    let said = String::from_utf8_lossy(&o.stdout);
    let err = String::from_utf8_lossy(&o.stderr);
    assert_ne!(o.status.code(), Some(0), "{said}{err}");
    assert!(said.contains("-- cut: FAIL (exit status: 124)"), "{said}");
    assert!(said.contains("-- later: deferred to the round"), "{said}");
    for name in ["cut", "cargo-hang"] {
        // A row cut before it started its child has left no pid.
        if let Ok(pid) = std::fs::read_to_string(d.path().join(format!("{name}.pid"))) {
            assert!(testkit::gone(pid.trim().parse().unwrap()), "{name}: {said}");
        }
    }
    for (row, name) in [
        ("plain", "plain"),
        ("apart", "apart"),
        ("unit", "cargo-test"),
        ("built", "tool"),
    ] {
        assert_ended_and_named(&d, &said, row, name);
        assert!(said.contains(&format!("said by {name}\n")), "{said}");
        assert!(err.contains(&format!("erred by {name}\n")), "{err}");
        assert!(said.contains(&format!("-- {row}: ok\n")), "{said}");
    }
    // The build step's own output is not shown.
    assert_ended_and_named(&d, &said, "built", "cargo-build");
}

/// The row's budget is spent when the script writes to `cut`, so its child, in a session of its own
/// and holding the output, is running by then and out of reach of the kill at the budget.
#[test_id(tw8b3xm)]
#[test]
fn a_row_cut_at_its_budget_has_what_left_its_group_ended_and_named() {
    let d = testkit::TempDir::new("work-checks-budget");
    let fifos = Command::new("mkfifo")
        .args(["cut", "up", "never"])
        .current_dir(d.path())
        .status()
        .unwrap();
    assert!(fifos.success());
    // Open both ways, so neither end waits for the other.
    let cut = std::fs::File::options()
        .read(true)
        .write(true)
        .open(d.path().join("cut"))
        .unwrap();
    let script = "(setsid sh -c 'echo up > up; read x < never' left-behind & echo $! > orphan.pid)
        read x < up
        echo > cut
        read x < never";

    let (out, left) = work::run_row(
        std::path::Path::new("/bin/sh"),
        &["-c".into(), script.into()],
        d.path(),
        std::ffi::OsStr::new(system_paths::SYSTEM_PATH_MIN),
        &[],
        86_400_000,
        Some(cut.into()),
    )
    .unwrap();

    assert!(work::cut_at_budget(out.status.code()), "{:?}", out.status);
    let pid = std::fs::read_to_string(d.path().join("orphan.pid")).unwrap();
    let pid: u32 = pid.trim().parse().unwrap();
    assert_eq!(
        work::left_running("cut", &left),
        format!("-- cut: left a process running, now ended: pid {pid}: sh -c echo up > up; read x < never left-behind\n")
    );
    assert!(testkit::gone(pid), "{pid} outlived the cut");
}

#[test_id(th6w2pf)]
#[test]
fn a_supervised_program_keeps_its_exit_and_what_it_left_running_is_ended_and_named() {
    let d = testkit::TempDir::new("work-checks-supervise");
    std::fs::write(d.path().join("leave.sh"), LEAVE).unwrap();
    let path = std::path::PathBuf::from(system_paths::SYSTEM_PATH_MIN);
    let o = work(
        &d,
        &[("PATH", &path)],
        &[
            "checks",
            "--supervise",
            "boxed",
            "--",
            "sh",
            "-c",
            ". ./leave.sh; exit 7",
            "sh",
            "boxed",
            "apart",
        ],
    );
    let said = String::from_utf8_lossy(&o.stdout);
    assert_eq!(o.status.code(), Some(7), "{said}");
    assert_ended_and_named(&d, &said, "boxed", "boxed");
}

struct KillAtDrop(std::path::PathBuf);

impl Drop for KillAtDrop {
    fn drop(&mut self) {
        if let Ok(pid) = std::fs::read_to_string(&self.0) {
            let _ = Command::new("kill").arg(pid.trim()).status();
        }
    }
}

#[test_id(tk3n8qs)]
#[test]
fn what_no_check_started_is_left_running() {
    let d = testkit::TempDir::new("work-checks-bystander");
    testkit::git(d.path(), &["init", "-q", "-b", "spira/sp-x"]);
    std::fs::create_dir(d.path().join(".spira")).unwrap();
    std::fs::write(
        d.path().join(".spira/checks.toml"),
        "[[check]]\nname = \"fix\"\nrun = \"sh fix.sh --fix\"\n[[check]]\nname = \"left\"\nrun = \"sh leave.sh left held\"\n",
    )
    .unwrap();
    std::fs::write(d.path().join("fix.sh"), "echo fixed > file\n").unwrap();
    std::fs::write(d.path().join("leave.sh"), LEAVE).unwrap();
    std::fs::write(d.path().join("file"), "broken\n").unwrap();
    testkit::git(d.path(), &["add", "-A"]);
    testkit::git(d.path(), &["commit", "-qm", "base"]);
    // What `work`'s own commit of the fix detaches is no check's doing.
    testkit::write_exe(
        d.path().join(".git/hooks/post-commit"),
        "#!/bin/sh\nmkfifo .git/never\nsh -c 'read x < .git/never' >/dev/null 2>&1 &\necho $! > .git/bystander.pid\n",
    );
    // Ends the bystander however this test ends: nothing else would.
    let _bystander = KillAtDrop(d.path().join(".git/bystander.pid"));
    let path = std::path::PathBuf::from(system_paths::SYSTEM_PATH_MIN);
    let env = [
        ("PATH", path.as_path()),
        ("HOME", d.path()),
        ("SPIRA_WORK_BEAD_ID", std::path::Path::new("sp-x")),
        ("GIT_AUTHOR_NAME", std::path::Path::new("t")),
        ("GIT_AUTHOR_EMAIL", std::path::Path::new("t@t")),
        ("GIT_COMMITTER_NAME", std::path::Path::new("t")),
        ("GIT_COMMITTER_EMAIL", std::path::Path::new("t@t")),
    ];
    let o = work(&d, &env, &["checks"]);
    let said = String::from_utf8_lossy(&o.stdout);
    assert_eq!(o.status.code(), Some(0), "{said}");
    let pid = std::fs::read_to_string(d.path().join(".git/bystander.pid")).unwrap();
    assert!(testkit::alive(pid.trim().parse().unwrap()), "{said}");
    assert_ended_and_named(&d, &said, "left", "left");
    assert_eq!(said.matches("left a process running").count(), 1, "{said}");
}

#[test_id(tq2h7vm)]
#[test]
fn nothing_is_committed_for_a_fixing_row_that_a_signal_killed() {
    let d = testkit::TempDir::new("work-checks-killed-fix");
    testkit::git(d.path(), &["init", "-q", "-b", "spira/sp-x"]);
    std::fs::create_dir(d.path().join(".spira")).unwrap();
    std::fs::write(
        d.path().join(".spira/checks.toml"),
        "[[check]]\nname = \"fix\"\nrun = \"sh fix.sh --fix\"\n",
    )
    .unwrap();
    std::fs::write(d.path().join("fix.sh"), "echo half > file\nkill -9 $$\n").unwrap();
    std::fs::write(d.path().join("file"), "broken\n").unwrap();
    testkit::git(d.path(), &["add", "-A"]);
    testkit::git(d.path(), &["commit", "-qm", "base"]);
    let base = testkit::git(d.path(), &["rev-parse", "HEAD"]);
    let path = std::path::PathBuf::from(system_paths::SYSTEM_PATH_MIN);
    let env = [
        ("PATH", path.as_path()),
        ("HOME", d.path()),
        ("SPIRA_WORK_BEAD_ID", std::path::Path::new("sp-x")),
        ("GIT_AUTHOR_NAME", std::path::Path::new("t")),
        ("GIT_AUTHOR_EMAIL", std::path::Path::new("t@t")),
        ("GIT_COMMITTER_NAME", std::path::Path::new("t")),
        ("GIT_COMMITTER_EMAIL", std::path::Path::new("t@t")),
    ];
    let o = work(&d, &env, &["checks"]);
    let said = String::from_utf8_lossy(&o.stdout);
    assert!(said.contains("-- fix: FAIL (exit status: 137)"), "{said}");
    assert_eq!(
        testkit::git(d.path(), &["rev-parse", "HEAD"]),
        base,
        "{said}"
    );
}
