//! The call world (`spira_sim::callworld`) plays the scheduler's call pass over the checkout's own
//! runes; `bound-classes` is the shipped walk of the bound-resource scheduler.

use spira_sim::callworld;

fn root() -> std::path::PathBuf {
    spira_config::resolve::locate_home_for_process().unwrap()
}

fn shipped() -> String {
    std::fs::read_to_string(testkit::manifest_dir().join("scenarios/bound-classes.toml"))
        .expect("the shipped scenario")
}

fn play(text: &str) -> (callworld::Script, Vec<callworld::Outcome>) {
    let script = callworld::parse(text).expect("it parses");
    let out = callworld::run(&root(), &script).expect("it runs");
    (script, out)
}

#[test_id(txmavzh)]
#[test]
fn bound_classes_scenario_meets_every_expectation_on_the_shipped_runes() {
    let (script, out) = play(&shipped());
    assert_eq!(callworld::missed(&script, &out), None, "{out:#?}");
}

#[test_id(tjy3ps9)]
#[test]
fn bound_classes_scenario_reads_the_cockpit_bound_at_the_spill() {
    let (_, out) = play(&shipped());
    let spill = out
        .iter()
        .find(|o| o.name.contains("second-mender"))
        .expect("the spill pass");
    assert_eq!(spill.calls, ["mender"]);
    assert_eq!(
        spill
            .sp_bound
            .split_whitespace()
            .take(3)
            .collect::<Vec<_>>(),
        ["build-disk", "9", "7"],
        "{spill:?}"
    );
    assert!(spill.sp_bound.ends_with(" 1"), "over the limit: {spill:?}");
}

/// The control: the same walk on a world where a reactive session is held like a planned one
/// (mender not reactive) must miss, so a pass that spills is what the scenario proves.
#[test_id(t1wlymf)]
#[test]
fn bound_classes_scenario_fails_when_the_reactive_spill_is_gone() {
    let text = format!("{}\n[rune.mender]\nreactive = false\n", shipped());
    let script = callworld::parse(&text).expect("it parses");
    let walked = callworld::run(&root(), &script).map(|out| callworld::missed(&script, &out));
    match walked {
        Err(why) => assert!(why.contains("mender"), "{why}"),
        Ok(Some(why)) => assert!(why.contains("mender") || why.contains("red-round"), "{why}"),
        Ok(None) => panic!("a mender held by build-disk must break the walk"),
    }
}

#[test_id(trsysa7)]
#[test]
fn a_scenario_naming_a_rune_the_home_lacks_is_refused() {
    let text = "driver = \"calls\"\nmax_dwarves = 7\nmax_live = 40\n[[pass]]\nname = \"p\"\nstarts = { nobody = 1 }\nexpect_calls = []\n";
    let script = callworld::parse(text).expect("parses");
    assert!(callworld::run(&root(), &script)
        .unwrap_err()
        .contains("nobody"));
}

fn sim_run(scenario: &std::path::Path) -> std::process::Output {
    std::process::Command::new(testkit::bin_exe("sim"))
        .arg("run")
        .arg(scenario)
        .current_dir(root())
        .output()
        .expect("sim runs")
}

#[test_id(tyaeklr)]
#[test]
fn sim_run_walks_bound_classes_and_fails_on_a_missed_expectation() {
    let ok = sim_run(&testkit::manifest_dir().join("scenarios/bound-classes.toml"));
    assert!(
        ok.status.success(),
        "{}",
        String::from_utf8_lossy(&ok.stderr)
    );
    assert!(
        String::from_utf8_lossy(&ok.stdout).contains("SP_BOUND='build-disk 9 7"),
        "{}",
        String::from_utf8_lossy(&ok.stdout)
    );
    let dir = testkit::TempDir::new("callworld-miss");
    let missed = dir.join("miss.toml");
    std::fs::write(
        &missed,
        shipped().replace(
            "expect_calls = [\"skuld\"]\nexpect_bound = [\"build-disk 1 7 0 0\"]",
            "expect_calls = []",
        ),
    )
    .unwrap();
    let bad = sim_run(&missed);
    assert!(
        !bad.status.success(),
        "{}",
        String::from_utf8_lossy(&bad.stdout)
    );
    assert!(
        String::from_utf8_lossy(&bad.stderr).contains("skuld-called"),
        "{}",
        String::from_utf8_lossy(&bad.stderr)
    );
}

#[test_id(t4ojs6p)]
#[test]
fn sim_run_answers_a_scenario_with_no_known_driver_with_a_usage_error_naming_both() {
    let dir = testkit::TempDir::new("sim-no-driver");
    let scenario = dir.join("none.toml");
    std::fs::write(&scenario, "epoch = 1\n").unwrap();
    let out = sim_run(&scenario);
    let err = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(2), "{err}");
    assert!(
        err.contains("driver = \"loop\"") && err.contains("driver = \"calls\""),
        "{err}"
    );
}
