//! The box drill's refused line, over what the built `work checks` prints.

use std::process::Command;

#[test_id(tdr9x3m)]
#[test]
fn a_refused_checks_line_names_the_rule_that_could_not_run_however_much_follows_it() {
    let t = testkit::TempDir::new("drill-checks");
    testkit::git(t.path(), &["init", "-q", "-b", "main"]);
    let write = |file: &str, text: &str| {
        std::fs::create_dir_all(t.join(file).parent().unwrap()).unwrap();
        std::fs::write(t.join(file), text).unwrap();
    };
    write(
        ".spira/checks.toml",
        "[[check]]\nname = \"spira-lint\"\nrun = \"sh lint.sh\"\n[[check]]\nname = \"later\"\nrun = \"seq 2000\"\n",
    );
    write(
        "lint.sh",
        "echo 'deps-lint: error: cannot read it' >&2\nexit 3\n",
    );
    testkit::git(t.path(), &["add", "-A"]);
    testkit::git(t.path(), &["commit", "-qm", "base"]);
    let out = Command::new(testkit::bin_exe("work"))
        .arg("checks")
        .current_dir(t.path())
        .env_clear()
        .env("PATH", system_paths::SYSTEM_PATH_MIN)
        .env("HOME", t.path())
        .output()
        .unwrap();

    let said = [out.stdout, out.stderr].concat();
    let log = format!(
        "@@box-drill begin checks\n{}@@box-drill end checks 3\n",
        String::from_utf8_lossy(&said)
    );
    let lines = dwarf::drill::report(&log, "rc=1");
    let (_, why) = lines.iter().find(|(n, _)| *n == "checks").unwrap();
    let why = why.as_deref().unwrap();
    assert!(why.contains("deps-lint: error: cannot read it"), "{why}");
}
