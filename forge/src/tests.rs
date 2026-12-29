//! Unit tests: a fake `Gh`/`Proc` that answers canned JSON by argv, exactly the technique
//! `test-forge-*.sh` used with a stub `gh` script — now in-process. Covers every verb's
//! fail-closed answer and the JSON-shaped decisions forge.sh's inline Python made.

use crate::cmds::*;
use crate::finished::Finished;
use crate::ports::{Gh, GhOut, Proc};
use crate::time::epoch;
use std::cell::RefCell;
use std::path::Path;

type Canned = (Vec<String>, i32, Vec<u8>, Vec<u8>);

/// Matches on the full argv (joined by `\x1f` for exact comparison) → canned (code, stdout).
#[derive(Default)]
struct FakeGh {
    answers: RefCell<Vec<Canned>>,
    calls: RefCell<Vec<Vec<String>>>,
    /// The stdin of each `call_merged`.
    inputs: RefCell<Vec<Option<Vec<u8>>>>,
    /// Answers consumed in order for one argv, ahead of `answers`.
    sequence: RefCell<Vec<(Vec<String>, std::collections::VecDeque<String>)>>,
}

impl FakeGh {
    fn on_in_turn(&self, args: &[&str], stdouts: &[&str]) {
        self.sequence.borrow_mut().push((
            args.iter().map(|s| s.to_string()).collect(),
            stdouts.iter().map(|s| s.to_string()).collect(),
        ));
    }

    fn on(&self, args: &[&str], code: i32, stdout: &str) {
        self.answers.borrow_mut().push((
            args.iter().map(|s| s.to_string()).collect(),
            code,
            stdout.as_bytes().to_vec(),
            Vec::new(),
        ));
    }

    fn on_err(&self, args: &[&str], code: i32, stdout: &str, stderr: &str) {
        self.on(args, code, stdout);
        self.answers.borrow_mut().last_mut().unwrap().3 = stderr.as_bytes().to_vec();
    }
}

impl Gh for FakeGh {
    fn call(&self, _repo: Option<&Path>, args: &[&str]) -> GhOut {
        self.calls
            .borrow_mut()
            .push(args.iter().map(|s| s.to_string()).collect());
        for (pat, queue) in self.sequence.borrow_mut().iter_mut() {
            if pat.iter().map(String::as_str).eq(args.iter().copied()) {
                if let Some(out) = queue.pop_front() {
                    return GhOut {
                        code: 0,
                        stdout: out.into_bytes(),
                        stderr: Vec::new(),
                    };
                }
            }
        }
        for (pat, code, out, err) in self.answers.borrow().iter() {
            if pat.iter().map(String::as_str).eq(args.iter().copied()) {
                return GhOut {
                    code: *code,
                    stdout: out.clone(),
                    stderr: err.clone(),
                };
            }
        }
        GhOut {
            code: 1,
            ..Default::default()
        }
    }
    fn call_merged(&self, repo: Option<&Path>, args: &[&str], input: Option<&[u8]>) -> GhOut {
        self.inputs.borrow_mut().push(input.map(<[u8]>::to_vec));
        self.call(repo, args)
    }
    fn change(&self, repo: Option<&Path>, args: &[&str]) -> GhOut {
        self.call(repo, args)
    }
    fn change_merged(&self, repo: Option<&Path>, args: &[&str], input: Option<&[u8]>) -> GhOut {
        self.call_merged(repo, args, input)
    }
}

#[test_id(thegcnh)]
#[test]
fn a_write_killed_at_its_limit_fails_even_where_gh_refusals_answer_zero() {
    let gh = FakeGh::default();
    let timed_out = spira_config::bounded::EXIT_DEADLINE;
    gh.on(&["run", "cancel", "7"], timed_out, "");
    gh.on(&["pr", "close", "7"], timed_out, "");
    assert_eq!(crate::cmds::run_cancel(&gh, repo(), "7").code, timed_out);
    assert_eq!(crate::cmds::pr_close(&gh, repo(), "7").code, timed_out);
}

#[derive(Default)]
struct NoProc;
impl Proc for NoProc {
    fn run(&self, _program: &str, _args: &[&str], _input: Option<&[u8]>) -> (i32, Vec<u8>) {
        (1, Vec::new())
    }
}

fn repo() -> &'static Path {
    Path::new("repo-does-not-need-to-exist")
}

// ── check-status ─────────────────────────────────────────────────────────────────────────

#[test_id(tt9f7r9)]
#[test]
fn check_status_with_no_branch_is_pending_never_a_guess() {
    let gh = FakeGh::default();
    let out = check_status(&gh, &NoProc, repo(), "Gate", "", &Finished::new());
    assert_eq!(out.lines, vec!["pending"]);
    assert!(
        gh.calls.borrow().is_empty(),
        "must not even ask gh without a branch to scope the run"
    );
}

#[test_id(tl6mqmh)]
#[test]
fn check_status_no_run_is_pending() {
    let gh = FakeGh::default();
    gh.on(
        &[
            "run",
            "list",
            "--branch",
            "spira/sp-x",
            "--workflow",
            "Gate",
            "--json",
            "databaseId,attempt,status,conclusion,headSha,url",
            "--limit",
            "1",
        ],
        0,
        "[]",
    );
    let out = check_status(&gh, &NoProc, repo(), "Gate", "spira/sp-x", &Finished::new());
    assert_eq!(out.lines, vec!["pending", "no-run: Gate"]);
}

#[test_id(tcsi470)]
#[test]
fn check_status_failed_listing_is_pending_without_no_run() {
    let gh = FakeGh::default();
    gh.on(
        &[
            "run",
            "list",
            "--branch",
            "spira/sp-x",
            "--workflow",
            "Gate",
            "--json",
            "databaseId,attempt,status,conclusion,headSha,url",
            "--limit",
            "1",
        ],
        1,
        "",
    );
    let out = check_status(&gh, &NoProc, repo(), "Gate", "spira/sp-x", &Finished::new());
    assert_eq!(out.lines, vec!["pending"]);
}

#[test_id(tk2rp5u)]
#[test]
fn check_status_runs_of_another_workflow_only_is_a_fault_naming_the_missing_one() {
    let gh = FakeGh::default();
    gh.on(
        &[
            "run",
            "list",
            "--branch",
            "spira/sp-x",
            "--workflow",
            "Gate",
            "--json",
            "databaseId,attempt,status,conclusion,headSha,url",
            "--limit",
            "1",
        ],
        0,
        "[]",
    );
    gh.on(
        &[
            "run",
            "list",
            "--branch",
            "spira/sp-x",
            "--json",
            "workflowName",
            "--limit",
            "1",
        ],
        0,
        r#"[{"workflowName":"CI"}]"#,
    );
    gh.on(
        &[
            "workflow", "list", "--all", "--json", "name", "--limit", "200",
        ],
        0,
        r#"[{"name":"CI"}]"#,
    );
    let out = check_status(&gh, &NoProc, repo(), "Gate", "spira/sp-x", &Finished::new());
    assert_eq!(out.lines, vec!["harness_fault", "missing-workflow: Gate"]);
}

#[test_id(tzjpto5)]
#[test]
fn check_status_other_workflow_ran_but_mapped_one_exists_is_pending() {
    let gh = FakeGh::default();
    gh.on(
        &[
            "run",
            "list",
            "--branch",
            "spira/sp-x",
            "--workflow",
            "Gate",
            "--json",
            "databaseId,attempt,status,conclusion,headSha,url",
            "--limit",
            "1",
        ],
        0,
        "[]",
    );
    gh.on(
        &[
            "run",
            "list",
            "--branch",
            "spira/sp-x",
            "--json",
            "workflowName",
            "--limit",
            "1",
        ],
        0,
        r#"[{"workflowName":"Test image"}]"#,
    );
    gh.on(
        &[
            "workflow", "list", "--all", "--json", "name", "--limit", "200",
        ],
        0,
        r#"[{"name":"Gate"},{"name":"Test image"}]"#,
    );
    let out = check_status(&gh, &NoProc, repo(), "Gate", "spira/sp-x", &Finished::new());
    assert_eq!(out.lines, vec!["pending", "no-run: Gate"]);
}

#[test_id(tuyrqdz)]
#[test]
fn check_status_failed_run_list_is_never_a_mapping_fault() {
    let gh = FakeGh::default();
    gh.on(
        &[
            "run",
            "list",
            "--branch",
            "spira/sp-x",
            "--workflow",
            "Gate",
            "--json",
            "databaseId,attempt,status,conclusion,headSha,url",
            "--limit",
            "1",
        ],
        1,
        "",
    );
    gh.on(
        &[
            "run",
            "list",
            "--branch",
            "spira/sp-x",
            "--json",
            "workflowName",
            "--limit",
            "1",
        ],
        0,
        r#"[{"workflowName":"CI"}]"#,
    );
    let out = check_status(&gh, &NoProc, repo(), "Gate", "spira/sp-x", &Finished::new());
    assert_eq!(out.lines, vec!["pending"]);
}

#[test_id(tt3lkg4)]
#[test]
fn check_status_green_on_success() {
    let gh = FakeGh::default();
    gh.on(
        &["run", "list", "--branch", "spira/sp-x", "--workflow", "Gate", "--json", "databaseId,attempt,status,conclusion,headSha,url", "--limit", "1"],
        0,
        r#"[{"databaseId":42,"status":"completed","conclusion":"success","headSha":"abc123","url":"https://x/42"}]"#,
    );
    gh.on(
        &["api", "repos/{owner}/{repo}/actions/runs/42/jobs"],
        0,
        r#"{"jobs":[]}"#,
    );
    let out = check_status(&gh, &NoProc, repo(), "Gate", "spira/sp-x", &Finished::new());
    assert_eq!(out.lines[0], "green");
    assert!(out.lines.contains(&"head-sha: abc123".to_string()));
    assert!(out.lines.contains(&"run-url: https://x/42".to_string()));
}

#[test_id(tkgnpto)]
#[test]
fn check_status_cancelled_conclusion_is_harness_fault_not_red() {
    let gh = FakeGh::default();
    gh.on(
        &[
            "run",
            "list",
            "--branch",
            "b",
            "--workflow",
            "Gate",
            "--json",
            "databaseId,attempt,status,conclusion,headSha,url",
            "--limit",
            "1",
        ],
        0,
        r#"[{"databaseId":1,"status":"completed","conclusion":"cancelled"}]"#,
    );
    gh.on(
        &["api", "repos/{owner}/{repo}/actions/runs/1/jobs"],
        0,
        r#"{"jobs":[]}"#,
    );
    let out = check_status(&gh, &NoProc, repo(), "Gate", "b", &Finished::new());
    assert_eq!(out.lines[0], "harness_fault");
}

#[test_id(t6xq3uf)]
#[test]
fn check_status_provision_job_failure_overrides_red() {
    let gh = FakeGh::default();
    gh.on(
        &[
            "run",
            "list",
            "--branch",
            "b",
            "--workflow",
            "Gate",
            "--json",
            "databaseId,attempt,status,conclusion,headSha,url",
            "--limit",
            "1",
        ],
        0,
        r#"[{"databaseId":7,"status":"completed","conclusion":"failure"}]"#,
    );
    gh.on(
        &["api", "repos/{owner}/{repo}/actions/runs/7/jobs"],
        0,
        r#"{"jobs":[{"name":"provision","conclusion":"failure"},{"name":"suites","conclusion":"failure"}]}"#,
    );
    let out = check_status(&gh, &NoProc, repo(), "Gate", "b", &Finished::new());
    assert_eq!(out.lines[0], "provision_fault");
}

#[test_id(tu2mg70)]
#[test]
fn check_status_provision_fault_names_a_capacity_marker_from_the_provision_log() {
    let gh = FakeGh::default();
    gh.on(
        &[
            "run",
            "list",
            "--branch",
            "b",
            "--workflow",
            "Gate",
            "--json",
            "databaseId,attempt,status,conclusion,headSha,url",
            "--limit",
            "1",
        ],
        0,
        r#"[{"databaseId":7,"status":"completed","conclusion":"failure"}]"#,
    );
    gh.on(
        &["api", "repos/{owner}/{repo}/actions/runs/7/jobs"],
        0,
        r#"{"jobs":[{"id":41,"name":"provision","conclusion":"failure"}]}"#,
    );
    gh.on(
        &["api", "repos/{owner}/{repo}/actions/jobs/41/logs"],
        0,
        "2026-10-14T01:00:00.000Z Error: VcpuLimitExceeded: current vCPU limit of 64\n",
    );
    let out = check_status(&gh, &NoProc, repo(), "Gate", "b", &Finished::new());
    assert_eq!(out.lines[0], "provision_fault");
    assert!(
        out.lines
            .contains(&"capacity: VcpuLimitExceeded".to_string()),
        "{:?}",
        out.lines
    );
    let gh = FakeGh::default();
    gh.on(
        &[
            "run",
            "list",
            "--branch",
            "b",
            "--workflow",
            "Gate",
            "--json",
            "databaseId,attempt,status,conclusion,headSha,url",
            "--limit",
            "1",
        ],
        0,
        r#"[{"databaseId":7,"status":"completed","conclusion":"failure"}]"#,
    );
    gh.on(
        &["api", "repos/{owner}/{repo}/actions/runs/7/jobs"],
        0,
        r#"{"jobs":[{"id":41,"name":"provision","conclusion":"failure"}]}"#,
    );
    gh.on(
        &["api", "repos/{owner}/{repo}/actions/jobs/41/logs"],
        0,
        "Error: ssh timed out\n",
    );
    let out = check_status(&gh, &NoProc, repo(), "Gate", "b", &Finished::new());
    assert!(
        !out.lines.iter().any(|l| l.starts_with("capacity: ")),
        "{:?}",
        out.lines
    );
}

#[test_id(tbgcxhf)]
#[test]
fn check_status_names_why_a_provision_job_failed_from_its_output_not_its_script() {
    for (log, expected) in [
        (
            "2026-10-14T01:00:00.000Z   echo \"::error::runner $LABEL never registered within ${TIMEOUT}s\"\n\
             2026-10-14T01:04:00.000Z ##[error]runner sp-x never registered within 240s\n",
            vec!["provision-error: ##[error]runner sp-x never registered within 240s"],
        ),
        (
            "2026-10-14T01:00:00.000Z template 9000 has apt automation enabled; reseal it\n",
            vec!["provision-error: template 9000 has apt automation enabled; reseal it"],
        ),
        (
            "  echo \"::error::runner $LABEL never registered within ${TIMEOUT}s\"\nssh timed out\n",
            vec![],
        ),
    ] {
        let gh = FakeGh::default();
        gh.on(
            &[
                "run",
                "list",
                "--branch",
                "b",
                "--workflow",
                "Gate",
                "--json",
                "databaseId,attempt,status,conclusion,headSha,url",
                "--limit",
                "1",
            ],
            0,
            r#"[{"databaseId":7,"status":"completed","conclusion":"failure"}]"#,
        );
        gh.on(
            &["api", "repos/{owner}/{repo}/actions/runs/7/jobs"],
            0,
            r#"{"jobs":[{"id":41,"name":"provision","conclusion":"failure"}]}"#,
        );
        gh.on(&["api", "repos/{owner}/{repo}/actions/jobs/41/logs"], 0, log);
        let out = check_status(&gh, &NoProc, repo(), "Gate", "b", &Finished::new());
        assert_eq!(out.lines[0], "provision_fault");
        let got: Vec<&String> = out
            .lines
            .iter()
            .filter(|l| l.starts_with("provision-error: "))
            .collect();
        assert_eq!(got, expected, "{log}");
    }
}

#[test_id(t3ft0if)]
#[test]
fn check_status_says_when_the_provision_job_it_reports_never_ran() {
    for (conclusion, skipped) in [("skipped", true), ("failure", false)] {
        let gh = FakeGh::default();
        gh.on(
            &[
                "run",
                "list",
                "--branch",
                "b",
                "--workflow",
                "Gate",
                "--json",
                "databaseId,attempt,status,conclusion,headSha,url",
                "--limit",
                "1",
            ],
            0,
            r#"[{"databaseId":7,"status":"completed","conclusion":"failure"}]"#,
        );
        let jobs =
            format!(r#"{{"jobs":[{{"id":41,"name":"provision","conclusion":"{conclusion}"}}]}}"#);
        gh.on(
            &["api", "repos/{owner}/{repo}/actions/runs/7/jobs"],
            0,
            &jobs,
        );
        gh.on(
            &["api", "repos/{owner}/{repo}/actions/jobs/41/logs"],
            0,
            "x\n",
        );
        let out = check_status(&gh, &NoProc, repo(), "Gate", "b", &Finished::new());
        assert_eq!(out.lines[0], "provision_fault");
        let said = out
            .lines
            .iter()
            .any(|l| l.starts_with("provision-skipped: "));
        assert_eq!(said, skipped, "{conclusion}");
    }
}

#[test_id(tkj60dw)]
#[test]
fn check_status_red_with_only_a_non_suite_step_names_the_step_and_its_log_tail() {
    let gh = FakeGh::default();
    gh.on(
        &[
            "run",
            "list",
            "--branch",
            "b",
            "--workflow",
            "Gate",
            "--json",
            "databaseId,attempt,status,conclusion,headSha,url",
            "--limit",
            "1",
        ],
        0,
        r#"[{"databaseId":7,"status":"completed","conclusion":"failure"}]"#,
    );
    gh.on(
        &["api", "repos/{owner}/{repo}/actions/runs/7/jobs"],
        0,
        r#"{"jobs":[{"id":99,"name":"build","conclusion":"success"},{"id":55,"name":"stage","conclusion":"failure","steps":[{"name":"Checkout","conclusion":"success"},{"name":"Stage the build as a release","conclusion":"failure"}]}]}"#,
    );
    let mut log = String::new();
    for i in 0..30 {
        log.push_str(&format!("2026-10-10T01:02:03.456Z line {i}\n"));
    }
    log.push_str("2026-10-10T01:02:04.000Z release: cannot create /x: Permission denied (os error 13)\n2026-10-10T01:02:04.100Z ##[error]Process completed with exit code 1.\n2026-10-10T01:02:05.000Z Post job cleanup.\n");
    gh.on(
        &["api", "repos/{owner}/{repo}/actions/jobs/55/logs"],
        0,
        &log,
    );
    let out = check_status(&gh, &NoProc, repo(), "Gate", "b", &Finished::new());
    assert_eq!(out.lines[0], "red");
    assert!(
        out.lines.contains(&"run-id: 7".to_string()),
        "{:?}",
        out.lines
    );
    assert!(
        out.lines
            .contains(&"failed-step: stage / Stage the build as a release".to_string()),
        "{:?}",
        out.lines
    );
    let tail: Vec<&String> = out
        .lines
        .iter()
        .filter(|l| l.starts_with("step-log: "))
        .collect();
    assert_eq!(tail.len(), 20);
    assert_eq!(
        tail[18],
        "step-log: release: cannot create /x: Permission denied (os error 13)"
    );
    assert_eq!(
        tail[19],
        "step-log: ##[error]Process completed with exit code 1."
    );
}

#[test_id(t2p1vrh)]
#[test]
fn check_status_red_carries_every_failing_line_with_context_counts_and_no_secrets() {
    let gh = FakeGh::default();
    gh.on(
        &[
            "run",
            "list",
            "--branch",
            "b",
            "--workflow",
            "Gate",
            "--json",
            "databaseId,attempt,status,conclusion,headSha,url",
            "--limit",
            "1",
        ],
        0,
        r#"[{"databaseId":7,"status":"completed","conclusion":"failure"}]"#,
    );
    gh.on(&["api", "repos/{owner}/{repo}/actions/runs/7/jobs"], 0, r#"{"jobs":[{"id":55,"name":"gate","conclusion":"failure","steps":[{"name":"deploy/ci.sh","conclusion":"failure"}]}]}"#);
    let mut log = String::new();
    for i in 0..40 {
        log.push_str(&format!("2026-10-18T01:02:03.456Z noise {i}\n"));
    }
    log.push_str("2026-10-18T01:02:04.000Z context before the failure\n");
    log.push_str("2026-10-18T01:02:04.100Z export GH_TOKEN=ghp_abcdefghijklmnopqrstuvwxyz0123456789 AWS_SECRET_ACCESS_KEY=hunter2hunter2\n");
    log.push_str(
        "2026-10-18T01:02:04.200Z FAIL tests/deploy/run.sh:1328: expected 3 units, got 2\n",
    );
    log.push_str("2026-10-18T01:02:04.300Z not ok 17 - unit enabled\n");
    log.push_str("2026-10-18T01:02:04.400Z !! stray process left behind\n");
    for i in 0..30 {
        log.push_str(&format!("2026-10-18T01:02:05.000Z later noise {i}\n"));
    }
    log.push_str("2026-10-18T01:02:06.000Z # pass 16\n2026-10-18T01:02:06.000Z # fail 2\n2026-10-18T01:02:07.000Z ##[error]Process completed with exit code 1.\n");
    gh.on(
        &["api", "repos/{owner}/{repo}/actions/jobs/55/logs"],
        0,
        &log,
    );
    let out = check_status(&gh, &NoProc, repo(), "Gate", "b", &Finished::new());
    let ev: Vec<&str> = out
        .lines
        .iter()
        .filter_map(|l| l.strip_prefix("fail-evidence: "))
        .collect();
    assert!(
        ev.contains(&"FAIL tests/deploy/run.sh:1328: expected 3 units, got 2"),
        "{ev:?}"
    );
    assert!(
        ev.contains(&"not ok 17 - unit enabled") && ev.contains(&"!! stray process left behind"),
        "{ev:?}"
    );
    assert!(
        ev.contains(&"context before the failure")
            && ev.contains(&"# pass 16")
            && ev.contains(&"# fail 2"),
        "{ev:?}"
    );
    assert!(
        !ev.contains(&"noise 0") && ev.contains(&"..."),
        "far noise is elided: {ev:?}"
    );
    let all = out.lines.join("\n");
    assert!(
        !all.contains("ghp_abcdef") && !all.contains("hunter2"),
        "{all}"
    );
    assert!(ev.iter().any(|l| l.contains("GH_TOKEN=***")), "{ev:?}");
}

fn red_gate_evidence(log: &str) -> Vec<String> {
    let gh = FakeGh::default();
    gh.on(
        &[
            "run",
            "list",
            "--branch",
            "b",
            "--workflow",
            "Gate",
            "--json",
            "databaseId,attempt,status,conclusion,headSha,url",
            "--limit",
            "1",
        ],
        0,
        r#"[{"databaseId":7,"status":"completed","conclusion":"failure"}]"#,
    );
    gh.on(&["api", "repos/{owner}/{repo}/actions/runs/7/jobs"], 0, r#"{"jobs":[{"id":55,"name":"gate","conclusion":"failure","steps":[{"name":"deploy/ci.sh","conclusion":"failure"}]}]}"#);
    gh.on(
        &["api", "repos/{owner}/{repo}/actions/jobs/55/logs"],
        0,
        log,
    );
    check_status(&gh, &NoProc, repo(), "Gate", "b", &Finished::new())
        .lines
        .iter()
        .filter_map(|l| l.strip_prefix("fail-evidence: ").map(str::to_string))
        .collect()
}

#[test_id(tks1emu)]
#[test]
fn check_status_red_evidence_carries_each_repos_failure_shape() {
    let ev = red_gate_evidence("2026-10-26T15:00:00Z running 3b backup-check\n2026-10-26T15:00:01Z FAIL  and no replica-sync message is needed by backup-check (expected no, got yes)\n2026-10-26T15:00:02Z FAILED: litestream\n2026-10-26T15:00:03Z !! CI FAILED during step: suites\n");
    assert!(
        ev.contains(
            &"FAIL  and no replica-sync message is needed by backup-check (expected no, got yes)"
                .to_string()
        ) && ev.contains(&"FAILED: litestream".to_string())
            && ev.contains(&"!! CI FAILED during step: suites".to_string()),
        "{ev:?}"
    );
    let ev = red_gate_evidence("collected 4 items\nFAILED tests/test_cards.py::test_dedupe - AssertionError: 3 != 4\n=== 1 failed, 3 passed in 0.4s ===\n");
    assert!(
        ev.contains(
            &"FAILED tests/test_cards.py::test_dedupe - AssertionError: 3 != 4".to_string()
        ),
        "{ev:?}"
    );
    let ev = red_gate_evidence("thread 'main' panicked at src/lib.rs:9:5:\nerror[E0308]: mismatched types\nassertion `left == right` failed\n");
    assert!(
        ev.iter().any(|l| l.contains("panicked at src/lib.rs"))
            && ev.iter().any(|l| l.starts_with("error[E0308]"))
            && ev.iter().any(|l| l.contains("assertion `left == right`")),
        "{ev:?}"
    );
}

#[test_id(tcoiibl)]
#[test]
fn check_status_red_evidence_keeps_a_pytest_failed_line_behind_the_match_cap() {
    let failed = "FAILED tests/test_tenant_zone_governance.py::test_prefixes_and_retention_have_not_drifted_across_their_homes - ValueError: too many values to unpack (expected 1)";
    let mut log = String::new();
    for i in 0..70 {
        log.push_str(&format!(
            "2026-12-02T23:00:{:02}Z    assert x{i} == y{i}\n",
            i % 60
        ));
    }
    log.push_str("2026-12-02T23:01:00Z =========== short test summary info ===========\n");
    log.push_str(&format!("2026-12-02T23:01:01Z {failed}\n"));
    log.push_str("2026-12-02T23:01:02Z 1 failed, 300 passed in 12.3s\n");
    for i in 0..30 {
        log.push_str(&format!("2026-12-02T23:02:00Z later tier line {i}\n"));
    }
    log.push_str("2026-12-02T23:03:00Z ##[error]Process completed with exit code 1.\n");
    let ev = red_gate_evidence(&log);
    assert!(ev.contains(&failed.to_string()), "{ev:?}");
}

#[test_id(tex2c4s)]
#[test]
fn check_status_unread_line_redacts_and_cuts_gh_stderr() {
    const LOGS: &[&str] = &["api", "repos/{owner}/{repo}/actions/jobs/11/logs"];
    let gh = two_job_gh(STATUS_LIST, &run_row("completed", "failure", 1));
    gh.answers
        .borrow_mut()
        .retain(|(argv, ..)| argv.as_slice() != RUN_JOBS);
    gh.on(RUN_JOBS, 0, r#"{"jobs":[{"id":11,"name":"gate","conclusion":"failure","steps":[{"name":"Run CI","conclusion":"failure"}]}]}"#);
    let err = format!(
        "\n\nauth failed token=hunter2hunter2 {}\nsecond line\n",
        "x".repeat(300)
    );
    gh.on_err(LOGS, 1, "", &err);
    let (lines, ..) = observed(check_status, &gh, &Finished::new());
    let unread = lines
        .iter()
        .find(|l| l.starts_with("step-log-unread:"))
        .expect("no unread line");
    assert!(
        unread.contains("(gh exit 1: auth failed token=***"),
        "{unread}"
    );
    assert!(
        !unread.contains("hunter2") && !unread.contains("second line"),
        "{unread}"
    );
    assert!(
        unread.len() < "step-log-unread: gate / Run CI (gh exit 1: )".len() + 201,
        "{unread}"
    );
}

#[test_id(t2f8yyi)]
#[test]
fn check_status_red_evidence_keeps_every_pytest_failed_line_in_order() {
    let a = "FAILED tests/test_a.py::test_one - ValueError: x";
    let b = "FAILED tests/test_b.py::test_two";
    let mut log = String::new();
    for i in 0..70 {
        log.push_str(&format!("    assert x{i} == y{i}\n"));
    }
    log.push_str(&format!("{a}\n{b}\nFAILED: not a pytest id\n"));
    let ev = red_gate_evidence(&log);
    let at = |l: &str| ev.iter().position(|e| e == l);
    assert!(at(a).is_some() && at(b) > at(a), "{ev:?}");
    let only = red_gate_evidence(&format!("collected 2 items\n{a}\n"));
    assert!(only.contains(&a.to_string()), "{only:?}");
}

#[test_id(tbntg07)]
#[test]
fn check_status_red_with_no_failing_lines_says_so_and_carries_the_log_tail() {
    let ev = red_gate_evidence("2026-10-26T15:00:00Z doing a thing\n2026-10-26T15:00:01Z exited quietly\n2026-10-26T15:00:02Z ##[error]Process completed with exit code 1.\n");
    assert_eq!(
        ev[0], "no FAIL/assert/panic lines found; log tail:",
        "{ev:?}"
    );
    assert!(ev.contains(&"exited quietly".to_string()), "{ev:?}");
}

#[test_id(tcvd3jp)]
#[test]
fn redact_keeps_file_line_tokens_and_blanks_credentials() {
    assert_eq!(
        redact_line("tests/key.rs:12: assertion failed"),
        "tests/key.rs:12: assertion failed"
    );
    assert_eq!(
        redact_line("Authorization: Bearer abc.def.ghi"),
        "Authorization: Bearer ***"
    );
    assert_eq!(redact_line("password=s3cret ok"), "password=*** ok");
}

#[test_id(t832v5c)]
#[test]
fn check_status_suites_job_cancelled_is_harness_fault_not_a_verdict() {
    let gh = FakeGh::default();
    gh.on(
        &[
            "run",
            "list",
            "--branch",
            "b",
            "--workflow",
            "Gate",
            "--json",
            "databaseId,attempt,status,conclusion,headSha,url",
            "--limit",
            "1",
        ],
        0,
        r#"[{"databaseId":7,"status":"completed","conclusion":"failure"}]"#,
    );
    gh.on(
        &["api", "repos/{owner}/{repo}/actions/runs/7/jobs"],
        0,
        r#"{"jobs":[{"name":"suites","conclusion":"cancelled"}]}"#,
    );
    let out = check_status(&gh, &NoProc, repo(), "Gate", "b", &Finished::new());
    assert_eq!(out.lines[0], "harness_fault");
}

#[test_id(tnb6xhd)]
#[test]
fn check_status_run_ci_cancelled_by_a_runner_loss_is_harness_fault_with_its_market() {
    let gh = FakeGh::default();
    gh.on(
        &[
            "run",
            "list",
            "--branch",
            "b",
            "--workflow",
            "Gate",
            "--json",
            "databaseId,attempt,status,conclusion,headSha,url",
            "--limit",
            "1",
        ],
        0,
        r#"[{"databaseId":40298362089,"status":"completed","conclusion":"failure"}]"#,
    );
    gh.on(
        &["api", "repos/{owner}/{repo}/actions/runs/40298362089/jobs"],
        0,
        r#"{"jobs":[{"name":"gate","id":5,"conclusion":"failure","steps":[{"name":"Report","conclusion":"failure"}]},{"name":"ci","id":4,"conclusion":"cancelled","steps":[{"name":"Set up job","conclusion":"success"},{"name":"Run CI","conclusion":"cancelled"}]}]}"#,
    );
    gh.on(
        &["api", "repos/{owner}/{repo}/actions/jobs/4/logs"],
        0,
        "2026-10-26T09:39:39Z ##[error]The runner has received a shutdown signal.\n",
    );
    gh.on(
        &["api", "repos/{owner}/{repo}/actions/variables/SPILL_MARKET"],
        0,
        r#"{"name":"SPILL_MARKET","value":"spot"}"#,
    );
    let out = check_status(&gh, &NoProc, repo(), "Gate", "b", &Finished::new());
    assert_eq!(out.lines[0], "harness_fault");
    assert!(
        out.lines.contains(&"runner-lost: ci / Run CI".to_string()),
        "{:?}",
        out.lines
    );
    assert!(
        out.lines.contains(&"runner-market: spot".to_string()),
        "{:?}",
        out.lines
    );
}

#[test_id(tzuanxh)]
#[test]
fn check_status_gate_declared_fault_in_a_failed_step_is_harness_fault_not_red() {
    let gh = FakeGh::default();
    gh.on(
        &[
            "run",
            "list",
            "--branch",
            "b",
            "--workflow",
            "Gate",
            "--json",
            "databaseId,attempt,status,conclusion,headSha,url",
            "--limit",
            "1",
        ],
        0,
        r#"[{"databaseId":7,"status":"completed","conclusion":"failure"}]"#,
    );
    gh.on(
        &["api", "repos/{owner}/{repo}/actions/runs/7/jobs"],
        0,
        r#"{"jobs":[{"name":"suites","id":99,"conclusion":"failure","steps":[{"name":"Suites","conclusion":"failure"}]}]}"#,
    );
    let log = "VERDICT FAULT rc=2 ran=481 reason=over-cap\ngate: HARNESS FAULT (batch rc=2) - the container did not come up\n";
    gh.on(
        &["api", "repos/{owner}/{repo}/actions/jobs/99/logs"],
        0,
        log,
    );
    assert_eq!(
        check_status(&gh, &NoProc, repo(), "Gate", "b", &Finished::new()).lines[0],
        "harness_fault"
    );

    let log = "FAILED tests/a.rs::t\ngate: suites failed (batch rc=1)\n";
    let gh2 = FakeGh::default();
    gh2.on(
        &[
            "run",
            "list",
            "--branch",
            "b",
            "--workflow",
            "Gate",
            "--json",
            "databaseId,attempt,status,conclusion,headSha,url",
            "--limit",
            "1",
        ],
        0,
        r#"[{"databaseId":7,"status":"completed","conclusion":"failure"}]"#,
    );
    gh2.on(
        &["api", "repos/{owner}/{repo}/actions/runs/7/jobs"],
        0,
        r#"{"jobs":[{"name":"suites","id":99,"conclusion":"failure","steps":[{"name":"Suites","conclusion":"failure"}]}]}"#,
    );
    gh2.on(
        &["api", "repos/{owner}/{repo}/actions/jobs/99/logs"],
        0,
        log,
    );
    assert_eq!(
        check_status(&gh2, &NoProc, repo(), "Gate", "b", &Finished::new()).lines[0],
        "red"
    );
}

#[test_id(tke7ar5)]
#[test]
fn check_status_build_failure_extracts_deduped_capped_error_lines() {
    let gh = FakeGh::default();
    gh.on(
        &[
            "run",
            "list",
            "--branch",
            "b",
            "--workflow",
            "Gate",
            "--json",
            "databaseId,attempt,status,conclusion,headSha,url",
            "--limit",
            "1",
        ],
        0,
        r#"[{"databaseId":7,"status":"completed","conclusion":"failure"}]"#,
    );
    gh.on(
        &["api", "repos/{owner}/{repo}/actions/runs/7/jobs"],
        0,
        r#"{"jobs":[{"name":"build","id":99,"conclusion":"failure"}]}"#,
    );
    let log = "2026-09-29T00:00:00.000Z error[E0433]: failed to resolve\n\
               2026-09-29T00:00:01.000Z error[E0433]: failed to resolve\n\
               2026-09-29T00:00:02.000Z note: this is not an error line\n\
               2026-09-29T00:00:03.000Z error: could not compile `x`\n";
    gh.on(
        &["api", "repos/{owner}/{repo}/actions/jobs/99/logs"],
        0,
        log,
    );
    let out = check_status(&gh, &NoProc, repo(), "Gate", "b", &Finished::new());
    let errs: Vec<&String> = out
        .lines
        .iter()
        .filter(|l| l.starts_with("build-error:"))
        .collect();
    assert_eq!(
        errs.len(),
        2,
        "the repeated E0433 line dedupes to one and the note line is excluded, got {errs:?}"
    );
}

#[test_id(tl30uu5)]
#[test]
fn pr_merge_commit_prints_the_sha_and_fails_closed_when_there_is_none() {
    let gh = FakeGh::default();
    gh.on(
        &[
            "pr",
            "view",
            "5",
            "--json",
            "mergeCommit",
            "-q",
            ".mergeCommit.oid",
        ],
        0,
        "abc123\n",
    );
    assert_eq!(pr_merge_commit(&gh, repo(), "5").lines, vec!["abc123"]);
    let none = FakeGh::default();
    let out = pr_merge_commit(&none, repo(), "5");
    assert!(out.code != 0 && out.lines.is_empty());
    none.on(
        &[
            "pr",
            "view",
            "5",
            "--json",
            "mergeCommit",
            "-q",
            ".mergeCommit.oid",
        ],
        0,
        "null\n",
    );
    assert!(pr_merge_commit(&none, repo(), "5").lines.is_empty());
}

// ── pr-mergeability / pr-state ───────────────────────────────────────────────────────────

#[test_id(tslh0ay)]
#[test]
fn pr_mergeability_maps_conflicting_and_dirty_to_dirty() {
    let gh = FakeGh::default();
    gh.on(
        &["pr", "view", "5", "--json", "mergeable,mergeStateStatus"],
        0,
        r#"{"mergeable":"CONFLICTING","mergeStateStatus":"CLEAN"}"#,
    );
    assert_eq!(pr_mergeability(&gh, repo(), "5").lines, vec!["DIRTY"]);
}

#[test_id(t5bm3nh)]
#[test]
fn pr_mergeability_unreadable_is_unknown_not_a_guess() {
    let gh = FakeGh::default();
    assert_eq!(pr_mergeability(&gh, repo(), "5").lines, vec!["UNKNOWN"]);
}

#[test_id(tos7rok)]
#[test]
fn pr_state_maps_every_github_state_and_falls_closed_to_unknown() {
    let gh = FakeGh::default();
    gh.on(
        &[
            "pr",
            "view",
            "spira/sp-a",
            "--json",
            "state",
            "-q",
            ".state",
        ],
        0,
        "MERGED\n",
    );
    assert_eq!(pr_state(&gh, repo(), "spira/sp-a").lines, vec!["merged"]);
    let gh2 = FakeGh::default();
    assert_eq!(pr_state(&gh2, repo(), "spira/sp-b").lines, vec!["unknown"]);
}

#[test_id(thuylgm)]
#[test]
fn pr_checks_lists_status_and_conclusion_for_runs_and_commit_statuses() {
    let gh = FakeGh::default();
    gh.on(
        &["pr", "view", "5", "--json", "statusCheckRollup"],
        0,
        r#"{"statusCheckRollup":[
            {"name":"suites","status":"COMPLETED","conclusion":"CANCELLED"},
            {"name":"gate","status":"IN_PROGRESS","conclusion":""},
            {"context":"legacy ci","state":"PENDING"}]}"#,
    );
    assert_eq!(
        pr_checks(&gh, repo(), "5").lines,
        vec![
            "COMPLETED CANCELLED suites",
            "IN_PROGRESS - gate",
            "IN_PROGRESS PENDING legacy ci"
        ]
    );
    assert!(pr_checks(&FakeGh::default(), repo(), "6").lines.is_empty());
}

#[test_id(tw7ghhu)]
#[test]
fn pr_red_names_the_failing_job_and_its_fail_lines_and_is_silent_otherwise() {
    let gh = FakeGh::default();
    gh.on(
        &["pr", "view", "spira/sp-a", "--json", "headRefOid,statusCheckRollup"],
        0,
        r#"{"headRefOid":"abc123","statusCheckRollup":[
            {"name":"lint","conclusion":"SUCCESS","detailsUrl":"https://x/actions/runs/1/job/10"},
            {"name":"suites","conclusion":"FAILURE","detailsUrl":"https://x/actions/runs/1/job/77"}]}"#,
    );
    gh.on(
        &["api", "repos/{owner}/{repo}/actions/jobs/77/logs"],
        0,
        "2026-10-10T00:00:01.0Z ok 1 a\n2026-10-10T00:00:02.0Z not ok 2 b\n",
    );
    assert_eq!(
        pr_red(&gh, repo(), "spira/sp-a").lines,
        vec![
            "head abc123",
            "job suites",
            "fail-line: 2026-10-10T00:00:02.0Z not ok 2 b"
        ]
    );
    let green = FakeGh::default();
    green.on(
        &[
            "pr",
            "view",
            "spira/sp-b",
            "--json",
            "headRefOid,statusCheckRollup",
        ],
        0,
        r#"{"headRefOid":"d","statusCheckRollup":[{"name":"x","conclusion":"SUCCESS"}]}"#,
    );
    assert!(pr_red(&green, repo(), "spira/sp-b").lines.is_empty());
    assert!(pr_red(&FakeGh::default(), repo(), "spira/sp-c")
        .lines
        .is_empty());
}

#[test_id(tnpzd6c)]
#[test]
fn pr_red_names_the_failed_step_and_its_output_when_the_log_has_no_fail_line() {
    let gh = FakeGh::default();
    gh.on(
        &["pr", "view", "spira/sp-a", "--json", "headRefOid,statusCheckRollup"],
        0,
        r#"{"headRefOid":"abc123","statusCheckRollup":[
            {"name":"infra","conclusion":"FAILURE","detailsUrl":"https://x/actions/runs/1/job/88"}]}"#,
    );
    gh.on(
        &["api", "repos/{owner}/{repo}/actions/jobs/88"],
        0,
        r#"{"steps":[{"name":"checkout","conclusion":"success"},{"name":"terraform fmt","conclusion":"failure"}]}"#,
    );
    gh.on(
        &["api", "repos/{owner}/{repo}/actions/jobs/88/logs"],
        0,
        "2026-12-11T13:13:00.0Z ##[group]Run setup\n\
         2026-12-11T13:13:00.1Z ##[error]an earlier annotation\n\
         2026-12-11T13:14:00.1Z ##[group]Run terraform fmt\n\
         2026-12-11T13:14:00.2Z ##[endgroup]\n\
         2026-12-11T13:14:01.0Z tests/spill.tftest.hcl\n\
         2026-12-11T13:14:01.1Z ##[error]Process completed with exit code 3.\n",
    );
    assert_eq!(
        pr_red(&gh, repo(), "spira/sp-a").lines,
        vec![
            "head abc123",
            "job infra",
            "step terraform fmt",
            "step-line: Run terraform fmt",
            "step-line: tests/spill.tftest.hcl",
            "step-line: Process completed with exit code 3.",
        ]
    );
}

// ── runs-active: fail-closed '?', never 0 ───────────────────────────────────────────────

#[test_id(tmjc4k2)]
#[test]
fn runs_active_prints_question_mark_when_the_api_call_fails() {
    let gh = FakeGh::default();
    assert_eq!(runs_active(&gh, repo()).lines, vec!["?"]);
}

#[test_id(tiv6lpg)]
#[test]
fn runs_active_counts_only_pull_request_runs_belonging_to_an_open_pr() {
    let gh = FakeGh::default();
    gh.on(
        &["api", "repos/{owner}/{repo}/actions/runs?per_page=100"],
        0,
        r#"{"workflow_runs":[
            {"event":"pull_request","status":"queued","pull_requests":[{"number":1}]},
            {"event":"pull_request","status":"in_progress","pull_requests":[{"number":2}]},
            {"event":"push","status":"queued","pull_requests":[]},
            {"event":"pull_request","status":"completed","pull_requests":[{"number":1}]}
        ]}"#,
    );
    gh.on(
        &["pr", "list", "--state", "open", "--json", "number"],
        0,
        r#"[{"number":1}]"#,
    );
    // Run for PR #2 is pull_request+queued-shaped but PR #2 is not open — excluded. The push
    // event is excluded outright. The completed run is excluded by status.
    assert_eq!(runs_active(&gh, repo()).lines, vec!["1"]);
}

#[test_id(tmv7py9)]
#[test]
fn runs_active_a_run_with_no_linked_pr_counts_as_active() {
    let gh = FakeGh::default();
    gh.on(
        &["api", "repos/{owner}/{repo}/actions/runs?per_page=100"],
        0,
        r#"{"workflow_runs":[{"event":"pull_request","status":"queued","pull_requests":[]}]}"#,
    );
    gh.on(
        &["pr", "list", "--state", "open", "--json", "number"],
        0,
        "[]",
    );
    assert_eq!(runs_active(&gh, repo()).lines, vec!["1"]);
}

// ── branch-protection-status: fail closed to unprotected ────────────────────────────────

#[test_id(tmarn0t)]
#[test]
fn branch_protection_status_unreadable_is_unprotected_not_a_guess() {
    let gh = FakeGh::default();
    assert_eq!(
        branch_protection_status(&gh, repo(), "main").lines,
        vec!["unprotected"]
    );
}

#[test_id(tt4xh6v)]
#[test]
fn branch_protection_status_reads_the_protected_field() {
    let gh = FakeGh::default();
    gh.on(
        &["api", "repos/{owner}/{repo}/branches/main"],
        0,
        r#"{"protected":true}"#,
    );
    assert_eq!(
        branch_protection_status(&gh, repo(), "main").lines,
        vec!["protected"]
    );
}

// ── pr-list-queue / pr-list-open (new) ───────────────────────────────────────────────────

#[test_id(tmvvf14)]
#[test]
fn pr_list_queue_filters_to_the_queue_prefix() {
    let gh = FakeGh::default();
    gh.on(
        &[
            "pr",
            "list",
            "--state",
            "open",
            "--json",
            "number,headRefName",
        ],
        0,
        r#"[{"number":1,"headRefName":"spira/queue/abc"},{"number":2,"headRefName":"spira/sp-x"}]"#,
    );
    assert_eq!(pr_list_queue(&gh, repo()).lines, vec!["1"]);
}

#[test_id(tz9dxj6)]
#[test]
fn pr_list_open_lists_every_open_pr_with_its_branch() {
    let gh = FakeGh::default();
    gh.on(
        &[
            "pr",
            "list",
            "--state",
            "open",
            "--json",
            "number,headRefName",
        ],
        0,
        r#"[{"number":1,"headRefName":"spira/queue/abc"},{"number":2,"headRefName":"spira/sp-x"}]"#,
    );
    assert_eq!(
        pr_list_open(&gh, repo()).lines,
        vec!["1 spira/queue/abc", "2 spira/sp-x"]
    );
}

// ── pr-automerge (new) ────────────────────────────────────────────────────────────────────

const ARMED: &str = r#"{"autoMergeRequest":{"mergeMethod":"MERGE"},"state":"OPEN"}"#;
const UNARMED: &str = r#"{"autoMergeRequest":null,"state":"OPEN"}"#;
const MERGED_UNREQUESTED: &str = r#"{"autoMergeRequest":null,"state":"MERGED"}"#;
const PROTECTION: &str = "repos/{owner}/{repo}/branches/trunk/protection/required_status_checks";
const UNPROTECTED_LINE: &str = "unprotected: trunk requires no status check — run forge branch-protect repo-does-not-need-to-exist trunk <check>, naming a check its CI reports";

fn based_on_trunk(gh: &FakeGh, selector: &str) {
    gh.on(
        &["pr", "view", selector, "--json", "baseRefName"],
        0,
        r#"{"baseRefName":"trunk"}"#,
    );
}

/// The PR's base requires a status check.
fn protected(gh: &FakeGh, selector: &str) {
    based_on_trunk(gh, selector);
    gh.on(
        &["api", PROTECTION],
        0,
        r#"{"contexts":[],"checks":[{"context":"gate"}]}"#,
    );
}

fn merge_calls(gh: &FakeGh) -> usize {
    gh.calls
        .borrow()
        .iter()
        .filter(|c| c.starts_with(&["pr".to_string(), "merge".to_string()]))
        .count()
}

#[test_id(t9y9m54)]
#[test]
fn pr_comment_reports_gh_s_exit() {
    let gh = FakeGh::default();
    gh.on(&["pr", "comment", "12", "--body", "said"], 0, "");
    assert_eq!(pr_comment(&gh, repo(), "12", "said").code, 0);
    assert_eq!(
        pr_comment(&gh, repo(), "13", "said").code,
        1,
        "an unposted comment is not a success"
    );
}

#[test_id(tvhujs8)]
#[test]
fn pr_automerge_arms_squash_and_reports_gh_s_exit() {
    let gh = FakeGh::default();
    protected(&gh, "spira/sp-a");
    gh.on(&["pr", "merge", "--auto", "--squash", "spira/sp-a"], 0, "");
    gh.on(
        &[
            "pr",
            "view",
            "spira/sp-a",
            "--json",
            "autoMergeRequest,state",
        ],
        0,
        ARMED,
    );
    assert_eq!(pr_automerge(&gh, repo(), "spira/sp-a", "").code, 0);
    let gh2 = FakeGh::default();
    protected(&gh2, "spira/sp-a");
    assert_eq!(pr_automerge(&gh2, repo(), "spira/sp-a", "").code, 1);
    let gh3 = FakeGh::default();
    protected(&gh3, "7");
    gh3.on(&["pr", "merge", "--auto", "--merge", "7"], 0, "");
    gh3.on(
        &["pr", "view", "7", "--json", "autoMergeRequest,state"],
        0,
        ARMED,
    );
    assert_eq!(pr_automerge(&gh3, repo(), "7", "merge").code, 0);
    assert_eq!(pr_automerge(&gh3, repo(), "7", "bogus").code, 1);
}

#[test_id(t5lppia)]
#[test]
fn pr_automerge_is_not_armed_until_the_pr_shows_the_request() {
    let gh = FakeGh::default();
    protected(&gh, "7");
    gh.on(&["pr", "merge", "--auto", "--merge", "7"], 0, "");
    gh.on(
        &["pr", "view", "7", "--json", "autoMergeRequest,state"],
        0,
        UNARMED,
    );
    assert_eq!(pr_automerge(&gh, repo(), "7", "merge").code, 1);
}

#[test_id(thjrs6g)]
#[test]
fn pr_automerge_that_merged_instead_of_arming_is_not_armed() {
    let gh = FakeGh::default();
    protected(&gh, "7");
    gh.on(&["pr", "merge", "--auto", "--merge", "7"], 0, "");
    gh.on(
        &["pr", "view", "7", "--json", "autoMergeRequest,state"],
        0,
        MERGED_UNREQUESTED,
    );
    assert_eq!(pr_automerge(&gh, repo(), "7", "merge").code, 1);
}

#[test_id(txavw2z)]
#[test]
fn pr_automerge_on_a_base_that_requires_no_check_never_calls_pr_merge() {
    for (code, answer) in [
        (1, r#"{"message":"Branch not protected"}"#),
        (1, r#"{"checks":[{"context":"gate"}]}"#),
        (0, "not json"),
        (0, r#"{"contexts":[],"checks":[]}"#),
        (0, r#"{"strict":true}"#),
    ] {
        let gh = FakeGh::default();
        based_on_trunk(&gh, "7");
        gh.on(&["api", PROTECTION], code, answer);
        gh.on(&["pr", "merge", "--auto", "--merge", "7"], 0, "");
        gh.on(
            &["pr", "view", "7", "--json", "autoMergeRequest,state"],
            0,
            MERGED_UNREQUESTED,
        );
        let o = pr_automerge(&gh, repo(), "7", "merge");
        assert_eq!(
            (o.code, o.lines),
            (3, vec![UNPROTECTED_LINE.to_string()]),
            "{code} {answer}"
        );
        assert_eq!(merge_calls(&gh), 0, "{:?}", gh.calls.borrow());
    }
    let no_base = FakeGh::default();
    let o = pr_automerge(&no_base, repo(), "7", "merge");
    assert_eq!(
        (o.code, o.lines),
        (3, vec!["unprotected: the pull request's base could not be read — run forge branch-protect repo-does-not-need-to-exist <base> <check>, naming a check its CI reports".to_string()])
    );
    assert_eq!(merge_calls(&no_base), 0);
    let contexts_only = FakeGh::default();
    based_on_trunk(&contexts_only, "7");
    contexts_only.on(&["api", PROTECTION], 0, r#"{"contexts":["gate"]}"#);
    pr_automerge(&contexts_only, repo(), "7", "merge");
    assert_eq!(merge_calls(&contexts_only), 1);
}

#[test_id(twjrb5k)]
#[test]
fn pr_arm_queue_reports_an_unprotected_batch_pr_without_failing() {
    let gh = FakeGh::default();
    gh.on(
        &[
            "pr",
            "list",
            "--state",
            "open",
            "--json",
            "number,headRefName,autoMergeRequest",
        ],
        0,
        r#"[{"number":1,"headRefName":"spira/queue/a","autoMergeRequest":null}]"#,
    );
    based_on_trunk(&gh, "1");
    gh.on(
        &["api", PROTECTION],
        1,
        r#"{"message":"Branch not protected"}"#,
    );
    gh.on(&["pr", "merge", "--auto", "--merge", "1"], 0, "");
    let o = pr_arm_queue(&gh, repo(), "merge");
    assert_eq!((o.code, o.lines), (0, vec!["unprotected 1".to_string()]));
    assert_eq!(merge_calls(&gh), 0);
}

#[test_id(t4z21z2)]
#[test]
fn branch_protect_requires_each_named_check() {
    let gh = FakeGh::default();
    gh.on(
        &[
            "api",
            "repos/{owner}/{repo}/branches/main/protection",
            "--method",
            "PUT",
            "--input",
            "-",
        ],
        0,
        "{}",
    );
    assert_eq!(
        branch_protect(&gh, repo(), "main", &["test", "infra"], "15368").code,
        0
    );
    let inputs = gh.inputs.borrow();
    let body: serde_json::Value = serde_json::from_slice(inputs[0].as_ref().unwrap()).unwrap();
    let checks = body["required_status_checks"]["checks"].as_array().unwrap();
    let contexts: Vec<&str> = checks
        .iter()
        .map(|c| c["context"].as_str().unwrap())
        .collect();
    assert_eq!(contexts, ["test", "infra"]);
    assert!(checks.iter().all(|c| c["app_id"] == 15368));
    let none = FakeGh::default();
    assert_ne!(branch_protect(&none, repo(), "main", &[], "15368").code, 0);
    assert!(none.calls.borrow().is_empty());
}

#[test_id(tvnzvu5)]
#[test]
fn pr_arm_queue_arms_only_unarmed_batch_prs() {
    let gh = FakeGh::default();
    gh.on(
        &[
            "pr",
            "list",
            "--state",
            "open",
            "--json",
            "number,headRefName,autoMergeRequest",
        ],
        0,
        r#"[{"number":1,"headRefName":"spira/queue/a","autoMergeRequest":null},
            {"number":2,"headRefName":"spira/queue/b","autoMergeRequest":{"mergeMethod":"MERGE"}},
            {"number":3,"headRefName":"spira/sp-x","autoMergeRequest":null}]"#,
    );
    protected(&gh, "1");
    gh.on(&["pr", "merge", "--auto", "--merge", "1"], 0, "");
    gh.on(
        &["pr", "view", "1", "--json", "autoMergeRequest,state"],
        0,
        ARMED,
    );
    let o = pr_arm_queue(&gh, repo(), "merge");
    assert_eq!((o.code, o.lines), (0, vec!["armed 1".to_string()]));
    let none = FakeGh::default();
    protected(&none, "1");
    none.on(
        &[
            "pr",
            "list",
            "--state",
            "open",
            "--json",
            "number,headRefName,autoMergeRequest",
        ],
        0,
        r#"[{"number":1,"headRefName":"spira/queue/a","autoMergeRequest":null}]"#,
    );
    let o = pr_arm_queue(&none, repo(), "merge");
    assert_eq!((o.code, o.lines), (1, vec!["failed 1".to_string()]));
}

// ── run-metadata: both last-activity lines, per forge.sh's own double-print ─────────────

#[test_id(t32961w)]
#[test]
fn run_metadata_prints_started_at_then_both_last_activity_lines() {
    let gh = FakeGh::default();
    gh.on(
        &["api", "repos/{owner}/{repo}/actions/runs/9"],
        0,
        r#"{"run_started_at":"2026-09-29T00:00:00Z","updated_at":"2026-09-29T00:05:00Z"}"#,
    );
    gh.on(
        &["api", "repos/{owner}/{repo}/actions/runs/9/jobs"],
        0,
        r#"{"jobs":[{"started_at":"2026-09-29T00:01:00Z","completed_at":"2026-09-29T00:10:00Z","steps":[]}]}"#,
    );
    let out = run_metadata(&gh, repo(), "9");
    let la: Vec<&String> = out
        .lines
        .iter()
        .filter(|l| l.starts_with("last-activity:"))
        .collect();
    assert_eq!(la.len(), 2, "the run-level and jobs-level last-activity both print; a reader takes the last one: {out:?}", out = out.lines);
    assert!(out.lines[0].starts_with("started-at:"));
}

#[test_id(tb58pqe)]
#[test]
fn run_metadata_reports_the_runs_own_status() {
    let gh = FakeGh::default();
    gh.on(
        &["api", "repos/{owner}/{repo}/actions/runs/9"],
        0,
        r#"{"status":"queued","run_started_at":"2026-09-29T00:00:00Z"}"#,
    );
    let out = run_metadata(&gh, repo(), "9");
    assert!(
        out.lines.contains(&"run-status: queued".to_string()),
        "{:?}",
        out.lines
    );
}

#[test_id(tbk77vw)]
#[test]
fn run_metadata_names_the_job_and_step_in_progress() {
    let gh = FakeGh::default();
    gh.on(
        &["api", "repos/{owner}/{repo}/actions/runs/9"],
        0,
        r#"{"run_started_at":"2026-09-29T00:00:00Z"}"#,
    );
    gh.on(
        &["api", "repos/{owner}/{repo}/actions/runs/9/jobs"],
        0,
        r#"{"jobs":[{"name":"lint","status":"completed","completed_at":"2026-09-29T00:02:00Z","steps":[]},{"name":"test","status":"completed","completed_at":"2026-09-29T00:03:00Z","steps":[]},{"name":"unit","status":"in_progress","started_at":"2026-09-29T00:01:00Z","steps":[{"name":"checkout","status":"completed"},{"name":"pytest","status":"in_progress"}]}]}"#,
    );
    let out = run_metadata(&gh, repo(), "9");
    assert!(
        out.lines
            .contains(&"running-step: unit / pytest".to_string()),
        "{:?}",
        out.lines
    );
}

#[test_id(toass2n)]
#[test]
fn run_metadata_reads_declared_timeout_and_live_job_log_activity() {
    let gh = FakeGh::default();
    gh.on(
        &["api", "repos/{owner}/{repo}/actions/runs/9"],
        0,
        r#"{"run_started_at":"2026-09-29T00:00:00Z","updated_at":"2026-09-29T00:05:00Z","path":".github/workflows/gate.yml@refs/heads/b","head_sha":"abc"}"#,
    );
    gh.on(
        &[
            "api",
            "-H",
            "Accept: application/vnd.github.raw",
            "repos/{owner}/{repo}/contents/.github/workflows/gate.yml?ref=abc",
        ],
        0,
        "jobs:\n  a:\n    timeout-minutes: 30\n  b:\n    timeout-minutes: 90 # long\n",
    );
    gh.on(
        &["api", "repos/{owner}/{repo}/actions/runs/9/jobs"],
        0,
        r#"{"jobs":[{"id":5,"status":"in_progress","started_at":"2026-09-29T00:01:00Z","steps":[]}]}"#,
    );
    gh.on(
        &["api", "repos/{owner}/{repo}/actions/jobs/5/logs"],
        0,
        "2026-09-29T00:02:00.1234567Z a\n2026-09-29T00:40:00.7654321Z b\n\n",
    );
    let out = run_metadata(&gh, repo(), "9").lines;
    assert!(out.contains(&"timeout-sec: 5400".to_string()), "{out:?}");
    assert_eq!(
        out.last().unwrap(),
        &format!("last-activity: {}", epoch("2026-09-29T00:40:00Z")),
        "{out:?}"
    );
}

// ── batch-ci-status ───────────────────────────────────────────────────────────────────────

#[test_id(tcm9kjx)]
#[test]
fn batch_ci_status_no_run_says_runs_zero() {
    let gh = FakeGh::default();
    gh.on(
        &[
            "run",
            "list",
            "--branch",
            "b",
            "--workflow",
            "Gate",
            "--json",
            "databaseId,attempt,conclusion,status,updatedAt,headSha,url",
            "--limit",
            "1",
        ],
        0,
        "[]",
    );
    let out = batch_ci_status(&gh, &NoProc, repo(), "Gate", "b", &Finished::new());
    assert_eq!((out.code, out.lines), (0, vec!["runs: 0".to_string()]));
}

#[test_id(txrvuf9)]
#[test]
fn batch_ci_status_failed_run_list_fails() {
    let gh = FakeGh::default();
    gh.on(
        &[
            "run",
            "list",
            "--branch",
            "b",
            "--workflow",
            "Gate",
            "--json",
            "databaseId,attempt,conclusion,status,updatedAt,headSha,url",
            "--limit",
            "1",
        ],
        1,
        "HTTP 403",
    );
    let out = batch_ci_status(&gh, &NoProc, repo(), "Gate", "b", &Finished::new());
    assert_ne!(out.code, 0);
    assert!(
        out.lines.iter().any(|l| l.contains("HTTP 403")),
        "{:?}",
        out.lines
    );
}

#[test_id(tivb4t9)]
#[test]
fn batch_ci_status_reports_queued_since_from_jobs() {
    let gh = FakeGh::default();
    gh.on(
        &[
            "run",
            "list",
            "--branch",
            "b",
            "--workflow",
            "Gate",
            "--json",
            "databaseId,attempt,conclusion,status,updatedAt,headSha,url",
            "--limit",
            "1",
        ],
        0,
        r#"[{"databaseId":3}]"#,
    );
    gh.on(
        &["api", "repos/{owner}/{repo}/actions/runs/3/jobs"],
        0,
        r#"{"jobs":[{"status":"queued","created_at":"2026-09-29T00:00:00Z"}]}"#,
    );
    let out = batch_ci_status(&gh, &NoProc, repo(), "Gate", "b", &Finished::new());
    assert!(out.lines.contains(&"run-id: 3".to_string()));
    assert!(out.lines.iter().any(|l| l.starts_with("queued-since:")));
}

#[test_id(tajx19e)]
#[test]
fn run_id_picks_the_gate_run_not_the_newest_run_of_another_workflow() {
    let gh = FakeGh::default();
    fn list(wf: Option<&str>) -> Vec<&str> {
        let mut a = vec!["run", "list", "--branch", "b"];
        if let Some(w) = wf {
            a.extend(["--workflow", w]);
        }
        a.extend([
            "--json",
            "databaseId",
            "--limit",
            "1",
            "-q",
            ".[0].databaseId",
        ]);
        a
    }
    gh.on(&list(None), 0, "9\n");
    gh.on(&list(Some("Gate")), 0, "3\n");
    let out = run_id(&gh, repo(), "Gate", "b");
    assert_eq!(out.lines, vec!["3".to_string()]);
}

// ── dispatch requires a ref ──────────────────────────────────────────────────────────────

#[test_id(thrc10d)]
#[test]
fn dispatch_refuses_without_a_ref() {
    let gh = FakeGh::default();
    let out = dispatch(&gh, repo(), "Gate", "", "some-suite");
    assert_eq!(out.code, 1);
}

// ── force-cancel names the VM it orphans ─────────────────────────────────────────────────

#[test_id(tef9eu8)]
#[test]
fn force_cancel_posts_the_force_cancel_endpoint_after_reading_the_jobs() {
    let gh = FakeGh::default();
    gh.on(
        &["api", "repos/{owner}/{repo}/actions/runs/9/jobs"],
        0,
        r#"{"jobs":[{"labels":["self-hosted","runner-a"]},{"labels":["runner-a"]}]}"#,
    );
    gh.on(
        &[
            "api",
            "--method",
            "POST",
            "repos/{owner}/{repo}/actions/runs/9/force-cancel",
        ],
        0,
        "",
    );
    let out = force_cancel(&gh, repo(), "9");
    assert_eq!(out.code, 0);
    let calls = gh.calls.borrow();
    assert_eq!(calls.len(), 2);
    assert!(
        calls[0].last().unwrap().ends_with("/jobs"),
        "jobs are read before the cancel: {calls:?}"
    );
    assert!(calls[1].last().unwrap().ends_with("/force-cancel"));
}

#[test_id(tguoxfh)]
#[test]
fn force_cancel_still_cancels_when_the_jobs_are_unreadable_and_refuses_without_a_run() {
    let gh = FakeGh::default();
    gh.on(
        &[
            "api",
            "--method",
            "POST",
            "repos/{owner}/{repo}/actions/runs/9/force-cancel",
        ],
        0,
        "",
    );
    assert_eq!(force_cancel(&gh, repo(), "9").code, 0);
    let gh = FakeGh::default();
    assert_eq!(force_cancel(&gh, repo(), "").code, 1);
    assert!(gh.calls.borrow().is_empty());
}

// ── workflow-rerun ───────────────────────────────────────────────────────────────────────

fn rerun_gh(conclusion: &str, jobs: &str) -> FakeGh {
    let gh = FakeGh::default();
    gh.on(&["api", "repos/{owner}/{repo}/actions/runs/9"], 0, &format!(r#"{{"status":"completed","conclusion":"{conclusion}","head_sha":"abc","path":".github/workflows/gate.yml"}}"#));
    gh.on(
        &["api", "repos/{owner}/{repo}/actions/runs/9/jobs"],
        0,
        jobs,
    );
    gh.on(
        &["run", "view", "9", "--json", "status", "-q", ".status"],
        0,
        "completed",
    );
    gh.on(&["run", "rerun", "9"], 0, "");
    gh
}

fn rerun_called(gh: &FakeGh) -> bool {
    gh.calls.borrow().iter().any(|c| {
        c.first().map(String::as_str) == Some("run")
            && c.get(1).map(String::as_str) == Some("rerun")
    })
}

const STATUS_VIEW: [&str; 6] = ["run", "view", "9", "--json", "status", "-q"];

fn status_view_args() -> Vec<&'static str> {
    let mut a = STATUS_VIEW.to_vec();
    a.push(".status");
    a
}

fn index_of(gh: &FakeGh, pred: impl Fn(&[String]) -> bool) -> Option<usize> {
    gh.calls.borrow().iter().position(|c| pred(c))
}

fn is_rerun(c: &[String]) -> bool {
    c.get(1).map(String::as_str) == Some("rerun")
}

#[test_id(tqsyoqs)]
#[test]
fn workflow_rerun_of_a_decided_run_is_refused_with_the_unchanged_inputs() {
    for concl in ["success", "failure"] {
        let gh = rerun_gh(
            concl,
            r#"{"jobs":[{"name":"suites","conclusion":"failure"}]}"#,
        );
        assert_eq!(workflow_rerun(&gh, repo(), "9").code, 3, "{concl}");
        assert!(!rerun_called(&gh), "{concl}: must not reach gh run rerun");
        let why = rerun_refusal(&gh, repo(), "9").unwrap();
        assert!(
            why.contains("abc") && why.contains("gate.yml") && why.contains("no input changed"),
            "{why}"
        );
    }
}

#[test_id(ts3pvz1)]
#[test]
fn the_flip_flag_reruns_a_failed_run_on_its_first_attempt_only() {
    let at = |attempt: u32| {
        let gh = rerun_gh(
            "failure",
            r#"{"jobs":[{"name":"suites","conclusion":"failure"}]}"#,
        );
        gh.on_in_turn(&["api", "repos/{owner}/{repo}/actions/runs/9"], &[&format!(r#"{{"status":"completed","conclusion":"failure","run_attempt":{attempt},"head_sha":"abc","path":".github/workflows/gate.yml"}}"#)]);
        gh
    };
    let flip = |gh: &FakeGh| {
        crate::client::workflow_rerun_verb(gh, repo(), &["9".to_string(), "--flip".to_string()])
    };

    let first = at(1);
    assert_eq!(flip(&first).code, 0);
    assert!(index_of(&first, is_rerun).is_some());

    let second = at(2);
    crate::diag::take();
    assert_eq!(flip(&second).code, 3);
    assert!(index_of(&second, is_rerun).is_none());
    let why = crate::diag::take().join("\n");
    assert!(why.contains("attempt 2"), "{why}");
}

const LOST_RUNNER_JOBS: &str = r#"{"jobs":[{"name":"suites","id":99,"conclusion":"failure","steps":[{"name":"Download binaries","conclusion":"cancelled"},{"name":"Suites","conclusion":"skipped"}]}]}"#;
const PROVISION_JOBS: &str = r#"{"jobs":[{"name":"provision","id":98,"conclusion":"failure","steps":[{"name":"Provision","conclusion":"failure"}]},{"name":"suites","id":99,"conclusion":"skipped"}]}"#;
const FAULT_LOG_JOBS: &str = r#"{"jobs":[{"name":"suites","id":99,"conclusion":"failure","steps":[{"name":"Suites","conclusion":"failure"}]}]}"#;

fn rerun_gh_with_log(jobs: &str, log: &str) -> FakeGh {
    let gh = rerun_gh("failure", jobs);
    gh.on(
        &["api", "repos/{owner}/{repo}/actions/jobs/99/logs"],
        0,
        log,
    );
    gh.on(
        &[
            "run",
            "list",
            "--branch",
            "b",
            "--workflow",
            "Gate",
            "--json",
            "databaseId,attempt,status,conclusion,headSha,url",
            "--limit",
            "1",
        ],
        0,
        r#"[{"databaseId":9,"status":"completed","conclusion":"failure"}]"#,
    );
    gh
}

#[test_id(tm4cl7q)]
#[test]
fn workflow_rerun_serves_a_run_that_never_tested_its_tree() {
    let shapes = [
        ("lost runner", LOST_RUNNER_JOBS, ""),
        ("failed provision", PROVISION_JOBS, ""),
        (
            "gate fault log",
            FAULT_LOG_JOBS,
            "gate: HARNESS FAULT (batch rc=2)\n",
        ),
    ];
    for (name, jobs, log) in shapes {
        let gh = rerun_gh_with_log(jobs, log);
        assert_eq!(workflow_rerun(&gh, repo(), "9").code, 0, "{name}");
        assert!(rerun_called(&gh), "{name}");
    }
}

#[test_id(tr9wk2d)]
#[test]
fn check_status_and_workflow_rerun_agree_on_which_failed_runs_were_never_tested() {
    let shapes = [
        ("lost runner", LOST_RUNNER_JOBS, "", true),
        ("failed provision", PROVISION_JOBS, "", true),
        (
            "gate fault log",
            FAULT_LOG_JOBS,
            "gate: HARNESS FAULT (batch rc=2)\n",
            true,
        ),
        (
            "real failed suite",
            FAULT_LOG_JOBS,
            "FAIL: some_test\n",
            false,
        ),
    ];
    for (name, jobs, log, untested) in shapes {
        let gh = rerun_gh_with_log(jobs, log);
        let status =
            check_status(&gh, &NoProc, repo(), "Gate", "b", &Finished::new()).lines[0].clone();
        assert_eq!(
            status != "red",
            untested,
            "{name}: check_status said {status}"
        );
        assert_eq!(
            rerun_refusal(&gh, repo(), "9").is_none(),
            untested,
            "{name}"
        );
    }
}

#[test_id(t0ux8uz)]
#[test]
fn workflow_rerun_still_serves_a_fault_and_an_unreadable_run() {
    let faulted = rerun_gh(
        "failure",
        r#"{"jobs":[{"name":"suites","conclusion":"cancelled"}]}"#,
    );
    assert_eq!(workflow_rerun(&faulted, repo(), "9").code, 0);
    assert!(rerun_called(&faulted));
    let cancelled = rerun_gh("cancelled", r#"{"jobs":[]}"#);
    assert_eq!(workflow_rerun(&cancelled, repo(), "9").code, 0);
    let unreadable = FakeGh::default();
    unreadable.on(&["run", "rerun", "9"], 0, "");
    assert_eq!(workflow_rerun(&unreadable, repo(), "9").code, 0);
    assert!(rerun_called(&unreadable));
}

#[test_id(tyrjxll)]
#[test]
fn workflow_rerun_serves_a_suites_job_killed_acquiring_the_image_not_a_failed_suite() {
    let killed = rerun_gh(
        "failure",
        r#"{"jobs":[{"name":"suites","conclusion":"failure","steps":[{"name":"Acquire the test image","conclusion":"failure"},{"name":"Suites","conclusion":"skipped"}]}]}"#,
    );
    assert_eq!(workflow_rerun(&killed, repo(), "9").code, 0);
    assert!(rerun_called(&killed));
    let real = rerun_gh(
        "failure",
        r#"{"jobs":[{"name":"suites","conclusion":"failure","steps":[{"name":"Acquire the test image","conclusion":"success"},{"name":"Suites","conclusion":"failure"}]}]}"#,
    );
    assert_eq!(workflow_rerun(&real, repo(), "9").code, 3);
    assert!(!rerun_called(&real));
}

// ── stranded-runners ─────────────────────────────────────────────────────────────────────

const NOW: u64 = 1_790_640_000 + 3600;
const RUNS: &[&str] = &["api", "repos/{owner}/{repo}/actions/runs?per_page=50"];
const RUNNERS: &[&str] = &["api", "repos/{owner}/{repo}/actions/runners?per_page=100"];
const ORG_RUNNERS: &[&str] = &["api", "orgs/{owner}/actions/runners?per_page=100"];
const JOBS: &[&str] = &[
    "api",
    "repos/{owner}/{repo}/actions/runs/9001/jobs?per_page=100",
];
const JOBS_UNPAGED: &[&str] = &["api", "repos/{owner}/{repo}/actions/runs/9001/jobs"];

fn stranded_fixture(age: u64, labels: &str, runners: &str) -> FakeGh {
    let gh = FakeGh::default();
    gh.on(
        RUNS,
        0,
        r#"{"workflow_runs":[{"id":9001,"status":"in_progress"}]}"#,
    );
    let created = crate::time::epoch("2026-09-29T00:00:00Z") + 3600 - age;
    let ts = {
        let d = created - 1_790_640_000;
        format!(
            "2026-09-29T{:02}:{:02}:{:02}Z",
            d / 3600,
            d % 3600 / 60,
            d % 60
        )
    };
    let jobs = format!(
        r#"{{"jobs":[{{"name":"suites","status":"queued","created_at":"{ts}","labels":{labels}}}]}}"#
    );
    gh.on(JOBS, 0, &jobs);
    gh.on(JOBS_UNPAGED, 0, &jobs);
    gh.on(RUNNERS, 0, runners);
    gh.on(ORG_RUNNERS, 0, r#"{"total_count":0,"runners":[]}"#);
    gh
}

fn stranded_jobs(gh: &FakeGh, jobs: &str) {
    gh.answers.borrow_mut().retain(|(p, ..)| {
        p.iter().map(String::as_str).ne(JOBS.iter().copied())
            && p.iter()
                .map(String::as_str)
                .ne(JOBS_UNPAGED.iter().copied())
    });
    gh.on(JOBS, 0, jobs);
    gh.on(JOBS_UNPAGED, 0, jobs);
}

const QUEUED_OLD: &str = r#"{"name":"suites","status":"queued","created_at":"2026-09-29T00:00:00Z","labels":["self-hosted","spira-run-9001"]}"#;

#[test_id(tzhc040)]
#[test]
fn stranded_unregistered_runner_fires_without_waiting_for_the_clock() {
    let gh = stranded_fixture(
        360,
        r#"["self-hosted","spira-run-9001"]"#,
        r#"{"runners":[]}"#,
    );
    let out = stranded_runners(&gh, repo(), NOW, 300);
    assert_eq!(
        out.lines,
        vec![
            r#"STRANDED run=9001 job="suites" label=spira-run-9001 queued=360s runner=none vmid=?"#
        ]
    );
}

#[test_id(tkbwwk4)]
#[test]
fn stranded_offline_runner_names_runner_and_vmid() {
    let gh = stranded_fixture(
        360,
        r#"["self-hosted","spira-run-9001"]"#,
        r#"{"runners":[{"name":"eph-133742","status":"offline","labels":[{"name":"self-hosted"},{"name":"spira-run-9001"}]}]}"#,
    );
    let out = stranded_runners(&gh, repo(), NOW, 300);
    assert_eq!(out.lines.len(), 1);
    assert!(
        out.lines[0].contains("runner=eph-133742 vmid=133742"),
        "{:?}",
        out.lines
    );
}

#[test_id(tyd4eh8)]
#[test]
fn stranded_is_silent_for_online_young_or_hosted_jobs() {
    let online = r#"{"runners":[{"name":"eph-1337","status":"online","labels":[{"name":"spira-run-9001"}]}]}"#;
    let g = stranded_fixture(360, r#"["self-hosted","spira-run-9001"]"#, online);
    assert!(stranded_runners(&g, repo(), NOW, 300).lines.is_empty());
    let g = stranded_fixture(
        30,
        r#"["self-hosted","spira-run-9001"]"#,
        r#"{"runners":[]}"#,
    );
    assert!(stranded_runners(&g, repo(), NOW, 300).lines.is_empty());
    let g = stranded_fixture(360, r#"["ubuntu-latest"]"#, r#"{"runners":[]}"#);
    assert!(stranded_runners(&g, repo(), NOW, 300).lines.is_empty());
}

#[test_id(txcjxky)]
#[test]
fn stranded_unreadable_runs_is_an_error_not_a_guess() {
    let out = stranded_runners(&FakeGh::default(), repo(), NOW, 300);
    assert!(out.lines.is_empty() && out.code != 0);
}

#[test_id(tstr0a1)]
#[test]
fn stranded_run_with_a_job_in_progress_is_not_stranded() {
    let gh = stranded_fixture(
        360,
        r#"["self-hosted","spira-run-9001"]"#,
        r#"{"runners":[]}"#,
    );
    stranded_jobs(
        &gh,
        &format!(
            r#"{{"jobs":[{QUEUED_OLD},{{"name":"build","status":"in_progress","created_at":"2026-09-29T00:00:00Z","labels":["self-hosted"]}}]}}"#
        ),
    );
    let out = stranded_runners(&gh, repo(), NOW, 300);
    assert!(out.code == 0 && out.lines.is_empty(), "{:?}", out.lines);
}

#[test_id(tstr0a2)]
#[test]
fn stranded_failed_repo_or_org_runner_listing_is_an_error() {
    for failing in [RUNNERS, ORG_RUNNERS] {
        let gh = stranded_fixture(
            360,
            r#"["self-hosted","spira-run-9001"]"#,
            r#"{"runners":[]}"#,
        );
        gh.answers
            .borrow_mut()
            .retain(|(p, ..)| p.iter().map(String::as_str).ne(failing.iter().copied()));
        let out = stranded_runners(&gh, repo(), NOW, 300);
        assert!(out.code != 0 && out.lines.is_empty(), "{failing:?}");
    }
}

#[test_id(tstr0a3)]
#[test]
fn stranded_online_runner_only_in_the_org_listing_is_not_stranded() {
    let gh = stranded_fixture(
        360,
        r#"["self-hosted","spira-run-9001"]"#,
        r#"{"runners":[]}"#,
    );
    gh.answers
        .borrow_mut()
        .retain(|(p, ..)| p.iter().map(String::as_str).ne(ORG_RUNNERS.iter().copied()));
    gh.on(ORG_RUNNERS, 0, r#"{"total_count":1,"runners":[{"name":"eph-1","status":"online","labels":[{"name":"spira-run-9001"}]}]}"#);
    let out = stranded_runners(&gh, repo(), NOW, 300);
    assert!(out.code == 0 && out.lines.is_empty(), "{:?}", out.lines);
}

#[test_id(tstr0a4)]
#[test]
fn stranded_listing_cut_short_of_its_total_is_an_error() {
    let gh = stranded_fixture(
        360,
        r#"["self-hosted","spira-run-9001"]"#,
        r#"{"total_count":150,"runners":[]}"#,
    );
    let out = stranded_runners(&gh, repo(), NOW, 300);
    assert!(out.code != 0 && out.lines.is_empty());
}

// ── per-repo gate workflow ───────────────────────────────────────────────────────────────

#[test_id(tl3fw65)]
#[test]
fn check_status_reads_the_named_workflow_so_a_ci_repo_goes_green() {
    let gh = FakeGh::default();
    gh.on(
        &[
            "run",
            "list",
            "--branch",
            "b",
            "--workflow",
            "CI",
            "--json",
            "databaseId,attempt,status,conclusion,headSha,url",
            "--limit",
            "1",
        ],
        0,
        r#"[{"databaseId":7,"status":"completed","conclusion":"success"}]"#,
    );
    gh.on(
        &["api", "repos/{owner}/{repo}/actions/runs/7/jobs"],
        0,
        r#"{"jobs":[]}"#,
    );
    assert_eq!(
        check_status(&gh, &NoProc, repo(), "CI", "b", &Finished::new()).lines[0],
        "green"
    );
    assert_eq!(
        check_status(&gh, &NoProc, repo(), "Gate", "b", &Finished::new()).lines[0],
        "pending"
    );
}

#[test_id(tzrvjqv)]
#[test]
fn every_run_list_verb_filters_on_the_workflow_it_is_given() {
    let gh = FakeGh::default();
    runs_for_branch(&gh, repo(), "CI", "b");
    runs_queue_branches(&gh, repo(), "CI");
    batch_ci_status(&gh, &NoProc, repo(), "CI", "b", &Finished::new());
    dispatch(&gh, repo(), "CI", "main", "s");
    let calls = gh.calls.borrow();
    assert!(calls.len() >= 4);
    for c in calls.iter() {
        assert!(!c.iter().any(|a| a == "Gate"), "{c:?}");
        assert!(c.iter().any(|a| a == "CI"), "{c:?}");
    }
}

#[test_id(tqc2jhf)]
#[test]
fn workflow_for_picks_the_repos_pair_else_the_default() {
    let t = "deck=CI pokedumpster=CI2";
    assert_eq!(workflow_for("Gate", t, Some("deck")), "CI");
    assert_eq!(workflow_for("Gate", t, Some("pokedumpster")), "CI2");
    assert_eq!(workflow_for("Gate", t, Some("deckdumpster")), "Gate");
    assert_eq!(workflow_for("Gate", t, None), "Gate");
    assert_eq!(workflow_for("Gate", "", Some("deck")), "Gate");
    assert_eq!(workflow_for("Gate", "deck=", Some("deck")), "Gate");
}

// ── pr-create: one open PR per installation per repo ──────────────────────────────────

const LIST_MINE: &[&str] = &[
    "pr",
    "list",
    "--state",
    "open",
    "--author",
    "@me",
    "--json",
    "number,headRefName",
];
const CREATE: &[&str] = &[
    "pr",
    "create",
    "--head",
    "spira/queue/b",
    "--base",
    "main",
    "--title",
    "t",
    "--body-file",
    "-",
];

fn creatable(open_json: &str) -> FakeGh {
    let gh = FakeGh::default();
    gh.on(LIST_MINE, 0, open_json);
    gh.on(CREATE, 0, "");
    gh.on(
        &[
            "pr",
            "view",
            "spira/queue/b",
            "--json",
            "number",
            "-q",
            ".number",
        ],
        0,
        "9\n",
    );
    gh
}

fn created(gh: &FakeGh) -> bool {
    gh.calls
        .borrow()
        .iter()
        .any(|c| c.iter().map(String::as_str).eq(CREATE.iter().copied()))
}

#[test_id(t091mdr)]
#[test]
fn pr_create_refuses_a_second_open_installation_pr_and_opens_nothing() {
    let gh = creatable(r#"[{"number":22,"headRefName":"spira/queue/a"}]"#);
    let out = pr_create(&gh, repo(), "spira/queue/b", "main", "t", b"", "");
    assert_eq!(out.code, 1);
    assert_eq!(out.lines, vec![String::new()]);
    assert!(!created(&gh));
}

#[test_id(t5upgj2)]
#[test]
fn pr_create_with_the_override_opens_the_second_pr() {
    let gh = creatable(r#"[{"number":22,"headRefName":"spira/queue/a"}]"#);
    let out = pr_create(
        &gh,
        repo(),
        "spira/queue/b",
        "main",
        "t",
        b"",
        "expunge fix",
    );
    assert_eq!((out.code, out.lines), (0, vec!["9".to_string()]));
    assert!(created(&gh));
}

#[test_id(tkpmu05)]
#[test]
fn pr_create_opens_when_the_only_open_prs_are_another_authors() {
    let gh = creatable("[]");
    assert_eq!(
        pr_create(&gh, repo(), "spira/queue/b", "main", "t", b"", "").lines,
        vec!["9".to_string()]
    );
    assert!(created(&gh));
}

#[test_id(t9h8cdf)]
#[test]
fn pr_create_refuses_when_the_listing_cannot_be_read() {
    let gh = FakeGh::default();
    gh.on(CREATE, 0, "");
    assert_eq!(
        pr_create(&gh, repo(), "spira/queue/b", "main", "t", b"", "").code,
        1
    );
    assert!(!created(&gh));
}

#[test_id(ta8fbtu)]
#[test]
fn pr_create_names_a_missing_gh_as_the_cause() {
    let gh = FakeGh::default();
    gh.on(LIST_MINE, 127, "");
    let out = pr_preflight(&gh, repo(), "spira/queue/b", "");
    assert_eq!(out.code, 1);
    assert!(!created(&gh));
}

#[test_id(tkqujrt)]
#[test]
fn pr_create_that_fails_says_what_gh_printed_on_one_line_without_credentials() {
    let view = [
        "pr",
        "view",
        "spira/queue/b",
        "--json",
        "number",
        "-q",
        ".number",
    ];
    let printed =
        "HTTP 403: rate limit exceeded\nremote https://bot:hunter2@example.com/r.git token=s3cret";
    for failing in [CREATE, &view] {
        let gh = FakeGh::default();
        gh.on(LIST_MINE, 0, "[]");
        gh.on_err(failing, 1, "", printed);
        gh.on(CREATE, 0, "");
        crate::diag::take();
        let out = pr_create(&gh, repo(), "spira/queue/b", "main", "t", b"", "");
        assert_eq!(out.code, 1);
        let said = crate::diag::take();
        assert_eq!(said.len(), 1, "{said:?}");
        assert!(
            said[0].contains(
                "HTTP 403: rate limit exceeded | remote https://***@example.com/r.git token=***"
            ),
            "{}",
            said[0]
        );
        assert!(!said[0].contains('\n'), "{}", said[0]);
    }
}

#[test_id(tu8xije)]
#[test]
fn pr_preflight_makes_no_create_call() {
    let gh = creatable("[]");
    assert_eq!(pr_preflight(&gh, repo(), "spira/queue/b", "").code, 0);
    assert!(!created(&gh));
}

#[test_id(t837hq4)]
#[test]
fn no_round_image_verb_is_known() {
    let dir = testkit::TempDir::new("forge-ami-verbs");
    let mut env = spira_config::process::fixture_metrics_env(dir.path(), "", &[]);
    env.retain(|(k, _)| matches!(*k, "SPIRA_TOML" | "SPIRA_HOME"));
    let edits: Vec<(&str, Option<&str>)> =
        env.iter().map(|(k, v)| (*k, Some(v.as_str()))).collect();
    let _env = testkit::env(&edits);
    for gone in [
        "ami-runs",
        "ami-dispatch",
        "ami-result",
        "ami-at",
        "ami-log",
    ] {
        let _ = crate::diag::take();
        let args = ["x".to_string(), "aaaaaaa".to_string()];
        crate::client::dispatch(
            &FakeGh::default(),
            &NoProc,
            &Finished::new(),
            gone,
            repo(),
            &args,
            None,
        );
        let said = crate::diag::take().join("\n");
        assert!(
            said.contains(&format!("unknown command: {gone}")),
            "{gone}: {said}"
        );
        assert!(!crate::telemetry::OPERATIONS.contains(&gone), "{gone}");
    }
}

// ── the library seam ─────────────────────────────────────────────────────────────────────

#[test_id(t7tzy8a)]
#[test]
fn what_a_verb_says_on_stderr_reaches_the_in_process_caller() {
    let _ = crate::diag::take();
    let out = crate::cmds::dispatch(&FakeGh::default(), repo(), "gate.yml", "", "");
    assert_eq!(out.code, 1);
    assert_eq!(
        crate::diag::take(),
        vec!["forge: dispatch: ref required".to_string()]
    );
    assert!(crate::diag::take().is_empty(), "a take empties the buffer");
}

#[test_id(trkhv8u)]
#[test]
fn a_refused_rerun_names_its_reason_on_stderr() {
    let _ = crate::diag::take();
    let gh = FakeGh::default();
    gh.on(
        &["api", "repos/{owner}/{repo}/actions/runs/7"],
        0,
        r#"{"status":"completed","conclusion":"success","head_sha":"abc","path":"gate.yml"}"#,
    );
    let out = workflow_rerun(&gh, repo(), "7");
    assert_eq!(out.code, 3);
    let err = crate::diag::take();
    assert_eq!(err.len(), 1, "{err:?}");
    assert!(
        err[0].starts_with("forge: workflow-rerun refused: run 7 concluded success"),
        "{err:?}"
    );
}

#[test_id(ti8ezub)]
#[test]
fn only_the_default_name_runs_in_process_and_any_declared_path_is_a_stand_in() {
    use crate::client::{route_of, Route};
    assert_eq!(route_of(Path::new("forge")), Route::InProcess);
    assert_eq!(route_of(Path::new("")), Route::InProcess);
    assert_eq!(
        route_of(Path::new("fx/forge-fake.sh")),
        Route::Program("fx/forge-fake.sh".into())
    );
    assert_eq!(
        route_of(Path::new("fx/forge")),
        Route::Program("fx/forge".into())
    );
}

#[test_id(t4p3j2o)]
#[test]
fn a_stand_in_answers_with_its_code_stdout_stderr_and_reads_the_input() {
    let dir = testkit::TempDir::new("forge-stand-in");
    let bin = dir.path().join("forge-fake.sh");
    testkit::write_exe(
        &bin,
        "#!/bin/sh\necho \"$1 $2 $3\"\ncat\necho oops >&2\nexit 4\n",
    );
    let r = crate::client::run(
        &crate::client::Route::Program(bin),
        "pr-create",
        Path::new("r"),
        &["h"],
        Some(b"body\n"),
    );
    assert_eq!(
        r,
        crate::client::Reply {
            code: 4,
            out: "pr-create r h\nbody\n".into(),
            err: "oops\n".into()
        }
    );
    assert_eq!(r.stdout(), None);
}

#[test_id(tevcju8)]
#[test]
fn workflow_rerun_waits_for_the_cancelled_run_to_complete_before_the_rerun() {
    let gh = rerun_gh("cancelled", r#"{"jobs":[]}"#);
    gh.on_in_turn(
        &status_view_args(),
        &["in_progress", "in_progress", "in_progress", "completed"],
    );
    let slept = RefCell::new(Vec::new());
    let out =
        workflow_rerun_after_cancel(&gh, repo(), "9", Some(120), &|s| slept.borrow_mut().push(s));
    assert_eq!(out.code, 0);
    assert_eq!(*slept.borrow(), [2, 2]);
    let reads: Vec<usize> = gh
        .calls
        .borrow()
        .iter()
        .enumerate()
        .filter(|(_, c)| c.iter().map(String::as_str).eq(status_view_args()))
        .map(|(i, _)| i)
        .collect();
    assert_eq!(reads.len(), 4, "the first read, then the polls");
    let rerun = index_of(&gh, is_rerun).expect("rerun asked for");
    assert!(rerun > reads[3], "the rerun comes after the completed read");
    let cancel = index_of(&gh, |c| c.get(1).map(String::as_str) == Some("cancel")).unwrap();
    assert!(cancel < reads[1]);
}

#[test_id(tenwtff)]
#[test]
fn workflow_rerun_that_never_sees_the_run_complete_exits_4_and_does_not_rerun() {
    let gh = rerun_gh("cancelled", r#"{"jobs":[]}"#);
    gh.on_in_turn(
        &status_view_args(),
        &[
            "queued",
            "in_progress",
            "in_progress",
            "in_progress",
            "in_progress",
        ],
    );
    let _ = crate::diag::take();
    let slept = RefCell::new(0u64);
    let out = workflow_rerun_after_cancel(&gh, repo(), "9", Some(4), &|s| *slept.borrow_mut() += s);
    assert_eq!(out.code, 4);
    assert!(!rerun_called(&gh));
    assert_eq!(*slept.borrow(), 4);
    assert_eq!(
        crate::diag::take(),
        vec!["forge: workflow-rerun: run 9 still in_progress 4s after cancel".to_string()]
    );
}

#[test_id(t8gmv9x)]
#[test]
fn workflow_rerun_of_a_completed_run_never_polls_even_when_told_to_wait() {
    let gh = rerun_gh("cancelled", r#"{"jobs":[]}"#);
    let out = workflow_rerun_after_cancel(&gh, repo(), "9", Some(120), &|_| panic!("slept"));
    assert_eq!(out.code, 0);
    let reads = gh
        .calls
        .borrow()
        .iter()
        .filter(|c| c.iter().map(String::as_str).eq(status_view_args()))
        .count();
    assert_eq!(reads, 1);
    assert!(rerun_called(&gh));
}

#[test_id(t4idy4n)]
#[test]
fn workflow_rerun_without_the_flag_asks_for_the_rerun_straight_after_the_cancel() {
    let gh = rerun_gh("cancelled", r#"{"jobs":[]}"#);
    gh.on_in_turn(&status_view_args(), &["in_progress"]);
    assert_eq!(workflow_rerun(&gh, repo(), "9").code, 0);
    let calls = gh.calls.borrow();
    let cancel = calls
        .iter()
        .position(|c| c.get(1).map(String::as_str) == Some("cancel"))
        .unwrap();
    assert!(is_rerun(&calls[cancel + 1]));
}

#[test_id(t1nbnzl)]
#[test]
fn pr_list_mine_lists_this_installations_open_prs_with_their_branches() {
    let gh = FakeGh::default();
    gh.on(
        LIST_MINE,
        0,
        r#"[{"number":232,"headRefName":"spira/sp-a"},{"number":9,"headRefName":"spira/sp-b"}]"#,
    );
    let out = pr_list_mine(&gh, repo());
    assert_eq!(
        (out.code, out.lines),
        (
            0,
            vec!["232 spira/sp-a".to_string(), "9 spira/sp-b".to_string()]
        )
    );
}

#[test_id(tu363rk)]
#[test]
fn pr_list_mine_says_none_by_success_and_unreadable_by_exit_one() {
    let none = FakeGh::default();
    none.on(LIST_MINE, 0, "[]");
    assert_eq!(
        (
            pr_list_mine(&none, repo()).code,
            pr_list_mine(&none, repo()).lines.len()
        ),
        (0, 0)
    );
    let broken = FakeGh::default();
    broken.on(LIST_MINE, 1, "");
    assert_eq!(pr_list_mine(&broken, repo()).code, 1);
    let garbled = FakeGh::default();
    garbled.on(LIST_MINE, 0, "not json");
    assert_eq!(pr_list_mine(&garbled, repo()).code, 1);
}

#[test_id(tq6oa7k)]
#[test]
fn variable_set_hands_gh_the_value_on_stdin_and_never_in_argv() {
    let gh = FakeGh::default();
    gh.on(&["variable", "set", "NAME"], 0, "");
    let out = variable_set(&gh, repo(), "NAME", b"line one\nline two\n");
    assert_eq!(out.code, 0);
    assert_eq!(*gh.calls.borrow(), [vec!["variable", "set", "NAME"]]);
    assert_eq!(
        *gh.inputs.borrow(),
        [Some(b"line one\nline two\n".to_vec())]
    );
}

#[test_id(tx8h1w1)]
#[test]
fn a_failed_variable_set_exits_non_zero_with_what_gh_said() {
    let gh = FakeGh::default();
    gh.on(
        &["variable", "set", "NAME"],
        1,
        "HTTP 403: Resource not accessible by integration\n",
    );
    let _ = crate::diag::take();
    let out = variable_set(&gh, repo(), "NAME", b"v");
    assert_eq!(out.code, 1);
    let said = crate::diag::take().join("\n");
    assert!(said.contains("NAME") && said.contains("HTTP 403"), "{said}");
}

#[test_id(t9c17z0)]
#[test]
fn variable_set_refuses_an_empty_name_or_value_without_calling_gh() {
    let gh = FakeGh::default();
    assert_eq!(variable_set(&gh, repo(), "", b"v").code, 1);
    assert_eq!(variable_set(&gh, repo(), "NAME", b"").code, 1);
    assert!(gh.calls.borrow().is_empty());
}

#[test_id(tkmuev8)]
#[test]
fn the_verb_table_routes_variable_set_with_its_stdin() {
    let dir = testkit::TempDir::new("forge-variable-set-dispatch");
    let mut env = spira_config::process::fixture_metrics_env(dir.path(), "", &[]);
    env.retain(|(k, _)| matches!(*k, "SPIRA_TOML" | "SPIRA_HOME"));
    let edits: Vec<(&str, Option<&str>)> =
        env.iter().map(|(k, v)| (*k, Some(v.as_str()))).collect();
    let _env = testkit::env(&edits);
    let gh = FakeGh::default();
    gh.on(&["variable", "set", "NAME"], 0, "");
    let out = crate::client::dispatch(
        &gh,
        &NoProc,
        &Finished::new(),
        "variable-set",
        repo(),
        &["NAME".to_string()],
        Some(b"v\n"),
    );
    assert_eq!(out.code, 0, "{:?}", crate::diag::take());
    assert_eq!(*gh.inputs.borrow(), [Some(b"v\n".to_vec())]);
}

#[test_id(tpkss4f)]
#[test]
fn the_verb_table_passes_every_argument_after_the_base_to_branch_protect_as_a_check() {
    let dir = testkit::TempDir::new("forge-branch-protect-dispatch");
    let mut env = spira_config::process::fixture_metrics_env(dir.path(), "", &[]);
    env.retain(|(k, _)| matches!(*k, "SPIRA_TOML" | "SPIRA_HOME"));
    let edits: Vec<(&str, Option<&str>)> =
        env.iter().map(|(k, v)| (*k, Some(v.as_str()))).collect();
    let _env = testkit::env(&edits);
    let gh = FakeGh::default();
    gh.on(
        &[
            "api",
            "repos/{owner}/{repo}/branches/main/protection",
            "--method",
            "PUT",
            "--input",
            "-",
        ],
        0,
        "{}",
    );
    let args: Vec<String> = ["main", "test", "infra"]
        .iter()
        .map(|s| s.to_string())
        .collect();
    let out = crate::client::dispatch(
        &gh,
        &NoProc,
        &Finished::new(),
        "branch-protect",
        repo(),
        &args,
        None,
    );
    assert_eq!(out.code, 0, "{:?}", crate::diag::take());
    let body = String::from_utf8(gh.inputs.borrow()[0].clone().unwrap()).unwrap();
    assert!(
        body.contains(r#""context":"test""#)
            && body.contains(r#""context":"infra""#)
            && !body.contains("gate"),
        "{body}"
    );
}

// ── finished-run memo ────────────────────────────────────────────────────────────────────

/// Records each program it is asked to run; the job-id reader answers with two ids.
#[derive(Default)]
struct CountingProc {
    ran: RefCell<Vec<String>>,
    /// A script holding this text exits non-zero.
    broken: Option<&'static str>,
}

impl Proc for CountingProc {
    fn run(&self, program: &str, args: &[&str], _input: Option<&[u8]>) -> (i32, Vec<u8>) {
        self.ran.borrow_mut().push(program.to_string());
        let script = args.get(1).copied().unwrap_or_default();
        if self.broken.is_some_and(|text| script.contains(text)) {
            return (1, Vec::new());
        }
        let ids = script.contains("get('jobs'");
        (
            0,
            if ids {
                b"11\n12\n".to_vec()
            } else {
                Vec::new()
            },
        )
    }
}

type Verb = fn(&dyn Gh, &dyn Proc, &Path, &str, &str, &Finished) -> Out;

const STATUS_LIST: &[&str] = &[
    "run",
    "list",
    "--branch",
    "b",
    "--workflow",
    "Gate",
    "--json",
    "databaseId,attempt,status,conclusion,headSha,url",
    "--limit",
    "1",
];
const BATCH_LIST: &[&str] = &[
    "run",
    "list",
    "--branch",
    "b",
    "--workflow",
    "Gate",
    "--json",
    "databaseId,attempt,conclusion,status,updatedAt,headSha,url",
    "--limit",
    "1",
];
const RUN_JOBS: &[&str] = &["api", "repos/{owner}/{repo}/actions/runs/5/jobs"];

fn run_row(status: &str, conclusion: &str, attempt: u32) -> String {
    format!(
        r#"[{{"databaseId":5,"attempt":{attempt},"status":"{status}","conclusion":"{conclusion}","headSha":"abc","url":"https://x/5","updatedAt":"2026-01-01T00:00:00Z"}}]"#
    )
}

/// A run of two jobs, every read of it answering.
fn two_job_gh(list: &[&str], row: &str) -> FakeGh {
    let gh = FakeGh::default();
    gh.on(list, 0, row);
    gh.on(
        RUN_JOBS,
        0,
        r#"{"jobs":[{"id":11,"conclusion":"success"},{"id":12,"conclusion":"success"}]}"#,
    );
    gh.on(
        &["api", "repos/{owner}/{repo}/actions/runs/5/artifacts"],
        0,
        r#"{"artifacts":[]}"#,
    );
    for job in ["11", "12"] {
        gh.on(
            &[
                "api",
                &format!("repos/{{owner}}/{{repo}}/check-runs/{job}/annotations"),
            ],
            0,
            "[]",
        );
    }
    gh
}

/// One call's answer, the `gh` argvs it made and how many programs it ran.
fn observed(
    verb: Verb,
    gh: &FakeGh,
    finished: &Finished,
) -> (Vec<String>, Vec<Vec<String>>, usize) {
    let proc = CountingProc::default();
    gh.calls.borrow_mut().clear();
    let out = verb(gh, &proc, repo(), "Gate", "b", finished);
    let ran = proc.ran.borrow().len();
    (out.lines, gh.calls.take(), ran)
}

#[test_id(tuaebwb)]
#[test]
fn check_status_red_whose_failed_job_log_cannot_be_read_says_so() {
    const LOGS: &[&str] = &["api", "repos/{owner}/{repo}/actions/jobs/11/logs"];
    const NOT_FOUND: &str =
        "HTTP 404: Not Found (https://api.github.com/repos/o/r/actions/jobs/11/logs)";
    let named = format!("(gh exit 1: {NOT_FOUND})");
    for (code, why, err) in [
        (124, "(gh exit 124)", ""),
        (0, "(empty log)", ""),
        (
            1,
            named.as_str(),
            "\nHTTP 404: Not Found (https://api.github.com/repos/o/r/actions/jobs/11/logs)\n",
        ),
    ] {
        let gh = two_job_gh(STATUS_LIST, &run_row("completed", "failure", 1));
        gh.answers
            .borrow_mut()
            .retain(|(argv, ..)| argv.as_slice() != RUN_JOBS);
        gh.on(RUN_JOBS, 0, r#"{"jobs":[{"id":11,"name":"gate","conclusion":"failure","steps":[{"name":"Run CI","conclusion":"failure"}]}]}"#);
        gh.on_err(LOGS, code, "", err);
        let finished = Finished::new();
        let (lines, ..) = observed(check_status, &gh, &finished);
        assert_eq!(lines[0], "red");
        let unread = format!("step-log-unread: gate / Run CI {why}");
        assert!(lines.contains(&unread), "{lines:?}");
        assert!(
            !lines
                .iter()
                .any(|l| l.starts_with("fail-evidence:") || l.starts_with("step-log: ")),
            "{lines:?}"
        );
        gh.answers
            .borrow_mut()
            .retain(|(argv, ..)| argv.as_slice() != LOGS);
        gh.on(LOGS, 0, "served now\n");
        let (again, ..) = observed(check_status, &gh, &finished);
        assert!(
            again.contains(&"step-log: served now".to_string()),
            "{why}: {again:?}"
        );
        let (_, calls, _) = observed(check_status, &gh, &finished);
        assert_eq!(calls, vec![STATUS_LIST.to_vec()], "a read log is held");
    }
}

fn answers_a_finished_run_once(verb: Verb, list: &[&str], conclusion: &str) {
    let gh = two_job_gh(list, &run_row("completed", conclusion, 1));
    let finished = Finished::new();
    let (first, first_calls, first_ran) = observed(verb, &gh, &finished);
    assert!(
        first_calls.len() >= 4 && first_ran >= 3,
        "the fixture must reach jobs and annotations: {first_calls:?}"
    );
    let (again, calls, ran) = observed(verb, &gh, &finished);
    assert_eq!(calls, vec![list.to_vec()]);
    assert_eq!(ran, 0);
    assert_eq!(again, first);
}

#[test_id(tu2s78g)]
#[test]
fn check_status_answers_a_finished_green_run_from_the_run_list_alone_the_second_time() {
    answers_a_finished_run_once(check_status, STATUS_LIST, "success");
}

#[test_id(tgbq7qr)]
#[test]
fn batch_ci_status_answers_a_finished_failed_run_from_the_run_list_alone_the_second_time() {
    answers_a_finished_run_once(batch_ci_status, BATCH_LIST, "failure");
}

#[test_id(tc147q0)]
#[test]
fn a_rerun_at_a_higher_attempt_reads_jobs_and_annotations_again() {
    for (verb, list, conclusion) in [
        (check_status as Verb, STATUS_LIST, "success"),
        (batch_ci_status as Verb, BATCH_LIST, "failure"),
    ] {
        let gh = two_job_gh(list, &run_row("completed", conclusion, 2));
        gh.on_in_turn(list, &[&run_row("completed", conclusion, 1)]);
        let finished = Finished::new();
        let (_, first_calls, first_ran) = observed(verb, &gh, &finished);
        let (_, calls, ran) = observed(verb, &gh, &finished);
        assert_eq!((calls, ran), (first_calls, first_ran));
    }
}

#[test_id(t4lhxvr)]
#[test]
fn an_unfinished_run_or_a_failed_read_is_read_again_every_time() {
    let verbs = [
        (check_status as Verb, STATUS_LIST, "success"),
        (batch_ci_status as Verb, BATCH_LIST, "failure"),
    ];
    for (verb, list, conclusion) in verbs {
        let running = two_job_gh(list, &run_row("in_progress", "", 1));
        // `batch-ci-status` reads the jobs of a run still going; `check-status` does not.
        let broken_jobs = two_job_gh(list, &run_row("completed", conclusion, 1));
        broken_jobs
            .answers
            .borrow_mut()
            .retain(|(argv, ..)| argv.as_slice() != RUN_JOBS);
        broken_jobs.on(RUN_JOBS, 1, "");
        let broken_annotation = two_job_gh(list, &run_row("completed", conclusion, 1));
        let annotation = "repos/{owner}/{repo}/check-runs/12/annotations";
        broken_annotation
            .answers
            .borrow_mut()
            .retain(|(argv, ..)| argv[1] != annotation);
        for (name, gh) in [
            ("in_progress", running),
            ("jobs read fails", broken_jobs),
            ("annotation read fails", broken_annotation),
        ] {
            let finished = Finished::new();
            let first = observed(verb, &gh, &finished);
            assert_eq!(observed(verb, &gh, &finished), first, "{name}");
        }
    }
}

#[test_id(t1gjv9r)]
#[test]
fn the_oldest_held_answer_is_dropped_at_the_cap() {
    let key = |attempt: usize| {
        let row = serde_json::json!({"databaseId": 5, "attempt": attempt, "status": "completed"});
        crate::finished::Key::of("check-status", repo(), "Gate", "b", &row).unwrap()
    };
    let finished = Finished::new();
    for attempt in 0..=crate::finished::MAX_HELD {
        finished.keep(
            key(attempt),
            &Out {
                code: 0,
                lines: vec![],
            },
        );
    }
    assert!(finished.get(&key(0)).is_none());
    assert!(finished.get(&key(1)).is_some());
    assert!(finished.get(&key(crate::finished::MAX_HELD)).is_some());
}

#[test_id(trxiefk)]
#[test]
fn a_failed_program_or_an_empty_artifact_download_is_read_again_next_time() {
    for (verb, list, conclusion) in [
        (check_status as Verb, STATUS_LIST, "failure"),
        (batch_ci_status as Verb, BATCH_LIST, "failure"),
    ] {
        let empty_zip = two_job_gh(list, &run_row("completed", conclusion, 1));
        empty_zip.on(
            &["api", "repos/{owner}/{repo}/actions/artifacts/77/zip"],
            0,
            "",
        );
        for (name, gh, broken) in [
            (
                "job-id reader",
                two_job_gh(list, &run_row("completed", conclusion, 1)),
                Some("get('jobs'"),
            ),
            (
                "annotation reader",
                two_job_gh(list, &run_row("completed", conclusion, 1)),
                Some("annotation_level"),
            ),
            ("empty artifact zip", empty_zip, None),
        ] {
            let finished = Finished::new();
            let calls: Vec<usize> = (0..2)
                .map(|_| {
                    let proc = ArtifactProc {
                        inner: CountingProc {
                            broken,
                            ..Default::default()
                        },
                        artifact: name == "empty artifact zip",
                    };
                    gh.calls.borrow_mut().clear();
                    verb(&gh, &proc, repo(), "Gate", "b", &finished);
                    gh.calls.take().len()
                })
                .collect();
            assert!(calls[0] > 1 && calls[1] == calls[0], "{name}: {calls:?}");
        }
    }
}

/// [`CountingProc`] that, when asked to, names an artifact in the run's listing.
struct ArtifactProc {
    inner: CountingProc,
    artifact: bool,
}

impl Proc for ArtifactProc {
    fn run(&self, program: &str, args: &[&str], input: Option<&[u8]>) -> (i32, Vec<u8>) {
        if self.artifact
            && args
                .get(1)
                .is_some_and(|script| script.contains("batch-results-"))
        {
            return (0, b"77\n".to_vec());
        }
        self.inner.run(program, args, input)
    }
}

#[test_id(t8w5kge)]
#[test]
fn one_verb_is_never_given_the_other_verbs_held_answer() {
    let gh = two_job_gh(STATUS_LIST, &run_row("completed", "success", 1));
    gh.on(BATCH_LIST, 0, &run_row("completed", "success", 1));
    let finished = Finished::new();
    let (status, ..) = observed(check_status, &gh, &finished);
    let (batch, calls, _) = observed(batch_ci_status, &gh, &finished);
    assert!(calls.len() > 1, "{calls:?}");
    assert_ne!(batch, status);
}

const ESCAPE_REFUSAL: &str = "the response contains terminal escape sequences; pass --allow-escape-sequences to output it anyway";

fn answer_log_like_gh(gh: &FakeGh, job: u32, raw: &str) {
    let url = format!("repos/{{owner}}/{{repo}}/actions/jobs/{job}/logs");
    gh.on_err(&["api", &url], 1, "", ESCAPE_REFUSAL);
    gh.on(&["api", &url, "--allow-escape-sequences"], 0, raw);
}

const COLOURED_FAIL: &str = "2026-12-05T06:00:00Z \x1b[32mok\x1b[0m 1\n2026-12-05T06:00:01Z \x1b[1;31mFAIL\x1b[0m  naming the repair command (expected 1, got 2)\n";

#[test_id(tc1l0rf)]
#[test]
fn check_status_reads_a_failed_step_log_that_carries_escape_sequences() {
    let gh = FakeGh::default();
    gh.on(
        &[
            "run",
            "list",
            "--branch",
            "b",
            "--workflow",
            "Gate",
            "--json",
            "databaseId,attempt,status,conclusion,headSha,url",
            "--limit",
            "1",
        ],
        0,
        r#"[{"databaseId":7,"status":"completed","conclusion":"failure"}]"#,
    );
    gh.on(&["api", "repos/{owner}/{repo}/actions/runs/7/jobs"], 0, r#"{"jobs":[{"id":55,"name":"gate","conclusion":"failure","steps":[{"name":"deploy/ci.sh","conclusion":"failure"}]}]}"#);
    answer_log_like_gh(&gh, 55, COLOURED_FAIL);
    let out = check_status(&gh, &NoProc, repo(), "Gate", "b", &Finished::new());
    assert!(
        out.lines
            .iter()
            .any(|l| l == "fail-evidence: FAIL  naming the repair command (expected 1, got 2)"),
        "{:?}",
        out.lines
    );
    assert!(
        out.lines.iter().any(|l| l.starts_with("step-log:")),
        "{:?}",
        out.lines
    );
    assert!(
        !out.lines
            .iter()
            .any(|l| l.starts_with("step-log-unread:") || l.contains('\x1b')),
        "{:?}",
        out.lines
    );
}

fn step_scoped_log_gh(step: &str, log: &str) -> FakeGh {
    let gh = FakeGh::default();
    gh.on(
        &[
            "run",
            "list",
            "--branch",
            "b",
            "--workflow",
            "Gate",
            "--json",
            "databaseId,attempt,status,conclusion,headSha,url",
            "--limit",
            "1",
        ],
        0,
        r#"[{"databaseId":7,"status":"completed","conclusion":"failure"}]"#,
    );
    gh.on(
        &["api", "repos/{owner}/{repo}/actions/runs/7/jobs"],
        0,
        &format!(r#"{{"jobs":[{{"id":55,"name":"gate","conclusion":"failure","steps":[{{"name":"Set up job","conclusion":"success"}},{{"name":"{step}","conclusion":"failure"}}]}}]}}"#),
    );
    answer_log_like_gh(&gh, 55, log);
    gh
}

#[test_id(tgufddg)]
#[test]
fn check_status_red_evidence_for_a_failed_curl_step_excludes_earlier_steps_output() {
    let log = "\
2026-12-05T17:58:01.1000000Z ##[group]Run nix build .#deps
2026-12-05T17:58:01.1100000Z nix build .#deps
2026-12-05T17:58:01.1200000Z ##[endgroup]
2026-12-05T17:58:02.2000000Z these 483 paths will be fetched (626.23 MiB download, 2.1 GiB unpacked):
2026-12-05T17:58:02.2100000Z   /nix/store/abc-libassert-1.0
2026-12-05T17:58:02.2200000Z   /nix/store/def-hello-2.12
2026-12-05T18:01:30.0000000Z ##[group]Run gh api statuses | curl -f -X POST
2026-12-05T18:01:30.0100000Z shell: bash -e {0}
2026-12-05T18:01:30.0200000Z ##[endgroup]
2026-12-05T18:01:31.5000000Z   % Total    % Received % Xferd  Average Speed   Time
2026-12-05T18:01:31.9000000Z curl: (22) The requested URL returned error: 502
2026-12-05T18:01:31.9100000Z ##[error]Process completed with exit code 22.
2026-12-05T18:01:32.0000000Z ##[group]Post job cleanup.
2026-12-05T18:01:32.1000000Z Post step line with nothing
";
    let gh = step_scoped_log_gh("Report result as commit status (test)", log);
    let out = check_status(&gh, &NoProc, repo(), "Gate", "b", &Finished::new());
    let ev: Vec<&String> = out
        .lines
        .iter()
        .filter(|l| l.starts_with("fail-evidence:"))
        .collect();
    assert!(
        ev.iter()
            .any(|l| l.contains("curl: (22) The requested URL returned error: 502")),
        "{:?}",
        out.lines
    );
    assert!(
        !ev.iter().any(|l| l.contains("483 paths")
            || l.contains("libassert")
            || l.contains("hello-2.12")),
        "{:?}",
        out.lines
    );
}

#[test_id(t19ayup)]
#[test]
fn check_status_red_evidence_for_a_suites_step_excludes_an_earlier_steps_assert_line() {
    let log = "\
2026-12-05T17:58:01.1000000Z ##[group]Run ./setup.sh
2026-12-05T17:58:02.2000000Z assert_cmd 2.0 downloaded
2026-12-05T17:58:02.3000000Z ##[endgroup]
2026-12-05T18:01:30.0000000Z ##[group]Run ./deploy/ci.sh suites
2026-12-05T18:01:30.0200000Z ##[endgroup]
2026-12-05T18:01:31.0000000Z running 3 tests
2026-12-05T18:01:31.5000000Z FAIL  suite alpha (expected 1, got 2)
2026-12-05T18:01:31.6000000Z cleanup of scratch
2026-12-05T18:01:31.9100000Z ##[error]Process completed with exit code 1.
2026-12-05T18:01:32.0000000Z ##[group]Post Run actions/checkout@v4
2026-12-05T18:01:32.1000000Z assert post-step noise
";
    let gh = step_scoped_log_gh("suites", log);
    let out = check_status(&gh, &NoProc, repo(), "Gate", "b", &Finished::new());
    let ev: Vec<&String> = out
        .lines
        .iter()
        .filter(|l| l.starts_with("fail-evidence:"))
        .collect();
    assert!(
        ev.iter().any(|l| l.contains("FAIL  suite alpha")),
        "{:?}",
        out.lines
    );
    assert!(
        ev.iter().any(|l| l.contains("running 3 tests")),
        "{:?}",
        out.lines
    );
    assert!(
        !ev.iter()
            .any(|l| l.contains("assert_cmd") || l.contains("post-step")),
        "{:?}",
        out.lines
    );
}

#[test_id(tp2r9ed)]
#[test]
fn pr_red_and_never_tested_read_a_log_that_carries_escape_sequences() {
    let gh = FakeGh::default();
    gh.on(
        &["pr", "view", "spira/sp-a", "--json", "headRefOid,statusCheckRollup"],
        0,
        r#"{"headRefOid":"abc123","statusCheckRollup":[{"name":"suites","conclusion":"FAILURE","detailsUrl":"https://x/actions/runs/1/job/77"}]}"#,
    );
    answer_log_like_gh(&gh, 77, COLOURED_FAIL);
    let lines = pr_red(&gh, repo(), "spira/sp-a").lines;
    assert!(
        lines.iter().any(|l| l.starts_with("fail-line:")
            && l.contains("FAIL  naming")
            && !l.contains('\x1b')),
        "{lines:?}"
    );

    let gh = rerun_gh("failure", FAULT_LOG_JOBS);
    answer_log_like_gh(&gh, 99, "\x1b[31mgate: HARNESS FAULT (batch rc=2)\x1b[0m\n");
    assert!(rerun_refusal(&gh, repo(), "9").is_none());
}

#[test_id(tg3s8qk)]
#[test]
fn job_log_refusal_for_any_other_reason_is_returned_as_gh_gave_it() {
    let gh = FakeGh::default();
    gh.on_err(
        &["api", "repos/{owner}/{repo}/actions/jobs/5/logs"],
        1,
        "",
        "HTTP 404: Not Found",
    );
    let out = crate::ports::job_log(&gh, repo(), 5);
    assert_eq!(
        (out.code, out.err_line().as_deref()),
        (1, Some("HTTP 404: Not Found"))
    );
    assert_eq!(gh.calls.borrow().len(), 1);
}

#[test_id(tr6m2vz)]
#[test]
fn run_metadata_and_build_errors_read_logs_that_carry_escape_sequences() {
    let gh = FakeGh::default();
    gh.on(&["api", "repos/{owner}/{repo}/actions/runs/9"], 0, r#"{"run_started_at":"2026-09-29T00:00:00Z","updated_at":"2026-09-29T00:05:00Z","path":".github/workflows/gate.yml@refs/heads/b","head_sha":"abc"}"#);
    gh.on(&["api", "repos/{owner}/{repo}/actions/runs/9/jobs"], 0, r#"{"jobs":[{"id":5,"status":"in_progress","started_at":"2026-09-29T00:01:00Z","steps":[]}]}"#);
    answer_log_like_gh(&gh, 5, "2026-09-29T00:40:00.7654321Z \x1b[0mb\x1b[0m\n");
    let out = run_metadata(&gh, repo(), "9").lines;
    assert_eq!(
        out.last().unwrap(),
        &format!("last-activity: {}", epoch("2026-09-29T00:40:00Z")),
        "{out:?}"
    );

    for (name, id, log, want) in [
        (
            "build",
            99,
            "2026-09-29T00:00:03.000Z \x1b[31merror: could not compile `x`\x1b[0m\n",
            "build-error: error: could not compile `x`",
        ),
        (
            "provision",
            41,
            "2026-10-14T01:00:00.000Z \x1b[31mError: VcpuLimitExceeded: limit\x1b[0m\n",
            "capacity: VcpuLimitExceeded",
        ),
    ] {
        let gh = FakeGh::default();
        gh.on(
            &[
                "run",
                "list",
                "--branch",
                "b",
                "--workflow",
                "Gate",
                "--json",
                "databaseId,attempt,status,conclusion,headSha,url",
                "--limit",
                "1",
            ],
            0,
            r#"[{"databaseId":7,"status":"completed","conclusion":"failure"}]"#,
        );
        gh.on(
            &["api", "repos/{owner}/{repo}/actions/runs/7/jobs"],
            0,
            &format!(r#"{{"jobs":[{{"name":"{name}","id":{id},"conclusion":"failure"}}]}}"#),
        );
        answer_log_like_gh(&gh, id, log);
        let lines = check_status(&gh, &NoProc, repo(), "Gate", "b", &Finished::new()).lines;
        assert!(lines.contains(&want.to_string()), "{name}: {lines:?}");
    }
}
