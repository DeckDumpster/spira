//! `spira/unit-tests.sh` against a stub cargo: what its own run builds is not taken for a
//! build its record does not name. It spawns the script because the script is what is under
//! test: the order of its clean, its builds and its stamp exists nowhere else.

#[macro_use]
extern crate spira_test_id;
use std::os::unix::fs::PermissionsExt;
use std::process::Command;

#[test_id(tkp9rdl)]
#[test]
fn a_second_run_keeps_the_units_the_first_run_built() {
    two_runs_keep_the_unit(0);
}

#[test_id(tsm9nv9)]
#[test]
fn a_red_run_exits_with_cargo_tests_status_and_still_keeps_its_units() {
    two_runs_keep_the_unit(101);
}

#[test_id(tagsbid)]
#[test]
fn a_second_run_after_the_root_manifest_alone_differs_keeps_the_units() {
    two_runs(
        0,
        false,
        Some("[workspace]\nmembers = [\"a\"]\n# another tree's manifest\n"),
    );
}

/// In the container the script's user can neither create nor remove a file in the checkout's
/// `target/`: it can only rewrite the copy testenv left there.
#[test_id(tsvwqv5)]
#[test]
fn a_run_that_cannot_write_target_still_rewrites_the_copy_testenv_left() {
    two_runs(0, true, None);
}

#[test_id(tex2gv1)]
#[test]
fn a_clean_that_fails_without_a_report_leaves_no_stale_copy() {
    failed_clean("exit 1", None);
}

#[test_id(thddzw4)]
#[test]
fn a_clean_that_fails_after_removing_something_still_leaves_its_report() {
    let report = r#"{"at":"2026-09-29T19:18:40.000000000Z","rc":1,"acts":[]}"#;
    failed_clean(
        &format!("echo '{report}' > \"$CARGO_TARGET_DIR/.target-clean-report.json\"; exit 1"),
        Some(1),
    );
}

/// Both ways the script can meet an old copy: one it can remove, and one it can only rewrite.
fn failed_clean(clean: &str, report_rc: Option<i32>) {
    for mode in [0o755, 0o555] {
        let d = testkit::TempDir::new("unit-tests-script-clean");
        let tree = d.path().join("tree");
        let target = d.path().join("cargo-target");
        for dir in [tree.join("spira"), tree.join("target"), target.clone()] {
            std::fs::create_dir_all(dir).unwrap();
        }
        let home = spira_config::resolve::locate_home_for_process().unwrap();
        std::fs::copy(home.join("unit-tests.sh"), tree.join("spira/unit-tests.sh")).unwrap();
        std::fs::write(tree.join("spira/target-clean.sh"), format!("{clean}\n")).unwrap();
        std::fs::write(tree.join("target/unit-tests.crates"), "crate-a\n").unwrap();
        let copy = tree.join("target/unit-tests.clean.json");
        std::fs::write(
            &copy,
            r#"{"at":"2026-09-29T19:18:40.000000000Z","rc":0,"acts":[]}"#,
        )
        .unwrap();
        assert!(
            spira_config::build_dir::clean_report_at(&copy).is_some(),
            "positive control: the old copy parses"
        );
        let lock = |m| {
            std::fs::set_permissions(tree.join("target"), std::fs::Permissions::from_mode(m))
                .unwrap()
        };
        lock(mode);
        let out = Command::new("bash")
            .arg(tree.join("spira/unit-tests.sh"))
            .env_clear()
            .env("PATH", std::env::var("PATH").unwrap_or_default())
            .env("CARGO_TARGET_DIR", &target)
            .output()
            .expect("unit-tests.sh runs");
        lock(0o755);
        assert_eq!(
            out.status.code(),
            Some(2),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert_eq!(
            spira_config::build_dir::clean_report_at(&copy).map(|r| r.rc),
            report_rc,
            "target mode {mode:o}"
        );
    }
}

#[test_id(txl9uww)]
#[test]
fn a_run_whose_build_step_fails_records_no_build_seconds() {
    let f = fixture("unit-tests-script-red-build", "false\n");
    let out = f.run(&f.d.path().join("cargo-target"));
    assert_eq!(
        out.status.code(),
        Some(1),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(!f
        .d
        .path()
        .join("cargo-target/debug/.lease-first-build-secs")
        .exists());
}

/// A cap's cut stops the script while its tests run, so nothing after them executes.
#[test_id(t8y84nu)]
#[test]
fn a_run_killed_in_its_test_step_keeps_the_units_its_build_step_built() {
    a_cut_run_keeps_what_its_build_step_built("", "true", "kill -KILL $PPID $$", None);
}

#[test_id(tr94dx8)]
#[test]
fn a_run_whose_build_step_fails_keeps_the_units_it_did_build() {
    a_cut_run_keeps_what_its_build_step_built("", "exit 101", "exit 0", Some(1));
}

#[test_id(tx9pyms)]
#[test]
fn a_run_whose_bins_step_fails_keeps_the_units_it_did_build() {
    a_cut_run_keeps_what_its_build_step_built("crate-a\n", "exit 101", "exit 0", Some(1));
}

/// The first compile step builds a unit, then does `build_then`; the test step does `test_step`.
/// With `bins` naming a crate that first step is the `--bins` build.
fn a_cut_run_keeps_what_its_build_step_built(
    bins: &str,
    build_then: &str,
    test_step: &str,
    status: Option<i32>,
) {
    let f = fixture("unit-tests-script-cut", "cargo\ncompile\n");
    std::fs::write(f.tree.join("target/unit-tests.bins"), bins).unwrap();
    let target = f.d.path().join("cargo-target");
    let unit = target.join("debug/.fingerprint/crate-a-0123456789abcdef");
    testkit::write_exe(
        f.d.path().join("bin/cargo"),
        &format!(
            "#!/bin/sh\n[ \"$1\" = test ] && {{ {test_step}; }}\ncase $1 in build|compile) ;; *) exit 0 ;; esac\n\
             [ -d {0} ] || {{ mkdir -p {0} && touch {0}/invoked.timestamp; }}\n{build_then}\n",
            unit.display()
        ),
    );
    let run = || f.run_expecting(&target, status);
    run();
    assert!(unit.exists(), "the stub built a unit");
    std::fs::write(unit.join("marker"), "first run").unwrap();
    let said = run();
    let report =
        spira_config::build_dir::clean_report_at(&f.tree.join("target/unit-tests.clean.json"))
            .expect("the copy parses");
    assert_eq!(report.acts, [], "{said}");
    assert!(
        unit.join("marker").exists(),
        "the second run keeps the unit: {said}"
    );
}

#[test_id(tm4w2qt)]
#[test]
fn the_built_marker_is_written_after_every_compile_step_and_before_the_tests() {
    let f = fixture("unit-tests-script-built", "cargo\ncompile\n");
    let marker = f.tree.join("target/unit-tests.built");
    let seen = f.d.path().join("seen");
    drop(testenv::unit::hold_until_built(&f.tree, std::time::Duration::from_secs(600)).unwrap());
    std::fs::write(f.tree.join("target/unit-tests.bins"), "crate-a\n").unwrap();
    testkit::write_exe(
        f.d.path().join("bin/cargo"),
        &format!(
            "#!/bin/sh\nif [ -s {} ]; then s=built; else s=compiling; fi\necho \"$1 $s\" >> {}\n",
            marker.display(),
            seen.display()
        ),
    );
    f.run_expecting(&f.d.path().join("cargo-target"), Some(0));
    assert_eq!(
        std::fs::read_to_string(seen).unwrap(),
        "clean compiling\nbuild compiling\ncompile compiling\ntest built\n"
    );
}

/// A tree's own target whose `debug/` links into a leased folder.
#[test_id(tvlus2z)]
#[test]
fn a_run_through_a_linked_debug_directory_records_the_seconds_in_the_leased_one() {
    let f = fixture("unit-tests-script-linked", "true\n");
    let leased = f.d.path().join("lease/debug");
    std::fs::create_dir_all(&leased).unwrap();
    std::os::unix::fs::symlink(&leased, f.tree.join("target/debug")).unwrap();
    let out = f.run(&f.tree.join("target"));
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(f
        .d
        .path()
        .join("lease/debug/.lease-first-build-secs")
        .is_file());
}

fn two_runs_keep_the_unit(test_exit: i32) {
    two_runs(test_exit, false, None);
}

struct Fixture {
    d: testkit::TempDir,
    tree: std::path::PathBuf,
}

/// A one-crate tree holding the scripts under test, with `build` as its build step.
fn fixture(name: &str, build: &str) -> Fixture {
    let d = testkit::TempDir::new(name);
    let tree = d.path().join("tree");
    std::fs::create_dir_all(tree.join("a/src")).unwrap();
    std::fs::create_dir_all(tree.join("target")).unwrap();
    for (f, body) in [
        ("Cargo.toml", "[workspace]\nmembers = [\"a\"]\n"),
        ("Cargo.lock", "# lock\n"),
        ("a/Cargo.toml", "[package]\nname = \"crate-a\"\n"),
        ("a/src/lib.rs", "pub fn f() {}\n"),
        ("target/unit-tests.crates", "crate-a\n"),
        ("target/unit-tests.bins", ""),
        ("target/unit-tests.build", build),
    ] {
        std::fs::write(tree.join(f), body).unwrap();
    }
    // The script takes the tree to be its own parent's parent.
    let home = spira_config::resolve::locate_home_for_process().unwrap();
    std::fs::create_dir_all(tree.join("spira")).unwrap();
    for script in ["unit-tests.sh", "target-clean.sh"] {
        std::fs::copy(home.join(script), tree.join("spira").join(script)).unwrap();
    }
    // The sandbox entry needs bwrap; this stand-in only runs what follows `--around`.
    std::fs::create_dir_all(tree.join("tools/test-sandbox")).unwrap();
    testkit::write_exe(
        tree.join("tools/test-sandbox/runner"),
        "#!/bin/sh\nshift\nexec \"$@\"\n",
    );
    std::fs::create_dir_all(d.path().join("bin")).unwrap();
    testkit::write_exe(d.path().join("bin/cargo"), "#!/bin/sh\nexit 0\n");
    Fixture { d, tree }
}

impl Fixture {
    fn run(&self, target: &std::path::Path) -> std::process::Output {
        let path = format!(
            "{}:{}",
            self.d.path().join("bin").display(),
            std::env::var("PATH").unwrap_or_default()
        );
        Command::new("bash")
            .arg(self.tree.join("spira/unit-tests.sh"))
            .env_clear()
            .env("PATH", path)
            .env("CARGO_TARGET_DIR", target)
            .output()
            .expect("unit-tests.sh runs")
    }

    /// Runs the script, requires `status` (`None` when a signal ended it) and returns what it said.
    fn run_expecting(&self, target: &std::path::Path, status: Option<i32>) -> String {
        let out = self.run(target);
        let said = String::from_utf8_lossy(&out.stdout).to_string()
            + &String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), status, "{said}");
        said
    }
}

fn two_runs(test_exit: i32, locked_target: bool, root_manifest_between: Option<&str>) {
    let f = fixture("unit-tests-script", "true\n");
    let (d, tree) = (&f.d, &f.tree);
    let copy = tree.join("target/unit-tests.clean.json");
    let lock = |mode| {
        std::fs::set_permissions(tree.join("target"), std::fs::Permissions::from_mode(mode))
            .unwrap()
    };
    if locked_target {
        // No built marker: a testenv that leaves none must still get its tests run.
        testenv::unit::prepare_clean_report(tree).unwrap();
        assert_eq!(
            std::fs::metadata(&copy).unwrap().permissions().mode() & 0o777,
            0o666,
            "another uid can rewrite it"
        );
        lock(0o555);
    }
    let report = || spira_config::build_dir::clean_report_at(&copy);
    let target = d.path().join("cargo-target");
    let unit = target.join("debug/.fingerprint/crate-a-0123456789abcdef");
    testkit::write_exe(
        d.path().join("bin/cargo"),
        &format!(
            "#!/bin/sh\n[ \"$1\" = test ] || exit 0\nmkdir -p {0} && touch {0}/invoked.timestamp\nexit {test_exit}\n",
            unit.display()
        ),
    );
    let run = || f.run_expecting(&target, Some(test_exit));
    run();
    let noted = target.join("debug/.lease-first-build-secs");
    let secs = std::fs::read_to_string(&noted).expect("the first run records its build's seconds");
    assert!(secs.trim().parse::<u64>().is_ok(), "{secs:?}");
    std::fs::write(&noted, "999\n").unwrap();
    assert!(unit.exists(), "the stub built a unit");
    assert!(copy.exists(), "the run leaves a copy of its clean's report");
    let first = report().expect("the copy parses");
    let acts: Vec<(&str, &str)> = first
        .acts
        .iter()
        .map(|a| (a.branch.as_str(), a.cause.as_str()))
        .collect();
    assert_eq!(acts, [("whole-workspace", "missing-record")]);
    // The stub's `test` would recreate a dropped unit, so the message and a marker tell.
    std::fs::write(unit.join("marker"), "first run").unwrap();
    if let Some(manifest) = root_manifest_between {
        std::fs::write(tree.join("Cargo.toml"), manifest).unwrap();
    }
    let said = run();
    assert_eq!(
        std::fs::read_to_string(&noted).unwrap(),
        "999\n",
        "the first build wins"
    );
    assert!(
        unit.join("marker").exists(),
        "the second run keeps the unit: {said}"
    );
    assert!(!said.contains("built since"), "{said}");
    assert_eq!(report().expect("the second copy parses").acts, [], "{said}");
    if locked_target {
        lock(0o755);
    }
}

#[test_id(tipvih1)]
#[test]
fn a_whole_workspace_clean_drops_the_members_units_in_a_build_directory_nested_in_the_target() {
    let f = fixture("unit-tests-script-nested", "true\n");
    let target = f.d.path().join("cargo-target");
    let nested = target.join("spawn-tally/debug/.fingerprint");
    for unit in ["crate-a-0123456789abcdef", "serde-0123456789abcdef"] {
        std::fs::create_dir_all(nested.join(unit)).unwrap();
    }
    let said = f.run_expecting(&target, Some(0));
    assert!(!nested.join("crate-a-0123456789abcdef").exists(), "{said}");
    assert!(nested.join("serde-0123456789abcdef").exists(), "{said}");
    let copy = f.tree.join("target/unit-tests.clean.json");
    let report = spira_config::build_dir::clean_report_at(&copy).expect("the copy parses");
    assert!(
        report.acts.iter().any(|a| a.branch == "nested-units"),
        "{said}"
    );
}

/// A sandboxed run as testenv prepares it, then what its test step ran: each `cargo` call, and
/// the argv words of every process between that call and this test.
fn sandboxed_run(nextest: &str) -> (Option<i32>, Vec<String>, Vec<String>) {
    let f = fixture("unit-tests-script-sandbox", "cargo\ncompile\n");
    let (calls, above) = (f.d.path().join("calls"), f.d.path().join("above"));
    testkit::write_exe(
        f.d.path().join("bin/cargo"),
        &format!(
            "#!/bin/sh\necho \"$*\" >> {calls}\ncase $1 in test|nextest) ;; *) exit 0 ;; esac\n\
             p=$$\nwhile [ $p -ne {me} ] && [ $p -gt 1 ]; do\n\
             tr '\\0' '\\n' < /proc/$p/cmdline >> {above}\n\
             p=$(sed -n 's/^PPid:\\t//p' /proc/$p/status)\ndone\n{nextest}\n",
            calls = calls.display(),
            above = above.display(),
            me = std::process::id(),
        ),
    );
    std::fs::write(f.tree.join("target/unit-tests.filter"), "::tfilter\n").unwrap();
    std::fs::write(f.tree.join("target/unit-tests.skip"), "needs_a_system\n").unwrap();
    std::fs::write(f.tree.join("target/unit-tests.deny"), "::tdenied\n").unwrap();
    let meta = serde_json::json!({
        "workspace_root": f.tree,
        "workspace_members": ["a"],
        "packages": [{"id": "a", "name": "crate-a", "manifest_path": f.tree.join("a/Cargo.toml"),
            "targets": [{"kind": ["lib"], "name": "a"}, {"kind": ["test"], "name": "it"}]}],
    });
    testenv::unit::write_sandbox_run(&f.tree, &meta.to_string(), (7, 3), (11, 4), 5).unwrap();
    let out = f.run(&f.d.path().join("cargo-target"));
    let lines = |p: &std::path::Path| -> Vec<String> {
        std::fs::read_to_string(p)
            .unwrap_or_default()
            .lines()
            .map(str::to_string)
            .collect()
    };
    (out.status.code(), lines(&calls), lines(&above))
}

/// Mosquitto not found, no harness home, a store view that never arrives and another test's
/// config values were all one cause: libtest runs a binary's tests in one process, where one
/// test's environment edits are every later test's.
#[test_id(ttzyv09)]
#[test]
fn a_sandboxed_run_gives_each_test_its_own_process_under_the_rounds_nextest_run() {
    let (rc, calls, _) = sandboxed_run("exit 0");
    assert_eq!(rc, Some(0), "{calls:?}");
    assert!(
        !calls.iter().any(|c| c.starts_with("test ")),
        "libtest ran the tests: {calls:?}"
    );
    let tiers: Vec<&String> = calls
        .iter()
        .filter(|c| c.starts_with("nextest run "))
        .collect();
    assert_eq!(tiers.len(), 2, "{calls:?}");
    for (tier, kind) in tiers.iter().zip(["--lib --bins", "--test *"]) {
        let round = format!(
            "--config-file {} --no-fail-fast --features integration",
            gate::compose::NEXTEST_CONFIG
        );
        assert!(tier.contains(&round) && tier.contains(kind), "{tier}");
        assert!(
            tier.ends_with(
                "--no-tests=pass --test-threads=5 -- ::tfilter --skip needs_a_system --skip ::tdenied"
            ),
            "the selection is the script's: {tier}"
        );
    }
    let wrapper = spira_config::unit_tier::wrapper_build_words(None);
    assert!(calls.contains(&wrapper), "{calls:?}");
}

/// A reap-log line names the script that reached it, read from the process's ancestors; the
/// round runs no test below a script.
#[test_id(t1kzkv8)]
#[test]
fn no_test_of_a_sandboxed_run_has_the_unit_script_for_an_ancestor() {
    let (_, _, above) = sandboxed_run("exit 0");
    assert!(
        above.iter().any(|w| w == "nextest" || w == "test"),
        "positive control: the walk read the test step's processes: {above:?}"
    );
    let scripts: Vec<&String> = above
        .iter()
        .filter(|w| w.ends_with("unit-tests.sh"))
        .collect();
    assert!(scripts.is_empty(), "{scripts:?}");
}

#[test_id(ttquijg)]
#[test]
fn a_sandboxed_run_exits_with_its_red_tiers_status() {
    let (rc, calls, _) = sandboxed_run("case \"$*\" in *'--test *'*) exit 100 ;; esac");
    assert_eq!(rc, Some(100), "{calls:?}");
}

#[test_id(tb9y1h3)]
#[test]
fn a_sandbox_without_nextest_is_no_verdict_and_runs_no_test() {
    let (rc, calls, _) = sandboxed_run("[ \"$2\" = --version ] && exit 101");
    assert_eq!(rc, Some(gate::compose::NO_NEXTEST_RC), "{calls:?}");
    assert!(
        !calls.iter().any(|c| c.starts_with("nextest run ")),
        "{calls:?}"
    );
}
