//! `spira/release-retract.sh`, run for real under `bash` with a stub forge CLI first on `PATH`.
//! Exception to `law-a-unit-test-calls-no-binary`: the defect is the order and exit status of
//! the script's forge calls, and only running it shows that.

#[macro_use]
extern crate spira_test_id;

use std::path::PathBuf;
use std::process::{Command, Output};

const STUB: &str = r#"#!/bin/sh
printf '%s\n' "$*" >> "$STUB_LOG"
case "$1 $2" in
    "release view") printf '%s\n' "$STUB_IS_DRAFT" ;;
    "release delete") [ -z "$STUB_FAIL_RELEASE_DELETE" ] || { echo "boom release" >&2; exit 1; } ;;
    "api --method") [ -z "$STUB_FAIL_TAG_DELETE" ] || { echo "boom tag" >&2; exit 1; } ;;
esac
"#;

fn retract(is_draft: &str, fail_release: bool, fail_tag: bool) -> (Output, Vec<String>) {
    let dir = testkit::TempDir::new("rr");
    let bin = dir.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    testkit::write_exe(bin.join("gh"), STUB);
    let log: PathBuf = dir.join("calls.log");
    let script = testkit::manifest_dir()
        .parent()
        .unwrap()
        .join("spira/release-retract.sh");
    let mut c = Command::new("bash");
    c.arg(script)
        .args(["spira-0.1.2", "--repo", "o/r"])
        .env_clear()
        .env("PATH", format!("{}:/usr/bin:/bin", bin.display()))
        .env("STUB_LOG", &log)
        .env("STUB_IS_DRAFT", is_draft);
    if fail_release {
        c.env("STUB_FAIL_RELEASE_DELETE", "1");
    }
    if fail_tag {
        c.env("STUB_FAIL_TAG_DELETE", "1");
    }
    let out = c.output().unwrap();
    let calls = std::fs::read_to_string(&log)
        .unwrap_or_default()
        .lines()
        .map(String::from)
        .collect();
    (out, calls)
}

#[test_id(tzhvdy4)]
#[test]
fn a_failed_release_delete_keeps_the_tag_and_fails() {
    let (o, calls) = retract("true", true, false);
    assert!(
        !o.status.success(),
        "script exited 0 after a failed release delete"
    );
    assert!(
        !calls.iter().any(|c| c.starts_with("api")),
        "tag DELETE called: {calls:?}"
    );
    let err = String::from_utf8_lossy(&o.stderr);
    assert!(
        err.contains("release-retract: could not delete draft release spira-0.1.2: boom release"),
        "{err}"
    );
}

#[test_id(t4a4vk4)]
#[test]
fn a_failed_tag_delete_fails_and_does_not_claim_retracted() {
    let (o, _) = retract("true", false, true);
    assert!(!o.status.success());
    assert!(String::from_utf8_lossy(&o.stderr)
        .contains("release-retract: could not delete tag spira-0.1.2"));
    assert!(!String::from_utf8_lossy(&o.stdout).contains("retracted draft"));
}

#[test_id(twab89m)]
#[test]
fn a_published_release_is_left_alone() {
    let (o, calls) = retract("false", false, false);
    assert!(o.status.success());
    assert!(
        calls.iter().all(|c| c.starts_with("release view")),
        "{calls:?}"
    );
}

#[test_id(tpny8rj)]
#[test]
fn a_clean_retract_deletes_release_then_tag() {
    let (o, calls) = retract("true", false, false);
    assert!(o.status.success());
    assert_eq!(calls.len(), 3, "{calls:?}");
    assert!(calls[1].starts_with("release delete spira-0.1.2"));
    assert!(calls[2].starts_with("api --method DELETE repos/o/r/git/refs/tags/spira-0.1.2"));
}

#[test_id(t3x9kpv)]
#[test]
fn no_repository_to_name_the_tag_in_fails_instead_of_claiming_retracted() {
    let dir = testkit::TempDir::new("rr-noslug");
    let bin = dir.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    testkit::write_exe(bin.join("gh"), STUB);
    let script = testkit::manifest_dir()
        .parent()
        .unwrap()
        .join("spira/release-retract.sh");
    let o = Command::new("bash")
        .arg(script)
        .arg("spira-0.1.2")
        .env_clear()
        .env("PATH", format!("{}:/usr/bin:/bin", bin.display()))
        .env("STUB_LOG", dir.join("calls.log"))
        .env("STUB_IS_DRAFT", "true")
        .output()
        .unwrap();
    assert!(!o.status.success());
    assert!(String::from_utf8_lossy(&o.stderr).contains("could not delete tag spira-0.1.2"));
    assert!(!String::from_utf8_lossy(&o.stdout).contains("retracted draft"));
}
