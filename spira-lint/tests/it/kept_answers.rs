//! `deps-lint` as the confined container runs it and as the gate does, over the built program.

use std::process::{Command, Output};

use system_paths::boxed::KEPT_ANSWERS_ENV;

use crate::write;

/// The program over a tree that spawns something no release ships, with no kept answer and no
/// tool to read a source with.
fn lint(kept: Option<&std::path::Path>) -> Output {
    let t = testkit::TempDir::new("kept-answers");
    let spawn = concat!(
        "fn main() { std::process::Command::new(\"spira-no",
        "-such\"); }\n"
    );
    for (path, text) in [
        ("Cargo.toml", "[workspace]\nmembers = [\"own\"]\n"),
        ("own/Cargo.toml", "[package]\nname = \"ours\"\n"),
        ("flake.nix", "{ }\n"),
        ("flake.lock", "{}\n"),
        ("src/main.rs", spawn),
    ] {
        write(&t, path, text);
    }
    testkit::git(&t, &["init", "-q", "-b", "main"]);
    let mut c = Command::new(testkit::bin_exe("spira-lint"));
    c.args(["--only", "deps-lint", "--root"])
        .arg(t.path())
        .env_clear()
        .env("HOME", t.path().join("home"))
        .env("PATH", system_paths::SYSTEM_PATH_MIN);
    if let Some(dir) = kept {
        c.env(KEPT_ANSWERS_ENV, dir);
    }
    c.output().unwrap()
}

#[test_id(tm6c2rh)]
#[test]
fn with_no_kept_answer_the_rule_is_named_as_not_run_and_is_not_a_pass_or_a_refusal() {
    let t = testkit::TempDir::new("kept-none");
    let out = lint(Some(t.path()));
    let said = String::from_utf8_lossy(&out.stderr).into_owned();
    assert_eq!(out.status.code(), Some(0), "{said}");
    let last = said.lines().last().unwrap_or_default();
    assert!(
        last.starts_with("deps-lint: not run here, left to the gate: cannot read spira-env"),
        "{said}"
    );
    assert!(said.contains("(0 rules: )"), "{said}");
}

#[test_id(tz8p5qe)]
#[test]
fn where_the_gate_runs_it_the_same_tree_is_judged_and_the_error_ends_the_output() {
    let out = lint(None);
    let said = String::from_utf8_lossy(&out.stderr).into_owned();
    assert_eq!(out.status.code(), Some(3), "{said}");
    let last = said.lines().last().unwrap_or_default();
    assert!(
        last.starts_with("deps-lint: error: cannot read spira-env"),
        "{said}"
    );
}
