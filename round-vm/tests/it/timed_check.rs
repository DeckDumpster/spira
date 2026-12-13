//! The entry of an unprofiled pass, run by bash against a scripted container client: a check
//! with a `timeout` starts its container and is cut when it outlives it.

use round_vm::policy_run::{entry, executor_entry};
use spira_config::check_policy::{CheckPolicy, RoundRun};

use crate::isolation::{said, Pass, IMAGE};

struct Ran {
    calls: String,
    result: String,
    out: String,
    left: Vec<String>,
    removals: String,
}

fn pass(build: fn(&RoundRun) -> String, backend: &str, script: &str, timeout: u64) -> Ran {
    pass_on(Pass::new("timed-check"), build, backend, script, timeout)
}

fn pass_on(
    p: Pass,
    build: fn(&RoundRun) -> String,
    backend: &str,
    script: &str,
    timeout: u64,
) -> Ran {
    let script = serde_json::to_string(script).unwrap();
    let policy = CheckPolicy::parse(
        "r",
        &format!(
            "[[check]]\nname = \"fast\"\nargv = [\"true\"]\nimage = \"{IMAGE}\"\n[[round_check]]\nname = \"slow\"\nargv = [\"sh\", \"-c\", {script}]\nimage = \"{IMAGE}\"\ntimeout = {timeout}\n"
        ),
    )
    .unwrap();
    let o = p.bash(backend, &build(&policy.round_run()));
    let output = p.result(&RoundRun::output_file("slow")).unwrap_or_default();
    let left = std::fs::read_dir(p.path(""))
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|n| n.starts_with("container-"))
        .collect();
    Ran {
        left,
        removals: p.read("removals"),
        calls: p.read("runs"),
        result: p.result(&RoundRun::result_file("slow")).unwrap_or_default(),
        out: format!("{output}{}", said(&o)),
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

#[test_id(t2lffgd)]
#[test]
fn a_cut_check_leaves_no_container_running() {
    for (backend, how) in [
        ("podman", "rm --force --ignore --time 0 "),
        ("docker", "rm --force --volumes "),
    ] {
        let r = pass(entry, backend, "exec sleep 30", 1);
        assert!(r.result.starts_with("fault "), "{} / {}", r.result, r.out);
        assert!(r.left.is_empty(), "{:?} / {}", r.left, r.calls);
        assert!(r.removals.starts_with(how), "{}", r.removals);
    }
}

#[test_id(tpqia07)]
#[test]
fn a_cut_container_that_cannot_be_removed_is_said_in_the_checks_output() {
    let p = Pass::new("timed-check-rm");
    std::fs::write(p.path("rm-fails"), "").unwrap();
    let r = pass_on(p, entry, "podman", "exec sleep 30", 1);
    assert!(r.result.starts_with("fault "), "{} / {}", r.result, r.out);
    assert!(
        r.out.contains("daemon busy") && r.out.contains("could not be removed"),
        "{}",
        r.out
    );
}

/// One pass of a one-second check in `p`'s home, and what it said.
fn cut_pass(p: &Pass, script: &str) -> String {
    let script = serde_json::to_string(script).unwrap();
    let policy = CheckPolicy::parse(
        "r",
        &format!(
            "[[check]]\nname = \"fast\"\nargv = [\"true\"]\nimage = \"{IMAGE}\"\n[[round_check]]\nname = \"slow\"\nargv = [\"sh\", \"-c\", {script}]\nimage = \"{IMAGE}\"\ntimeout = 1\n"
        ),
    )
    .unwrap();
    let o = p.bash("podman", &entry(&policy.round_run()));
    let output = p.result(&RoundRun::output_file("slow")).unwrap_or_default();
    format!("{output}{}", said(&o))
}

#[test_id(t6x869b)]
#[test]
fn an_unremoved_container_is_named_in_the_results_and_removed_by_the_next_pass_first() {
    let p = Pass::new("timed-check-reconcile");
    std::fs::write(p.path("container-unrelated"), "").unwrap();
    std::fs::write(p.path("rm-fails"), "").unwrap();
    let said = cut_pass(&p, "exec sleep 30");
    let left = p.result("check.slow.unremoved").unwrap_or_default();
    let mut lines = left.lines();
    let id = lines.next().unwrap_or_default().to_string();
    assert!(
        p.path(&format!("container-{id}")).exists(),
        "{left:?} / {said}"
    );
    assert!(
        lines.next().is_some_and(|l| l.contains("daemon busy")),
        "{left:?}"
    );
    assert!(said.contains("check slow") && said.contains(&id), "{said}");

    std::fs::remove_file(p.path("rm-fails")).unwrap();
    let said = cut_pass(&p, &format!("test ! -e \"$HOME/container-{id}\""));
    let result = p.result("check.slow.result").unwrap_or_default();
    assert!(
        result.starts_with("ok "),
        "the old container was still there at the first check: {result} / {said}"
    );
    assert!(p.result("check.slow.unremoved").is_none(), "{said}");
    assert!(p.path("container-unrelated").exists());
}
