//! The entry of an unprofiled pass, run by bash against a scripted container client: a check
//! with a `timeout` starts its container and is cut when it outlives it.

use std::process::Command;

use round_vm::policy_run::{entry, executor_entry};
use spira_config::check_policy::{CheckPolicy, RoundRun};

const IMAGE: &str = "img:1";

/// `pull` succeeds; `run` records its arguments and runs the argv after the image natively.
const FAKE_CLIENT: &str = r#"#!/bin/sh
[ "$1" = -H ] && shift 2
[ "$1" = pull ] && exit 0
echo "$*" >> "$HOME/calls"
shift
while [ $# -gt 0 ]; do
  case $1 in
    --rm) shift ;;
    --pids-limit|-v|-w|-e) shift 2 ;;
    *) break ;;
  esac
done
shift
exec "$@"
"#;

struct Ran {
    calls: String,
    result: String,
    out: String,
}

fn pass(build: fn(&RoundRun) -> String, backend: &str, script: &str, timeout: u64) -> Ran {
    let home = testkit::TempDir::new("timed-check");
    let tree = home.path().join("round-work");
    let results = tree.join(".runtime/spira/batch-results");
    std::fs::create_dir_all(&results).unwrap();
    let bin = home.path().join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    testkit::write_exe(bin.join("podman"), FAKE_CLIENT);
    testkit::write_exe(bin.join("docker"), FAKE_CLIENT);
    let script = serde_json::to_string(script).unwrap();
    let policy = CheckPolicy::parse(
        "r",
        &format!(
            "[[check]]\nname = \"fast\"\nargv = [\"true\"]\nimage = \"{IMAGE}\"\n[[round_check]]\nname = \"slow\"\nargv = [\"sh\", \"-c\", {script}]\nimage = \"{IMAGE}\"\ntimeout = {timeout}\n"
        ),
    )
    .unwrap();
    let o = Command::new("bash")
        .args(["-c", &build(&policy.round_run())])
        .current_dir(&tree)
        .env_clear()
        .env("HOME", home.path())
        .env(
            "PATH",
            format!("{}:{}", bin.display(), system_paths::SYSTEM_PATH_MIN),
        )
        .env("SPIRA_CONTAINER_BACKEND", backend)
        .env("SPIRA_DOCKER_HOST", "unix:///synthetic")
        .env("pids_limit", "100")
        .output()
        .unwrap();
    let read = |p: std::path::PathBuf| std::fs::read_to_string(p).unwrap_or_default();
    Ran {
        calls: read(home.path().join("calls")),
        result: read(results.join(RoundRun::result_file("slow"))),
        out: format!(
            "{}{}",
            read(results.join(RoundRun::output_file("slow"))),
            String::from_utf8_lossy(&o.stderr)
        ),
    }
}

#[test_id(tifiyas)]
#[test]
fn a_check_with_a_timeout_starts_its_container_on_both_entries() {
    for build in [entry, executor_entry] {
        for backend in ["podman", "docker"] {
            let r = pass(build, backend, "exit 0", 60);
            assert!(
                r.result.starts_with("ok ") && r.result.ends_with(" 0\n"),
                "{} / {}",
                r.result,
                r.out
            );
            assert!(
                r.calls.starts_with("run ") && r.calls.contains(IMAGE),
                "{}",
                r.calls
            );
        }
    }
}

#[test_id(to6fwj9)]
#[test]
fn a_check_that_outlives_its_timeout_is_a_fault_with_the_cut_exit() {
    let r = pass(entry, "podman", "exec sleep 30", 1);
    let words: Vec<&str> = r.result.split_whitespace().collect();
    assert!(
        matches!(words[..], ["fault", _, "124" | "137"]),
        "{} / {}",
        r.result,
        r.out
    );
}
