//! The simulation's one test program. Its tests are the scenario files under `scenarios/` that
//! carry an `id`, listed when it starts; a scenario names a `driver` that `sim run` plays, or a
//! `check` below. The playing tests run the built `sim`; `storecheck` calls the crates in process.

use std::path::Path;
use std::process::{Command, Output};

use testkit::scenarios::{run_program, Plays, Scenario};

#[path = "support/failures.rs"]
mod failures;
#[path = "support/storecheck.rs"]
mod storecheck;

type Check = fn() -> Result<(), String>;

const CHECKS: &[(&str, Check)] = &[
    (
        "every_failure_can_be_asked_for_at_an_exact_moment",
        failures::every_failure_can_be_asked_for_at_an_exact_moment,
    ),
    (
        "a_failure_at_a_moment_that_once_broke_a_promise_keeps_it",
        failures::a_failure_at_a_moment_that_once_broke_a_promise_keeps_it,
    ),
    (
        "seeded_runs_meet_every_failure_and_keep_every_promise_but_those_found",
        failures::seeded_runs_meet_every_failure_and_keep_every_promise_but_those_found,
    ),
    (
        "the_same_seed_played_twice_gives_the_same_run",
        failures::the_same_seed_played_twice_gives_the_same_run,
    ),
    (
        "every_store_read_model_answers_as_the_control_store_does",
        storecheck::every_store_read_model_answers_as_the_control_store_does,
    ),
    (
        "a_loop_run_that_misses_its_goal_exits_1_and_keeps_its_run_directory",
        a_loop_run_that_misses_its_goal_exits_1_and_keeps_its_run_directory,
    ),
    (
        "ten_wanderers_keep_what_spira_promises_over_several_seeds",
        ten_wanderers_keep_what_spira_promises_over_several_seeds,
    ),
    (
        "a_session_of_another_class_than_the_scenario_names_misses_it",
        a_session_of_another_class_than_the_scenario_names_misses_it,
    ),
    (
        "every_class_is_run_by_a_scenario_that_names_it",
        every_class_is_run_by_a_scenario_that_names_it,
    ),
    (
        "a_scenario_sim_run_fails_is_a_failed_test_of_the_program",
        a_scenario_sim_run_fails_is_a_failed_test_of_the_program,
    ),
];

/// What a passing loop scenario never prints: a task's facts unfetched, or a registry looked up
/// in the process's configuration.
const UNWANTED: &[&str] = &["has no source of facts", "SPIRA_TOML is not set"];

const MISSED_GOAL: &str =
    "driver = \"loop\"\nuntil = 60000\ngoal = \"sp-idle:LANDED\"\n[[bead]]\nid = \"sp-idle\"\n";

fn sim_run(scenario: &Path, tmp: &Path) -> Output {
    let home = testkit::manifest_dir().join("..");
    Command::new(testkit::bin_exe("sim"))
        .env_clear()
        .env("CARGO_MANIFEST_DIR", testkit::manifest_dir())
        .env("SPIRA_HOME", home)
        .env("TMPDIR", tmp)
        .arg("run")
        .arg(scenario)
        .output()
        .expect("sim starts")
}

fn play(s: &Scenario) -> Result<(), String> {
    match &s.plays {
        Plays::Check(name) => match CHECKS.iter().find(|(n, _)| n == name) {
            Some((_, check)) => check(),
            None => Err(format!("no check named {name} is compiled in")),
        },
        Plays::Driver(_) => {
            let tmp = testkit::TempDir::new("sim-scenario");
            let out = sim_run(&s.path, tmp.path());
            let said = format!(
                "{}{}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            );
            if !out.status.success() {
                return Err(String::from_utf8_lossy(&out.stderr).into_owned());
            }
            match UNWANTED.iter().find(|u| said.contains(*u)) {
                Some(u) => Err(format!("a passing run printed {u:?}:\n{said}")),
                None => Ok(()),
            }
        }
    }
}

fn a_loop_run_that_misses_its_goal_exits_1_and_keeps_its_run_directory() -> Result<(), String> {
    let tmp = testkit::TempDir::new("sim-missed-goal");
    let file = tmp.path().join("missed.toml");
    std::fs::write(&file, MISSED_GOAL).map_err(|e| e.to_string())?;
    let out = sim_run(&file, tmp.path());
    let said = String::from_utf8_lossy(&out.stderr);
    if out.status.code() != Some(1) {
        return Err(format!("exit {:?}: {said}", out.status.code()));
    }
    let kept = said
        .lines()
        .find_map(|l| l.strip_prefix("sim: run directory kept at "))
        .ok_or_else(|| format!("no kept directory named: {said}"))?;
    let kept = Path::new(kept);
    (kept.join(".sim-world").is_file() && kept.join("exec.log").is_file())
        .then_some(())
        .ok_or_else(|| format!("{} lacks its marker and exec.log", kept.display()))
}

const CLASSED: &str = "builder-claude-code-70b4d136";
const OTHER_CLASS: &str = "builder-claude-code-08ae216a";

fn class_scenario(class: &str) -> std::path::PathBuf {
    testkit::manifest_dir().join(format!("scenarios/class-{class}.toml"))
}

fn a_session_of_another_class_than_the_scenario_names_misses_it() -> Result<(), String> {
    let tmp = testkit::TempDir::new("sim-wrong-class");
    let text = std::fs::read_to_string(class_scenario(CLASSED)).map_err(|e| e.to_string())?;
    let wrong = text
        .lines()
        .filter(|l| !l.starts_with("id = \"t"))
        .map(|l| {
            if l.starts_with("class = ") {
                format!("class = \"{OTHER_CLASS}\"")
            } else {
                l.to_string()
            }
        })
        .collect::<Vec<_>>()
        .join("\n");
    let file = tmp.path().join("wrong.toml");
    std::fs::write(&file, format!("{wrong}\n")).map_err(|e| e.to_string())?;
    let out = sim_run(&file, tmp.path());
    let said = String::from_utf8_lossy(&out.stderr);
    (out.status.code() == Some(1) && said.contains(&format!("is class {CLASSED}")))
        .then_some(())
        .ok_or_else(|| format!("exit {:?}: {said}", out.status.code()))
}

fn every_class_is_run_by_a_scenario_that_names_it() -> Result<(), String> {
    for class in spira_sim::classes::CLASSES {
        let text = std::fs::read_to_string(class_scenario(class.name))
            .map_err(|e| format!("{}: {e}", class.name))?;
        let parsed: toml::Value = text.parse().map_err(|e| format!("{}: {e}", class.name))?;
        let named = parsed["expect"][0]["class"].as_str() == Some(class.name)
            && parsed["bead"][0]["fake"].as_str() == Some(class.name);
        let drawn = parsed["expect"][0]["drawn_from"]
            .as_array()
            .map_or(0, Vec::len);
        if !named || drawn < 2 {
            return Err(format!(
                "{}: its scenario does not name it and its sessions",
                class.name
            ));
        }
    }
    Ok(())
}

fn a_scenario_sim_run_fails_is_a_failed_test_of_the_program() -> Result<(), String> {
    let tmp = testkit::TempDir::new("sim-failed-test");
    std::fs::write(
        tmp.path().join("missed.toml"),
        format!("id = \"t0mmmmm\"\n{MISSED_GOAL}"),
    )
    .map_err(|e| e.to_string())?;
    let out = Command::new(std::env::current_exe().map_err(|e| e.to_string())?)
        .env_clear()
        .env("CARGO_MANIFEST_DIR", testkit::manifest_dir())
        .env("SPIRA_HOME", testkit::manifest_dir().join(".."))
        .env("TMPDIR", tmp.path())
        .arg("--scenarios")
        .arg(tmp.path())
        .output()
        .map_err(|e| e.to_string())?;
    let said = String::from_utf8_lossy(&out.stdout);
    (out.status.code() == Some(101) && said.contains("missed::t0mmmmm ... FAILED"))
        .then_some(())
        .ok_or_else(|| format!("exit {:?}: {said}", out.status.code()))
}

/// Seeds the wanderers are played under; a failure names its own, and `sim run` repeats it.
const SEEDS: std::ops::RangeInclusive<u64> = 1..=6;

fn sim_run_seeded(scenario: &Path, tmp: &Path, seed: u64) -> Output {
    let home = testkit::manifest_dir().join("..");
    Command::new(testkit::bin_exe("sim"))
        .env_clear()
        .env("CARGO_MANIFEST_DIR", testkit::manifest_dir())
        .env("SPIRA_HOME", home)
        .env("TMPDIR", tmp)
        .args(["run"])
        .arg(scenario)
        .args(["--seed", &seed.to_string()])
        .output()
        .expect("sim starts")
}

fn ten_wanderers_keep_what_spira_promises_over_several_seeds() -> Result<(), String> {
    let tmp = testkit::TempDir::new("sim-wanderers");
    let scenario = testkit::manifest_dir().join("scenarios/ten-wanderers.toml");
    for seed in SEEDS {
        let out = sim_run_seeded(&scenario, tmp.path(), seed);
        if !out.status.success() {
            return Err(format!(
                "seed {seed}: {}",
                String::from_utf8_lossy(&out.stderr)
            ));
        }
    }
    Ok(())
}

fn main() {
    let argv: Vec<String> = std::env::args().skip(1).collect();
    if let [flag, sock] = &argv[..] {
        if flag == storecheck::CHILD {
            let said = storecheck::compare(Path::new(sock));
            if let Err(why) = &said {
                eprintln!("{why}");
            }
            std::process::exit(i32::from(said.is_err()));
        }
    }
    let code = run_program(
        &argv,
        &testkit::manifest_dir().join("scenarios"),
        &play,
        &mut std::io::stdout(),
        &mut std::io::stderr(),
    );
    std::process::exit(code);
}
