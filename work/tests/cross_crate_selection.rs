//! The gate's and `work checks`' crate selection over this workspace's real member set, for
//! changes to files another crate's tests read.

#[macro_use]
extern crate spira_test_id;

use gate::compose::{compose, parse_metadata, select_crates, with_transitive_dependents};
use gate::compose::{parse_diff_raw, Composition, Forces};
use spira_config::GateMode;

fn metadata() -> String {
    let out = std::process::Command::new("cargo")
        .current_dir(spira_config::resolve::checkout_root_for_process().unwrap())
        .args(["metadata", "--format-version", "1", "--no-deps"])
        .output()
        .expect("cargo spawns");
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap()
}

fn diff(paths: &[&str]) -> Vec<u8> {
    paths
        .iter()
        .flat_map(|p| format!(":100644 100644 aaa bbb M\0{p}\0").into_bytes())
        .collect()
}

/// What the round's unit tier and both gate modes select for a diff of `paths`.
fn selections(paths: &[&str]) -> Vec<(&'static str, Vec<String>)> {
    let meta = metadata();
    let members = parse_metadata(&meta).unwrap();
    let changed = parse_diff_raw(&diff(paths));
    let mut out = vec![(
        "select_crates",
        select_crates(&diff(paths), &meta, true).unwrap(),
    )];
    for (name, mode) in [("fences", GateMode::Fences), ("unit", GateMode::Unit)] {
        let crates = match compose(mode, &Forces::default(), &changed, Ok(&members)) {
            Composition::Unit { crates, .. } => crates,
            Composition::Fences => Vec::new(),
            other => panic!("{other:?}"),
        };
        // The feature unifier is built with a selection and is no part of what is tested.
        let tested = crates.into_iter().filter(|c| c != "spira-unify").collect();
        out.push((name, tested));
    }
    out
}

fn closure(touched: &str, also: &[&str]) -> Vec<String> {
    let members = parse_metadata(&metadata()).unwrap();
    let mut out = with_transitive_dependents(&[touched.to_string()].into(), &members);
    out.extend(also.iter().map(|s| s.to_string()));
    out.sort();
    out.dedup();
    out
}

const RUNTIME_TEST_TARGET: [&str; 2] = ["spira-runtime/Cargo.toml", "spira-runtime/tests/x.rs"];

#[test_id(tdpydsd)]
#[test]
fn a_new_spira_runtime_test_target_selects_testenv_and_none_of_testenvs_dependents() {
    let want = closure("spira-runtime", &["testenv"]);
    for (name, got) in selections(&RUNTIME_TEST_TARGET) {
        assert_eq!(got, want, "{name}");
    }
}

#[test_id(t66e5jd)]
#[test]
fn work_checks_selects_testenv_for_a_new_spira_runtime_test_target() {
    let scope = work::affected_scope(&diff(&RUNTIME_TEST_TARGET), &metadata()).unwrap();
    assert!(
        matches!(&scope, work::Affected::Crates(c) if c.iter().any(|c| c == "testenv")),
        "{scope:?}"
    );
}

#[test_id(tzvcv6n)]
#[test]
fn a_file_outside_every_crate_that_testenv_reads_selects_testenv() {
    for path in [
        ".config/nextest.toml",
        "spira/testlib/complete.toml",
        "spira/testenv/Containerfile",
        "spira/conf.d/SPIRA_UNIT_TEST_DEADLINE_SECS",
    ] {
        for (name, got) in selections(&[path]) {
            assert!(got.iter().any(|c| c == "testenv"), "{path} {name}: {got:?}");
        }
    }
}

#[test_id(ts9kp2w)]
#[test]
fn a_file_no_other_crate_reads_selects_its_crate_and_dependents_alone() {
    let want = closure("spira-runtime", &[]);
    for (name, got) in selections(&["spira-runtime/src/lib.rs"]) {
        assert_eq!(got, want, "{name}");
    }
}
