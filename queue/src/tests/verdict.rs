//! `queue verdict` (DESIGN-verdict.md §2): one test per row of §2.1 and §2.2, in the
//! crate's world of fakes.

use super::*;
use crate::ops::verdict::{
    classify_fault_rerun, classify_pending, infra_red, normalize_status, parse_declared_timeout,
    parse_run_metadata, Pending,
};

fn has_call(v: &RefCell<Vec<String>>, prefix: &str) -> bool {
    v.borrow().iter().any(|c| c.starts_with(prefix))
}

fn count(v: &RefCell<Vec<String>>, prefix: &str) -> usize {
    v.borrow().iter().filter(|c| c.starts_with(prefix)).count()
}

// ------------------------------------------------------------------------ pure parts

#[test_id(tk0jqms)]
#[test]
fn classifiers_match_the_table() {
    let _env = testkit::env_read();
    assert_eq!(
        classify_pending(None, None, 3600, 600),
        Pending::WaitUnknown
    );
    assert_eq!(
        classify_pending(Some(10), None, 3600, 600),
        Pending::WaitRunning
    );
    assert_eq!(
        classify_pending(Some(3600), Some(599), 3600, 600),
        Pending::WaitProgressing
    );
    assert_eq!(
        classify_pending(Some(3600), Some(600), 3600, 600),
        Pending::Cancel
    );
    assert_eq!(
        classify_pending(Some(9999), None, 3600, 600),
        Pending::Cancel
    );
    assert!(classify_fault_rerun(0, 2) && classify_fault_rerun(1, 2));
    assert!(!classify_fault_rerun(2, 2) && !classify_fault_rerun(0, 0));
    assert_eq!(normalize_status("provision_fault"), "harness_fault");
    assert_eq!(normalize_status("green"), "green");
    assert_eq!(
        parse_run_metadata(
            "started-at: 100\nlast-activity: 150\nlast-activity: 140\nlast-activity: x\n"
        ),
        (Some(100), Some(150))
    );
    assert_eq!(parse_run_metadata(""), (None, None));
    assert_eq!(
        parse_declared_timeout("timeout-sec: 600\ntimeout-sec: 5400\ntimeout-sec: x\n"),
        Some(5400)
    );
    assert_eq!(parse_declared_timeout(""), None);
}

#[test_id(td0exhz)]
#[test]
fn cli_takes_exactly_one_repository() {
    let _env = testkit::env_read();
    let p = |a: &[&str]| cli::parse(&a.iter().map(|s| s.to_string()).collect::<Vec<_>>());
    assert_eq!(
        p(&["verdict", "spira"]),
        Ok(Cmd::Verdict {
            repo: "spira".into()
        })
    );
    assert_eq!(
        p(&["verdict"]),
        Err(cli::Usage("queue verdict: repo required".into()))
    );
    assert!(p(&["verdict", "a", "b"]).is_err());
    assert!(p(&["verdict", "--all"]).is_err());
    assert!(cli::USAGE.contains("queue verdict <repo>"));
}

// ------------------------------------------------------------------ queue.local publish

fn publish_record(t: &T) {
    fs::write(
        t.qfile("publish"),
        "pr=77\nhead=m3\nbase=f0\nmembers=sp-a:t1 sp-b:t2\nopened=900\nbranch=spira/publish/X\nremote=origin\nforge_branch=main\n",
    )
    .unwrap();
}

#[test_id(tuavkld)]
#[test]
fn publish_with_no_record_does_nothing() {
    let t = T::new(LandMode::QueueLocal);
    assert_eq!(t.run(&["verdict", "spira"]), 0);
    assert!(t.forge.calls.borrow().is_empty());
    assert!(t.out().is_empty() && t.err().is_empty());
}

#[test_id(tov74lu)]
#[test]
fn publish_record_missing_a_field_is_left_for_a_hand_look() {
    let t = T::new(LandMode::QueueLocal);
    fs::write(
        t.qfile("publish"),
        "pr=77\nhead=m3\nbranch=b\nremote=origin\n",
    )
    .unwrap();
    assert_eq!(t.run(&["verdict", "spira"]), 1);
    assert!(
        t.err().contains(
            "verdict spira: publish record is missing a field — leaving it for a hand look:"
        ),
        "{}",
        t.err()
    );
    assert!(t.qfile("publish").exists());
    assert!(t.forge.calls.borrow().is_empty());
}

#[test_id(thsaqrm)]
#[test]
fn publish_on_a_pr_that_is_not_open_never_moves_the_forge_target() {
    for state in ["closed", "merged"] {
        let t = T::new(LandMode::QueueLocal);
        publish_record(&t);
        *t.forge.pr_state.borrow_mut() = Some(state.into());
        t.forge.status.borrow_mut().push(Some("green\n".into()));
        assert_eq!(t.run(&["verdict", "spira"]), 0, "{}", t.err());
        assert!(!t.lib.has("push origin"), "{state}");
        assert!(!has_call(&t.forge.calls, "check-status"), "{state}");
        assert!(!t.qfile("publish").exists());
        assert!(t.landing_log().contains(&format!(
            "QUEUE PUBLISH_ABANDONED 1000 repo=spira pr=77 state={state}"
        )));
        assert!(!t.landing_log().contains("PUBLISH_GREEN"));
    }
}

#[test_id(tlf45z5)]
#[test]
fn publish_with_unreadable_pr_state_waits_and_keeps_the_record() {
    let t = T::new(LandMode::QueueLocal);
    publish_record(&t);
    *t.forge.pr_state.borrow_mut() = Some("unknown".into());
    assert_eq!(t.run(&["verdict", "spira"]), 0);
    assert!(
        t.out().contains("cannot read PR state (unknown) — waiting"),
        "{}",
        t.out()
    );
    assert!(t.qfile("publish").exists());
    assert!(!t.lib.has("push origin"));
    assert!(!has_call(&t.forge.calls, "check-status"));
}

#[test_id(tt11go9)]
#[test]
fn publish_green_that_would_not_fast_forward_keeps_the_record_and_says_so() {
    let t = T::new(LandMode::QueueLocal);
    publish_record(&t);
    t.lib.push_ok.set(false);
    t.forge.status.borrow_mut().push(Some("green\n".into()));
    assert_eq!(t.run(&["verdict", "spira"]), 1);
    assert!(t.err().contains(
        "publish PR 77 green but origin/main would not fast-forward — something moved it"
    ));
    assert!(t
        .lib
        .has("notify spira publish PR 77 green but fast-forward refused"));
    assert!(t.qfile("publish").exists());
    assert!(!has_call(&t.forge.calls, "pr-close"));
}

#[test_id(tlnu1su)]
#[test]
fn publish_pending_or_faulted_waits_and_changes_nothing() {
    for (answer, word) in [(Some("pending\n"), "pending"), (None, "")] {
        let t = T::new(LandMode::QueueLocal);
        publish_record(&t);
        t.forge.status.borrow_mut().push(answer.map(String::from));
        assert_eq!(t.run(&["verdict", "spira"]), 0);
        assert!(
            t.out()
                .contains(&format!("verdict spira: publish PR 77: {word} — waiting")),
            "{}",
            t.out()
        );
        assert!(t.qfile("publish").exists());
        assert!(!t.lib.has("push") && !has_call(&t.forge.calls, "pr-close"));
    }
}

fn cancelled_checks(t: &T) {
    *t.forge.checks.borrow_mut() = Some(vec![
        ("COMPLETED".into(), "SUCCESS".into()),
        ("COMPLETED".into(), "CANCELLED".into()),
    ]);
}

#[test_id(twl4b0d)]
#[test]
fn completed_checks_with_a_cancelled_one_are_redriven_once_then_red() {
    let t = T::new(LandMode::QueueLocal);
    publish_record(&t);
    *t.forge.run.borrow_mut() = Some("77".into());
    cancelled_checks(&t);
    assert_eq!(t.run(&["verdict", "spira"]), 0, "{}", t.err());
    assert_eq!(count(&t.forge.calls, "workflow-rerun 77"), 1);
    assert!(t.out().contains("re-driven once"), "{}", t.out());
    assert_eq!(t.run(&["verdict", "spira"]), 0, "{}", t.err());
    assert_eq!(count(&t.forge.calls, "workflow-rerun 77"), 1);
    assert!(has_call(&t.forge.calls, "pr-close 77"));
    assert!(t.out().contains("publish PR 77 red"), "{}", t.out());
    assert!(!t.qfile("publish").exists());
}

#[test_id(tyhym2d)]
#[test]
fn checks_still_running_or_unreadable_are_not_redriven() {
    for checks in [
        Some(vec![
            ("IN_PROGRESS".to_string(), "-".to_string()),
            ("COMPLETED".to_string(), "CANCELLED".to_string()),
        ]),
        Some(vec![]),
        None,
    ] {
        let t = T::new(LandMode::QueueLocal);
        publish_record(&t);
        *t.forge.run.borrow_mut() = Some("77".into());
        *t.forge.checks.borrow_mut() = checks;
        assert_eq!(t.run(&["verdict", "spira"]), 0, "{}", t.err());
        assert_eq!(count(&t.forge.calls, "workflow-rerun"), 0);
    }
}

#[test_id(txjveqv)]
#[test]
fn a_publish_harness_fault_reruns_within_the_budget_and_never_files_a_bead() {
    let t = T::new(LandMode::QueueLocal);
    publish_record(&t);
    *t.forge.run.borrow_mut() = Some("77".into());
    for word in ["harness_fault", "provision_fault", "harness_fault"] {
        t.forge.status.borrow_mut().push(Some(format!("{word}\n")));
        assert_eq!(t.run(&["verdict", "spira"]), 0, "{}", t.err());
    }
    assert_eq!(count(&t.forge.calls, "workflow-rerun 77"), 2);
    assert!(t
        .out()
        .contains("publish PR 77 harness fault — re-running (attempt 2/2)"));
    assert!(t
        .out()
        .contains("harness fault — retries exhausted, waiting"));
    assert_eq!(
        t.lib
            .calls
            .borrow()
            .iter()
            .filter(|c| c.starts_with("notify spira publish PR 77: CI harness fault"))
            .count(),
        1
    );
    assert!(t.qfile("publish").exists());
    assert!(!t
        .lib
        .calls
        .borrow()
        .iter()
        .any(|c| c.starts_with("create_bug")));
    assert!(!has_call(&t.forge.calls, "pr-close"));
}

#[test_id(tsrzslv)]
#[test]
fn a_refused_publish_rerun_is_not_counted_and_mails_once_per_head() {
    let t = T::new(LandMode::QueueLocal);
    publish_record(&t);
    *t.forge.run.borrow_mut() = Some("77".into());
    *t.forge.rerun_refused.borrow_mut() = true;
    for _ in 0..3 {
        t.forge
            .status
            .borrow_mut()
            .push(Some("harness_fault\n".into()));
        assert_eq!(t.run(&["verdict", "spira"]), 0, "{}", t.err());
    }
    assert!(!t.qfile("publish-fault-retries").exists());
    assert!(!t.out().contains("re-running"), "{}", t.out());
    assert!(t.err().contains("re-run of the gate run could not start"));
    let mails = t
        .lib
        .calls
        .borrow()
        .iter()
        .filter(|c| c.starts_with("notify spira re-run of PR 77's gate run could not start"))
        .count();
    assert_eq!(mails, 1);
}

#[test_id(tgswby8)]
#[test]
fn a_publish_run_decided_red_on_an_unchanged_tree_is_settled_not_rerun_forever() {
    let t = T::new(LandMode::QueueLocal);
    publish_record(&t);
    *t.forge.run.borrow_mut() = Some("77".into());
    *t.forge.rerun_decided.borrow_mut() =
        Some("run 77 concluded failure on tree m3, same harness: no input changed".into());
    t.forge.status.borrow_mut().push(Some(
        "harness_fault\nfailed-step: Run suites\nfail-evidence: boom\n".into(),
    ));
    assert_eq!(t.run(&["verdict", "spira"]), 0, "{}", t.err());
    assert_eq!(count(&t.forge.calls, "workflow-rerun 77"), 1);
    assert!(has_call(&t.forge.calls, "pr-close 77"));
    assert!(!t.qfile("publish").exists());
    assert!(t.qfile("publish-red").exists());
    assert!(!t.err().contains("could not start"), "{}", t.err());
    assert!(!t.qfile("publish-fault-retries").exists());
    assert!(!t.qfile("publish-rerun-refused").exists());
    let lib = t.lib.calls.borrow();
    assert!(!lib.iter().any(|c| c.starts_with("notify spira re-run")));
    for id in ["sp-a", "sp-b"] {
        let note = lib
            .iter()
            .find(|c| c.starts_with(&format!("comment {id} ")))
            .unwrap_or_else(|| panic!("no note on {id}: {lib:?}"));
        assert!(
            note.contains("no input changed") && note.contains("boom"),
            "{note}"
        );
    }
    assert!(lib.iter().any(|c| c.starts_with("create_bug")));
}

#[test_id(t2w09n8)]
#[test]
fn a_publish_fault_with_no_gate_run_is_not_counted_and_a_new_head_mails_again() {
    let t = T::new(LandMode::QueueLocal);
    publish_record(&t);
    for _ in 0..2 {
        t.forge
            .status
            .borrow_mut()
            .push(Some("harness_fault\n".into()));
        assert_eq!(t.run(&["verdict", "spira"]), 0, "{}", t.err());
    }
    assert!(!t.qfile("publish-fault-retries").exists());
    assert_eq!(count(&t.forge.calls, "workflow-rerun"), 0);
    let mails = |t: &T| {
        t.lib
            .calls
            .borrow()
            .iter()
            .filter(|c| c.starts_with("notify spira re-run of PR 77's gate run could not start"))
            .count()
    };
    assert_eq!(mails(&t), 1);
    let rec = fs::read_to_string(t.qfile("publish")).unwrap();
    fs::write(t.qfile("publish"), rec.replace("head=m3", "head=m4")).unwrap();
    t.forge
        .status
        .borrow_mut()
        .push(Some("harness_fault\n".into()));
    assert_eq!(t.run(&["verdict", "spira"]), 0, "{}", t.err());
    assert_eq!(mails(&t), 2);
}

#[test_id(t157koz)]
#[test]
fn publish_with_a_missing_workflow_mapping_mails_once_per_head() {
    let t = T::new(LandMode::QueueLocal);
    publish_record(&t);
    for _ in 0..2 {
        t.forge
            .status
            .borrow_mut()
            .push(Some("harness_fault\nmissing-workflow: Gate\n".into()));
        assert_eq!(t.run(&["verdict", "spira"]), 0);
    }
    assert!(
        t.out()
            .contains("spira has no workflow Gate — configuration fault"),
        "{}",
        t.out()
    );
    let mails = t
        .lib
        .calls
        .borrow()
        .iter()
        .filter(|c| c.starts_with("notify spira publish PR 77: spira has no workflow Gate"))
        .count();
    assert_eq!(mails, 1);
}

#[test_id(tzpp34w)]
#[test]
fn a_batch_with_a_missing_workflow_mapping_is_reported_and_left_open() {
    let t = T::new(LandMode::Queue);
    lc_batch(&t);
    *t.forge.run.borrow_mut() = Some("77".into());
    for _ in 0..3 {
        t.forge
            .status
            .borrow_mut()
            .push(Some("harness_fault\nmissing-workflow: Gate\n".into()));
        assert_eq!(t.run(&["verdict", "spira"]), 0, "{}", t.err());
    }
    assert_eq!(count(&t.forge.calls, "workflow-rerun"), 0);
    assert!(!has_call(&t.forge.calls, "pr-close"));
    assert!(t.qfile("open").exists());
    assert!(!record(&t).contains("retries="), "{}", record(&t));
    let mails = t
        .lib
        .calls
        .borrow()
        .iter()
        .filter(|c| c.starts_with("notify spira PR 12: spira has no workflow Gate"))
        .count();
    assert_eq!(mails, 1);
}

#[test_id(tel4p2i)]
#[test]
fn publish_red_files_one_fix_forward_and_marks_the_head() {
    // Local attribution (attribute.sh) is retired, sp-uwhx0 — the fix-forward bead now
    // names red suites and members only, no local reproduction.
    let t = T::new(LandMode::QueueLocal);
    publish_record(&t);
    t.forge.status.borrow_mut().push(Some(
        "red\nred-suite: test-b.sh\nred-suite: test-a.sh test-b.sh\nrun-url: http://r/9\n".into(),
    ));
    assert_eq!(t.run(&["verdict", "spira"]), 0, "{}", t.err());
    // one check-status call: the red half reads the answer the locked half judged
    assert_eq!(count(&t.forge.calls, "check-status"), 1);
    assert!(has_call(&t.forge.calls, "pr-close 77"));
    let bug = t
        .lib
        .calls
        .borrow()
        .iter()
        .find(|c| c.starts_with("create_bug"))
        .cloned()
        .unwrap();
    assert!(bug.starts_with("create_bug queue 1 spira,plan,repo:spira publish PR 77 red for spira: test-b.sh,test-a.sh\n"), "{bug}");
    assert!(bug.contains("Publish PR 77 red for spira (http://r/9).\n\nPublished range: f0..m3\nRed suites: test-b.sh,test-a.sh\n\nMembers in this publish: sp-a,sp-b\n\n"));
    assert!(bug.contains("Fix forward on local/main — the next publish carries the fix. Production was never rolled back and no member bead was reopened."));
    assert!(
        t.lc.has("create-bead sp-fix1 --repo spira"),
        "{:?}",
        t.lc.calls.borrow()
    );
    assert!(!t.qfile("publish").exists());
    assert_eq!(
        fs::read_to_string(t.qfile("publish-red")).unwrap(),
        "head=m3\nfix_forward=sp-fix1\nsuites=test-b.sh,test-a.sh\n"
    );
    assert!(t.landing_log().contains(
        "QUEUE PUBLISH_RED 1000 repo=spira pr=77 suites=test-b.sh,test-a.sh fix_forward=sp-fix1"
    ));
    assert!(t.lib.has("notify spira publish PR 77 red"));
    assert!(t
        .out()
        .contains("verdict spira: publish PR 77 red — filed fix-forward sp-fix1"));
    // never a reopen, never a mender
    assert!(!t.lib.has("bead_reopen") && !t.lc.has("abandon-batch"));
}

#[test_id(tl2av3o)]
#[test]
fn a_publish_red_naming_a_test_only_in_the_fail_evidence_is_fixed_forward_not_a_fault() {
    let t = T::new(LandMode::QueueLocal);
    publish_record(&t);
    t.forge.status.borrow_mut().push(Some(
        "red\nstep-log: ##[error]Process completed with exit code 1.\nfail-evidence: FAILED tests/test_a.py::test_x - boom\n".into(),
    ));
    assert_eq!(t.run(&["verdict", "spira"]), 0, "{}", t.err());
    assert!(
        has_call(&t.forge.calls, "pr-close 77"),
        "{:?}",
        t.forge.calls.borrow()
    );
    let calls = t.lib.calls.borrow();
    let bug = calls
        .iter()
        .find(|c| c.starts_with("create_bug"))
        .unwrap_or_else(|| panic!("{calls:?}"));
    let build = bug.split_once("## Build").expect("a Build section").1;
    assert!(
        build.contains("First failing lines:\nFAILED tests/test_a.py::test_x - boom\n"),
        "{bug}"
    );
    let log = fs::read_to_string(t.s().run.join("landing.log")).unwrap();
    assert!(
        log.contains("QUEUE PUBLISH_RED") && log.contains("suites=tests/test_a.py "),
        "{log}"
    );
}

#[test_id(tljic4l)]
#[test]
fn publish_red_naming_no_suite_still_files_one_bead_and_frees_the_lock() {
    let t = T::new(LandMode::QueueLocal);
    publish_record(&t);
    *t.forge.run.borrow_mut() = Some("77".into());
    *t.forge.rerun_decided.borrow_mut() = Some("no input changed".into());
    t.var("SPIRA_QUEUE_ACTOR", "concierge");
    t.forge.status.borrow_mut().push(Some("red\n".into()));
    assert_eq!(t.run(&["verdict", "spira"]), 0);
    let bug = t
        .lib
        .calls
        .borrow()
        .iter()
        .find(|c| c.starts_with("create_bug"))
        .cloned()
        .unwrap();
    assert!(
        bug.starts_with(
            "create_bug concierge 1 spira,plan,repo:spira publish PR 77 red for spira\n"
        ),
        "{bug}"
    );
    assert!(bug.contains("Red suites: <none named>"));
    assert!(matches!(
        crate::lock::try_lock(&t.s().queue_dir, "spira"),
        crate::lock::Acquire::Held(_)
    ));
}

#[test_id(tz3nhk3)]
#[test]
fn a_publish_red_naming_no_suite_is_an_infra_fault_rerun_not_a_fix_forward() {
    let t = T::new(LandMode::QueueLocal);
    publish_record(&t);
    *t.forge.run.borrow_mut() = Some("77".into());
    t.forge
        .status
        .borrow_mut()
        .push(Some("red\nrun-id: 77\nfailed-step: Run suites\n".into()));
    assert_eq!(t.run(&["verdict", "spira"]), 0, "{}", t.err());
    assert_eq!(count(&t.forge.calls, "workflow-rerun 77"), 1);
    assert!(!has_call(&t.forge.calls, "pr-close"));
    assert!(t.qfile("publish").exists());
    assert!(!t.qfile("publish-red").exists());
    assert!(!t
        .lib
        .calls
        .borrow()
        .iter()
        .any(|c| c.starts_with("create_bug")));
}

#[test_id(tfcxmzr)]
#[test]
fn a_publish_red_naming_no_suite_that_is_still_nameless_past_the_budget_mails_and_files_nothing() {
    let t = T::new(LandMode::QueueLocal);
    publish_record(&t);
    *t.forge.run.borrow_mut() = Some("77".into());
    for _ in 0..4 {
        t.forge
            .status
            .borrow_mut()
            .push(Some("red\nrun-id: 77\nfailed-step: Run suites\n".into()));
        assert_eq!(t.run(&["verdict", "spira"]), 0, "{}", t.err());
    }
    assert_eq!(count(&t.forge.calls, "workflow-rerun 77"), 2);
    assert!(!t
        .lib
        .calls
        .borrow()
        .iter()
        .any(|c| c.starts_with("create_bug")));
    assert!(t
        .lib
        .calls
        .borrow()
        .iter()
        .any(|c| c.starts_with("notify spira publish PR 77: CI harness fault")));
}

#[test_id(t1wd3bu)]
#[test]
fn a_publish_red_that_names_a_suite_or_a_test_is_never_rerun() {
    for red in [
        "red\nred-suite: test-a.sh\n",
        "red\nrun-id: 77\nstep-log: FAILED tests/test_x.py::t - boom\n",
        "red\nrun-id: 77\nstep-log:         FAIL [   0.412s] (1/1) demo::it a_test\n",
    ] {
        let t = T::new(LandMode::QueueLocal);
        publish_record(&t);
        *t.forge.run.borrow_mut() = Some("77".into());
        t.forge.status.borrow_mut().push(Some(red.into()));
        assert_eq!(t.run(&["verdict", "spira"]), 0, "{}", t.err());
        assert_eq!(count(&t.forge.calls, "workflow-rerun"), 0);
        assert!(t
            .lib
            .calls
            .borrow()
            .iter()
            .any(|c| c.starts_with("create_bug")));
    }
}

#[test_id(togndzo)]
#[test]
fn a_nameless_publish_red_whose_rerun_is_refused_is_mailed_not_filed() {
    let t = T::new(LandMode::QueueLocal);
    publish_record(&t);
    *t.forge.run.borrow_mut() = Some("77".into());
    *t.forge.rerun_refused.borrow_mut() = true;
    t.forge
        .status
        .borrow_mut()
        .push(Some("red\nrun-id: 77\nfailed-step: Run suites\n".into()));
    assert_eq!(t.run(&["verdict", "spira"]), 0, "{}", t.err());
    assert!(t.err().contains("re-run of the gate run could not start"));
    assert!(!t
        .lib
        .calls
        .borrow()
        .iter()
        .any(|c| c.starts_with("create_bug")));
}

#[test_id(t06s0k8)]
#[test]
fn publish_red_with_no_bead_filed_is_a_fault_but_still_marks_the_head() {
    let t = T::new(LandMode::QueueLocal);
    publish_record(&t);
    *t.lib.bug_id.borrow_mut() = None;
    t.forge
        .status
        .borrow_mut()
        .push(Some("red\nred-suite: test-a.sh\n".into()));
    assert_eq!(t.run(&["verdict", "spira"]), 1);
    assert_eq!(
        fs::read_to_string(t.qfile("publish-red")).unwrap(),
        "head=m3\nfix_forward=<create-failed>\nsuites=test-a.sh\n"
    );
    assert!(t.out().contains("filed fix-forward <create-failed>"));
}

const CONTRACT_REFUSAL: &str = "bead: refusing: spira does not meet the landing contract\nnot met submit-checks: .spira/checks.toml does not exist\nbead: set BEAD_CONTRACT_CONSIDERED=\"<why>\" to file anyway";

fn red_publish_pass(t: &T) {
    publish_record(t);
    t.forge
        .status
        .borrow_mut()
        .push(Some("red\nred-suite: test-a.sh\n".into()));
    t.run(&["verdict", "spira"]);
}

fn refusal_mails(t: &T) -> Vec<String> {
    t.lib
        .mails
        .borrow()
        .iter()
        .filter(|(subject, _)| subject == "filing refused")
        .map(|(_, body)| body.clone())
        .collect()
}

#[test_id(t66scf8)]
#[test]
fn a_refused_publish_red_filing_mails_the_doors_text_once_until_it_changes() {
    let t = T::new(LandMode::QueueLocal);
    *t.lib.bug_not_filed.borrow_mut() = Some(NotFiled::Refused(CONTRACT_REFUSAL.into()));
    red_publish_pass(&t);
    let mails = refusal_mails(&t);
    assert_eq!(mails.len(), 1, "{:?}", t.lib.mails.borrow());
    assert!(
        mails[0].contains("Title: publish PR 77 red for spira: test-a.sh\n")
            && mails[0].contains("Labels: spira,plan,repo:spira\n")
            && mails[0].contains(CONTRACT_REFUSAL),
        "{}",
        mails[0]
    );
    assert!(
        t.lib
            .mails
            .borrow()
            .iter()
            .any(|(s, b)| s == "publish PR 77 red"
                && b.contains(CONTRACT_REFUSAL)
                && !b.contains("<create failed>")),
        "{:?}",
        t.lib.mails.borrow()
    );

    red_publish_pass(&t);
    assert_eq!(
        refusal_mails(&t).len(),
        1,
        "the same refusal is not mailed again"
    );

    *t.lib.bug_not_filed.borrow_mut() =
        Some(NotFiled::Refused("bead: --repo <name> required".into()));
    red_publish_pass(&t);
    let mails = refusal_mails(&t);
    assert_eq!(mails.len(), 2);
    assert!(
        mails[1].contains("bead: --repo <name> required"),
        "{}",
        mails[1]
    );
}

#[test_id(tbt680r)]
#[test]
fn a_publish_red_filing_of_unknown_outcome_is_not_reported_refused() {
    let t = T::new(LandMode::QueueLocal);
    *t.lib.bug_not_filed.borrow_mut() = Some(NotFiled::Unknown("cannot tell: deadline".into()));
    red_publish_pass(&t);
    assert!(refusal_mails(&t).is_empty());
    assert!(
        t.lib
            .mails
            .borrow()
            .iter()
            .any(|(s, b)| s == "publish PR 77 red"
                && b.contains("cannot tell: deadline")
                && b.contains("publish PR 77 red for spira: test-a.sh")),
        "{:?}",
        t.lib.mails.borrow()
    );
}

#[test_id(t6vrsa3)]
#[test]
fn a_refused_fix_forward_note_mails_the_doors_text_and_still_files_a_new_bead() {
    let t = T::new(LandMode::QueueLocal);
    red_publish_pass(&t);
    t.lib.calls.borrow_mut().clear();
    *t.lib.note_not_filed.borrow_mut() = Some(NotFiled::Refused(CONTRACT_REFUSAL.into()));
    red_publish_pass(&t);
    let mails = refusal_mails(&t);
    assert_eq!(mails.len(), 1, "{:?}", t.lib.mails.borrow());
    assert!(
        mails[0].contains("Title: note on sp-fix1: publish PR 77 red for spira: test-a.sh\n")
            && mails[0].contains(CONTRACT_REFUSAL),
        "{}",
        mails[0]
    );
    assert!(t.lib.has("create_bug"));
}

#[test_id(td0c88q)]
#[test]
fn a_refusal_whose_mail_was_not_delivered_is_mailed_again() {
    let t = T::new(LandMode::QueueLocal);
    *t.lib.bug_not_filed.borrow_mut() = Some(NotFiled::Refused(CONTRACT_REFUSAL.into()));
    t.lib.mail_down.set(true);
    red_publish_pass(&t);
    t.lib.mail_down.set(false);
    red_publish_pass(&t);
    red_publish_pass(&t);
    assert_eq!(
        refusal_mails(&t).len(),
        2,
        "one attempt lost, one delivered, then quiet"
    );
}

#[test_id(t73dqf8)]
#[test]
fn publish_settle_skips_its_turn_when_the_queue_lock_is_held() {
    let t = T::new(LandMode::QueueLocal);
    publish_record(&t);
    let _g = t.hold_lock();
    assert_eq!(t.run(&["verdict", "spira"]), 0);
    assert!(t
        .out()
        .contains("verdict spira: another queue operation holds the lock"));
    assert!(t.forge.calls.borrow().is_empty());
}

#[test_id(tpid5b3)]
#[test]
fn step_on_queue_local_settles_a_green_publish_before_publishing_again() {
    let t = T::new(LandMode::QueueLocal);
    t.git.set("refs/remotes/origin/main", "m3");
    t.git.set("refs/heads/local/main", "m3");
    publish_record(&t);
    t.forge.status.borrow_mut().push(Some("green\n".into()));
    assert_eq!(t.run(&["step", "spira"]), 0);
    let out = t.out();
    let settled = out.find("publish PR 77 green").expect("settled");
    let published = out
        .find("nothing to publish for spira")
        .expect("publish ran after");
    assert!(settled < published, "{out}");
}

// ------------------------------------------------------- the flip rerun of a test-only red

const NEXTEST_RED: &str = "red\nfailed-step: gate / Run tests\nrun-url: http://r/77\nstep-log:         FAIL [   0.412s] (957/957) demo::it a_test\nstep-log:      Summary [ 60.0s] 957 tests run: 956 passed, 1 failed, 0 skipped\nstep-log:         FAIL [   0.412s] (957/957) demo::it a_test\n";

fn flip_world() -> T {
    let t = T::new(LandMode::Queue);
    t.submitted(&["sp-a", "sp-b"]);
    lc_batch(&t);
    *t.forge.run.borrow_mut() = Some("77".into());
    t
}

fn pass_on(t: &T, status: &str) -> i32 {
    t.forge.status.borrow_mut().push(Some(status.into()));
    t.run(&["verdict", "spira"])
}

#[test_id(ttycgoo)]
#[test]
fn a_test_only_red_gets_the_flip_rerun_before_anyone_is_judged_or_ejected() {
    let t = flip_world();
    assert_eq!(pass_on(&t, NEXTEST_RED), 0, "{}", t.err());
    assert_eq!(
        count(&t.forge.calls, "workflow-rerun 77 --flip"),
        1,
        "{:?}",
        t.forge.calls.borrow()
    );
    assert!(record(&t).contains("flip_rerun=77\n"), "{}", record(&t));
    assert!(
        record(&t).contains("flip_tests=demo::it a_test\n"),
        "{}",
        record(&t)
    );
    assert!(!t.lc.has("eject-member"), "{:?}", t.lc.calls.borrow());
    assert!(!has_call(&t.forge.calls, "pr-close"));
}

#[test_id(tb74oth)]
#[test]
fn a_flip_fix_bead_body_names_what_to_build_under_a_build_heading() {
    let t = flip_world();
    let red = "red\nrun-url: http://r/77\nstep-log: FAILED tests/test_a.py::test_x - boom\nstep-log: == 1 failed, 9 passed in 2s ==\n";
    assert_eq!(pass_on(&t, red), 0, "{}", t.err());
    assert_eq!(
        pass_on(&t, "green\nhead-sha: h1\nrun-url: http://r/77/2\n"),
        0,
        "{}",
        t.err()
    );
    let calls = t.lib.calls.borrow();
    let filed = calls
        .iter()
        .find(|c| c.starts_with("file_flip_fix"))
        .expect("a flip fix");
    let after = filed.split_once("## Build\n").expect(filed).1;
    assert!(after.lines().any(|l| !l.trim().is_empty()), "{filed}");
}

#[test_id(t7v0a3b)]
#[test]
fn a_green_flip_rerun_files_a_fix_bead_per_test_and_then_lands() {
    let t = flip_world();
    let red = "red\nrun-url: http://r/77\nstep-log: FAILED tests/test_a.py::test_x - boom\nstep-log: FAILED tests/test_a.py::test_y[1, 2] - bang\nstep-log: == 2 failed, 9 passed in 2s ==\n";
    assert_eq!(pass_on(&t, red), 0, "{}", t.err());
    assert_eq!(
        pass_on(&t, "green\nhead-sha: h1\nrun-url: http://r/77/2\n"),
        0,
        "{}",
        t.err()
    );
    let filed: Vec<String> = t
        .lib
        .calls
        .borrow()
        .iter()
        .filter(|c| c.starts_with("file_flip_fix"))
        .cloned()
        .collect();
    assert_eq!(filed.len(), 2, "{filed:?}");
    assert!(filed[0].starts_with("file_flip_fix spira spira: tests/test_a.py::test_x flipped on batch PR 12 and was rerun — fix it or replace it with a deterministic test\n"), "{}", filed[0]);
    assert!(
        filed[0].contains("FAILED tests/test_a.py::test_x - boom")
            && filed[0].contains("http://r/77/2"),
        "{}",
        filed[0]
    );
    assert!(
        filed[1].contains("tests/test_a.py::test_y[1; 2] flipped"),
        "{}",
        filed[1]
    );
    assert!(t.lib.has("push origin h1:main"), "{}", t.out());
    let calls = t.lib.calls.borrow();
    let at = |p: &str| calls.iter().position(|c| c.starts_with(p)).unwrap();
    assert!(at("file_flip_fix") < at("push origin h1:main"));
}

#[test_id(ttn1nna)]
#[test]
fn a_flip_whose_fix_bead_cannot_be_filed_is_not_landed_and_is_filed_on_a_later_pass() {
    let t = flip_world();
    assert_eq!(pass_on(&t, NEXTEST_RED), 0, "{}", t.err());
    t.lib.flip_filing_down.set(true);
    assert_eq!(pass_on(&t, "green\nhead-sha: h1\n"), 1);
    assert!(!t.lib.has("push origin h1:main"));
    assert!(
        record(&t).contains("flip_tests=demo::it a_test\n"),
        "{}",
        record(&t)
    );
    t.lib.flip_filing_down.set(false);
    assert_eq!(pass_on(&t, "green\nhead-sha: h1\n"), 0, "{}", t.err());
    assert!(t.lib.has("push origin h1:main"));
}

/// A green flip rerun of `demo::it a_test`, over the fix items `seed`ed.
fn green_flip_over(seed: &[(&str, &str)]) -> T {
    let t = flip_world();
    for (id, state) in seed {
        t.lib.fixes.item(id, "demo::it a_test", state);
    }
    assert_eq!(pass_on(&t, NEXTEST_RED), 0, "{}", t.err());
    assert_eq!(pass_on(&t, "green\nhead-sha: h1\n"), 0, "{}", t.err());
    t
}

#[test_id(t8eziit)]
#[test]
fn a_green_flip_rerun_of_a_test_with_an_open_fix_item_files_nothing_and_lands() {
    let t = green_flip_over(&[("sp-open", "WORKING")]);
    assert!(!has_call(&t.lib.calls, "file_flip_fix"));
    assert!(t.out().contains("fix bead sp-open"), "{}", t.out());
    assert!(t.lib.has("push origin h1:main"), "{}", t.out());
}

#[test_id(txzto7z)]
#[test]
fn a_queue_flip_of_a_test_whose_fix_item_landed_files_one_new_item() {
    let t = green_flip_over(&[("sp-done", "LANDED")]);
    assert_eq!(count(&t.lib.calls, "file_flip_fix"), 1);
    assert!(t.out().contains("fix bead sp-flip1"), "{}", t.out());
}

#[test_id(t6s0moc)]
#[test]
fn a_queue_flip_whose_records_cannot_be_read_files_nothing_and_does_not_land() {
    let t = flip_world();
    assert_eq!(pass_on(&t, NEXTEST_RED), 0, "{}", t.err());
    t.lib.fixes.unreadable.set(true);
    assert_eq!(pass_on(&t, "green\nhead-sha: h1\n"), 1);
    assert!(!has_call(&t.lib.calls, "file_flip_fix"));
    assert!(!t.lib.has("push origin h1:main"));
    assert!(t.err().contains("demo::it a_test"), "{}", t.err());
    assert!(
        record(&t).contains("flip_tests=demo::it a_test\n"),
        "{}",
        record(&t)
    );
}

/// How many fix items a green rerun of `a::testing` and `b::testing` files, in a repository
/// that is the home one or not.
fn filed_for_two_names(home: bool) -> usize {
    let mut t = flip_world();
    if home {
        t.lib.s.home_repo = "spira".into();
    }
    let red = "red\nrun-url: http://r/77\nstep-log: FAILED a::testing - x\nstep-log: FAILED b::testing - y\nstep-log: == 2 failed, 9 passed in 2s ==\n";
    assert_eq!(pass_on(&t, red), 0, "{}", t.err());
    assert_eq!(pass_on(&t, "green\nhead-sha: h1\n"), 0, "{}", t.err());
    count(&t.lib.calls, "file_flip_fix")
}

#[test_id(tkmd4sy)]
#[test]
fn another_repositorys_test_names_are_never_read_as_test_ids() {
    assert_eq!(filed_for_two_names(false), 2);
    assert_eq!(filed_for_two_names(true), 1);
}

#[test_id(tmlja8y)]
#[test]
fn a_pr_merged_on_a_green_flip_rerun_still_files_its_fix_beads_before_it_lands() {
    let t = flip_world();
    assert_eq!(pass_on(&t, NEXTEST_RED), 0, "{}", t.err());
    *t.forge.pr_state.borrow_mut() = Some("merged".into());
    *t.forge.merge_commit.borrow_mut() = Some("abc123".into());
    t.lib.flip_filing_down.set(true);
    assert_eq!(t.run(&["verdict", "spira"]), 1);
    assert!(t.qfile("open").exists());
    assert!(!t.lib.has("bead_close"));
    t.lib.flip_filing_down.set(false);
    assert_eq!(t.run(&["verdict", "spira"]), 0, "{}", t.err());
    assert_eq!(count(&t.lib.calls, "file_flip_fix"), 2);
    assert!(t.lib.has("bead_close sp-a abc123"));
}

#[test_id(t42d827)]
#[test]
fn a_flip_rerun_that_is_red_again_goes_to_its_mender_and_is_not_rerun() {
    let t = flip_world();
    let red = format!("{NEXTEST_RED}run-id: 77\n");
    assert_eq!(pass_on(&t, &red), 0, "{}", t.err());
    assert_eq!(pass_on(&t, &red), 0, "{}", t.err());
    assert_eq!(count(&t.forge.calls, "workflow-rerun"), 1);
    assert_eq!(red_forge_creates(&t).len(), 1);
    assert!(
        t.lib
            .calls
            .borrow()
            .iter()
            .any(|c| c.starts_with("comment sp-a") && c.contains("red twice on the same run")),
        "{:?}",
        t.lib.calls.borrow()
    );
}

#[test_id(txsdt2g)]
#[test]
fn a_red_with_more_failures_than_the_flip_cap_or_unnamed_ones_goes_to_its_mender_without_a_rerun() {
    let four: String = (0..4)
        .map(|n| format!("step-log: FAILED t.py::t{n} - x\n"))
        .collect();
    let truncated = "step-log: FAILED t.py::t0 - x\nstep-log: == 9 failed, 1 passed in 2s ==\n";
    let tier_only = "step-log: CI FAILED during step: unit\n";
    let with_errors = "step-log: FAILED t.py::t0 - x\nstep-log: == 1 failed, 2 errors in 2s ==\n";
    let second_job_cut = "failed-step: a / t\nstep-log: FAILED t.py::t0 - x\nstep-log: FAILED t.py::t1 - x\nstep-log: == 2 failed in 2s ==\nfailed-step: b / t\nstep-log: == 2 failed in 2s ==\n";
    let a_job_naming_no_test = "failed-step: a / t\nstep-log: FAILED t.py::t0 - x\nfailed-step: b / lint\nstep-log: lint: refused\n";
    for log in [
        four.as_str(),
        truncated,
        tier_only,
        with_errors,
        second_job_cut,
        a_job_naming_no_test,
    ] {
        let t = flip_world();
        assert_eq!(pass_on(&t, &format!("red\n{log}")), 0, "{}", t.err());
        assert_eq!(count(&t.forge.calls, "workflow-rerun"), 0, "{log}");
        assert_eq!(red_forge_creates(&t).len(), 1, "{log}");
    }
}

#[test_id(trkks75)]
#[test]
fn tests_red_on_both_runs_are_owed_no_flip_bead_even_if_the_pr_then_merges() {
    let t = flip_world();
    assert_eq!(pass_on(&t, NEXTEST_RED), 0, "{}", t.err());
    assert_eq!(pass_on(&t, NEXTEST_RED), 0, "{}", t.err());
    assert!(!record(&t).contains("flip_tests="), "{}", record(&t));
    *t.forge.pr_state.borrow_mut() = Some("merged".into());
    *t.forge.merge_commit.borrow_mut() = Some("abc123".into());
    assert_eq!(t.run(&["verdict", "spira"]), 0, "{}", t.err());
    assert!(!has_call(&t.lib.calls, "file_flip_fix"));
}

#[test_id(te9m6zh)]
#[test]
fn a_rebuild_on_a_moved_base_gives_the_new_head_its_own_flip_rerun() {
    let t = flip_world();
    assert_eq!(pass_on(&t, NEXTEST_RED), 0, "{}", t.err());
    t.git.set("refs/remotes/origin/main", "b1");
    assert_eq!(pass_on(&t, "green\nhead-sha: h1\n"), 0, "{}", t.err());
    assert!(t.out().contains("rebuilt on moved base"), "{}", t.out());
    assert!(!record(&t).contains("flip_"), "{}", record(&t));
    assert_eq!(pass_on(&t, NEXTEST_RED), 0, "{}", t.err());
    assert_eq!(count(&t.forge.calls, "workflow-rerun 77 --flip"), 2);
}

fn rebuild_world() -> T {
    let t = flip_world();
    t.git.set("refs/remotes/origin/main", "b1");
    reads_the_list_at(
        &t,
        "merged-tb",
        "      run: echo \"${{ vars.SPIRA_TEST_DENY_LIST }}\" > deny\n",
    );
    t
}

#[test_id(t1e7990)]
#[test]
fn a_rebuild_on_a_moved_base_writes_the_deny_list_variable_before_the_new_head_is_pushed() {
    let t = rebuild_world();
    assert_eq!(pass_on(&t, "green\nhead-sha: h1\n"), 0, "{}", t.err());
    assert!(t.out().contains("rebuilt on moved base"), "{}", t.out());
    assert_eq!(
        count(
            &t.forge.calls,
            "variable-set SPIRA_TEST_DENY_LIST\n# test-registry deny-list at="
        ),
        1
    );
}

#[test_id(t158vo2)]
#[test]
fn a_rebuild_whose_variable_write_fails_pushes_nothing_and_keeps_the_batch_open() {
    let t = rebuild_world();
    *t.forge.variable_err.borrow_mut() = Some("rc=1: HTTP 403".into());
    assert_eq!(pass_on(&t, "green\nhead-sha: h1\n"), 1, "{}", t.out());
    let err = t.err();
    assert!(
        err.contains("SPIRA_TEST_DENY_LIST") && err.contains("HTTP 403"),
        "{err}"
    );
    assert!(!t.lib.has("push origin +"), "{:?}", t.lib.calls.borrow());
    assert!(!has_call(&t.forge.calls, "pr-close"));
    assert!(record(&t).contains("head=h1\nbase=b0\n"), "{}", record(&t));
    assert_eq!(pass_on(&t, "green\nhead-sha: h1\n"), 1);
    assert_eq!(t.lib.mails.borrow().len(), 1, "{:?}", t.lib.mails.borrow());
    assert!(
        t.lib.mails.borrow()[0].1.contains("queue abandon"),
        "{:?}",
        t.lib.mails.borrow()
    );
    *t.forge.variable_err.borrow_mut() = None;
    assert_eq!(pass_on(&t, "green\nhead-sha: h1\n"), 0, "{}", t.err());
    assert!(t.lib.has("push origin +"), "{:?}", t.lib.calls.borrow());
}

// ------------------------------------------------------------------ queue.forge batch

fn batch(t: &T) {
    t.open_record("pr=12\nhead=h1\nbase=b0\nmembers=sp-a:ta sp-b:tb\nopened=500\nbranch=spira/queue/x\nowner=batcher\n");
    t.git.set("refs/remotes/origin/main", "b0");
}

/// `batch`, with the lifecycle batch row spira-lc cut for it.
fn lc_batch(t: &T) {
    batch(t);
    let rec = record(t);
    t.open_record(&format!("{rec}batch_id=spira-1\nversion=3\n"));
}

fn record(t: &T) -> String {
    fs::read_to_string(t.qfile("open")).unwrap_or_default()
}

#[test_id(t7etc8f)]
#[test]
fn a_malformed_batch_record_is_refused() {
    let t = T::new(LandMode::Queue);
    t.open_record("pr=12\nhead=h1\n");
    assert_eq!(t.run(&["verdict", "spira"]), 1);
    assert!(t.err().contains("verdict spira: malformed batch record"));
    assert!(t.forge.calls.borrow().is_empty());
}

#[test_id(t0so7or)]
#[test]
fn a_concierge_claim_refuses_the_whole_pass() {
    let t = T::new(LandMode::Queue);
    t.open_record("pr=12\nhead=h1\nbase=b0\nmembers=sp-a:ta\nowner=concierge\n");
    assert_eq!(t.run(&["verdict", "spira"]), 0);
    assert!(
        t.err()
            .contains("verdict spira: refused — this batch is claimed by concierge"),
        "{}",
        t.err()
    );
    assert_eq!(*t.forge.calls.borrow(), vec!["pr-state 12".to_string()]);
    assert!(!has_call(&t.forge.calls, "check-status"));
    // the concierge itself, or the override, may settle it
    t.var("SPIRA_QUEUE_ACTOR", "concierge");
    assert_eq!(t.run(&["verdict", "spira"]), 0);
    assert!(has_call(&t.forge.calls, "check-status 12"));
}

fn claimed_lc_batch(t: &T) {
    lc_batch(t);
    let rec = record(t);
    t.open_record(&format!("{rec}owner=concierge\n"));
}

#[test_id(tk12bic)]
#[test]
fn a_concierge_claimed_batch_whose_pr_merged_is_landed_without_override() {
    let t = T::new(LandMode::Queue);
    t.submitted(&["sp-a", "sp-b"]);
    claimed_lc_batch(&t);
    *t.forge.pr_state.borrow_mut() = Some("merged".into());
    *t.forge.merge_commit.borrow_mut() = Some("m1".into());
    t.lc.batch_states
        .borrow_mut()
        .insert("spira-1".into(), ("GREEN".into(), "5".into()));
    assert_eq!(t.run(&["verdict", "spira"]), 0, "{}", t.err());
    assert!(t.lc.has("land spira-1 5 m1"), "{:?}", t.lc.calls.borrow());
    for id in ["sp-a", "sp-b"] {
        assert!(t.lib.has(&format!("bead_close {id} m1")));
    }
    assert!(!t.qfile("open").exists());
    assert!(!has_call(&t.forge.calls, "check-status"));
    assert!(!t.err().contains("claimed by concierge"), "{}", t.err());
}

#[test_id(t6v2ip6)]
#[test]
fn a_concierge_claimed_batch_whose_pr_closed_is_abandoned_without_override() {
    let t = T::new(LandMode::Queue);
    claimed_lc_batch(&t);
    *t.forge.pr_state.borrow_mut() = Some("closed".into());
    assert_eq!(t.run(&["verdict", "spira"]), 0, "{}", t.err());
    assert!(
        t.lc.has("abandon-batch spira-1"),
        "{:?}",
        t.lc.calls.borrow()
    );
    assert!(!t.qfile("open").exists());
    assert!(!has_call(&t.forge.calls, "check-status"));
    assert!(!t.err().contains("claimed by concierge"), "{}", t.err());
}

#[test_id(txedu4c)]
#[test]
fn a_concierge_claim_still_refuses_an_empty_batch_and_a_batch_with_no_pr() {
    let t = T::new(LandMode::Queue);
    t.open_record("pr=12\nhead=h1\nbase=b0\nmembers=\nopened=500\nowner=concierge\nbatch_id=spira-1\nversion=3\n");
    assert_eq!(t.run(&["verdict", "spira"]), 0);
    assert!(t.err().contains("claimed by concierge"), "{}", t.err());
    assert!(!t.lc.has("abandon-batch"));
    assert!(t.qfile("open").exists());

    let t = T::new(LandMode::Queue);
    t.open_record("head=h1\nbase=b0\nmembers=sp-a:ta\nopened=500\nowner=concierge\nbatch_id=spira-1\nversion=3\n");
    t.clock.now.set(500 + t.s().verdict.ci_maxsec + 1);
    assert_eq!(t.run(&["verdict", "spira"]), 0);
    assert!(t.err().contains("claimed by concierge"), "{}", t.err());
    assert!(!t.lc.has("abandon-batch"));
    assert!(t.qfile("open").exists());
}

#[test_id(trumibs)]
#[test]
fn pending_waits_while_the_run_is_young_or_progressing_and_cancels_a_stuck_one() {
    // no run yet: age from the record's opened stamp
    let t = T::new(LandMode::Queue);
    batch(&t);
    assert_eq!(t.run(&["verdict", "spira"]), 0);
    assert!(
        t.out()
            .contains("verdict spira: PR 12 pending (run age 500s)"),
        "{}",
        t.out()
    );
    // a run whose start cannot be read: never cancelled
    let t = T::new(LandMode::Queue);
    batch(&t);
    *t.forge.run.borrow_mut() = Some("77".into());
    assert_eq!(t.run(&["verdict", "spira"]), 0);
    assert!(
        t.out()
            .contains("verdict spira: PR 12 pending (run 77 age unknown)"),
        "{}",
        t.out()
    );
    // old but active
    let mut t = T::new(LandMode::Queue);
    batch(&t);
    t.lib.s.verdict.ci_maxsec = 100;
    *t.forge.run.borrow_mut() = Some("77".into());
    *t.forge.meta.borrow_mut() = "started-at: 800\nlast-activity: 950\n".into();
    assert_eq!(t.run(&["verdict", "spira"]), 0);
    assert!(
        t.out()
            .contains("verdict spira: PR 12 run 77 progressing (last activity 50s ago)"),
        "{}",
        t.out()
    );
    assert!(!has_call(&t.forge.calls, "run-cancel"));
    // past the global cap but inside the run's declared timeout: never cancelled, even idle
    let mut t = T::new(LandMode::Queue);
    batch(&t);
    t.lib.s.verdict.ci_maxsec = 100;
    t.lib.s.verdict.ci_idle_sec = 30;
    *t.forge.run.borrow_mut() = Some("77".into());
    *t.forge.meta.borrow_mut() = "started-at: 800\nlast-activity: 950\ntimeout-sec: 5400\n".into();
    assert_eq!(t.run(&["verdict", "spira"]), 0);
    assert!(!has_call(&t.forge.calls, "run-cancel"));
    assert!(t.out().contains("pending (run age 200s)"), "{}", t.out());
    // past its declared timeout and idle: cancelled
    let mut t = T::new(LandMode::Queue);
    batch(&t);
    t.lib.s.verdict.ci_maxsec = 100;
    t.lib.s.verdict.ci_idle_sec = 30;
    *t.forge.run.borrow_mut() = Some("77".into());
    *t.forge.meta.borrow_mut() = "started-at: 800\nlast-activity: 950\ntimeout-sec: 150\n".into();
    assert_eq!(t.run(&["verdict", "spira"]), 0);
    assert!(has_call(&t.forge.calls, "run-cancel 77"));
    // old and idle: cancelled, the record untouched for the next pass
    let mut t = T::new(LandMode::Queue);
    batch(&t);
    t.lib.s.verdict.ci_maxsec = 100;
    t.lib.s.verdict.ci_idle_sec = 30;
    *t.forge.run.borrow_mut() = Some("77".into());
    *t.forge.meta.borrow_mut() = "started-at: 800\nlast-activity: 950\n".into();
    let before = record(&t);
    assert_eq!(t.run(&["verdict", "spira"]), 0);
    assert!(has_call(&t.forge.calls, "run-cancel 77"));
    assert!(
        t.out().contains(
            "verdict spira: PR 12 run stuck (200s, idle 50s) — cancelled; will retry on next pass"
        ),
        "{}",
        t.out()
    );
    assert_eq!(record(&t), before);
}

#[test_id(tvmxa00)]
#[test]
fn a_failed_status_call_is_pending_not_a_verdict() {
    let t = T::new(LandMode::Queue);
    batch(&t);
    t.forge.status.borrow_mut().push(None);
    assert_eq!(t.run(&["verdict", "spira"]), 0);
    assert!(t.out().contains("PR 12 pending"), "{}", t.out());
    assert!(!t.lc.has("abandon-batch"));
}

#[test_id(t89ldd3)]
#[test]
fn a_refused_batch_rerun_is_not_counted_and_mails_once_per_head() {
    let t = T::new(LandMode::Queue);
    lc_batch(&t);
    *t.forge.run.borrow_mut() = Some("77".into());
    *t.forge.rerun_refused.borrow_mut() = true;
    for _ in 0..3 {
        t.forge
            .status
            .borrow_mut()
            .push(Some("harness_fault\n".into()));
        assert_eq!(t.run(&["verdict", "spira"]), 0, "{}", t.err());
    }
    assert!(!record(&t).contains("retries="), "{}", record(&t));
    assert!(!t.out().contains("re-running"), "{}", t.out());
    let mails = t
        .lib
        .calls
        .borrow()
        .iter()
        .filter(|c| c.starts_with("notify spira re-run of PR 12's gate run could not start"))
        .count();
    assert_eq!(mails, 1);
}

#[test_id(tyf4ou2)]
#[test]
fn harness_fault_reruns_within_the_budget_then_closes_and_returns_members() {
    let t = T::new(LandMode::Queue);
    lc_batch(&t);
    *t.forge.run.borrow_mut() = Some("77".into());
    t.forge.status.borrow_mut().extend([
        Some("harness_fault\n".into()),
        Some("provision_fault\n".into()),
        Some("harness_fault\n".into()),
    ]);
    assert_eq!(t.run(&["verdict", "spira"]), 0);
    assert!(t
        .out()
        .contains("verdict spira: PR 12 harness fault — re-running (attempt 1/2)"));
    assert!(record(&t).ends_with("retries=1\n"));
    assert_eq!(t.run(&["verdict", "spira"]), 0);
    assert!(t.out().contains("re-running (attempt 2/2)"));
    assert!(record(&t).ends_with("retries=2\n") && !record(&t).contains("retries=1"));
    assert_eq!(count(&t.forge.calls, "workflow-rerun 77"), 2);
    assert_eq!(t.run(&["verdict", "spira"]), 0);
    assert!(t
        .out()
        .contains("verdict spira: PR 12 harness fault — retries exhausted; closing batch"));
    assert!(has_call(&t.forge.calls, "pr-close 12"));
    assert!(t.lc.has("abandon-batch spira-1 CI_RUNNING 4 batch closed"));
    assert!(!t.qfile("open").exists());
    let calls = t.lc.calls.borrow();
    let abandon = calls
        .iter()
        .position(|c| c.starts_with("abandon-batch"))
        .unwrap();
    let last_close = calls
        .iter()
        .rposition(|c| c == "mending-close-ended")
        .unwrap();
    assert!(
        last_close > abandon,
        "open MENDING rows are ended after the batch is terminal: {calls:?}"
    );
    drop(calls);
    let mail = t
        .scripts
        .calls
        .borrow()
        .iter()
        .find(|c| c.starts_with("mail-operator"))
        .cloned()
        .unwrap();
    assert!(mail.starts_with("mail-operator Merge queue: spira CI fault after 3 attempts\n## Note\nMerge queue batch for spira closed after 3 failed CI run attempts.\n\nPR 12 (head h1) has been closed."), "{mail}");
}

/// The `(repo, reason)` of each provision failure the verbs in `run` pushed.
fn provision_failures(t: &T, run: impl FnOnce()) -> Vec<(String, String, f64)> {
    let cap = spira_otel::metrics::fixture::Capture::start();
    t.env
        .resolved
        .borrow_mut()
        .insert("SPIRA_METRICS_ENDPOINT".into(), cap.addr.clone());
    run();
    cap.samples(0)
        .iter()
        .filter(|c| c.name == "spira_ci_provision_failed")
        .map(|c| {
            let label = |k| c.label(k).unwrap_or("").to_string();
            (label("repo"), label("reason"), c.value)
        })
        .collect()
}

fn one(reason: &str) -> Vec<(String, String, f64)> {
    vec![("spira".into(), reason.into(), 1.0)]
}

#[test_id(tuk07cz)]
#[test]
fn a_failed_provision_is_counted_under_the_reason_its_output_gives() {
    for (answer, reason) in [
        (
            "provision_fault\nprovision-error: ##[error]runner sp-x never registered within 240s\n",
            "never-registered",
        ),
        (
            "provision_fault\nprovision-error: template 9000 has apt automation enabled; reseal it\n",
            "apt-automation",
        ),
        ("provision_fault\ncapacity: VcpuLimitExceeded\n", "capacity"),
        ("provision_fault\n", "other"),
    ] {
        let t = T::new(LandMode::Queue);
        lc_batch(&t);
        *t.forge.run.borrow_mut() = Some("77".into());
        t.forge.status.borrow_mut().push(Some(answer.into()));
        let got = provision_failures(&t, || {
            assert_eq!(t.run(&["verdict", "spira"]), 0, "{}", t.err());
        });
        assert_eq!(got, one(reason), "{answer}");
        if reason == "capacity" {
            assert!(t.qfile("capacity-backoff").is_file());
            assert!(has_call(&t.scripts.calls, "mail-operator Merge queue: spira waiting on capacity"));
        }
    }
}

#[test_id(txswbgj)]
#[test]
fn each_failed_provision_attempt_is_counted_once_and_no_other_fault_is() {
    let t = T::new(LandMode::Queue);
    lc_batch(&t);
    *t.forge.run.borrow_mut() = Some("77".into());
    let fault = || {
        t.forge
            .status
            .borrow_mut()
            .push(Some("provision_fault\n".into()))
    };
    let pass = || assert_eq!(t.run(&["verdict", "spira"]), 0, "{}", t.err());
    let got = provision_failures(&t, || {
        fault();
        *t.forge.rerun_refused.borrow_mut() = true;
        pass();
        fault();
        pass();
        *t.forge.rerun_refused.borrow_mut() = false;
        fault();
        pass();
        fault();
        pass();
        t.forge
            .status
            .borrow_mut()
            .push(Some("harness_fault\n".into()));
        pass();
        let skipped = "provision_fault\nprovision-skipped: provision\n";
        t.forge.status.borrow_mut().push(Some(skipped.into()));
        // The budget is spent and that batch closed: a new one, nothing counted on it yet.
        lc_batch(&t);
        pass();
    });
    assert_eq!(got, [one("other"), one("other")].concat(), "{}", t.out());
}

#[test_id(ty063j7)]
#[test]
fn a_publish_prs_failed_provision_is_counted_once_an_attempt_however_often_it_is_judged() {
    let t = T::new(LandMode::QueueLocal);
    publish_record(&t);
    *t.forge.run.borrow_mut() = Some("77".into());
    let got = provision_failures(&t, || {
        // Two re-runs, the pass that exhausts them, and two more that find it still failed.
        for _ in 0..5 {
            t.forge
                .status
                .borrow_mut()
                .push(Some("provision_fault\n".into()));
            assert_eq!(t.run(&["verdict", "spira"]), 0, "{}", t.err());
        }
    });
    assert_eq!(got, [one("other"), one("other"), one("other")].concat());
}

#[test_id(tpuuvzx)]
#[test]
fn a_provision_failure_on_a_rebuilt_head_is_counted_though_its_retries_start_again() {
    let t = T::new(LandMode::Queue);
    lc_batch(&t);
    *t.forge.run.borrow_mut() = Some("77".into());
    *t.forge.rerun_refused.borrow_mut() = true;
    let fault = || {
        t.forge
            .status
            .borrow_mut()
            .push(Some("provision_fault\n".into()));
        assert_eq!(t.run(&["verdict", "spira"]), 0, "{}", t.err());
    };
    let got = provision_failures(&t, || {
        fault();
        // What a moved-base rebuild leaves: a new head, no retries, the rest of the record.
        let rebuilt = record(&t).replace("head=h1\n", "head=h2\n");
        t.open_record(&rebuilt);
        fault();
    });
    assert_eq!(got, [one("other"), one("other")].concat());
}

#[test_id(tptcgm6)]
#[test]
fn a_runner_loss_reruns_once_then_escalates_as_environment_and_ejects_nobody() {
    let t = T::new(LandMode::Queue);
    lc_batch(&t);
    *t.forge.run.borrow_mut() = Some("77".into());
    let lost = "harness_fault\nrunner-lost: ci / Run CI\nrunner-market: spot\n";
    t.forge
        .status
        .borrow_mut()
        .extend([Some(lost.into()), Some(lost.into())]);
    assert_eq!(t.run(&["verdict", "spira"]), 0);
    assert!(
        t.out().contains("runner lost (ci / Run CI, market spot)"),
        "{}",
        t.out()
    );
    assert!(t.out().contains("re-running (attempt 1/1)"), "{}", t.out());
    assert_eq!(t.run(&["verdict", "spira"]), 0);
    assert!(t.out().contains("runner lost"), "{}", t.out());
    assert!(!t.out().contains("ejected"), "{}", t.out());
    assert_eq!(count(&t.forge.calls, "workflow-rerun 77"), 1);
    assert!(t
        .scripts
        .calls
        .borrow()
        .iter()
        .any(|c| c.contains("runner lost twice on one tip (environment fault)")));
}

#[test_id(tm8qepx)]
#[test]
fn green_on_another_head_or_no_head_is_refused_as_a_fault() {
    for (answer, line, subject) in [
        ("green\nhead-sha: hX\n", "verdict spira: PR 12 CI head mismatch (ci=hX sealed=h1) — harness fault; PR closed, members requeued", "Merge queue: spira CI head mismatch"),
        ("green\n", "verdict spira: PR 12 green but head-sha missing — cannot verify sealed head; harness fault; PR closed, members requeued", "Merge queue: spira CI head unverifiable (missing head-sha)"),
    ] {
        let t = T::new(LandMode::Queue);
        lc_batch(&t);
        t.forge.status.borrow_mut().push(Some(answer.into()));
        assert_eq!(t.run(&["verdict", "spira"]), 0);
        assert!(t.out().contains(line), "{}", t.out());
        assert!(has_call(&t.scripts.calls, &format!("mail-operator {subject}\n")));
        assert!(t.lc.has("abandon-batch spira-1"));
        assert!(!t.lib.has("push") && !t.lc.has("land "));
        assert!(!t.qfile("open").exists());
    }
}

#[test_id(tx8ylkc)]
#[test]
fn a_refused_fast_forward_keeps_the_batch() {
    let t = T::new(LandMode::Queue);
    batch(&t);
    t.lib.push_ok.set(false);
    t.forge
        .status
        .borrow_mut()
        .push(Some("green\nhead-sha: h1\n".into()));
    assert_eq!(t.run(&["verdict", "spira"]), 1);
    assert!(t
        .err()
        .contains("verdict spira: PR 12 fast-forward push failed"));
    assert!(t.qfile("open").exists());
    assert!(!t.lc.has("abandon-batch"));
}

// covers: UC-landing-merge-queue-45
#[test_id(ta5y6y0)]
#[test]
fn green_on_an_unmoved_master_based_repo_fast_forwards_master_and_never_main() {
    let t = T::new(LandMode::Queue);
    t.submitted(&["sp-a", "sp-b"]);
    batch(&t);
    t.lib.r.borrow_mut().landref = Some("origin/master".into());
    t.git.set("refs/remotes/origin/master", "b0");
    t.forge
        .status
        .borrow_mut()
        .push(Some("green\nhead-sha: h1\n".into()));
    assert_eq!(t.run(&["verdict", "spira"]), 0, "{}", t.err());
    assert!(
        t.lib.has("push origin h1:master"),
        "{:?}",
        t.lib.calls.borrow()
    );
    assert!(!t.lib.has("push origin h1:main"));
}

// covers: UC-landing-merge-queue-45
#[test_id(t2jl9ik)]
#[test]
fn green_with_lifecycle_on_walks_the_batch_to_landed_on_spira_lc() {
    let t = T::new(LandMode::Queue);
    t.open_record("pr=12\nhead=h1\nbase=b0\nmembers=sp-a:ta\nbranch=\nbatch_id=B1\nversion=3\n");
    t.git.set("refs/remotes/origin/main", "b0");
    t.lc.batch_states
        .borrow_mut()
        .insert("B1".into(), ("OPEN".into(), "3".into()));
    t.forge
        .status
        .borrow_mut()
        .push(Some("green\nhead-sha: h1\n".into()));
    assert_eq!(t.run(&["verdict", "spira"]), 0, "{}", t.err());
    let lc = t.lc.calls.borrow().clone();
    assert!(
        lc.contains(&"event batch B1 OPEN 3 {\"CiStarted\":{\"run\":\"12\"}}".to_string()),
        "{lc:?}"
    );
    assert!(
        lc.contains(&"event batch B1 CI_RUNNING 4 \"Green\"".to_string()),
        "{lc:?}"
    );
    assert!(lc.contains(&"land B1 5 h1".to_string()), "{lc:?}");
    assert!(t.out().contains("verdict: B1 landed on spira-lc (sha=h1)"));
}

#[test_id(tnvfqt7)]
#[test]
fn green_on_a_batch_a_red_already_started_records_green_with_no_gap_and_no_second_ci_started() {
    let t = T::new(LandMode::Queue);
    t.open_record("pr=12\nhead=h1\nbase=b0\nmembers=sp-a:ta\nbranch=\nbatch_id=B1\nversion=3\n");
    t.git.set("refs/remotes/origin/main", "b0");
    t.lc.batch_states
        .borrow_mut()
        .insert("B1".into(), ("CI_RUNNING".into(), "4".into()));
    t.forge
        .status
        .borrow_mut()
        .push(Some("green\nhead-sha: h1\n".into()));
    assert_eq!(t.run(&["verdict", "spira"]), 0, "{}", t.err());
    let lc = t.lc.calls.borrow().clone();
    assert!(!lc.iter().any(|c| c.contains("CiStarted")), "{lc:?}");
    assert!(
        lc.contains(&"event batch B1 CI_RUNNING 4 \"Green\"".to_string()),
        "{lc:?}"
    );
    assert!(lc.contains(&"land B1 5 h1".to_string()), "{lc:?}");
}

#[test_id(tr4pa6z)]
#[test]
fn a_local_branch_named_like_the_remote_land_ref_is_not_read_as_the_base() {
    let t = T::new(LandMode::Queue);
    t.submitted(&["sp-a"]);
    lc_batch(&t);
    t.git.set("refs/remotes/origin/main", "b0");
    t.git.set("refs/heads/origin/main", "h1");
    t.git.ancestor("ta", "h1");
    t.forge
        .status
        .borrow_mut()
        .push(Some("green\nhead-sha: h1\n".into()));
    assert_eq!(t.run(&["verdict", "spira"]), 0, "{}", t.err());
    assert!(
        t.out()
            .contains("verdict spira: PR 12 landed by fast-forward (h1)"),
        "{}",
        t.out()
    );
}

#[test_id(ti62ugo)]
#[test]
fn a_moved_base_already_carrying_a_member_closes_and_lands_that_member() {
    let t = T::new(LandMode::Queue);
    t.submitted(&["sp-a"]);
    lc_batch(&t);
    t.git.set("refs/remotes/origin/main", "b1");
    t.git.ancestor("ta", "b1");
    t.forge
        .status
        .borrow_mut()
        .push(Some("green\nhead-sha: h1\n".into()));
    assert_eq!(t.run(&["verdict", "spira"]), 0);
    assert!(!t.git.calls.borrow().iter().any(|c| c.starts_with("merge")));
    assert!(has_call(&t.forge.calls, "pr-close 12"));
    assert!(t
        .out()
        .contains("verdict spira: PR 12 base moved (b1) — closed, members requeued"));
    assert!(
        t.lc.has("abandon-batch spira-1 CI_RUNNING 4 base moved")
            && t.lc.has("event bead sp-a CERTIFIED 3 \"Deliver\"")
            && t.lib.has("bead_close sp-a b1")
    );
    assert!(t
        .out()
        .contains("verdict spira: sp-a already in moved base — LANDED"));
    assert!(!t.lc.has("event bead sp-b"));
    assert!(!t.qfile("open").exists());
}

#[test_id(to9a2i1)]
#[test]
fn red_calls_a_mender_once_per_suite_and_records_it() {
    let t = T::new(LandMode::Queue);
    lc_batch(&t);
    t.forge.status.borrow_mut().push(Some("red\nred-suite: test-b.sh\nred-suite: test-a.sh\nred-suite: test-b.sh\nrun-url: http://r/5\n".into()));
    assert_eq!(t.run(&["verdict", "spira"]), 0, "{}", t.err());
    assert_eq!(red_forge_creates(&t).len(), 2, "{}", t.out());
    assert!(
        record(&t).ends_with("mender=sp-fix1,sp-fix1\n"),
        "{}",
        record(&t)
    );
    assert!(t.out().contains(
        "verdict spira: PR 12 red (test-b.sh,test-a.sh) — batcher-owned, called mender (sp-fix1,sp-fix1)"
    ));
    assert!(
        !has_call(&t.forge.calls, "pr-close")
            && !t.lc.has("abandon-batch")
            && !t.lib.has("bead_reopen")
    );
    t.forge
        .status
        .borrow_mut()
        .push(Some("red\nred-suite: test-a.sh\n".into()));
    assert_eq!(t.run(&["verdict", "spira"]), 0);
    assert_eq!(red_forge_creates(&t).len(), 2);
    assert!(t.out().contains(
        "verdict spira: PR 12 red — batcher-owned, mender already called (sp-fix1,sp-fix1)"
    ));
}

#[test_id(tbhqbta)]
#[test]
fn a_red_batch_bars_every_member_tip_until_an_abandon_or_an_eject_attributes_it() {
    let t = T::new(LandMode::Queue);
    lc_batch(&t);
    t.forge
        .status
        .borrow_mut()
        .push(Some("red\nred-suite: test-a.sh\n".into()));
    assert_eq!(t.run(&["verdict", "spira"]), 0, "{}", t.err());
    assert_eq!(
        fs::read_to_string(t.qfile("red-tips")).unwrap(),
        "sp-a ta\nsp-b tb\n"
    );
    assert_eq!(t.run(&["abandon", "--reason", "flake"]), 0, "{}", t.err());
    assert_eq!(fs::read_to_string(t.qfile("red-tips")).unwrap(), "");
}

#[test_id(todno2f)]
#[test]
fn a_red_forge_batch_calls_a_mender_per_red_suite_once() {
    let t = T::new(LandMode::Queue);
    lc_batch(&t);
    t.forge.status.borrow_mut().push(Some(
        "red\nred-suite: test-b.sh\nred-suite: test-a.sh\n".into(),
    ));
    assert_eq!(t.run(&["verdict", "spira"]), 0, "{}", t.err());
    let events = |t: &T| {
        t.lc.calls
            .borrow()
            .iter()
            .filter(|c| c.contains("\"Failed\""))
            .count()
    };
    assert_eq!(events(&t), 2);
    assert!(t.lib.has("create_bug"), "{}", t.out());
    assert_eq!(
        t.lib
            .calls
            .borrow()
            .iter()
            .filter(|c| c.starts_with("create_bug") && c.contains("mender-failure"))
            .count(),
        2
    );
    t.forge
        .status
        .borrow_mut()
        .push(Some("red\nred-suite: test-a.sh\n".into()));
    assert_eq!(t.run(&["verdict", "spira"]), 0);
    assert_eq!(events(&t), 2);
}

fn red_forge_creates(t: &T) -> Vec<String> {
    t.lib
        .calls
        .borrow()
        .iter()
        .filter(|c| c.starts_with("create_bug"))
        .cloned()
        .collect()
}

fn red_forge_run(t: &T) {
    t.forge
        .status
        .borrow_mut()
        .push(Some("red\nred-suite: gate-deploy-ci-sh\n".into()));
    assert_eq!(t.run(&["verdict", "spira"]), 0, "{}", t.err());
}

#[test_id(tdqvo0c)]
#[test]
fn a_one_member_red_forge_batch_files_a_mend_and_returns_no_member_without_its_verdict() {
    let t = T::new(LandMode::Queue);
    t.open_record("pr=12\nhead=h1\nbase=b0\nmembers=sp-a:ta\nopened=500\nbranch=spira/queue/x\nowner=batcher\nbatch_id=spira-1\nversion=3\n");
    t.git.set("refs/remotes/origin/main", "b0");
    red_forge_run(&t);
    assert_eq!(red_forge_creates(&t).len(), 1, "{}", t.out());
    assert!(!t.lc.has("return"), "{:?}", t.lc.calls.borrow());
    assert!(!has_call(&t.forge.calls, "pr-close"));
}

#[test_id(t6364cr)]
#[test]
fn a_red_forge_batch_with_a_member_in_rework_files_a_mend() {
    let t = T::new(LandMode::Queue);
    lc_batch(&t);
    t.lc.bead_rows
        .borrow_mut()
        .insert("sp-a".into(), ("REWORK".into(), "3".into()));
    red_forge_run(&t);
    assert_eq!(red_forge_creates(&t).len(), 1, "{}", t.out());
}

#[test_id(ti4d603)]
#[test]
fn a_multi_member_red_forge_batch_files_one_mend_carrying_the_repo_label() {
    let t = T::new(LandMode::Queue);
    lc_batch(&t);
    red_forge_run(&t);
    let made = red_forge_creates(&t);
    assert_eq!(made.len(), 1, "{made:?}");
    assert!(made[0].contains(",repo:spira "), "{made:?}");
}

#[test_id(t4mjwo2)]
#[test]
fn a_red_forge_batch_starts_its_pass_before_the_failed_event_because_its_row_is_open() {
    let t = T::new(LandMode::Queue);
    lc_batch(&t);
    *t.lc.batch_view.borrow_mut() = Some(("OPEN".into(), 3, 0, String::new()));
    t.forge.status.borrow_mut().push(Some(
        "red\nred-suite: test-a.sh\nred-suite: test-b.sh\n".into(),
    ));
    assert_eq!(t.run(&["verdict", "spira"]), 0, "{}", t.err());
    let calls = t.lc.calls.borrow().clone();
    let at = |needle: &str| {
        calls
            .iter()
            .position(|c| c.starts_with("event batch") && c.contains(needle))
    };
    assert!(
        at("\"PassStarted\"").is_some() && at("\"PassStarted\"") < at("\"Failed\""),
        "{calls:?}"
    );
    assert_eq!(
        calls
            .iter()
            .filter(|c| c.contains("\"PassStarted\""))
            .count(),
        1,
        "the second red finds the pass already running"
    );
    assert!(!t.err().contains("no mender for"), "{}", t.err());
}

#[test_id(t0omay3)]
#[test]
fn a_hand_cut_batch_red_goes_to_its_mender_too() {
    let t = T::new(LandMode::Queue);
    t.open_record(
        "pr=12\nhead=h1\nbase=b0\nmembers=sp-a:ta\nowner=operator\nbatch_id=spira-1\nversion=3\n",
    );
    t.forge
        .status
        .borrow_mut()
        .push(Some("red\nred-suite: test-a.sh\n".into()));
    assert_eq!(t.run(&["verdict", "spira"]), 0, "{}", t.err());
    assert_eq!(red_forge_creates(&t).len(), 1, "{}", t.out());
    assert!(
        t.out()
            .contains("verdict spira: PR 12 red (test-a.sh) — called mender (sp-fix1)"),
        "{}",
        t.out()
    );
}

#[test_id(tehba0t)]
#[test]
fn a_setup_red_is_rerun_once_then_abandoned_with_evidence_never_an_endless_defer() {
    let t = T::new(LandMode::Queue);
    lc_batch(&t);
    *t.forge.run.borrow_mut() = Some("77".into());
    let red = "red\nfailed-step: gate / Set up runner\nstep-log: no space left\n";
    let tick = |t: &T| {
        t.forge.status.borrow_mut().push(Some(red.into()));
        assert_eq!(t.run(&["verdict", "spira"]), 0, "{}", t.err());
    };
    let count = |t: &T, what: &str| {
        t.forge
            .calls
            .borrow()
            .iter()
            .filter(|c| c.starts_with(what))
            .count()
    };
    let mails = |t: &T| {
        t.scripts
            .calls
            .borrow()
            .iter()
            .filter(|c| c.starts_with("mail-operator"))
            .count()
    };
    tick(&t);
    assert_eq!(count(&t, "workflow-rerun 77"), 1);
    assert_eq!(mails(&t), 0);
    *t.forge.meta.borrow_mut() = "run-status: in_progress\n".into();
    tick(&t);
    assert_eq!(count(&t, "workflow-rerun 77"), 1, "{}", t.out());
    assert!(
        t.out().contains("setup red, re-run in flight"),
        "{}",
        t.out()
    );
    assert_eq!(mails(&t), 0, "a rerun inside the grace is still in flight");
    t.clock
        .now
        .set(t.clock.now.get() + t.lib.s.verdict.ci_idle_sec + 1);
    tick(&t);
    assert_eq!(mails(&t), 1);
    let calls = t.scripts.calls.borrow().join("\n");
    assert!(
        calls.contains("Failed step: gate / Set up runner") && calls.contains("no space left"),
        "{calls}"
    );
    assert!(
        t.lc.calls.borrow().iter().any(|c| c
            .starts_with("abandon-batch spira-1 CI_RUNNING 4 setup red")
            && c.contains("no space left")),
        "{:?}",
        t.lc.calls.borrow()
    );
    assert!(
        has_call(&t.forge.calls, "pr-close 12"),
        "{:?}",
        t.forge.calls.borrow()
    );
    assert!(
        !t.qfile("open").exists(),
        "the record goes so the next batch can be cut"
    );
    assert_eq!(count(&t, "workflow-rerun 77"), 1);
}

#[test_id(tu4vbth)]
#[test]
fn a_single_member_batch_red_at_the_same_step_after_the_rerun_bars_the_members_tip() {
    let t = T::new(LandMode::Queue);
    batch(&t);
    let rec = record(&t).replace("members=sp-a:ta sp-b:tb", "members=sp-b:tb");
    t.open_record(&format!("{rec}batch_id=spira-1\nversion=3\n"));
    *t.forge.run.borrow_mut() = Some("77".into());
    let red = "red\nfailed-step: gate / Lint\nstep-log: ##[error]I001 Organize imports\n";
    t.forge.status.borrow_mut().push(Some(red.into()));
    assert_eq!(t.run(&["verdict", "spira"]), 0, "{}", t.err());
    assert!(!t.lc.has("eject-member"), "{:?}", t.lc.calls.borrow());
    t.clock
        .now
        .set(t.clock.now.get() + t.lib.s.verdict.ci_idle_sec + 1);
    t.forge.status.borrow_mut().push(Some(red.into()));
    assert_eq!(t.run(&["verdict", "spira"]), 0, "{}", t.err());
    assert!(
        t.lc.has("eject-member spira-1 sp-b"),
        "{:?}",
        t.lc.calls.borrow()
    );
    assert_eq!(
        fs::read_to_string(t.qfile("red-tips")).unwrap(),
        "sp-b tb\n"
    );
    assert!(!t.qfile("open").exists());
}

#[test_id(tg2fyvg)]
#[test]
fn an_image_build_red_with_an_infra_signature_never_bars_the_single_members_tip() {
    let t = T::new(LandMode::Queue);
    batch(&t);
    let rec = record(&t).replace("members=sp-a:ta sp-b:tb", "members=sp-b:tb");
    t.open_record(&format!("{rec}batch_id=spira-1\nversion=3\n"));
    t.git.stat("b0", "tb", &[("deploy/image-lib.sh", 3, 1)]);
    *t.forge.run.borrow_mut() = Some("77".into());
    let red = "red\nfailed-step: gate / Build image\nstep-log: deploy/image-lib.sh:68: sccache: error: Timed out waiting for server startup\n";
    t.forge.status.borrow_mut().push(Some(red.into()));
    assert_eq!(t.run(&["verdict", "spira"]), 0, "{}", t.err());
    assert!(
        t.forge
            .calls
            .borrow()
            .iter()
            .any(|c| c.starts_with("workflow-rerun 77")),
        "the infra red is re-run first: {:?}",
        t.forge.calls.borrow()
    );
    t.clock
        .now
        .set(t.clock.now.get() + t.lib.s.verdict.ci_idle_sec + 1);
    t.forge.status.borrow_mut().push(Some(red.into()));
    assert_eq!(t.run(&["verdict", "spira"]), 0, "{}", t.err());
    assert!(!t.lc.has("eject-member"), "{:?}", t.lc.calls.borrow());
    assert!(
        !t.lc
            .calls
            .borrow()
            .iter()
            .any(|c| c.contains("batch-ejected")),
        "{:?}",
        t.lc.calls.borrow()
    );
    assert!(
        t.lc.calls
            .borrow()
            .iter()
            .any(|c| c.starts_with("abandon-batch spira-1")),
        "{:?}",
        t.lc.calls.borrow()
    );
    assert!(
        !t.qfile("red-tips").exists()
            || fs::read_to_string(t.qfile("red-tips")).unwrap().is_empty()
    );
    assert!(
        !t.qfile("open").exists(),
        "the record goes so the members are re-cut"
    );
}

#[test_id(tf167ol)]
#[test]
fn infra_red_reads_signatures_and_runner_provisioning_and_nothing_else() {
    let _env = testkit::env_read();
    assert!(infra_red("red\nfailed-step: build / Build image\nstep-log: sccache: error: Timed out waiting for server startup\n"));
    assert!(infra_red("red\nfailed-step: gate / Set up runner\n"));
    assert!(infra_red(
        "red\nfailed-step: x\nstep-log: dial tcp: TLS handshake timeout\n"
    ));
    assert!(!infra_red(
        "red\nfailed-step: gate / Lint\nstep-log: ##[error]I001 Organize imports\n"
    ));
    assert!(!infra_red(
        "red\nfailed-step: build / Build image\nstep-log: error[E0308]: mismatched types\n"
    ));
}

#[test_id(ts0we7a)]
#[test]
fn a_rerun_that_never_started_is_not_called_in_flight() {
    let t = T::new(LandMode::Queue);
    lc_batch(&t);
    *t.forge.run.borrow_mut() = Some("77".into());
    *t.forge.meta.borrow_mut() = "run-status: completed\n".into();
    let red = "red\nfailed-step: gate / Set up runner\nstep-log: no space left\n";
    for _ in 0..2 {
        t.forge.status.borrow_mut().push(Some(red.into()));
        assert_eq!(t.run(&["verdict", "spira"]), 0, "{}", t.err());
    }
    assert!(!t.out().contains("re-run in flight"), "{}", t.out());
    assert!(
        has_call(&t.forge.calls, "pr-close 12"),
        "{:?}",
        t.forge.calls.borrow()
    );
}

#[test_id(t157ezy)]
#[test]
fn a_compile_red_naming_a_members_file_ejects_that_member_with_the_compilers_location() {
    let t = T::new(LandMode::Queue);
    lc_batch(&t);
    t.git.stat("b0", "ta", &[("other/src/lib.rs", 1, 0)]);
    t.git
        .stat("b0", "tb", &[("spira-config/src/retired_keys.rs", 1, 0)]);
    *t.forge.run.borrow_mut() = Some("77".into());
    let red = "red\nfailed-step: gate / Build\nstep-log: error[E0062]: field `key` specified more than once\nstep-log:   --> spira-config/src/retired_keys.rs:1104:9\n";
    t.forge.status.borrow_mut().push(Some(red.into()));
    assert_eq!(t.run(&["verdict", "spira"]), 0, "{}", t.err());
    assert!(
        t.out()
            .contains("sp-b ejected: --> spira-config/src/retired_keys.rs:1104:9"),
        "{}",
        t.out()
    );
    assert!(
        !t.lc.has("eject-member spira-1 sp-a"),
        "{:?}",
        t.lc.calls.borrow()
    );
}

#[test_id(trfwqpc)]
#[test]
fn a_lint_red_naming_a_members_file_ejects_that_member_and_bars_its_tip() {
    let t = T::new(LandMode::Queue);
    lc_batch(&t);
    t.git.stat("b0", "ta", &[("mtg_collector/other.py", 1, 0)]);
    t.git
        .stat("b0", "tb", &[("mtg_collector/cli/data_cmd.py", 3, 1)]);
    *t.forge.run.borrow_mut() = Some("77".into());
    let red = "red\nfailed-step: gate / Lint\nstep-log: mtg_collector/cli/data_cmd.py:3:1: I001 [*] Import block is un-sorted or un-formatted\nstep-log: Found 1 error.\n";
    t.forge.status.borrow_mut().push(Some(red.into()));
    assert_eq!(t.run(&["verdict", "spira"]), 0, "{}", t.err());
    assert!(
        t.out()
            .contains("sp-b ejected: mtg_collector/cli/data_cmd.py:3:1: I001"),
        "{}",
        t.out()
    );
    assert!(
        t.lc.has("eject-member spira-1 sp-b"),
        "{:?}",
        t.lc.calls.borrow()
    );
    assert!(
        !t.lc.has("eject-member spira-1 sp-a"),
        "{:?}",
        t.lc.calls.borrow()
    );
    assert!(t.lib.has("cause_event sp-b eject-red"));
    assert!(!t
        .forge
        .calls
        .borrow()
        .iter()
        .any(|c| c.starts_with("workflow-rerun")));
    assert!(has_call(&t.forge.calls, "pr-close 12"));
    assert!(!t.qfile("open").exists());
    assert_eq!(
        fs::read_to_string(t.qfile("red-tips")).unwrap(),
        "sp-b tb\n"
    );
    let calls = t.lib.calls.borrow();
    let bugs: Vec<&String> = calls
        .iter()
        .filter(|c| c.starts_with("create_bug"))
        .collect();
    assert_eq!(bugs.len(), 1, "{bugs:?}");
    assert!(
        bugs[0].contains("mender-failure")
            && bugs[0].contains("gate-lint")
            && bugs[0].contains("sp-b")
            && bugs[0].contains("I001")
            && !bugs[0].contains("sp-a"),
        "{}",
        bugs[0]
    );
    assert!(
        t.lc.calls
            .borrow()
            .iter()
            .any(|c| c.contains("Failed") && c.contains("gate-lint")),
        "{:?}",
        t.lc.calls.borrow()
    );
}

#[test_id(tuytti3)]
#[test]
fn ejecting_the_member_a_red_names_retires_the_mender_bead_it_filed() {
    let t = T::new(LandMode::Queue);
    lc_batch(&t);
    *t.lib.bug_id.borrow_mut() = Some("sp-m1".into());
    t.git.stat("b0", "ta", &[("mtg_collector/other.py", 1, 0)]);
    t.git
        .stat("b0", "tb", &[("mtg_collector/cli/data_cmd.py", 3, 1)]);
    *t.forge.run.borrow_mut() = Some("77".into());
    t.forge.status.borrow_mut().push(Some(
        "red\nfailed-step: gate / Lint\nstep-log: mtg_collector/cli/data_cmd.py:3:1: I001\n".into(),
    ));
    assert_eq!(t.run(&["verdict", "spira"]), 0, "{}", t.err());
    assert!(t.lib.has("create_bug"), "{}", t.out());
    assert!(t.lib.has("bead_close sp-m1"), "{:?}", t.lib.calls.borrow());
    assert!(t.out().contains("mender bead sp-m1 retired"), "{}", t.out());
}

#[test_id(tr5k3u2)]
#[test]
fn a_lint_red_naming_no_members_file_is_still_a_setup_red() {
    let t = T::new(LandMode::Queue);
    lc_batch(&t);
    t.git.stat("b0", "ta", &[("a.py", 1, 0)]);
    t.git.stat("b0", "tb", &[("b.py", 1, 0)]);
    *t.forge.run.borrow_mut() = Some("77".into());
    t.forge.status.borrow_mut().push(Some(
        "red\nfailed-step: gate / Lint\nstep-log: elsewhere.py:3:1: I001 x\n".into(),
    ));
    assert_eq!(t.run(&["verdict", "spira"]), 0, "{}", t.err());
    assert!(!t.lc.has("eject-member"), "{:?}", t.lc.calls.borrow());
    assert!(t.out().contains("no suite annotations"), "{}", t.out());
}

#[test_id(tojnq8l)]
#[test]
fn a_pytest_failure_with_no_annotations_is_a_test_red_not_a_setup_red() {
    let t = T::new(LandMode::Queue);
    lc_batch(&t);
    *t.forge.run.borrow_mut() = Some("77".into());
    *t.forge.rerun_decided.borrow_mut() = Some("run 77 is at attempt 2".into());
    t.forge.status.borrow_mut().push(Some("red\nfailed-step: gate / Run tests\nstep-log: FAILED tests/test_progress_file.py::test_x - AssertionError\nstep-log: ===== 1 failed, 9 passed in 2s =====\nstep-log: CI FAILED during step: unit\n".into()));
    assert_eq!(t.run(&["verdict", "spira"]), 0, "{}", t.err());
    assert_eq!(red_forge_creates(&t).len(), 1, "{}", t.out());
    assert_eq!(count(&t.forge.calls, "workflow-rerun 77 --flip"), 1);
    assert!(!record(&t).contains("flip_"), "{}", record(&t));
    assert!(t.out().contains("called mender (sp-fix1)"), "{}", t.out());
}

#[test_id(tz1tto1)]
#[test]
fn a_red_step_of_any_name_goes_to_one_mender_in_one_pass() {
    let long = "x".repeat(300);
    for step in [
        "cargo test (status 101)",
        "lint, then test",
        "build/test",
        "-x",
        "✗ ✗",
        &long,
    ] {
        let t = T::new(LandMode::Queue);
        lc_batch(&t);
        let red = format!("red\nstep-log: !! CI FAILED during step: {step}\n");
        assert_eq!(pass_on(&t, &red), 0, "{step}: {}", t.err());
        assert_eq!(red_forge_creates(&t).len(), 1, "{step}: {}", t.err());
        assert!(
            t.out().contains("called mender (sp-fix1)"),
            "{step}: {}",
            t.out()
        );
    }
}

#[test_id(tm8s5yg)]
#[test]
fn a_name_the_pass_refuses_is_left_for_its_mail_until_the_next_pass() {
    let t = T::new(LandMode::Queue);
    t.open_record("pr=1 2\nhead=h1\nbase=b0\nmembers=sp-a:ta\nopened=500\n");
    assert_eq!(t.run(&["verdict", "spira"]), 1);
    let refused = t.qfile("refused-name");
    assert_eq!(
        fs::read_to_string(&refused).unwrap(),
        "pr '1 2' contains ' '\n"
    );
    lc_batch(&t);
    assert_eq!(pass_on(&t, "pending\n"), 0, "{}", t.err());
    assert!(!refused.exists());
}

const MCP_FAILED: &str = "FAILED tests/test_mcp_tools.py::test_x - AttributeError: module 'tests.mcp_world' has no attribute 'FIXTURE'";

/// `lc_batch` with sp-a's diff holding the red test's file.
fn named_red_world() -> T {
    let t = T::new(LandMode::Queue);
    lc_batch(&t);
    t.git
        .stat("b0", "ta", &[("tests/test_mcp_tools.py", 40, 0)]);
    t.git.stat("b0", "tb", &[("app/other.py", 1, 0)]);
    *t.forge.run.borrow_mut() = Some("77".into());
    *t.forge.rerun_decided.borrow_mut() = Some("run 77 is at attempt 2".into());
    t
}

fn only_sp_a_is_ejected_with(t: &T, line: &str) {
    assert!(
        t.lc.has("eject-member spira-1 sp-a"),
        "{:?} / {}",
        t.lc.calls.borrow(),
        t.out()
    );
    assert!(
        !t.lc.has("eject-member spira-1 sp-b"),
        "{:?}",
        t.lc.calls.borrow()
    );
    assert_eq!(
        fs::read_to_string(t.qfile("red-tips")).unwrap(),
        "sp-a ta\n"
    );
    assert!(
        has_call(&t.forge.calls, "pr-close 12"),
        "{:?}",
        t.forge.calls.borrow()
    );
    assert!(
        t.lib
            .calls
            .borrow()
            .iter()
            .any(|c| c.starts_with("comment sp-a") && c.contains("Ejected") && c.contains(line)),
        "{:?}",
        t.lib.calls.borrow()
    );
}

#[test_id(t6r5npb)]
#[test]
fn a_named_test_red_in_a_file_a_member_changed_ejects_that_member_with_the_failing_line() {
    let t = named_red_world();
    let red = format!("red\nfailed-step: gate / Run CI\nstep-log: {MCP_FAILED}\nstep-log: 1 failed, 3461 passed, 195 skipped\nstep-log: ==> Unit tests FAILED (exit 1)\n");
    assert_eq!(pass_on(&t, &red), 0, "{}", t.err());
    only_sp_a_is_ejected_with(&t, MCP_FAILED);
}

#[test_id(te9nwt8)]
#[test]
fn a_named_test_only_in_the_fail_evidence_ejects_the_member_that_changed_its_file() {
    let t = named_red_world();
    let red = format!("red\nfailed-step: gate / Run CI\nstep-log: ##[error]Process completed with exit code 1.\nfail-evidence: {MCP_FAILED}\n");
    assert_eq!(pass_on(&t, &red), 0, "{}", t.err());
    only_sp_a_is_ejected_with(&t, MCP_FAILED);
}

#[test_id(th7vxv7)]
#[test]
fn a_named_test_red_in_a_members_file_is_rerun_before_that_member_is_ejected() {
    for place in ["step-log", "fail-evidence"] {
        let t = named_red_world();
        *t.forge.rerun_decided.borrow_mut() = None;
        let red = format!("red\nfailed-step: gate / Run CI\nstep-log: ##[error]Process completed with exit code 1.\n{place}: {MCP_FAILED}\n");
        assert_eq!(pass_on(&t, &red), 0, "{}", t.err());
        assert_eq!(
            count(&t.forge.calls, "workflow-rerun 77 --flip"),
            1,
            "{place}: {}",
            t.out()
        );
        assert!(
            !t.lc.has("eject-member"),
            "{place}: {:?}",
            t.lc.calls.borrow()
        );
        assert!(!has_call(&t.forge.calls, "pr-close"), "{place}");
        assert!(!t.qfile("red-tips").exists(), "{place}");
        assert_eq!(pass_on(&t, &red), 0, "{}", t.err());
        assert_eq!(count(&t.forge.calls, "workflow-rerun"), 1, "{place}");
        only_sp_a_is_ejected_with(&t, MCP_FAILED);
    }
}

#[test_id(tykmvuf)]
#[test]
fn a_stray_count_among_the_excerpts_context_lines_does_not_cost_the_flip_rerun() {
    let t = named_red_world();
    *t.forge.rerun_decided.borrow_mut() = None;
    let red = format!("red\nfailed-step: gate / Run CI\nstep-log: {MCP_FAILED}\nstep-log: 1 failed, 9 passed in 2s\nfail-evidence: 5 executed statements\nfail-evidence: 3 errors were logged by the fixture\nfail-evidence: {MCP_FAILED}\n");
    assert_eq!(pass_on(&t, &red), 0, "{}", t.err());
    assert_eq!(
        count(&t.forge.calls, "workflow-rerun 77 --flip"),
        1,
        "{}",
        t.out()
    );
    assert!(!t.lc.has("eject-member"), "{:?}", t.lc.calls.borrow());
}

#[test_id(tspjm39)]
#[test]
fn an_excerpts_summary_counting_more_failures_than_it_names_refuses_the_flip_rerun() {
    for summary in [
        "===== 5 failed, 9 passed in 2s =====",
        "5 failed in 2s",
        "Summary [ 60.0s] 9 tests run: 4 passed, 5 failed, 0 skipped",
    ] {
        let t = named_red_world();
        *t.forge.rerun_decided.borrow_mut() = None;
        let red = format!("red\nfailed-step: gate / Run CI\nstep-log: ##[error]exit 1\nfail-evidence: {MCP_FAILED}\nfail-evidence: {summary}\n");
        assert_eq!(pass_on(&t, &red), 0, "{}", t.err());
        assert_eq!(count(&t.forge.calls, "workflow-rerun"), 0, "{summary}");
        only_sp_a_is_ejected_with(&t, MCP_FAILED);
    }
}

#[test_id(tven8nm)]
#[test]
fn a_named_test_in_a_file_no_member_changed_goes_to_its_mender_with_no_member_ejected() {
    let t = named_red_world();
    let line = "FAILED tests/test_other.py::test_y - boom";
    let red = format!("red\nfailed-step: gate / Run CI\nrun-url: http://r/77\nstep-log: {line}\nstep-log: 2 failed, 9 passed\nfail-evidence: {line}\n");
    assert_eq!(pass_on(&t, &red), 0, "{}", t.err());
    assert!(!t.lc.has("eject-member"), "{:?}", t.lc.calls.borrow());
    assert_eq!(red_forge_creates(&t).len(), 1, "{}", t.out());
}

#[test_id(tb27b2w)]
#[test]
fn a_mass_failure_keeps_the_eject_comment_under_the_argument_limit() {
    let lines: String = (0..600)
        .map(|n| {
            format!(
                "fail-evidence: FAILED tests/test_mcp_tools.py::test_{n} - {}\n",
                "x".repeat(250)
            )
        })
        .collect();
    let red = format!("red\nfailed-step: gate / Run CI\nstep-log: ##[error]exit 1\n{lines}");
    let t = named_red_world();
    assert_eq!(pass_on(&t, &red), 0, "{}", t.err());
    let calls = t.lib.calls.borrow().clone();
    let sent = calls
        .iter()
        .find(|c| c.starts_with("comment sp-a Ejected"))
        .unwrap_or_else(|| panic!("{}", t.out()));
    assert!(sent.len() < 10_000, "{}", sent.len());
    assert!(sent.contains("FAILED tests/test_mcp_tools.py::test_0 - "));
    assert!(sent.contains("more FAILED lines in the run log"));
}

#[test_id(tok2y0r)]
#[test]
fn an_abandoned_setup_red_carries_the_failing_lines_in_its_mail_and_pr_comment() {
    let first = format!(
        "!! unit spira-landing.service did not start: {}",
        "journal ".repeat(20)
    );
    let first = first.trim();
    let last = "assert deployed_units == expected_units, 'expected 3 units, got 2'";
    let t = T::new(LandMode::Queue);
    lc_batch(&t);
    refused_setup_red(&t);
    t.forge.status.borrow_mut().clear();
    t.forge.status.borrow_mut().push(Some(
        format!("red\nfailed-step: gate / Deploy\nstep-log: boom\nfail-evidence: {first}\nfail-evidence: {last}\n"),
    ));
    assert_eq!(t.run(&["verdict", "spira"]), 0, "{}", t.err());
    let calls = t.scripts.calls.borrow().join("\n");
    let section = calls
        .split_once("Failing lines:")
        .unwrap_or_else(|| panic!("{calls}"))
        .1;
    assert!(section.contains(first) && section.contains(last), "{calls}");
    let forge = t.forge.calls.borrow();
    let comment = forge
        .iter()
        .find(|c| c.starts_with("pr-comment 12"))
        .expect("commented");
    assert!(comment.contains("failed step: gate / Deploy"), "{comment}");
    let section = comment
        .split_once("Failing lines:")
        .unwrap_or_else(|| panic!("{comment}"))
        .1;
    assert!(
        section.contains(first) && section.contains(last),
        "{comment}"
    );
}

#[test_id(tsogawz)]
#[test]
fn a_nextest_failure_with_no_annotations_is_a_test_red_not_a_setup_red() {
    for status in ["FAIL", "TIMEOUT"] {
        let t = T::new(LandMode::Queue);
        t.open_record("pr=12\nhead=h1\nbase=b0\nmembers=sp-a:ta\nopened=500\nbranch=spira/queue/x\nowner=batcher\nbatch_id=spira-1\nversion=3\n");
        t.git.set("refs/remotes/origin/main", "b0");
        *t.forge.rerun_decided.borrow_mut() = Some("no input changed".into());
        *t.forge.run.borrow_mut() = Some("77".into());
        let red = format!("step-log:         {status} [   0.412s] (957/957) dumpstar-cli::rust_cache a_lost_server_under_on_is_said_once_and_the_run_goes_on_cold\n");
        t.forge.status.borrow_mut().push(Some(format!(
            "red\nfailed-step: gate / Run tests\n{red}step-log:      Summary [ 60.0s] 957 tests run: 956 passed, 1 failed, 0 skipped\n{red}"
        )));
        assert_eq!(t.run(&["verdict", "spira"]), 0, "{}", t.err());
        assert_eq!(red_forge_creates(&t).len(), 1, "{status}: {}", t.out());
        assert_eq!(count(&t.forge.calls, "workflow-rerun 77 --flip"), 1);
        assert!(!t.lc.has("eject-member"), "{:?}", t.lc.calls.borrow());
    }
}

#[test_id(tp27xdf)]
#[test]
fn a_provision_failure_log_stays_setup_red_and_an_unparseable_one_still_raises_an_incident() {
    for log in ["step-log: no space left on device\n", ""] {
        let mut t = T::new(LandMode::Queue);
        batch(&t);
        t.lib.s.batcher_bin = Some(PathBuf::from("batcher"));
        *t.forge.run.borrow_mut() = Some("77".into());
        t.forge.status.borrow_mut().push(Some(format!(
            "red\nfailed-step: gate / Set up runner\n{log}"
        )));
        assert_eq!(t.run(&["verdict", "spira"]), 0, "{}", t.err());
        assert!(t.out().contains("no suite annotations"), "{}", t.out());
        t.clock
            .now
            .set(t.clock.now.get() + t.lib.s.verdict.ci_idle_sec + 1);
        t.forge.status.borrow_mut().push(Some(format!(
            "red\nfailed-step: gate / Set up runner\n{log}"
        )));
        assert_eq!(t.run(&["verdict", "spira"]), 0, "{}", t.err());
        assert!(t
            .scripts
            .calls
            .borrow()
            .iter()
            .any(|c| c.starts_with("mail-operator")));
    }
}

fn refused_setup_red(t: &T) {
    t.forge.status.borrow_mut().push(Some(
        "red\nfailed-step: gate / Run bash tests/x.sh\nstep-log: boom\n".into(),
    ));
    *t.forge.run.borrow_mut() = Some("77".into());
    *t.forge.rerun_decided.borrow_mut() = Some("no input changed".into());
}

#[test_id(tfiz3x3)]
#[test]
fn a_failing_lines_section_over_the_comment_cap_says_it_was_cut() {
    let t = T::new(LandMode::Queue);
    lc_batch(&t);
    refused_setup_red(&t);
    t.forge.status.borrow_mut().clear();
    let long = "x".repeat(300);
    let mut red = String::from("red\nfailed-step: gate / Deploy\nstep-log: boom\n");
    for n in 0..50 {
        red.push_str(&format!("fail-evidence: line {n} {long}\n"));
    }
    t.forge.status.borrow_mut().push(Some(red));
    assert_eq!(t.run(&["verdict", "spira"]), 0, "{}", t.err());
    let forge = t.forge.calls.borrow();
    let comment = forge
        .iter()
        .find(|c| c.starts_with("pr-comment 12"))
        .expect("commented");
    assert!(
        comment.len() < 9000 && !comment.contains("line 49 "),
        "{}",
        comment.len()
    );
    assert!(
        comment.ends_with("(cut; the queue mail holds the whole section)"),
        "{comment}"
    );
    assert!(t.scripts.calls.borrow().join("\n").contains("line 49 "));
}

#[test_id(tfee2cs)]
#[test]
fn a_single_member_setup_red_whose_rerun_the_forge_refuses_is_ejected_in_that_pass() {
    let t = T::new(LandMode::Queue);
    t.open_record("pr=12\nhead=h1\nbase=b0\nmembers=sp-a:ta\nopened=500\nbranch=spira/queue/x\nowner=batcher\nbatch_id=spira-1\nversion=3\n");
    t.git.set("refs/remotes/origin/main", "b0");
    refused_setup_red(&t);
    assert_eq!(t.run(&["verdict", "spira"]), 0, "{}", t.err());
    assert!(
        t.out()
            .contains("failed step: gate / Run bash tests/x.sh | boom")
            && !t.out().contains("re-running run 77 once"),
        "{}",
        t.out()
    );
    assert!(
        t.lc.calls
            .borrow()
            .iter()
            .any(|c| c.contains("member red: sp-a")),
        "{:?}",
        t.lc.calls.borrow()
    );
    assert!(
        t.lc.calls
            .borrow()
            .iter()
            .any(|c| c.starts_with("eject-member spira-1 sp-a")
                && c.contains("gate / Run bash tests/x.sh")),
        "{:?}",
        t.lc.calls.borrow()
    );
    assert!(
        t.lib
            .calls
            .borrow()
            .iter()
            .any(|c| c.starts_with("comment sp-a")
                && c.contains("failed step: gate / Run bash tests/x.sh")
                && c.contains("boom")),
        "{:?}",
        t.lib.calls.borrow()
    );
    let reruns = t
        .forge
        .calls
        .borrow()
        .iter()
        .filter(|c| c.starts_with("workflow-rerun"))
        .count();
    assert_eq!(reruns, 1);
}

#[test_id(tnmvhuy)]
#[test]
fn a_forge_red_member_is_ejected_before_its_mender_opens_the_pass() {
    let t = T::new(LandMode::Queue);
    t.open_record("pr=12\nhead=h1\nbase=b0\nmembers=sp-a:ta\nopened=500\nbranch=spira/queue/x\nowner=batcher\nbatch_id=spira-1\nversion=3\n");
    t.git.set("refs/remotes/origin/main", "b0");
    refused_setup_red(&t);
    t.lc.eject_refused_while_running.set(true);
    assert_eq!(t.run(&["verdict", "spira"]), 0, "{}", t.err());
    assert!(!t.err().contains("eject-member refused"), "{}", t.err());
    let calls = t.lc.calls.borrow();
    let eject = calls
        .iter()
        .position(|c| c.starts_with("eject-member spira-1 sp-a"));
    let failed = calls
        .iter()
        .position(|c| c.starts_with("event batch spira-1 ") && c.contains("{\"Failed\""));
    assert!(
        matches!((eject, failed), (Some(e), Some(f)) if e < f),
        "{calls:?}"
    );
}

#[test_id(tb7o3wj)]
#[test]
fn a_multi_member_setup_red_whose_rerun_the_forge_refuses_is_abandoned_in_that_pass() {
    let t = T::new(LandMode::Queue);
    lc_batch(&t);
    refused_setup_red(&t);
    assert_eq!(t.run(&["verdict", "spira"]), 0, "{}", t.err());
    let mail = t.scripts.calls.borrow().join("\n");
    assert!(mail.contains("re-run refused: no input changed"), "{mail}");
    assert!(
        t.lc.calls
            .borrow()
            .iter()
            .any(|c| c.starts_with("abandon-batch spira-1")),
        "{:?}",
        t.lc.calls.borrow()
    );
    assert!(!t.qfile("open").exists());
}

#[test_id(toz28k6)]
#[test]
fn an_abandoned_multi_member_setup_red_records_its_members_and_tips_as_the_red_set() {
    let t = T::new(LandMode::Queue);
    lc_batch(&t);
    refused_setup_red(&t);
    assert_eq!(t.run(&["verdict", "spira"]), 0, "{}", t.err());
    let (pr, members) = spira_config::red_set_record::read(&t.s().run, "spira").expect("a red set");
    assert_eq!(pr, "12");
    assert_eq!(
        members,
        vec![
            ("sp-a".to_string(), "ta".to_string()),
            ("sp-b".to_string(), "tb".to_string())
        ]
    );
}

#[test_id(t5lri66)]
#[test]
fn an_infrastructure_setup_red_records_no_red_set() {
    let t = T::new(LandMode::Queue);
    lc_batch(&t);
    refused_setup_red(&t);
    t.forge.status.borrow_mut().clear();
    t.forge.status.borrow_mut().push(Some(
        "red\nfailed-step: gate / Set up job\nstep-log: boom\n".into(),
    ));
    assert_eq!(t.run(&["verdict", "spira"]), 0, "{}", t.err());
    assert!(t
        .lc
        .calls
        .borrow()
        .iter()
        .any(|c| c.starts_with("abandon-batch spira-1")));
    assert_eq!(
        spira_config::red_set_record::read(&t.s().run, "spira"),
        None
    );
}

#[test_id(t7d7wdq)]
#[test]
fn a_setup_red_whose_rerun_the_forge_fails_to_start_settles_nothing_and_records_no_rerun() {
    let t = T::new(LandMode::Queue);
    lc_batch(&t);
    refused_setup_red(&t);
    *t.forge.rerun_decided.borrow_mut() = None;
    *t.forge.rerun_refused.borrow_mut() = true;
    assert_eq!(t.run(&["verdict", "spira"]), 0, "{}", t.err());
    assert!(t.err().contains("could not start"), "{}", t.err());
    assert!(!record(&t).contains("setup_rerun"), "{}", record(&t));
    assert!(t.qfile("open").exists());
    assert!(!t
        .lc
        .calls
        .borrow()
        .iter()
        .any(|c| c.starts_with("abandon-batch")));
}

#[test_id(tn3yjad)]
#[test]
fn a_red_without_suites_is_a_setup_red_and_a_red_with_no_batch_row_to_mend_fails_closed() {
    let t = T::new(LandMode::Queue);
    batch(&t);
    t.forge.status.borrow_mut().push(Some("red\n".into()));
    *t.forge.run.borrow_mut() = Some("77".into());
    assert_eq!(t.run(&["verdict", "spira"]), 0);
    assert!(t.out().contains("verdict spira: PR 12 red — batcher-owned, no suite annotations (step: unknown); re-running run 77 once"), "{}", t.out());
    let t = T::new(LandMode::Queue);
    batch(&t);
    t.forge
        .status
        .borrow_mut()
        .push(Some("red\nred-suite: test-a.sh\n".into()));
    let before = record(&t);
    assert_eq!(t.run(&["verdict", "spira"]), 1);
    assert!(t
        .err()
        .contains("batcher-owned, no mender bead could be named for it"));
    assert!(red_forge_creates(&t).is_empty());
    assert_eq!(
        record(&t).replace("pass_recorded=h1/0/red\npasses=1\n", ""),
        before
    );
}

#[test_id(ttyhh66)]
#[test]
fn an_unknown_status_is_a_fault() {
    let t = T::new(LandMode::Queue);
    batch(&t);
    t.forge.status.borrow_mut().push(Some("weird\n".into()));
    assert_eq!(t.run(&["verdict", "spira"]), 1);
    assert!(t
        .err()
        .contains("verdict spira: PR 12 unknown check status: weird"));
    assert!(t.qfile("open").exists());
}

#[test_id(tkdqen4)]
#[test]
fn a_held_lock_is_waited_for_then_counted_toward_starvation() {
    let mut t = T::new(LandMode::Queue);
    batch(&t);
    t.lib.s.verdict.lock_wait = 3;
    t.lib.s.verdict.lock_starve_max = 2;
    let g = t.hold_lock();
    assert_eq!(t.run(&["verdict", "spira"]), 0);
    assert!(
        t.out()
            .ends_with("verdict spira: another queue operation holds the lock\n"),
        "{}",
        t.out()
    );
    assert_eq!(t.clock.now(), 1_003, "waited lock_wait seconds");
    assert_eq!(fs::read_to_string(t.qfile("lock-skips")).unwrap(), "1\n");
    assert_eq!(t.run(&["verdict", "spira"]), 0);
    assert!(
        t.out().ends_with(
            "verdict spira: queue lock starvation — skipped 2 consecutive ticks waiting for lock\n"
        ),
        "{}",
        t.out()
    );
    // the signal fires once per gridlock, not on every tick past the threshold
    assert_eq!(t.run(&["verdict", "spira"]), 0);
    assert!(
        t.out()
            .ends_with("verdict spira: another queue operation holds the lock\n"),
        "{}",
        t.out()
    );
    assert_eq!(fs::read_to_string(t.qfile("lock-skips")).unwrap(), "3\n");
    drop(g);
    assert_eq!(t.run(&["verdict", "spira"]), 0);
    assert!(!t.qfile("lock-skips").exists());
    assert!(has_call(&t.forge.calls, "check-status 12"));
}

#[test_id(tdqwzwb)]
#[test]
fn an_express_takeover_stash_is_named_not_silently_skipped() {
    let t = T::new(LandMode::Queue);
    fs::write(t.qfile("attributing-41"), "pr=41\n").unwrap();
    fs::write(t.qfile("attributing-41.lock"), "").unwrap();
    assert_eq!(t.run(&["verdict", "spira"]), 1);
    let err = t.err();
    assert!(
        err.contains("attributing-41 is an express-takeover stash — its attribution is retired"),
        "{err}"
    );
    assert!(!err.contains("attributing-41.lock"));
}

#[test_id(tv4vp1t)]
#[test]
fn other_modes_have_nothing_to_settle() {
    for m in [LandMode::Push, LandMode::Pr, LandMode::Hold] {
        let t = T::new(m);
        batch(&t);
        assert_eq!(t.run(&["verdict", "spira"]), 0);
        assert!(t.forge.calls.borrow().is_empty());
    }
}

#[test_id(tgla18n)]
#[test]
fn verdict_with_lifecycle_on_and_spira_lc_unreachable_refuses_before_reading_anything() {
    let t = T::new(LandMode::Queue);
    batch(&t);
    *t.lc.rows.borrow_mut() = Err("dolt down".into());
    assert_eq!(t.run(&["verdict", "spira"]), 1);
    assert!(t
        .err()
        .contains("queue verdict: spira-lc is unreachable (dolt down)"));
    assert!(t.forge.calls.borrow().is_empty());
}

#[test_id(tfwuzco)]
#[test]
fn a_repo_the_map_does_not_carry_is_refused() {
    let t = T::new(LandMode::Queue);
    t.lib.r.borrow_mut().path = None;
    assert_eq!(t.run(&["verdict", "spira"]), 1);
    assert!(t
        .err()
        .contains("verdict spira: not a registered repository (no checkout path)"));
}

#[test_id(t73kc1j)]
#[test]
fn no_open_batch_never_calls_the_forge() {
    let t = T::new(LandMode::Queue);
    assert_eq!(t.run(&["verdict", "spira"]), 0);
    assert!(t.forge.calls.borrow().is_empty());
    assert!(t.out().is_empty() && t.err().is_empty());
}

#[test_id(tx7bsq1)]
#[test]
fn a_publish_red_bead_carries_the_failing_suite_lines() {
    let t = T::new(LandMode::QueueLocal);
    publish_record(&t);
    *t.forge.run.borrow_mut() = Some("555".into());
    *t.forge.fails.borrow_mut() =
        "fail-line: test-a.sh: gate: test-a.sh FAILED\nfail-line: test-a.sh: not ok 3 - widget\n"
            .into();
    t.forge.status.borrow_mut().push(Some(
        "red\nred-suite: test-a.sh\nrun-url: http://r/9\n".into(),
    ));
    assert_eq!(t.run(&["verdict", "spira"]), 0, "{}", t.err());
    assert!(has_call(&t.forge.calls, "fail-lines 555 test-a.sh"));
    assert!(t.lib.has("create_bug"));
    let bug = t
        .lib
        .calls
        .borrow()
        .iter()
        .find(|c| c.starts_with("create_bug"))
        .cloned()
        .unwrap();
    assert!(bug.contains("Failing lines:\nfail-line: test-a.sh: gate: test-a.sh FAILED\nfail-line: test-a.sh: not ok 3 - widget"), "{bug}");
}

#[test_id(thhcs0y)]
#[test]
fn a_publish_red_from_a_non_suite_step_carries_the_step_and_log_tail_and_files_once_per_run() {
    let t = T::new(LandMode::QueueLocal);
    let red = "red\nrun-id: 38071344778\nfailed-step: stage / Stage the build as a release\nstep-log: release: cannot create /x: Permission denied (os error 13)\nstep-log: ##[error]Process completed with exit code 1.\n";
    publish_record(&t);
    *t.forge.run.borrow_mut() = Some("77".into());
    *t.forge.rerun_decided.borrow_mut() = Some("no input changed".into());
    t.forge.status.borrow_mut().push(Some(red.into()));
    assert_eq!(t.run(&["verdict", "spira"]), 0, "{}", t.err());
    let bug = t
        .lib
        .calls
        .borrow()
        .iter()
        .find(|c| c.starts_with("create_bug"))
        .cloned()
        .unwrap();
    assert!(
        bug.contains("Failed steps:\n- stage / Stage the build as a release\n"),
        "{bug}"
    );
    assert!(bug.contains("Log tail of the failed step:\nrelease: cannot create /x: Permission denied (os error 13)\n##[error]Process completed with exit code 1."), "{bug}");
    publish_record(&t);
    t.forge.status.borrow_mut().push(Some(red.into()));
    assert_eq!(t.run(&["verdict", "spira"]), 0, "{}", t.err());
    assert_eq!(
        t.lib
            .calls
            .borrow()
            .iter()
            .filter(|c| c.starts_with("create_bug"))
            .count(),
        1
    );
    assert!(
        t.out()
            .contains("run 38071344778 already has tracker sp-fix1"),
        "{}",
        t.out()
    );
}

#[test_id(twlp32x)]
#[test]
fn a_publish_red_bead_names_the_failing_test_under_build() {
    let t = T::new(LandMode::QueueLocal);
    publish_record(&t);
    t.forge.status.borrow_mut().push(Some(
        "red\nrun-id: 77\nrun-url: http://r/77\nfailed-step: suites / run\nstep-log: FAILED tests/test_cubby.py::test_roundtrip - assert 1 == 2\n".into(),
    ));
    assert_eq!(t.run(&["verdict", "spira"]), 0, "{}", t.err());
    let bug = t
        .lib
        .calls
        .borrow()
        .iter()
        .find(|c| c.starts_with("create_bug"))
        .cloned()
        .unwrap();
    let build = bug.split("## Build").nth(1).expect(&bug);
    assert!(
        build.contains("FAILED tests/test_cubby.py::test_roundtrip"),
        "{bug}"
    );
    assert!(build.contains("http://r/77"), "{bug}");
}

#[test_id(tbyns4n)]
#[test]
fn a_publish_red_bead_carries_the_red_tracker_label_only_when_one_is_configured() {
    for (label, want) in [("tracker-x", true), ("", false)] {
        let mut t = T::new(LandMode::QueueLocal);
        t.lib.s.verdict.red_tracker_label = label.into();
        publish_record(&t);
        t.forge
            .status
            .borrow_mut()
            .push(Some("red\nred-suite: test-a.sh\n".into()));
        assert_eq!(t.run(&["verdict", "spira"]), 0, "{}", t.err());
        let bug = t
            .lib
            .calls
            .borrow()
            .iter()
            .find(|c| c.starts_with("create_bug"))
            .cloned()
            .unwrap();
        assert_eq!(bug.contains(",tracker-x"), want, "{bug}");
    }
}

#[test_id(tnbkjtq)]
#[test]
fn a_second_publish_red_with_the_same_failing_set_amends_the_first_with_its_lines() {
    let t = T::new(LandMode::QueueLocal);
    publish_record(&t);
    fs::write(
        t.qfile("publish-red"),
        "head=m2\nfix_forward=sp-old\nsuites=test-a.sh\n",
    )
    .unwrap();
    *t.forge.run.borrow_mut() = Some("556".into());
    *t.forge.fails.borrow_mut() = "fail-line: test-a.sh: not ok 3 - widget\n".into();
    t.forge
        .status
        .borrow_mut()
        .push(Some("red\nred-suite: test-a.sh\n".into()));
    assert_eq!(t.run(&["verdict", "spira"]), 0, "{}", t.err());
    assert!(t.lib.has("amend_bug queue sp-old"));
    let note = t
        .lib
        .calls
        .borrow()
        .iter()
        .find(|c| c.starts_with("amend_bug"))
        .cloned()
        .unwrap();
    assert!(note.contains("not ok 3 - widget"), "{note}");
    assert!(!t.lib.has("create_bug"));
}

#[test_id(tz9o3m4)]
#[test]
fn a_repeat_publish_red_for_the_same_suites_amends_the_open_bead_rather_than_filing() {
    let t = T::new(LandMode::QueueLocal);
    publish_record(&t);
    fs::write(
        t.qfile("publish-red"),
        "head=m2\nfix_forward=sp-old\nsuites=test-b.sh,test-a.sh\n",
    )
    .unwrap();
    t.forge.status.borrow_mut().push(Some(
        "red\nred-suite: test-b.sh\nred-suite: test-a.sh test-b.sh\nrun-url: http://r/9\n".into(),
    ));
    assert_eq!(t.run(&["verdict", "spira"]), 0, "{}", t.err());
    assert!(t.lib.has("amend_bug queue sp-old"));
    assert!(!t.lib.has("create_bug"));
    assert!(fs::read_to_string(t.qfile("publish-red"))
        .unwrap()
        .starts_with("head=m3\nfix_forward=sp-old\n"));
    assert!(t.out().contains("amended open fix-forward sp-old"));
}

#[test_id(thtdj2s)]
#[test]
fn a_repeat_publish_red_files_anew_when_the_prior_bead_is_closed_or_the_suites_differ() {
    for (prior, ok) in [
        ("sp-old\nsuites=test-b.sh,test-a.sh", false),
        ("sp-old\nsuites=test-z.sh", true),
    ] {
        let t = T::new(LandMode::QueueLocal);
        publish_record(&t);
        t.lib.amend_ok.set(ok);
        fs::write(
            t.qfile("publish-red"),
            format!("head=m2\nfix_forward={prior}\n"),
        )
        .unwrap();
        t.forge.status.borrow_mut().push(Some(
            "red\nred-suite: test-b.sh\nred-suite: test-a.sh test-b.sh\n".into(),
        ));
        assert_eq!(t.run(&["verdict", "spira"]), 0, "{}", t.err());
        assert!(t.lib.has("create_bug"), "{prior}");
    }
}

#[test_id(tjeshq8)]
#[test]
fn publish_green_fast_forwards_the_forge_and_retires_the_record() {
    let t = T::new(LandMode::QueueLocal);
    publish_record(&t);
    t.forge
        .status
        .borrow_mut()
        .push(Some("green\nrun-url: http://r/1\n".into()));
    assert_eq!(t.run(&["verdict", "spira"]), 0, "{}", t.err());
    assert_eq!(t.forge.calls.borrow()[1], "check-status 77 spira/publish/X");
    assert!(t.lib.has("push origin m3:refs/heads/main"));
    assert!(has_call(&t.forge.calls, "pr-close 77"));
    assert!(!t.qfile("publish").exists());
    assert!(t
        .landing_log()
        .contains("QUEUE PUBLISH_GREEN 1000 repo=spira pr=77 head=m3"));
    assert!(!t.lib.has("notify spira publish PR 77 merged"));
    assert!(t
        .out()
        .contains("verdict spira: publish PR 77 green — origin/main fast-forwarded to m3"));
}

// covers: UC-landing-merge-queue-45
#[test_id(teobfzj)]
#[test]
fn green_on_an_unmoved_base_fast_forwards_lands_every_member_and_cleans_up() {
    let t = T::new(LandMode::Queue);
    t.submitted(&["sp-a", "sp-b"]);
    batch(&t);
    // Never armed: an unprotected base leaves the batch here, and its own green still lands it.
    let unarmed = record(&t);
    t.open_record(&format!("{unarmed}forge.phase=open\n"));
    t.git.set("refs/heads/spira/queue/x", "h1");
    t.git.set("refs/heads/spira/queue/old", "o1");
    t.git
        .ancestor("spira/queue/old", "refs/remotes/origin/main");
    *t.git.branches.borrow_mut() = vec![
        ("spira/queue/old".into(), "o1".into()),
        ("spira/queue/new".into(), "n1".into()),
    ];
    t.forge
        .status
        .borrow_mut()
        .push(Some("green\nhead-sha: h1\nflaky: test-f.sh\n".into()));
    assert_eq!(t.run(&["verdict", "spira"]), 0, "{}", t.err());
    assert!(t.lib.has("push origin h1:main"));
    assert!(t
        .out()
        .contains("verdict spira: PR 12 landed by fast-forward (h1)"));
    for id in ["sp-a", "sp-b"] {
        assert!(t.lib.has(&format!("gh_closeout {id} h1")));
        assert!(t.lib.has(&format!("bead_close {id} h1")));
    }
    assert!(!t.lib.has("notify spira PR 12 merged (fast-forward)"));
    assert!(!t
        .scripts
        .calls
        .borrow()
        .iter()
        .any(|c| c.starts_with("observe-flake")));
    assert!(!t.qfile("open").exists());
    assert!(t.lib.has("push origin :refs/heads/spira/queue/x"));
    assert!(t
        .git
        .calls
        .borrow()
        .contains(&"branch -D sanctioned spira/queue/x".to_string()));
    assert!(t
        .out()
        .contains("verdict spira: deleted batch branch spira/queue/x"));
    assert!(t
        .out()
        .contains("verdict spira: reaped stale queue ref spira/queue/old"));
    assert!(!t
        .git
        .calls
        .borrow()
        .iter()
        .any(|c| c.ends_with("spira/queue/new")));
}

#[test_id(tg2zv7x)]
#[test]
fn each_pass_leaves_the_forge_state_the_pane_reads() {
    let t = T::new(LandMode::Queue);
    lc_batch(&t);
    *t.forge.pr_state.borrow_mut() = Some("open".into());
    *t.forge.run.borrow_mut() = Some("77".into());
    *t.forge.meta.borrow_mut() =
        "started-at: 800\nlast-activity: 950\nrunning-step: unit / pytest\n".into();
    assert_eq!(t.run(&["verdict", "spira"]), 0);
    let state = fs::read_to_string(t.qfile("forge-state")).unwrap();
    for want in [
        "batch_id=spira-1\n",
        "pr=12\n",
        "pr_state=open\n",
        "ci=pending\n",
        "run=77\n",
        "run_started=800\n",
        "last_activity=950\n",
        "step=unit / pytest\n",
    ] {
        assert!(state.contains(want), "{want:?} missing from {state}");
    }
}

// ------------------------------------------------------------------- forge batch reconciler

fn archived(t: &T) -> bool {
    fs::read_dir(t.qfile(""))
        .map(|d| {
            d.flatten()
                .any(|e| e.file_name().to_string_lossy().starts_with("closed-pr"))
        })
        .unwrap_or(false)
}

#[test_id(tsarjk4)]
#[test]
fn a_merged_pr_lands_the_batch_with_the_merge_commit_and_a_second_pass_is_a_no_op() {
    let t = T::new(LandMode::Queue);
    t.submitted(&["sp-a", "sp-b"]);
    lc_batch(&t);
    *t.forge.pr_state.borrow_mut() = Some("merged".into());
    *t.forge.merge_commit.borrow_mut() = Some("m1".into());
    t.lc.batch_states
        .borrow_mut()
        .insert("spira-1".into(), ("GREEN".into(), "5".into()));
    assert_eq!(t.run(&["verdict", "spira"]), 0, "{}", t.err());
    assert!(t.lc.has("land spira-1 5 m1"), "{:?}", t.lc.calls.borrow());
    for id in ["sp-a", "sp-b"] {
        assert!(t.lib.has(&format!("bead_close {id} m1")));
    }
    assert!(!t.qfile("open").exists());
    assert!(
        !has_call(&t.forge.calls, "check-status"),
        "a merged PR's CI is not read"
    );
    let writes = |t: &T| {
        (
            t.lc.calls
                .borrow()
                .iter()
                .filter(|c| {
                    c.starts_with("land ")
                        || c.starts_with("abandon-batch")
                        || c.starts_with("event")
                })
                .count(),
            t.lib.calls.borrow().len(),
        )
    };
    let before = writes(&t);
    assert_eq!(t.run(&["verdict", "spira"]), 0);
    assert_eq!(writes(&t), before);
}

#[test_id(tvnvtq0)]
#[test]
fn a_merged_pr_on_a_batch_still_open_on_the_lifecycle_walks_it_to_landed() {
    let t = T::new(LandMode::Queue);
    lc_batch(&t);
    *t.forge.pr_state.borrow_mut() = Some("merged".into());
    *t.forge.merge_commit.borrow_mut() = Some("m1".into());
    t.lc.batch_states
        .borrow_mut()
        .insert("spira-1".into(), ("OPEN".into(), "3".into()));
    assert_eq!(t.run(&["verdict", "spira"]), 0, "{}", t.err());
    let lc = t.lc.calls.borrow().clone();
    assert!(
        lc.contains(&"event batch spira-1 OPEN 3 {\"CiStarted\":{\"run\":\"12\"}}".to_string()),
        "{lc:?}"
    );
    assert!(
        lc.contains(&"event batch spira-1 CI_RUNNING 4 \"Green\"".to_string()),
        "{lc:?}"
    );
    assert!(lc.contains(&"land spira-1 5 m1".to_string()), "{lc:?}");
}

#[test_id(ty7ioze)]
#[test]
fn a_merged_pr_whose_batch_the_lifecycle_already_landed_only_retires_the_record() {
    let t = T::new(LandMode::Queue);
    lc_batch(&t);
    *t.forge.pr_state.borrow_mut() = Some("merged".into());
    *t.forge.merge_commit.borrow_mut() = Some("m1".into());
    t.lc.batch_states
        .borrow_mut()
        .insert("spira-1".into(), ("LANDED".into(), "6".into()));
    assert_eq!(t.run(&["verdict", "spira"]), 0, "{}", t.err());
    assert!(!t.lc.has("land "));
    assert!(!t.qfile("open").exists());
}

#[test_id(tlu8d93)]
#[test]
fn a_merged_pr_whose_batch_was_abandoned_lands_its_members_from_the_merge() {
    let t = T::new(LandMode::Queue);
    t.submitted(&["sp-a", "sp-b"]);
    lc_batch(&t);
    *t.forge.pr_state.borrow_mut() = Some("merged".into());
    *t.forge.merge_commit.borrow_mut() = Some("m1".into());
    t.git.ancestor("h1", "refs/remotes/origin/main");
    t.lc.batch_states
        .borrow_mut()
        .insert("spira-1".into(), ("ABANDONED".into(), "6".into()));
    assert_eq!(t.run(&["verdict", "spira"]), 0, "{}", t.err());
    let lc = t.lc.calls.borrow().clone();
    for id in ["sp-a", "sp-b"] {
        let want = format!(
            "event bead {id} CERTIFIED 3 {{\"ContentOnBase\":{{\"proof\":\"ancestry:m1\"}}}}"
        );
        assert!(lc.contains(&want), "{lc:?}");
        assert!(t.lib.has(&format!("bead_close {id} m1")));
    }
    assert!(!t.lc.has("land "));
    assert!(!t.qfile("open").exists());
}

#[test_id(tqoh2sk)]
#[test]
fn a_merged_pr_on_an_abandoned_batch_with_a_member_not_on_the_base_keeps_the_record() {
    let t = T::new(LandMode::Queue);
    lc_batch(&t);
    *t.forge.pr_state.borrow_mut() = Some("merged".into());
    *t.forge.merge_commit.borrow_mut() = Some("m1".into());
    t.lc.batch_states
        .borrow_mut()
        .insert("spira-1".into(), ("ABANDONED".into(), "6".into()));
    assert_eq!(t.run(&["verdict", "spira"]), 1);
    assert!(t.err().contains("members not landed"), "{}", t.err());
    assert!(!t
        .lc
        .calls
        .borrow()
        .iter()
        .any(|c| c.starts_with("event bead")));
    assert!(t.qfile("open").exists());
}

#[test_id(tpug93t)]
#[test]
fn a_merged_pr_falls_back_to_the_sealed_head_when_it_is_on_the_base() {
    let t = T::new(LandMode::Queue);
    lc_batch(&t);
    *t.forge.pr_state.borrow_mut() = Some("merged".into());
    t.git.ancestor("h1", "refs/remotes/origin/main");
    t.lc.batch_states
        .borrow_mut()
        .insert("spira-1".into(), ("GREEN".into(), "5".into()));
    assert_eq!(t.run(&["verdict", "spira"]), 0, "{}", t.err());
    assert!(t.lc.has("land spira-1 5 h1"));
}

#[test_id(tg80sgu)]
#[test]
fn a_land_the_lifecycle_refuses_keeps_the_record_and_alerts_once() {
    let t = T::new(LandMode::Queue);
    lc_batch(&t);
    *t.forge.pr_state.borrow_mut() = Some("merged".into());
    *t.forge.merge_commit.borrow_mut() = Some("m1".into());
    t.lc.batch_states
        .borrow_mut()
        .insert("spira-1".into(), ("GREEN".into(), "5".into()));
    t.lc.land_refused.set(Some("stale version"));
    assert_eq!(t.run(&["verdict", "spira"]), 1);
    assert_eq!(t.run(&["verdict", "spira"]), 1);
    assert!(t.qfile("open").exists());
    assert_eq!(
        t.lib
            .calls
            .borrow()
            .iter()
            .filter(|c| c.starts_with("notify spira forge batch cannot converge"))
            .count(),
        1
    );
    t.lc.land_refused.set(None);
    assert_eq!(t.run(&["verdict", "spira"]), 0, "{}", t.err());
    assert!(!t.qfile("open").exists());
}

#[test_id(timzoly)]
#[test]
fn a_closed_unmerged_pr_retires_the_mender_beads_filed_for_its_red() {
    let t = T::new(LandMode::Queue);
    lc_batch(&t);
    let rounds = t.s().run.join("rounds");
    fs::create_dir_all(&rounds).unwrap();
    fs::write(rounds.join("spira-1.mender-1-gate-lint"), "sp-m1\n").unwrap();
    fs::write(rounds.join("other-9.mender-1-gate-lint"), "sp-m2\n").unwrap();
    *t.forge.pr_state.borrow_mut() = Some("closed".into());
    assert_eq!(t.run(&["verdict", "spira"]), 0, "{}", t.err());
    assert!(t.lib.has("bead_close sp-m1"), "{:?}", t.lib.calls.borrow());
    assert!(!t.lib.has("bead_close sp-m2"), "{:?}", t.lib.calls.borrow());
    assert!(rounds.join("spira-1.mender-1-gate-lint.retired").exists());
}

#[test_id(tvhku1f)]
#[test]
fn a_mender_bead_of_a_slash_named_batch_is_retired_when_its_pr_closes() {
    let t = T::new(LandMode::Queue);
    batch(&t);
    let rec = record(&t);
    t.open_record(&format!("{rec}batch_id=spira/queue/1\nversion=3\n"));
    let rounds = t.s().run.join("rounds");
    fs::create_dir_all(&rounds).unwrap();
    fs::write(
        rounds.join("spira%2Fqueue%2F1.mender-1-gate-lint"),
        "sp-m1\n",
    )
    .unwrap();
    *t.forge.pr_state.borrow_mut() = Some("closed".into());
    assert_eq!(t.run(&["verdict", "spira"]), 0, "{}", t.err());
    assert!(t.lib.has("bead_close sp-m1"), "{:?}", t.lib.calls.borrow());
    assert!(rounds
        .join("spira%2Fqueue%2F1.mender-1-gate-lint.retired")
        .exists());
}

#[test_id(tkpjye6)]
#[test]
fn a_batch_with_no_members_is_abandoned_and_its_open_pr_closed() {
    let t = T::new(LandMode::Queue);
    t.open_record("pr=12\nhead=h1\nbase=b0\nmembers=\nopened=500\nbranch=spira/queue/x\nbatch_id=spira-1\nversion=3\n");
    assert_eq!(t.run(&["verdict", "spira"]), 0, "{}", t.err());
    assert!(t.lc.has("abandon-batch spira-1"));
    assert!(has_call(&t.forge.calls, "pr-close 12"));
    assert!(t.lib.has("cancel_runs spira/queue/x"));
    assert!(!t.qfile("open").exists());
    assert!(archived(&t));
}

#[test_id(tstsgs5)]
#[test]
fn a_batch_with_no_pr_is_left_young_and_abandoned_past_the_grace() {
    let t = T::new(LandMode::Queue);
    t.open_record("head=h1\nbase=b0\nmembers=sp-a:ta\nopened=500\nbatch_id=spira-1\nversion=3\n");
    assert_eq!(t.run(&["verdict", "spira"]), 1);
    assert!(t.err().contains("malformed batch record"));
    assert!(!t.lc.has("abandon-batch"));
    t.clock.now.set(500 + t.s().verdict.ci_maxsec + 1);
    assert_eq!(t.run(&["verdict", "spira"]), 0, "{}", t.err());
    assert!(t.lc.has("abandon-batch spira-1"));
    assert!(!t.qfile("open").exists());
}

#[test_id(tmywen6)]
#[test]
fn a_refused_land_in_the_verdict_keeps_the_record_for_the_reconciler() {
    let t = T::new(LandMode::Queue);
    lc_batch(&t);
    t.forge
        .status
        .borrow_mut()
        .push(Some("green\nhead-sha: h1\n".into()));
    t.lc.land_refused.set(Some("stale version"));
    assert_eq!(t.run(&["verdict", "spira"]), 1);
    assert!(t.qfile("open").exists());
}

#[test_id(tgctinm)]
#[test]
fn a_queue_pr_that_is_not_the_recorded_batch_is_closed_and_its_runs_cancelled() {
    let t = T::new(LandMode::Queue);
    t.open_record("pr=501\nhead=h1\nbase=b0\nmembers=sp-a:ta\nopened=500\nbranch=spira/queue/B\nbatch_id=spira-1\nversion=3\n");
    *t.forge.queue_prs.borrow_mut() = vec![
        ("500".into(), "spira/queue/A".into()),
        ("501".into(), "spira/queue/B".into()),
    ];
    t.run(&["verdict", "spira"]);
    assert!(
        has_call(&t.forge.calls, "pr-close 500"),
        "{:?}",
        t.forge.calls.borrow()
    );
    assert!(!has_call(&t.forge.calls, "pr-close 501"));
    assert!(t.lib.has("cancel_runs spira/queue/A"));
    assert!(!t.lib.has("cancel_runs spira/queue/B"));
}

#[test_id(tekdpbp)]
#[test]
fn with_no_recorded_batch_every_open_queue_pr_is_stray() {
    let t = T::new(LandMode::Queue);
    *t.forge.queue_prs.borrow_mut() = vec![("500".into(), "spira/queue/A".into())];
    assert_eq!(t.run(&["verdict", "spira"]), 0, "{}", t.err());
    assert!(has_call(&t.forge.calls, "pr-close 500"));
}

#[test_id(tkgq07y)]
#[test]
fn a_record_naming_no_branch_closes_nothing() {
    let t = T::new(LandMode::Queue);
    t.open_record(
        "pr=501\nhead=h1\nbase=b0\nmembers=sp-a:ta\nopened=500\nbatch_id=spira-1\nversion=3\n",
    );
    *t.forge.queue_prs.borrow_mut() = vec![("500".into(), "spira/queue/A".into())];
    t.run(&["verdict", "spira"]);
    assert!(!has_call(&t.forge.calls, "pr-close 500"));
}

fn pass_rows(t: &T) -> Vec<serde_json::Value> {
    let text =
        fs::read_to_string(tsd::family_path(&t.s().run, tsd::pass::FAMILY)).unwrap_or_default();
    text.lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect()
}

#[test_id(tl8lxxt)]
#[test]
fn a_judged_forge_run_leaves_one_cert_pass_row_and_a_reread_leaves_no_second() {
    let t = T::new(LandMode::Queue);
    lc_batch(&t);
    t.lib.push_ok.set(false);
    for _ in 0..2 {
        t.forge
            .status
            .borrow_mut()
            .push(Some("green\nhead-sha: h1\n".into()));
        assert_eq!(t.run(&["verdict", "spira"]), 1);
    }
    let rows = pass_rows(&t);
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(
        (
            rows[0]["repo"].as_str(),
            rows[0]["batch"].as_str(),
            rows[0]["pass"].as_str(),
            rows[0]["cause"].as_str()
        ),
        (Some("spira"), Some("spira-1"), Some("1"), Some("green"))
    );
    assert_eq!(rows[0]["members"], serde_json::json!(["sp-a", "sp-b"]));
}

#[test_id(ta2k8xz)]
#[test]
fn a_pending_run_leaves_no_row_and_a_harness_fault_or_mismatched_green_leaves_an_infra_row() {
    let t = T::new(LandMode::Queue);
    lc_batch(&t);
    t.forge.status.borrow_mut().push(Some("pending".into()));
    t.run(&["verdict", "spira"]);
    assert!(pass_rows(&t).is_empty());

    let t = T::new(LandMode::Queue);
    lc_batch(&t);
    t.forge
        .status
        .borrow_mut()
        .push(Some("green\nhead-sha: hX\n".into()));
    t.run(&["verdict", "spira"]);
    let rows = pass_rows(&t);
    assert_eq!(
        (
            rows.len(),
            rows[0]["cause"].as_str(),
            rows[0]["verdict"].as_str()
        ),
        (1, Some("infra"), Some("incomplete"))
    );
}

#[test_id(t9urqa9)]
#[test]
fn a_red_batch_writes_the_failing_lines_into_every_members_bead_once_per_run() {
    let t = T::new(LandMode::Queue);
    lc_batch(&t);
    *t.forge.run.borrow_mut() = Some("77".into());
    let red = "red\nrun-id: 77\nrun-url: https://example.test/runs/77\nfailed-step: gate / deploy/ci.sh\nstep-log: x\nfail-evidence: FAIL tests/deploy/run.sh:1328: expected 3 units, got 2\nfail-evidence: # fail 1\n";
    let tick = |t: &T| {
        t.forge.status.borrow_mut().push(Some(red.into()));
        t.run(&["verdict", "spira"]);
    };
    tick(&t);
    tick(&t);
    let calls = t.lib.calls.borrow();
    let notes: Vec<&String> = calls
        .iter()
        .filter(|c| c.starts_with("comment ") && c.contains("FAIL tests/deploy/run.sh:1328"))
        .collect();
    assert!(
        notes.iter().any(|c| c.starts_with("comment sp-a "))
            && notes.iter().any(|c| c.starts_with("comment sp-b ")),
        "{calls:?}"
    );
    assert!(
        notes.iter().all(|c| c.contains("run 77")
            && c.contains("Failed step: gate / deploy/ci.sh")
            && c.contains("# fail 1")),
        "{notes:?}"
    );
    assert_eq!(
        notes
            .iter()
            .filter(|c| c.starts_with("comment sp-a "))
            .count(),
        1,
        "one note per run, not per pass: {notes:?}"
    );
}

#[test_id(ter3pep)]
#[test]
fn a_red_batch_with_no_extracted_lines_still_notes_the_log_tail_and_bounds_a_long_excerpt() {
    let t = T::new(LandMode::Queue);
    lc_batch(&t);
    *t.forge.run.borrow_mut() = Some("77".into());
    t.forge.status.borrow_mut().push(Some(
        "red\nrun-id: 77\nrun-url: https://example.test/runs/77\nfailed-step: gate / suites\nstep-log: last words\n".into(),
    ));
    t.run(&["verdict", "spira"]);
    {
        let calls = t.lib.calls.borrow();
        assert!(
            calls.iter().any(|c| c.starts_with("comment sp-a ")
                && c.contains("No failing lines could be extracted")
                && c.contains("last words")),
            "{calls:?}"
        );
    }
    let t = T::new(LandMode::Queue);
    lc_batch(&t);
    *t.forge.run.borrow_mut() = Some("78".into());
    let mut red = String::from("red\nrun-id: 78\nfailed-step: gate / suites\n");
    for i in 0..90 {
        red.push_str(&format!("fail-evidence: FAIL line {i}\n"));
    }
    t.forge.status.borrow_mut().push(Some(red));
    t.run(&["verdict", "spira"]);
    let calls = t.lib.calls.borrow();
    let note = calls
        .iter()
        .find(|c| c.starts_with("comment sp-a "))
        .unwrap();
    assert!(
        note.contains("FAIL line 59")
            && !note.contains("FAIL line 60")
            && note.contains("30 more lines"),
        "{note}"
    );
}

fn red_publish(t: &T, pr: u32) {
    fs::write(
        t.qfile("publish"),
        format!("pr={pr}\nhead=m3\nbase=f0\nmembers=sp-a:t1 sp-b:t2\nopened=900\nbranch=spira/publish/X\nremote=origin\nforge_branch=main\n"),
    )
    .unwrap();
    t.forge
        .status
        .borrow_mut()
        .push(Some("red\nred-suite: test-a.sh\n".into()));
    assert_eq!(t.run(&["verdict", "spira"]), 0, "{}", t.err());
}

fn operator_mails(t: &T) -> Vec<String> {
    t.scripts
        .calls
        .borrow()
        .iter()
        .filter(|c| c.starts_with("mail-operator"))
        .cloned()
        .collect()
}

#[test_id(tlkqj5c)]
#[test]
fn a_red_publish_tracker_is_filed_at_the_publish_red_priority_not_the_incident_one() {
    let mut t = T::new(LandMode::QueueLocal);
    t.lib.s.verdict.incident_priority = "3".into();
    t.lib.s.publish_red_priority = "1".into();
    red_publish(&t, 77);
    assert!(
        t.lib.has("create_bug queue 1 "),
        "{:?}",
        t.lib.calls.borrow()
    );
}

#[test_id(tnwzne6)]
#[test]
fn three_consecutive_red_publishes_escalate_once_and_a_fourth_does_not() {
    let mut t = T::new(LandMode::QueueLocal);
    t.lib.s.publish_red_escalate_after = 3;
    for pr in [77, 78] {
        red_publish(&t, pr);
        fs::remove_file(t.qfile("publish-red")).unwrap();
    }
    assert!(operator_mails(&t).is_empty());
    red_publish(&t, 79);
    fs::remove_file(t.qfile("publish-red")).unwrap();
    let mails = operator_mails(&t);
    assert_eq!(mails.len(), 1, "{mails:?}");
    assert!(
        mails[0].contains("spira: 3 consecutive publishes red"),
        "{}",
        mails[0]
    );
    assert!(
        mails[0].contains("Publish PRs 77, 78, 79 for spira"),
        "{}",
        mails[0]
    );
    assert!(
        mails[0].contains("Open tracker beads: sp-fix1"),
        "{}",
        mails[0]
    );
    assert!(
        mails[0].contains("Landed beads waiting to publish: "),
        "{}",
        mails[0]
    );
    red_publish(&t, 80);
    assert_eq!(operator_mails(&t).len(), 1);
}

#[test_id(tz67yyj)]
#[test]
fn a_green_publish_resets_the_red_run() {
    let mut t = T::new(LandMode::QueueLocal);
    t.lib.s.publish_red_escalate_after = 2;
    red_publish(&t, 77);
    fs::remove_file(t.qfile("publish-red")).unwrap();
    fs::write(
        t.qfile("publish"),
        "pr=78\nhead=m3\nbase=f0\nmembers=sp-a:t1\nopened=900\nbranch=b\nremote=origin\nforge_branch=main\n",
    )
    .unwrap();
    t.forge.status.borrow_mut().push(Some("green\n".into()));
    assert_eq!(t.run(&["verdict", "spira"]), 0, "{}", t.err());
    assert!(!t.qfile("publish-red-streak").exists());
    red_publish(&t, 79);
    assert!(operator_mails(&t).is_empty());
}

#[test_id(ts78dre)]
#[test]
fn a_merged_forge_batch_left_in_queue_local_lands_and_clears_its_records() {
    let t = T::new(LandMode::QueueLocal);
    t.submitted(&["sp-a", "sp-b"]);
    lc_batch(&t);
    fs::write(t.qfile("forge-state"), "ci=green\n").unwrap();
    *t.forge.pr_state.borrow_mut() = Some("merged".into());
    *t.forge.merge_commit.borrow_mut() = Some("m1".into());
    t.lc.batch_states
        .borrow_mut()
        .insert("spira-1".into(), ("GREEN".into(), "5".into()));
    assert_eq!(t.run(&["verdict", "spira"]), 0, "{}", t.err());
    assert!(t.lc.has("land spira-1 5 m1"), "{:?}", t.lc.calls.borrow());
    for f in ["open", "forge-state"] {
        assert!(!t.qfile(f).exists(), "{f} survived the settle");
    }
}

#[test_id(t8pv1mn)]
#[test]
fn a_live_forge_batch_left_in_queue_local_is_not_driven_and_keeps_its_records() {
    let t = T::new(LandMode::QueueLocal);
    t.submitted(&["sp-a", "sp-b"]);
    lc_batch(&t);
    *t.forge.pr_state.borrow_mut() = Some("open".into());
    t.run(&["verdict", "spira"]);
    assert!(!has_call(&t.forge.calls, "check-status"));
    assert!(t.qfile("open").exists());
}

#[test_id(t9u9fvb)]
#[test]
fn mode_switch_refuses_on_an_unsettled_batch() {
    let t = T::new(LandMode::QueueLocal);
    t.submitted(&["sp-a", "sp-b"]);
    lc_batch(&t);
    *t.forge.pr_state.borrow_mut() = Some("open".into());
    assert_eq!(t.run(&["mode-switch", "spira", "queue.forge"]), 1);
    assert!(t.qfile("open").exists());
    assert_eq!(t.run(&["mode-switch", "spira", "queue.local"]), 1);
    assert!(t.err().contains("already queue.local"));
}

#[test_id(t0ur415)]
#[test]
fn an_ungated_landing_walks_a_submitted_member_to_landed_with_the_override_on_the_transition() {
    let _env = testkit::env_read();
    use crate::model::Member;
    use crate::ops::land::{lc_deliver, BreakGlass};
    let t = T::new(LandMode::Queue);
    t.git.ancestor("m1", "h1");
    t.lc.bead_rows
        .borrow_mut()
        .insert("sp-a".into(), ("SUBMITTED".into(), "2".into()));
    let m = Member {
        id: "sp-a".into(),
        tip: "m1".into(),
    };
    let g = BreakGlass {
        reason: "round loser".into(),
        by: "operator".into(),
        evidence: "e1".into(),
    };
    let ok = t.with_world(|w| lc_deliver(w, Path::new("repo"), "h1", &m, Some(&g)));
    assert!(ok, "{}", t.err());
    let calls = t.lc.calls.borrow().clone();
    let ev = calls
        .iter()
        .find(|c| c.starts_with("event bead sp-a SUBMITTED 2 "))
        .expect("event");
    assert!(
        ev.contains("ContentOnBase")
            && ev.contains("operator")
            && ev.contains("round loser")
            && ev.contains("e1"),
        "{ev}"
    );
}

#[test_id(tji6lp1)]
#[test]
fn lc_deliver_takes_a_submitted_member_at_its_tip_to_landed() {
    let _env = testkit::env_read();
    use crate::model::Member;
    use crate::ops::land::lc_deliver;
    let t = T::new(LandMode::Queue);
    t.git.ancestor("m1", "h1");
    t.lc.bead_rows
        .borrow_mut()
        .insert("sp-a".into(), ("SUBMITTED".into(), "2".into()));
    let m = Member {
        id: "sp-a".into(),
        tip: "m1".into(),
    };
    assert!(
        t.with_world(|w| lc_deliver(w, Path::new("repo"), "h1", &m, None)),
        "{}",
        t.err()
    );
    let calls = t.lc.calls.borrow().clone();
    let deliver = calls
        .iter()
        .position(|c| c == "event bead sp-a SUBMITTED 2 \"Deliver\"")
        .unwrap_or_else(|| panic!("no Deliver: {calls:?}"));
    let delivered = calls
        .iter()
        .position(|c| c.starts_with("event bead sp-a IN_DELIVERY 3 ") && c.contains("Delivered"))
        .unwrap_or_else(|| panic!("no Delivered: {calls:?}"));
    assert!(deliver < delivered);
}

#[test_id(tdx10cf)]
#[test]
fn an_ungated_landing_of_an_already_landed_member_is_not_a_fault() {
    let _env = testkit::env_read();
    use crate::model::Member;
    use crate::ops::land::{lc_deliver, BreakGlass};
    let t = T::new(LandMode::Queue);
    t.git.ancestor("m1", "h1");
    t.lc.bead_rows
        .borrow_mut()
        .insert("sp-a".into(), ("LANDED".into(), "5".into()));
    let m = Member {
        id: "sp-a".into(),
        tip: "m1".into(),
    };
    let g = BreakGlass {
        reason: "r".into(),
        by: "operator".into(),
        evidence: "e1".into(),
    };
    assert!(t.with_world(|w| lc_deliver(w, Path::new("repo"), "h1", &m, Some(&g))));
    assert!(!t.lc.has("event bead"));
}

// ------------------------------------------------------------ a red whose log was not read

const UNREAD_RED: &str =
    "red\nfailed-step: gate / Run CI\nstep-log-unread: gate / Run CI (gh exit 124)\n";

fn pass_with(t: &T, status: &str) {
    t.forge.status.borrow_mut().push(Some(status.into()));
    assert_eq!(t.run(&["verdict", "spira"]), 0, "{}", t.err());
}

fn past_the_unread_bound(t: &T) {
    t.clock
        .now
        .set(t.clock.now.get() + t.lib.s.verdict.ci_idle_sec + 1);
}

#[test_id(tt2zcgb)]
#[test]
fn a_red_whose_failed_step_log_was_unread_is_read_again_not_abandoned() {
    let t = T::new(LandMode::Queue);
    lc_batch(&t);
    *t.forge.run.borrow_mut() = Some("77".into());
    pass_with(&t, UNREAD_RED);
    let first = format!("log_unread={}\n", t.clock.now.get());
    t.clock.now.set(t.clock.now.get() + 1);
    pass_with(&t, UNREAD_RED);
    assert!(record(&t).contains(&first), "{}", record(&t));
    assert!(!has_call(&t.forge.calls, "pr-close"));
    assert!(!has_call(&t.forge.calls, "pr-comment"));
    assert!(!has_call(&t.forge.calls, "workflow-rerun"));
    assert!(!has_call(&t.scripts.calls, "mail-operator"));
    assert!(!t.lc.has("eject-member") && !t.lc.has("abandon-batch"));
    assert!(!t.lib.has("comment "), "{:?}", t.lib.calls.borrow());
    assert!(!record(&t).contains("pass_recorded"), "{}", record(&t));
    assert!(!t.s().run.join("tsd/cert-pass.jsonl").exists());
    assert!(
        t.out().contains(
            "failed-step log unread (gate / Run CI (gh exit 124)); reading again next pass"
        ),
        "{}",
        t.out()
    );
}

#[test_id(tn3o927)]
#[test]
fn a_log_still_unread_past_the_bound_is_a_setup_red_that_says_since_when() {
    let t = T::new(LandMode::Queue);
    lc_batch(&t);
    pass_with(&t, UNREAD_RED);
    let since = tsd::iso_utc(t.clock.now.get());
    past_the_unread_bound(&t);
    pass_with(&t, UNREAD_RED);
    let line = format!("Failed-step log unread since {since}: gate / Run CI (gh exit 124)");
    for (calls, call) in [
        (&t.scripts.calls, "mail-operator"),
        (&t.forge.calls, "pr-comment"),
    ] {
        assert!(
            calls
                .borrow()
                .iter()
                .any(|c| c.starts_with(call) && c.contains(&line)),
            "{call}: {:?}",
            calls.borrow()
        );
    }
    assert!(has_call(&t.forge.calls, "pr-close 12"));
}

#[test_id(t5tyae6)]
#[test]
fn a_log_read_on_a_later_pass_is_judged_and_the_unread_clock_is_cleared() {
    let t = T::new(LandMode::Queue);
    lc_batch(&t);
    *t.forge.run.borrow_mut() = Some("77".into());
    pass_with(&t, UNREAD_RED);
    assert!(record(&t).contains("log_unread="), "{}", record(&t));
    pass_with(
        &t,
        "red\nfailed-step: gate / Run CI\nstep-log: FAILED tests/t.py::t - x\n",
    );
    assert_eq!(
        count(&t.forge.calls, "workflow-rerun 77 --flip"),
        1,
        "{}",
        t.out()
    );
    assert!(record(&t).contains("pass_recorded="), "{}", record(&t));
    assert!(!record(&t).contains("log_unread"), "{}", record(&t));
}

#[test_id(tox0ezi)]
#[test]
fn a_pass_that_is_not_unread_restarts_the_unread_bound() {
    let t = T::new(LandMode::Queue);
    lc_batch(&t);
    pass_with(&t, UNREAD_RED);
    pass_with(&t, "pending\n");
    assert!(!record(&t).contains("log_unread"), "{}", record(&t));
    past_the_unread_bound(&t);
    pass_with(&t, UNREAD_RED);
    assert!(!has_call(&t.forge.calls, "pr-close"));
}

#[test_id(t9lx9jo)]
#[test]
fn a_publish_red_whose_failed_step_log_was_unread_waits_until_the_bound() {
    let t = T::new(LandMode::QueueLocal);
    publish_record(&t);
    *t.forge.run.borrow_mut() = Some("77".into());
    pass_with(&t, UNREAD_RED);
    let rec = fs::read_to_string(t.qfile("publish")).unwrap();
    assert!(
        rec.contains(&format!("log_unread={}\n", t.clock.now.get())),
        "{rec}"
    );
    assert!(!has_call(&t.forge.calls, "workflow-rerun"));
    assert!(!has_call(&t.forge.calls, "pr-close"));
    assert!(!t.qfile("publish-fault-retries").exists());
    assert!(t.out().contains("reading again next pass"), "{}", t.out());
    past_the_unread_bound(&t);
    pass_with(&t, UNREAD_RED);
    assert_eq!(count(&t.forge.calls, "workflow-rerun 77"), 1);
    pass_with(&t, "pending\n");
    let rec = fs::read_to_string(t.qfile("publish")).unwrap();
    assert!(!rec.contains("log_unread"), "{rec}");
}

#[test_id(t1opics)]
#[test]
fn a_single_member_ejected_past_the_unread_bound_is_told_the_log_was_unread() {
    let t = T::new(LandMode::Queue);
    batch(&t);
    let rec = record(&t).replace("members=sp-a:ta sp-b:tb", "members=sp-b:tb");
    t.open_record(&format!("{rec}batch_id=spira-1\nversion=3\n"));
    *t.forge.run.borrow_mut() = Some("77".into());
    *t.forge.rerun_decided.borrow_mut() = Some("no input changed".into());
    pass_with(&t, UNREAD_RED);
    let since = tsd::iso_utc(t.clock.now.get());
    past_the_unread_bound(&t);
    pass_with(&t, UNREAD_RED);
    assert!(
        t.lc.has("eject-member spira-1 sp-b"),
        "{:?}",
        t.lc.calls.borrow()
    );
    let line = format!("Failed-step log unread since {since}: gate / Run CI (gh exit 124)");
    assert!(
        t.lib
            .calls
            .borrow()
            .iter()
            .any(|c| c.starts_with("comment sp-b") && c.contains(&line)),
        "{:?}",
        t.lib.calls.borrow()
    );
}

#[test_id(t0td871)]
#[test]
fn a_pass_the_forge_does_not_answer_keeps_the_unread_clock() {
    for publish in [false, true] {
        let t = T::new(if publish {
            LandMode::QueueLocal
        } else {
            LandMode::Queue
        });
        if publish {
            publish_record(&t);
        } else {
            lc_batch(&t);
        }
        let file = t.qfile(if publish { "publish" } else { "open" });
        pass_with(&t, UNREAD_RED);
        let first = format!("log_unread={}\n", t.clock.now.get());
        t.clock.now.set(t.clock.now.get() + 1);
        t.forge.status.borrow_mut().push(None);
        assert_eq!(t.run(&["verdict", "spira"]), 0, "{}", t.err());
        let rec = fs::read_to_string(file).unwrap();
        assert!(rec.contains(&first), "publish={publish}: {rec}");
    }
}

pub(in crate::tests) mod on_spira_lcs_rules {
    use super::*;

    const TIP_A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const TIP_B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
    const BOTH: [(&str, &str); 2] = [("sp-a", TIP_A), ("sp-b", TIP_B)];

    struct Dispatch;

    impl spira_lc::CallerMachine for Dispatch {
        fn call(&mut self, args: &[String]) -> (i32, String) {
            spira_lc::dispatch(args)
        }
    }

    /// `args` as the binary serves them: `certify` is a caller verb, every other a primitive.
    fn served(args: &[String]) -> (i32, String) {
        if args.first().map(String::as_str) != Some("certify") {
            return spira_lc::dispatch(args);
        }
        let answer = spira_lc::run_caller("certify", &args[1..], &mut Dispatch);
        let text = format!("{}{}", answer.stdout, answer.stderr);
        (answer.code, text)
    }

    /// spira-lc's own dispatch, in this process, on a throwaway control store.
    struct SpiraLcProgram {
        toml: PathBuf,
        home: PathBuf,
        dir: PathBuf,
    }

    impl SpiraLcProgram {
        fn run(&self, args: &[String]) -> (i32, String, String) {
            let release = self.dir.join("release");
            let home = self.dir.join("home");
            let _env = testkit::env(&[
                ("SPIRA_TOML", self.toml.to_str()),
                ("SPIRA_HOME", self.home.to_str()),
                ("SPIRA_RELEASE", release.to_str()),
                ("HOME", home.to_str()),
            ]);
            let (code, out) = spira_config::process::with_fresh(|| served(args))
                .expect("the fixture config resolves");
            if code == 0 {
                (code, out, String::new())
            } else {
                (code, String::new(), out)
            }
        }
    }

    impl spira_store::lc_call::Transport for SpiraLcProgram {
        fn exchange(
            &self,
            argv: &[String],
            _: Option<&str>,
            _: std::time::Duration,
        ) -> Result<spira_store::lc_call::Reply, String> {
            let (code, out, err) = self.run(argv);
            Ok(spira_store::lc_call::Reply {
                code,
                out,
                err,
                read_ended: false,
            })
        }
    }

    pub(in crate::tests) fn rules_lc(t: &T) -> RealLc {
        let dir = t.dir.join("lc");
        let run = dir.join("run");
        fs::create_dir_all(&run).unwrap();
        fs::create_dir_all(dir.join("release/bin")).unwrap();
        let (d, r, store) = (
            dir.display().to_string(),
            run.display().to_string(),
            dir.join("control.db").display().to_string(),
        );
        let toml = spira_config::process::fixture_toml(
            &dir,
            &[
                ("SPIRA_WORKSPACES", &d),
                ("SPIRA_RUN", &r),
                ("SPIRA_LC_STORE_PATH", &store),
                ("SPIRA_VICTORIALOGS_URL", "http://127.0.0.1:9"),
            ],
        );
        let home = spira_config::resolve::locate_home_for_process()
            .expect("SPIRA_HOME names the harness tree");
        let program = SpiraLcProgram { toml, home, dir };
        let (rc, out, err) = program.run(&["admin-create-store".into()]);
        assert_eq!(rc, 0, "{out}{err}");
        RealLc {
            bin: None,
            client: Some(spira_store::lc_call::LcClient::over(
                std::sync::Arc::new(program),
                false,
            )),
        }
    }

    /// A bead SUBMITTED at `tip`, certified there when `certified`.
    pub(in crate::tests) fn lc_bead(lc: &RealLc, id: &str, tip: &str, certified: bool) {
        let step = |state: &str, version: &str, kind: String| {
            lc.bead_event(id, state, version, "test", &kind)
                .unwrap_or_else(|e| panic!("{id} {kind}: {e:?}"))
        };
        lc.create_bead_in(id, "spira");
        step(
            "READY",
            "0",
            r#"{"Claim":{"holder":"dwarf-1","lease_until":4102444800}}"#.into(),
        );
        step("WORKING", "1", format!(r#"{{"Submit":{{"tip":"{tip}"}}}}"#));
        if certified {
            step(
                "SUBMITTED",
                "2",
                format!(r#"{{"GatePass":{{"tip":"{tip}","gate_key":"k1"}}}}"#),
            );
        }
    }

    /// A forge batch of sp-a (SUBMITTED) and sp-b (CERTIFIED), cut and its CI running, on spira-lc's rules.
    fn rules_world(members: &[(&str, &str)]) -> T {
        let mut t = T::new(LandMode::Queue);
        let lc = rules_lc(&t);
        for (id, tip) in members {
            lc_bead(&lc, id, tip, *id == "sp-b");
        }
        let listed = members.iter().map(|(id, tip)| format!("{id}:{tip}"));
        lc.cut(
            "spira-1",
            "spira",
            "h1",
            "b0",
            &listed.clone().collect::<Vec<_>>().join(","),
            "test",
            None,
        )
        .expect("cut");
        let (state, version) = lc.batch_state("spira-1").expect("the cut round");
        lc.batch_event(
            "spira-1",
            &state,
            &version,
            "test",
            r#"{"CiStarted":{"run":"77"}}"#,
            None,
        )
        .expect("CI started");
        *t.lc.rules.borrow_mut() = Some(lc);
        t.open_record(&format!("pr=12\nhead=h1\nbase=b0\nmembers={}\nopened=500\nbranch=spira/queue/x\nowner=batcher\nbatch_id=spira-1\nversion=3\n", listed.collect::<Vec<_>>().join(" ")));
        t.git.set("refs/remotes/origin/main", "b0");
        t.git.stat("b0", TIP_A, &[("app/a.py", 3, 1)]);
        t.git.stat("b0", TIP_B, &[("app/other.py", 1, 0)]);
        t.lib.s.batcher_bin = Some(PathBuf::from("batcher"));
        *t.forge.run.borrow_mut() = Some("77".into());
        t
    }

    fn the_row(t: &T, id: &str) -> LcBeadRow {
        t.lc.rules
            .borrow()
            .as_ref()
            .expect("rules")
            .bead_row(id)
            .unwrap_or_else(|| panic!("no row for {id}"))
    }

    fn the_ejected_member_is_in_rework_and_the_other_requeued(t: &T, line: &str, others: bool) {
        let a = the_row(t, "sp-a");
        assert_eq!(
            (a.state.as_str(), a.reason.as_deref()),
            ("REWORK", Some("batch-ejected-red")),
            "{a:?} / {} / {}",
            t.out(),
            t.err()
        );
        assert_eq!(a.ejected_red_tip.as_deref(), Some(TIP_A), "{a:?}");
        assert!(
            t.lib
                .calls
                .borrow()
                .iter()
                .any(|c| c.starts_with("comment sp-a")
                    && c.contains("Ejected")
                    && c.contains(line)),
            "{:?}",
            t.lib.calls.borrow()
        );
        if others {
            let b = the_row(t, "sp-b");
            assert_eq!(
                (b.state.as_str(), b.ejected_red_tip.as_deref()),
                ("CERTIFIED", None),
                "{b:?}"
            );
        }
        assert_eq!(
            t.lc.batch_state("spira-1").map(|s| s.0).as_deref(),
            Some("ABANDONED"),
            "{}",
            t.err()
        );
    }

    fn the_batch_red_ends_in_rework(return_refused: bool) {
        let t = rules_world(&BOTH);
        t.lc.return_refused_once.set(return_refused);
        let red = "red\nfailed-step: gate / Lint\nstep-log: app/a.py:3:1: I001 [*] Import block is un-sorted or un-formatted\nstep-log: Found 1 error.\n";
        let rc = pass_on(&t, red);
        the_ejected_member_is_in_rework_and_the_other_requeued(&t, "app/a.py:3:1: I001", true);
        assert_eq!(rc, 0, "{}", t.err());
        assert!(
            !t.err().contains("not returned to REWORK"),
            "a return made good is not reported: {}",
            t.err()
        );
    }

    fn the_setup_red_ends_in_rework(scenario: &str, return_refused: bool) {
        let t = rules_world(&BOTH[..1]);
        t.lc.return_refused_once.set(return_refused);
        refused_setup_red(&t);
        match scenario {
            "spent rerun" => {
                *t.forge.rerun_decided.borrow_mut() = None;
                let rec = record(&t);
                t.open_record(&format!(
                    "{rec}setup_rerun=1\nsetup_step=gate / Run bash tests/x.sh\n"
                ));
                past_the_unread_bound(&t);
            }
            "unread log past its bound" => {
                t.forge.status.borrow_mut().clear();
                pass_with(&t, UNREAD_RED);
                past_the_unread_bound(&t);
                t.forge.status.borrow_mut().push(Some(UNREAD_RED.into()));
            }
            _ => {}
        }
        let rc = t.run(&["verdict", "spira"]);
        let line = if scenario == "unread log past its bound" {
            "failed step: gate / Run CI"
        } else {
            "failed step: gate / Run bash tests/x.sh"
        };
        the_ejected_member_is_in_rework_and_the_other_requeued(&t, line, false);
        assert_eq!(rc, 0, "{scenario} refused={return_refused}: {}", t.err());
    }

    // -------------------------------- an ended mender, on a batch held on the control store

    const FIXED: &str = "ffffffffffffffffffffffffffffffffffffffff";

    /// `bead` claimed and ended with no tip, as a mender session leaves its own row.
    fn lc_mender_done(lc: &RealLc, id: &str) {
        lc.create_bead_in(id, "spira");
        let step = |state: &str, version: &str, kind: &str| {
            lc.bead_event(id, state, version, "test", kind)
                .unwrap_or_else(|e| panic!("{id} {kind}: {e:?}"))
        };
        step(
            "READY",
            "0",
            r#"{"Claim":{"holder":"batcher-1","lease_until":4102444800}}"#,
        );
        step(
            "WORKING",
            "1",
            r#"{"Done":{"delivers":"fixed it on the branch"}}"#,
        );
    }

    /// The batcher's one-member forge batch `spira-1` as the store holds it after `batch open` and a
    /// red call for a mender: the record names `sp-j1`, which has ended, and sp-a is IN_DELIVERY.
    fn mended_store_world(head: &str) -> T {
        mended_world_of(&[("sp-a", TIP_A, head)])
    }

    /// [`mended_store_world`] over `members` as `(id, recorded tip, branch head)`; sp-b is certified.
    fn mended_world_of(of: &[(&str, &str, &str)]) -> T {
        let t = T::new(LandMode::Queue);
        let lc = rules_lc(&t);
        for (id, tip, _) in of {
            lc_bead(&lc, id, tip, *id == "sp-b");
        }
        lc_mender_done(&lc, "sp-j1");
        let members: Vec<String> = of
            .iter()
            .map(|(id, tip, _)| format!("{id}:{tip}"))
            .collect();
        let spaced = members.join(" ");
        let members = members.join(",");
        let mut kv = crate::records::Kv::default();
        for (k, v) in [
            ("batch_id", "spira-1"),
            ("forge.phase", "armed"),
            ("owner", "batcher"),
            ("mender", "sp-j1"),
            ("pr", "12"),
            ("branch", "spira/queue/x"),
            ("head", "h1"),
            ("base", "b0"),
            ("members", &spaced),
            ("opened", "500"),
        ] {
            kv.push(k, v);
        }
        lc.cut("spira-1", "spira", "h1", "b0", &members, "test", Some(&kv))
            .expect("cut");
        let (state, version) = lc.batch_state("spira-1").expect("the cut round");
        lc.batch_event(
            "spira-1",
            &state,
            &version,
            "test",
            r#"{"CiStarted":{"run":"77"}}"#,
            None,
        )
        .expect("CI started");
        let door = RealLc {
            bin: None,
            client: lc.client.clone(),
        };
        t.lc.rules_door.set(door).ok().expect("one door");
        *t.lc.rules.borrow_mut() = Some(lc);
        t.git.set("refs/remotes/origin/main", "b0");
        for (id, _, head) in of {
            t.git.set(&format!("refs/heads/spira/{id}"), head);
        }
        t.var("SPIRA_ROUND_LEASE_TTL_SECS", "300");
        for _ in 0..4 {
            t.forge.status.borrow_mut().push(Some(RED_LINES.into()));
        }
        t
    }

    fn settled_batch(t: &T) {
        assert!(
            has_call(&t.forge.calls, "pr-close"),
            "{:?}",
            t.forge.calls.borrow()
        );
        assert_eq!(
            t.lc.batch_state("spira-1").map(|s| s.0).as_deref(),
            Some("ABANDONED"),
            "{} / {}",
            t.out(),
            t.err()
        );
    }

    #[test_id(twckl48)]
    #[test]
    fn a_store_held_batch_whose_member_is_refused_stays_open_and_is_settled_by_the_next_verdict() {
        let t = mended_store_world(FIXED);
        t.lc.submit_only_refused.set(true);
        assert_eq!(t.run(&["verdict", "spira"]), 1, "{}", t.out());
        assert!(t.err().contains("sp-a"), "{}", t.err());
        assert!(
            !has_call(&t.forge.calls, "pr-close"),
            "an unsettled batch keeps its PR"
        );
        t.lc.submit_only_refused.set(false);
        let rc = t.run(&["verdict", "spira"]);
        let a = the_row(&t, "sp-a");
        assert_eq!(
            (a.state.as_str(), a.tip.as_deref()),
            ("SUBMITTED", Some(FIXED)),
            "the second pass did not settle it: {a:?} / {} / {}",
            t.out(),
            t.err()
        );
        settled_batch(&t);
        assert_eq!(rc, 0, "{}", t.err());
    }

    #[test_id(tkx29fr)]
    #[test]
    fn a_store_held_batch_whose_abandon_is_refused_keeps_its_pr_and_is_settled_by_the_next_verdict()
    {
        let t = mended_store_world(FIXED);
        t.lc.abandon_refused.set(Some("refused: IllegalTransition"));
        assert_eq!(t.run(&["verdict", "spira"]), 1, "{}", t.out());
        assert!(!has_call(&t.forge.calls, "pr-close"), "{}", t.err());
        t.lc.abandon_refused.set(None);
        let rc = t.run(&["verdict", "spira"]);
        settled_batch(&t);
        assert_eq!(
            the_row(&t, "sp-a").tip.as_deref(),
            Some(FIXED),
            "{}",
            t.err()
        );
        assert_eq!(rc, 0, "{}", t.err());
    }

    #[test_id(trige8o)]
    #[test]
    fn a_store_held_batch_of_two_retips_the_moved_member_and_requeues_the_other_at_its_tip() {
        let t = mended_world_of(&[("sp-a", TIP_A, FIXED), ("sp-b", TIP_B, TIP_B)]);
        let rc = t.run(&["verdict", "spira"]);
        settled_batch(&t);
        let (a, b) = (the_row(&t, "sp-a"), the_row(&t, "sp-b"));
        assert_eq!(
            (a.state.as_str(), a.tip.as_deref()),
            ("SUBMITTED", Some(FIXED)),
            "{a:?} / {}",
            t.err()
        );
        assert_eq!(
            (b.state.as_str(), b.tip.as_deref()),
            ("CERTIFIED", Some(TIP_B)),
            "{b:?} / {}",
            t.err()
        );
        assert_eq!(rc, 0, "{}", t.err());
    }

    #[test_id(t9blfv9)]
    #[test]
    fn a_store_held_batch_whose_mender_returned_every_member_ends_with_them_in_rework() {
        let t = mended_world_of(&[("sp-a", TIP_A, TIP_A), ("sp-b", TIP_B, TIP_B)]);
        mender_returns(&t, &["sp-a", "sp-b"]);
        let rc = t.run(&["verdict", "spira"]);
        settled_batch(&t);
        for id in ["sp-a", "sp-b"] {
            let row = the_row(&t, id);
            assert_eq!(row.state, "REWORK", "{row:?} / {} / {}", t.out(), t.err());
        }
        assert_eq!(rc, 0, "{}", t.err());
    }

    /// The mender's row and its commit, at the clock of a red whose mender ran out of time: the
    /// fix is committed and leaned to `return`, and the deadline passes before any answer.
    fn expired_on_a_provisional_return(t: &T, id: &str) {
        use lifecycle::mending::{apply, MendingEvent, MendingEventKind, MendingRow, Provisional};
        let mut row = MendingRow::failed("spira-1", 1, "test-a.sh");
        for kind in [
            MendingEventKind::Pickup {
                at: 1798669082,
                deadline_s: 300,
            },
            MendingEventKind::Provisional {
                verdict: Provisional::Return {
                    members: vec![id.into()],
                },
                diagnosis: "the mender's diagnosis".into(),
            },
            MendingEventKind::Expire { at: 1798669382 },
        ] {
            let ev = MendingEvent {
                expect: row.state,
                version: row.version,
                kind,
                actor: "test".into(),
            };
            let out = apply(&row, &ev);
            assert!(out.applied, "{:?}", out.refusal);
            row = out.row;
        }
        *t.lc.mendings.borrow_mut() = vec![row];
        let rounds = t.s().run.join("rounds");
        fs::create_dir_all(&rounds).unwrap();
        fs::write(rounds.join("spira-1.mender-1-test-a.sh"), "sp-j1\n").unwrap();
    }

    #[test_id(tv7q2md)]
    #[test]
    fn a_member_returned_at_the_menders_deadline_goes_to_rework_with_its_red_tip_barred() {
        let t = mended_store_world(FIXED);
        expired_on_a_provisional_return(&t, "sp-a");
        *t.git.log.borrow_mut() = vec![RangeCommit {
            sha: FIXED.into(),
            parents: vec![TIP_A.into()],
            subject: "sp-a: round spira-1: the sample map has the page".into(),
        }];

        assert_eq!(t.run(&["verdict", "spira"]), 0, "{}", t.err());

        settled_batch(&t);
        let a = the_row(&t, "sp-a");
        assert_eq!(a.state, "REWORK", "{a:?} / {} / {}", t.out(), t.err());
        assert_eq!(a.ejected_red_tip.as_deref(), Some(TIP_A), "{a:?}");
        let note = note_on(&t, "sp-a");
        assert!(
            note.contains("the mender's diagnosis") && note.contains(FIXED),
            "{note}"
        );
    }

    #[test_id(tl9xr2k)]
    #[test]
    fn a_member_a_batch_red_names_ends_the_pass_in_rework_with_its_ejected_tip_on_spira_lcs_rules()
    {
        the_batch_red_ends_in_rework(false);
    }

    #[test_id(tzbiyji)]
    #[test]
    fn a_member_whose_return_is_refused_once_still_ends_the_batch_red_pass_in_rework_on_spira_lcs_rules(
    ) {
        the_batch_red_ends_in_rework(true);
    }

    #[test_id(tm3wq8d)]
    #[test]
    fn a_single_member_setup_red_ends_the_pass_in_rework_with_its_ejected_tip_on_spira_lcs_rules() {
        the_setup_red_ends_in_rework("refused rerun", false);
    }

    #[test_id(tp0melt)]
    #[test]
    fn a_setup_red_whose_return_is_refused_once_still_ends_in_rework_on_spira_lcs_rules() {
        the_setup_red_ends_in_rework("refused rerun", true);
    }

    #[test_id(tnomx7z)]
    #[test]
    fn a_spent_setup_rerun_ends_the_pass_in_rework_on_spira_lcs_rules() {
        the_setup_red_ends_in_rework("spent rerun", false);
    }

    #[test_id(tfy7bdv)]
    #[test]
    fn an_unread_log_past_its_bound_ends_the_pass_in_rework_on_spira_lcs_rules() {
        the_setup_red_ends_in_rework("unread log past its bound", false);
    }
}

#[test_id(tx0k4hv)]
#[test]
fn a_member_spira_lc_will_not_return_to_rework_is_named_with_the_refusal_and_not_reported_ejected()
{
    let t = T::new(LandMode::Queue);
    lc_batch(&t);
    t.git.stat("b0", "ta", &[("mtg_collector/other.py", 1, 0)]);
    t.git
        .stat("b0", "tb", &[("mtg_collector/cli/data_cmd.py", 3, 1)]);
    *t.forge.run.borrow_mut() = Some("77".into());
    t.lc.event_refused.set(Some("the store is locked"));
    let red = "red\nfailed-step: gate / Lint\nstep-log: mtg_collector/cli/data_cmd.py:3:1: I001 [*] Import block is un-sorted or un-formatted\n";
    assert_eq!(pass_on(&t, red), 1);
    let err = t.err();
    assert!(
        err.contains("sp-b")
            && err.contains("the store is locked")
            && err.contains("not in REWORK"),
        "{err}"
    );
    assert!(!t.out().contains("sp-b ejected"), "{}", t.out());
    assert!(
        !t.lib
            .calls
            .borrow()
            .iter()
            .any(|c| c.starts_with("comment sp-b")),
        "{:?}",
        t.lib.calls.borrow()
    );
}

// ------------------------------------------------------------ an ended mender

/// The one mender row of the batch's pass, settled as a return of `ids`.
fn mender_returns(t: &T, ids: &[&str]) {
    let mut row = lifecycle::mending::MendingRow::failed("spira-1", 1, "test-a.sh");
    row.state = lifecycle::mending::MendingState::Returned;
    row.diagnosis = Some("the mender's diagnosis".into());
    row.returned = ids.iter().map(|id| id.to_string()).collect();
    *t.lc.mendings.borrow_mut() = vec![row];
}

const RED_LINES: &str =
    "red\nred-suite: test-a.sh\nstep-log: FAILED tests/test_x.py::test_one - boom\n";

/// A red batch of `members` (`id:tip`) whose recorded mender `sp-j1` is in `mender_state`.
fn mended_batch(t: &T, members: &str, mender_state: &str) {
    t.open_record(&format!(
        "pr=12\nhead=h1\nbase=b0\nmembers={members}\nopened=500\nbranch=spira/queue/x\nowner=batcher\nbatch_id=spira-1\nversion=3\nmender=sp-j1\n"
    ));
    t.git.set("refs/remotes/origin/main", "b0");
    t.lc_row("sp-j1", mender_state, "-", 1);
    for m in members.split_whitespace() {
        let (id, tip) = m.split_once(':').unwrap();
        t.lc_requeues_to(id, tip, None, "SUBMITTED");
        t.git.set(&format!("refs/heads/spira/{id}"), tip);
    }
    fs::write(t.qfile("red-tips"), "sp-a ta\nsp-b tb\n").unwrap();
}

#[test_id(t5k3m9q)]
#[test]
fn a_member_the_ended_mender_moved_is_requeued_at_the_branch_head_and_not_barred() {
    let t = T::new(LandMode::Queue);
    mended_batch(&t, "sp-a:ta", "DONE");
    t.git.set("refs/heads/spira/sp-a", "fixa");
    t.forge.status.borrow_mut().push(Some(RED_LINES.into()));
    assert_eq!(t.run(&["verdict", "spira"]), 0, "{}", t.err());
    assert!(
        has_call(&t.forge.calls, "pr-close"),
        "{:?}",
        t.forge.calls.borrow()
    );
    assert!(t.lc.has("abandon-batch spira-1"));
    assert!(!t.qfile("open").exists());
    assert!(
        t.lc.has("submit_only sp-a fixa"),
        "{:?}",
        t.lc.calls.borrow()
    );
    assert!(!t.out().contains("mender already called"), "{}", t.out());
    assert!(
        t.out().contains("sp-a requeued SUBMITTED at fixa") && t.out().contains("sp-j1"),
        "{}",
        t.out()
    );
    let bars = fs::read_to_string(t.qfile("red-tips")).unwrap();
    assert!(bars.contains("sp-a ta") && !bars.contains("fixa"), "{bars}");
    assert!(!t
        .lc
        .calls
        .borrow()
        .iter()
        .any(|c| c.contains("batch-ejected-red")));
}

#[test_id(tw4n8rz)]
#[test]
fn a_mender_that_returns_one_member_and_mends_another_reworks_the_one_and_requeues_the_fix() {
    let t = T::new(LandMode::Queue);
    mended_batch(&t, "sp-a:ta sp-b:tb", "DONE");
    t.git.set("refs/heads/spira/sp-a", "fixa");
    mender_returns(&t, &["sp-b"]);
    t.forge.status.borrow_mut().push(Some(RED_LINES.into()));
    assert_eq!(t.run(&["verdict", "spira"]), 0, "{}", t.err());
    assert!(
        t.lc.has("submit_only sp-a fixa"),
        "{:?}",
        t.lc.calls.borrow()
    );
    assert!(t.out().contains("sp-b REWORK"), "{}", t.out());
    assert!(!t.out().contains("sp-b requeued"), "{}", t.out());
    let calls = t.lib.calls.borrow();
    assert!(
        calls
            .iter()
            .any(|c| c.starts_with("comment sp-b") && c.contains("the mender's diagnosis")),
        "{calls:?}"
    );
}

#[test_id(tz2w8hb)]
#[test]
fn a_member_the_mender_returned_in_a_one_member_batch_goes_to_rework_with_the_evidence() {
    let t = T::new(LandMode::Queue);
    mended_batch(&t, "sp-a:ta", "DONE");
    mender_returns(&t, &["sp-a"]);
    t.forge.status.borrow_mut().push(Some(RED_LINES.into()));
    assert_eq!(t.run(&["verdict", "spira"]), 0, "{}", t.err());
    assert!(has_call(&t.forge.calls, "pr-close"));
    assert!(!t.qfile("open").exists());
    assert!(
        t.lc.calls
            .borrow()
            .iter()
            .any(|c| c.contains("batch-ejected-red")),
        "{:?}",
        t.lc.calls.borrow()
    );
    assert!(!t.lc.has("submit_only"));
    let note = t
        .lib
        .calls
        .borrow()
        .iter()
        .find(|c| c.starts_with("comment sp-a"))
        .cloned()
        .unwrap_or_default();
    assert!(
        note.contains("sp-j1")
            && note.contains("the mender's diagnosis")
            && note.contains("test_one - boom"),
        "{note}"
    );
    assert!(
        t.out().contains("sp-a REWORK") && t.out().contains("sp-j1"),
        "{}",
        t.out()
    );
}

#[test_id(tc5n8wr)]
#[test]
fn a_returned_members_note_lists_the_commits_a_refused_move_left_on_the_menders_branch() {
    let t = T::new(LandMode::Queue);
    mended_batch(&t, "sp-a:ta", "DONE");
    mender_returns(&t, &["sp-a"]);
    let rounds = t.s().run.join("rounds");
    fs::create_dir_all(&rounds).unwrap();
    fs::write(rounds.join("spira-1.mender-1-test-a.sh"), "sp-j1\n").unwrap();
    t.git.set("refs/heads/spira/sp-j1", "fixm");
    let commit = |sha: &str, subject: &str| RangeCommit {
        sha: sha.into(),
        parents: vec!["ta".into()],
        subject: subject.into(),
    };
    *t.git.log.borrow_mut() = vec![
        commit("c0ffee1", "sp-a: round spira-1: the fix"),
        commit("c0ffee2", "sp-b: another member's work"),
    ];
    // The member's own branch is unmoved: only the mender's holds anything past the red tip.
    t.git.refs.borrow_mut().remove("refs/heads/spira/sp-a");
    t.forge.status.borrow_mut().push(Some(RED_LINES.into()));
    assert_eq!(t.run(&["verdict", "spira"]), 0, "{}", t.err());
    let note = note_on(&t, "sp-a");
    assert!(
        note.contains("c0ffee1 (spira/sp-j1)") && !note.contains("c0ffee2"),
        "{note}"
    );
}

#[test_id(tlnrw7g)]
#[test]
fn in_a_two_member_batch_the_moved_member_is_retipped_and_the_unmoved_one_is_unbarred() {
    let t = T::new(LandMode::Queue);
    mended_batch(&t, "sp-a:ta sp-b:tb", "DONE");
    t.git.set("refs/heads/spira/sp-a", "fixa");
    t.forge.status.borrow_mut().push(Some(RED_LINES.into()));
    assert_eq!(t.run(&["verdict", "spira"]), 0, "{}", t.err());
    assert!(t.lc.has("submit_only sp-a fixa"));
    assert!(!t.lc.has("submit_only sp-b"));
    assert!(!t
        .lc
        .calls
        .borrow()
        .iter()
        .any(|c| c.contains("batch-ejected-red")));
    assert!(t.out().contains("sp-b requeued at tb"), "{}", t.out());
    let bars = fs::read_to_string(t.qfile("red-tips")).unwrap();
    assert!(
        bars.contains("sp-a ta") && !bars.contains("sp-b") && !bars.contains("fixa"),
        "{bars}"
    );
}

fn returned_red(t: &T, id: &str) -> bool {
    t.lc.calls
        .borrow()
        .iter()
        .any(|c| c.contains(id) && c.contains("batch-ejected-red"))
}

fn note_on(t: &T, id: &str) -> String {
    t.lib
        .calls
        .borrow()
        .iter()
        .filter(|c| c.starts_with(&format!("comment {id}")))
        .cloned()
        .collect()
}

#[test_id(tlgwkku)]
#[test]
fn a_mender_that_returns_nobody_and_moves_nothing_requeues_every_member_with_its_bar_lifted() {
    let t = T::new(LandMode::Queue);
    mended_batch(&t, "sp-a:ta sp-b:tb", "DONE");
    t.forge.status.borrow_mut().push(Some(RED_LINES.into()));
    assert_eq!(t.run(&["verdict", "spira"]), 0, "{}", t.err());
    for id in ["sp-a", "sp-b"] {
        assert!(!returned_red(&t, id), "{id}: {:?}", t.lc.calls.borrow());
        assert!(
            t.out().contains(&format!("{id} requeued at")),
            "{}",
            t.out()
        );
    }
    assert_eq!(fs::read_to_string(t.qfile("red-tips")).unwrap(), "");
    assert!(has_call(&t.forge.calls, "pr-close"));
    assert!(!t.qfile("open").exists());
}

#[test_id(tn8bkib)]
#[test]
fn a_mender_that_moves_nothing_returns_the_member_it_names_and_unbars_the_rest() {
    let t = T::new(LandMode::Queue);
    mended_batch(&t, "sp-a:ta sp-b:tb", "DONE");
    mender_returns(&t, &["sp-b"]);
    t.forge.status.borrow_mut().push(Some(
        "red\nred-suite: test-a.sh\nstep-log: FAILED tests/test_x.py::test_one - boom\n".into(),
    ));
    assert_eq!(t.run(&["verdict", "spira"]), 0, "{}", t.err());
    assert!(returned_red(&t, "sp-b"), "{:?}", t.lc.calls.borrow());
    assert!(!returned_red(&t, "sp-a"), "{:?}", t.lc.calls.borrow());
    let note = note_on(&t, "sp-b");
    assert!(
        note.contains("the mender's diagnosis") && note.contains("test_one - boom"),
        "{note}"
    );
    assert_eq!(note_on(&t, "sp-a"), "");
    let bars = fs::read_to_string(t.qfile("red-tips")).unwrap();
    assert!(!bars.contains("sp-a") && bars.contains("sp-b tb"), "{bars}");
}

#[test_id(t9ua6hu)]
#[test]
fn a_return_refused_while_settling_keeps_the_batch_until_the_next_pass_returns_every_member() {
    let t = T::new(LandMode::Queue);
    mended_batch(&t, "sp-a:ta sp-b:tb", "DONE");
    mender_returns(&t, &["sp-a", "sp-b"]);
    t.lc.event_refused.set(Some("the store is locked"));
    t.forge.status.borrow_mut().push(Some(RED_LINES.into()));
    assert_eq!(t.run(&["verdict", "spira"]), 1, "{}", t.out());
    assert!(t.qfile("open").exists());
    assert!(!has_call(&t.forge.calls, "pr-close") && !t.lc.has("abandon-batch"));
    assert_eq!(note_on(&t, "sp-a"), "");

    t.lc.event_refused.set(None);
    t.forge.status.borrow_mut().push(Some(RED_LINES.into()));
    assert_eq!(t.run(&["verdict", "spira"]), 0, "{}", t.err());
    assert!(!t.qfile("open").exists());
    for id in ["sp-a", "sp-b"] {
        assert!(note_on(&t, id).contains("sp-j1"), "{id}");
        assert!(t.out().contains(&format!("{id} REWORK")), "{}", t.out());
    }
}

#[test_id(tr6y1ds)]
#[test]
fn a_mender_still_open_leaves_the_batch_as_it_is() {
    for state in ["WORKING", "READY", "REWORK"] {
        let t = T::new(LandMode::Queue);
        mended_batch(&t, "sp-a:ta", state);
        t.git.set("refs/heads/spira/sp-a", "fixa");
        t.forge.status.borrow_mut().push(Some(RED_LINES.into()));
        assert_eq!(t.run(&["verdict", "spira"]), 0, "{}", t.err());
        assert!(
            t.out().contains("mender already called (sp-j1)"),
            "{state}: {}",
            t.out()
        );
        assert!(
            !has_call(&t.forge.calls, "pr-close") && !t.lc.has("abandon-batch"),
            "{state}"
        );
        assert!(t.qfile("open").exists(), "{state}");
    }
}

#[test_id(tm3p0xe)]
#[test]
fn the_worktree_of_a_member_the_mender_moved_is_brought_to_the_branch_head() {
    let t = T::new(LandMode::Queue);
    mended_batch(&t, "sp-a:ta", "DONE");
    t.git.set("refs/heads/spira/sp-a", "fixa");
    t.forge.status.borrow_mut().push(Some(RED_LINES.into()));
    assert_eq!(t.run(&["verdict", "spira"]), 0, "{}", t.err());
    assert!(
        t.git
            .calls
            .borrow()
            .iter()
            .any(|c| c == "move-branch sp-a fixa fixa"),
        "{:?}",
        t.git.calls.borrow()
    );
}

#[test_id(tz3v6qa)]
#[test]
fn a_kept_member_worktree_is_named_with_its_condition_and_the_member_is_still_requeued_at_the_head()
{
    let t = T::new(LandMode::Queue);
    mended_batch(&t, "sp-a:ta", "DONE");
    t.git.set("refs/heads/spira/sp-a", "fixa");
    *t.git.move_fail.borrow_mut() =
        Some("held: spira/sp-a is Dirty; not reset to fixa: it has untracked files".into());
    t.forge.status.borrow_mut().push(Some(RED_LINES.into()));
    assert_eq!(t.run(&["verdict", "spira"]), 0, "{}", t.err());
    assert!(
        t.err().contains("sp-a's worktree is not at fixa") && t.err().contains("untracked files"),
        "{}",
        t.err()
    );
    assert!(t.lc.has("submit_only sp-a fixa"));
    assert!(
        t.out().contains("sp-a requeued SUBMITTED at fixa"),
        "{}",
        t.out()
    );
    assert_eq!(
        *t.git.moved_past.borrow(),
        [("sp-a".to_string(), "ta".to_string())],
        "the move is given the tip the batch recorded"
    );
}

#[test_id(tk2h8ye)]
#[test]
fn a_mended_pass_deletes_the_superseded_ref_of_a_terminal_item_and_keeps_a_live_ones() {
    let t = T::new(LandMode::Queue);
    mended_batch(&t, "sp-a:ta", "DONE");
    t.git.set("refs/heads/spira/sp-a", "fixa");
    t.git
        .superseded
        .borrow_mut()
        .extend(["sp-a".to_string(), "sp-z".to_string()]);
    t.lc.bead_rows
        .borrow_mut()
        .insert("sp-z".into(), ("LANDED".into(), "1".into()));
    t.forge.status.borrow_mut().push(Some(RED_LINES.into()));
    assert_eq!(t.run(&["verdict", "spira"]), 0, "{}", t.err());
    assert_eq!(*t.git.superseded.borrow(), ["sp-a"]);
}

#[test_id(tb8c2fn)]
#[test]
fn a_member_spira_lc_refuses_keeps_the_record_so_the_next_pass_settles_it() {
    let t = T::new(LandMode::Queue);
    mended_batch(&t, "sp-a:ta", "DONE");
    t.git.set("refs/heads/spira/sp-a", "fixa");
    t.lc.submit_only_refused.set(true);
    t.forge.status.borrow_mut().push(Some(RED_LINES.into()));
    assert_eq!(t.run(&["verdict", "spira"]), 1);
    assert!(
        t.qfile("open").exists() && t.err().contains("sp-a"),
        "{}",
        t.err()
    );
    t.lc.submit_only_refused.set(false);
    t.forge.status.borrow_mut().push(Some(RED_LINES.into()));
    assert_eq!(t.run(&["verdict", "spira"]), 0, "{}", t.err());
    assert!(t.lc.has("submit_only sp-a fixa") && !t.qfile("open").exists());
}

#[test_id(tg4h7ju)]
#[test]
fn a_mender_whose_row_cannot_be_read_is_not_taken_as_ended() {
    let t = T::new(LandMode::Queue);
    mended_batch(&t, "sp-a:ta", "DONE");
    t.lc.row_fails.set(true);
    t.forge.status.borrow_mut().push(Some(RED_LINES.into()));
    assert_eq!(t.run(&["verdict", "spira"]), 0, "{}", t.err());
    assert!(
        t.out().contains("mender already called (sp-j1)"),
        "{}",
        t.out()
    );
    assert!(!has_call(&t.forge.calls, "pr-close") && t.qfile("open").exists());
}

#[test_id(tk9d5vs)]
#[test]
fn a_hand_cut_batch_whose_mender_ended_is_settled_the_same_way() {
    let t = T::new(LandMode::Queue);
    mended_batch(&t, "sp-a:ta", "DONE");
    t.open_record("pr=12\nhead=h1\nbase=b0\nmembers=sp-a:ta\nowner=operator\nbatch_id=spira-1\nversion=3\nmender=sp-j1\n");
    t.git.set("refs/heads/spira/sp-a", "fixa");
    t.forge.status.borrow_mut().push(Some(RED_LINES.into()));
    assert_eq!(t.run(&["verdict", "spira"]), 0, "{}", t.err());
    assert!(t.lc.has("submit_only sp-a fixa") && !t.qfile("open").exists());
}

// ------------------------------------------------------------ what a GitHub batch's mender is given

// Job logs recorded from two red runs, paths made generic. The pytest log's closing summary
// lines were cut from the record and are written here in pytest's own format.
const PYTEST_LOG: &str = include_str!("logs/gate-pytest.log");
const RUNNER_DEPS_LOG: &str = include_str!("logs/gate-runner-deps.log");

/// The forge holding one failed run of one job, whose log is `log`, or the exit of reading it.
struct RedRun {
    step: &'static str,
    log: Result<&'static str, i32>,
}

impl RedRun {
    fn answer(&self, args: &[&str]) -> forge::ports::GhOut {
        let said = |text: String| forge::ports::GhOut {
            stdout: text.into_bytes(),
            ..Default::default()
        };
        match args {
            ["run", "list", ..] => said(
                r#"[{"databaseId":7,"attempt":1,"status":"completed","conclusion":"failure"}]"#
                    .into(),
            ),
            ["api", url, ..] if url.ends_with("runs/7/jobs") => said(format!(
                r#"{{"jobs":[{{"id":11,"name":"gate","conclusion":"failure","steps":[{{"name":"{}","conclusion":"failure"}}]}}]}}"#,
                self.step
            )),
            ["api", url, ..] if url.ends_with("jobs/11/logs") => match self.log {
                Ok(log) => said(log.into()),
                Err(code) => forge::ports::GhOut {
                    code,
                    ..Default::default()
                },
            },
            _ => said(String::new()),
        }
    }

    /// What the real `check-status` says of the run.
    fn status(&self) -> String {
        forge::cmds::check_status(
            self,
            self,
            Path::new("repo"),
            "Gate",
            "spira/queue/x",
            &forge::finished::Finished::new(),
        )
        .lines
        .join("\n")
            + "\n"
    }
}

impl forge::ports::Gh for RedRun {
    fn call(&self, _: Option<&Path>, args: &[&str]) -> forge::ports::GhOut {
        self.answer(args)
    }
    fn call_merged(
        &self,
        _: Option<&Path>,
        args: &[&str],
        _: Option<&[u8]>,
    ) -> forge::ports::GhOut {
        self.answer(args)
    }
    fn change(&self, _: Option<&Path>, args: &[&str]) -> forge::ports::GhOut {
        self.answer(args)
    }
    fn change_merged(
        &self,
        _: Option<&Path>,
        args: &[&str],
        _: Option<&[u8]>,
    ) -> forge::ports::GhOut {
        self.answer(args)
    }
}

impl forge::ports::Proc for RedRun {
    fn run(&self, _: &str, _: &[&str], _: Option<&[u8]>) -> (i32, Vec<u8>) {
        (1, Vec::new())
    }
}

fn mender_spec(t: &T) -> serde_json::Value {
    let spec = fs::read_dir(t.s().run.join("rounds"))
        .unwrap()
        .map(|e| e.unwrap().path())
        .find(|p| p.to_string_lossy().contains(".spec-"))
        .unwrap_or_else(|| panic!("no mender spec: {} {}", t.out(), t.err()));
    serde_json::from_str(&fs::read_to_string(spec).unwrap()).unwrap()
}

fn holds(text: &str, wanted: &[&str]) {
    for w in wanted {
        assert!(text.contains(w), "{w} missing: {text}");
    }
}

#[test_id(tg7m4ry)]
#[test]
fn the_mender_of_a_red_github_run_is_given_the_failing_test_and_its_output() {
    let t = T::new(LandMode::Queue);
    lc_batch(&t);
    let run = RedRun {
        step: "Run CI",
        log: Ok(PYTEST_LOG),
    };
    pass_with(&t, &run.status());
    let spec = mender_spec(&t);
    let test = "tests/test_box_controls_page.py::test_the_deck_picker_offers_no_boxed_copy";
    assert_eq!(
        spec["github"],
        serde_json::json!({"tests": [test], "sent_back": false})
    );
    holds(
        spec["output"].as_str().unwrap(),
        &[
            "Failed step: gate / Run CI",
            test,
            "tests/test_box_controls_page.py:182",
            "Cannot read properties of undefined (reading 'state')",
        ],
    );
}

#[test_id(th3x9pd)]
#[test]
fn a_failing_step_that_is_not_a_test_is_given_with_its_name_and_output() {
    let t = T::new(LandMode::Queue);
    lc_batch(&t);
    let run = RedRun {
        step: "Install runner dependencies",
        log: Ok(RUNNER_DEPS_LOG),
    };
    // The suite name the forge's annotations give the red.
    pass_with(&t, &format!("{}red-suite: runner-deps\n", run.status()));
    let spec = mender_spec(&t);
    assert_eq!(spec["github"]["tests"], serde_json::json!([]));
    holds(
        spec["output"].as_str().unwrap(),
        &[
            "Failed step: gate / Install runner dependencies",
            "still missing after install: dumpster-kit-materializer 0.2.0",
            "No failing test was named by the run.",
        ],
    );
}

#[test_id(tw5c8ne)]
#[test]
fn a_mender_is_told_the_log_was_unread_and_why() {
    let t = T::new(LandMode::Queue);
    lc_batch(&t);
    let run = RedRun {
        step: "Run CI",
        log: Err(124),
    };
    let status = format!("{}red-suite: unit\n", run.status());
    pass_with(&t, &status);
    past_the_unread_bound(&t);
    pass_with(&t, &status);
    let spec = mender_spec(&t);
    let output = spec["output"].as_str().unwrap();
    holds(
        output,
        &[
            "Failed step: gate / Run CI",
            "The log of this step could not be read: gate / Run CI (gh exit 124)",
        ],
    );
    assert!(!output.contains("left no output"), "{output}");
}

#[test_id(tf4j6rb)]
#[test]
fn the_mender_of_a_member_sent_back_for_a_red_step_is_given_the_step_too() {
    let t = T::new(LandMode::Queue);
    lc_batch(&t);
    t.git.stats.borrow_mut().insert(
        ("b0".into(), "ta".into()),
        vec![("mtg_collector/cli/data_cmd.py".into(), 1, 0)],
    );
    pass_with(
        &t,
        "red\nfailed-step: gate / Lint\nstep-log: mtg_collector/cli/data_cmd.py:3:1: I001 unsorted\nstep-log: Found 1 error.\n",
    );
    let spec = mender_spec(&t);
    assert_eq!(spec["github"]["sent_back"], true);
    holds(
        spec["output"].as_str().unwrap(),
        &["Failed step: gate / Lint", "Found 1 error.", "Member sp-a"],
    );
}

#[test_id(tk2v9sd)]
#[test]
fn the_mender_of_a_one_member_setup_red_is_given_the_step_and_its_output() {
    let t = T::new(LandMode::Queue);
    t.open_record("pr=12\nhead=h1\nbase=b0\nmembers=sp-a:ta\nopened=500\nbranch=spira/queue/x\nowner=batcher\nbatch_id=spira-1\nversion=3\n");
    t.git.set("refs/remotes/origin/main", "b0");
    refused_setup_red(&t);
    assert_eq!(t.run(&["verdict", "spira"]), 0, "{}", t.err());
    let spec = mender_spec(&t);
    assert_eq!(spec["suite"], "gate-run-bash-tests-x-sh");
    holds(
        spec["output"].as_str().unwrap(),
        &["Failed step: gate / Run bash tests/x.sh", "boom"],
    );
}

#[test_id(tm6h4xb)]
#[test]
fn every_failed_step_keeps_its_name_and_last_words_however_long_the_output() {
    let t = T::new(LandMode::Queue);
    lc_batch(&t);
    let mut red = String::from("red\nred-suite: unit\n");
    for step in ["one", "two"] {
        red.push_str(&format!("failed-step: gate / {step}\n"));
        red.push_str(&format!("step-log: the real error of {step}\n"));
        for n in 0..300 {
            red.push_str(&format!("fail-evidence: assert {n} {}\n", "x".repeat(200)));
        }
    }
    // A repo-config refusal quoted by the run is not this box's, and still gets a mender.
    red.push_str("fail-evidence: assert 'declares no ci_entry' in said\n");
    red.push_str("fail-evidence: FAILED tests/test_a.py::test_x[a-long-parameter] - boom\n");
    pass_with(&t, &red);
    let spec = mender_spec(&t);
    assert_eq!(
        spec["github"]["tests"],
        serde_json::json!(["tests/test_a.py::test_x[a-long-parameter]"])
    );
    let output = spec["output"].as_str().unwrap();
    holds(
        output,
        &[
            "Failed step: gate / one",
            "Failed step: gate / two",
            "the real error of one",
            "the real error of two",
            "declares no ci_entry",
        ],
    );
    assert!(output.len() < 50_000, "{}", output.len());
}

// ------------------------------------------------------------ plain cargo test reds

/// Records a `.rs` file at `head` in `FakeGit` and indexes every `fn <name>` it defines.
fn put_rs(t: &T, head: &str, path: &str, content: &str) {
    t.git
        .files
        .borrow_mut()
        .insert(format!("{head}:{path}"), content.into());
    for line in content.lines() {
        if let Some((_, after)) = line.split_once("fn ") {
            let name: String = after
                .trim_start()
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
                .collect();
            if !name.is_empty() {
                t.git
                    .greps
                    .borrow_mut()
                    .entry(format!("{head}:fn {name}"))
                    .or_default()
                    .push(path.into());
            }
        }
    }
}

fn put_manifest(t: &T, head: &str, path: &str, pkg: &str) {
    t.git.files.borrow_mut().insert(
        format!("{head}:{path}"),
        format!("[package]\nname = \"{pkg}\"\n"),
    );
}

// Constructed in cargo's output format from the failure lines quoted in the request (the live
// CI log was unreadable here).
const CARGO_HELPER_PANIC_RED: &str = concat!(
    "red\n",
    "failed-step: gate / Test\n",
    "run-url: http://r/77\n",
    "run-id: 77\n",
    "step-log:      Running crates/play/tests/page.rs (target/debug/deps/page-0123456789abcdef)\n",
    "step-log: running 2 tests\n",
    "step-log: test other_ok ... ok\n",
    "step-log: test draft_page::a_pick2_draft_queues_boosters_peeks_both_faces_and_finishes_open ... FAILED\n",
    "step-log: failures:\n",
    "step-log: ---- draft_page::a_pick2_draft_queues_boosters_peeks_both_faces_and_finishes_open stdout ----\n",
    "step-log: thread 'draft_page::a_pick2_draft_...' (21108) panicked at crates/play/tests/page.rs:188:9:\n",
    "step-log: assertion failed: until() timed out after 3 errors\n",
    "step-log: failures:\n",
    "step-log:     draft_page::a_pick2_draft_queues_boosters_peeks_both_faces_and_finishes_open\n",
    "step-log: test result: FAILED. 1 passed; 1 failed; 0 ignored; 0 measured; 0 filtered out; finished in 5.00s\n",
    "step-log: error: test failed, to rerun pass `-p play --test page`\n",
);

fn cargo_play_world(members: &str) -> T {
    let t = T::new(LandMode::Queue);
    t.open_record(&format!(
        "pr=12\nhead=h1\nbase=b0\nmembers={members}\nopened=500\nbranch=spira/queue/x\nowner=batcher\nbatch_id=spira-1\nversion=3\n"
    ));
    t.git.set("refs/remotes/origin/main", "b0");
    *t.forge.run.borrow_mut() = Some("77".into());
    put_manifest(&t, "h1", "crates/play/Cargo.toml", "play");
    put_rs(
        &t,
        "h1",
        "crates/play/tests/page.rs",
        "mod draft_page;\nfn until() {}\n",
    );
    put_rs(
        &t,
        "h1",
        "crates/play/tests/draft_page/mod.rs",
        "#[test]\nfn a_pick2_draft_queues_boosters_peeks_both_faces_and_finishes_open() {}\n",
    );
    t
}

#[test_id(t709mlj)]
#[test]
fn a_cargo_test_panic_in_a_shared_helper_never_sends_back_the_member_that_changed_the_helper() {
    let t = cargo_play_world("sp-a:ta sp-b:tb");
    // sp-a changed the shared helper file named in the panic; sp-b owns the failing test's file.
    t.git
        .stat("b0", "ta", &[("crates/play/tests/page.rs", 5, 1)]);
    t.git.stat(
        "b0",
        "tb",
        &[("crates/play/tests/draft_page/mod.rs", 40, 0)],
    );

    assert_eq!(pass_on(&t, CARGO_HELPER_PANIC_RED), 0, "{}", t.err());
    assert_eq!(count(&t.forge.calls, "workflow-rerun 77 --flip"), 1);
    assert!(!t.lc.has("eject-member"), "{:?}", t.lc.calls.borrow());
    assert!(
        record(&t).contains(
            "flip_tests=play::page draft_page::a_pick2_draft_queues_boosters_peeks_both_faces_and_finishes_open\n"
        ),
        "{}",
        record(&t)
    );

    assert_eq!(pass_on(&t, CARGO_HELPER_PANIC_RED), 0, "{}", t.err());
    assert_eq!(count(&t.forge.calls, "workflow-rerun"), 1);
    assert!(
        !t.lc.has("eject-member spira-1 sp-a"),
        "sp-a only changed the panic helper: {:?}",
        t.lc.calls.borrow()
    );
    assert!(
        t.lc.has("eject-member spira-1 sp-b"),
        "{:?} / {}",
        t.lc.calls.borrow(),
        t.out()
    );
    assert_eq!(
        fs::read_to_string(t.qfile("red-tips")).unwrap(),
        "sp-b tb\n"
    );
    let comment = note_on(&t, "sp-b");
    holds(
        &comment,
        &[
            "Ejected from batch PR 12",
            "test draft_page::a_pick2_draft_queues_boosters_peeks_both_faces_and_finishes_open ... FAILED",
            "---- draft_page::a_pick2_draft_queues_boosters_peeks_both_faces_and_finishes_open stdout ----",
            "panicked at crates/play/tests/page.rs:188:9:",
        ],
    );
}

#[test_id(tpffc1p)]
#[test]
fn a_single_failing_cargo_test_is_rerun_once_and_lands_with_a_flip_bead_when_green() {
    for members in ["sp-a:ta", "sp-a:ta sp-b:tb"] {
        let t = cargo_play_world(members);
        t.git
            .stat("b0", "ta", &[("crates/play/tests/page.rs", 2, 0)]);
        assert_eq!(
            pass_on(&t, CARGO_HELPER_PANIC_RED),
            0,
            "{members}: {}",
            t.err()
        );
        assert_eq!(
            count(&t.forge.calls, "workflow-rerun 77 --flip"),
            1,
            "{members}"
        );
        assert!(
            !t.lc.has("eject-member"),
            "{members}: {:?}",
            t.lc.calls.borrow()
        );
        assert_eq!(
            pass_on(&t, "green\nhead-sha: h1\nrun-url: http://r/77/2\n"),
            0,
            "{members}: {}",
            t.err()
        );
        let filed: Vec<String> = t
            .lib
            .calls
            .borrow()
            .iter()
            .filter(|c| c.starts_with("file_flip_fix"))
            .cloned()
            .collect();
        assert_eq!(filed.len(), 1, "{members}: {filed:?}");
        assert!(
            filed[0].contains(
                "play::page draft_page::a_pick2_draft_queues_boosters_peeks_both_faces_and_finishes_open flipped"
            ),
            "{members}: {}",
            filed[0]
        );
        assert!(t.lib.has("push origin h1:main"), "{members}: {}", t.out());
    }
}

#[test_id(tykgra0)]
#[test]
fn a_cargo_test_red_twice_with_no_member_holding_its_defining_file_goes_to_the_mender() {
    let t = cargo_play_world("sp-a:ta sp-b:tb");
    t.git
        .stat("b0", "ta", &[("crates/play/tests/page.rs", 5, 1)]);
    t.git.stat("b0", "tb", &[("crates/play/src/lib.rs", 3, 0)]);
    assert_eq!(pass_on(&t, CARGO_HELPER_PANIC_RED), 0, "{}", t.err());
    assert_eq!(pass_on(&t, CARGO_HELPER_PANIC_RED), 0, "{}", t.err());
    assert!(!t.lc.has("eject-member"), "{:?}", t.lc.calls.borrow());
    assert_eq!(red_forge_creates(&t).len(), 1, "{}", t.out());
    let spec = mender_spec(&t);
    assert_eq!(spec["suite"], "play::page");
    assert_eq!(
        spec["github"]["tests"],
        serde_json::json!([
            "play::page draft_page::a_pick2_draft_queues_boosters_peeks_both_faces_and_finishes_open"
        ])
    );
}

#[test_id(t2bnv3k)]
#[test]
fn a_cargo_test_whose_defining_file_is_ambiguous_sends_nobody_back_until_the_binary_names_it() {
    let setup = |red: &str| {
        let t = T::new(LandMode::Queue);
        lc_batch(&t);
        *t.forge.run.borrow_mut() = Some("77".into());
        *t.forge.rerun_decided.borrow_mut() = Some("run 77 is at attempt 2".into());
        put_manifest(&t, "h1", "crates/play/Cargo.toml", "play");
        put_rs(
            &t,
            "h1",
            "crates/play/tests/one.rs",
            "#[test]\nfn smoke() {}\n",
        );
        put_rs(
            &t,
            "h1",
            "crates/play/tests/two.rs",
            "#[test]\nfn smoke() {}\n",
        );
        t.git
            .stat("b0", "ta", &[("crates/play/tests/one.rs", 5, 0)]);
        t.git.stat("b0", "tb", &[("crates/play/src/lib.rs", 1, 0)]);
        assert_eq!(pass_on(&t, red), 0, "{}", t.err());
        t
    };

    let ambiguous =
        "red\nfailed-step: gate / Test\nstep-log: test smoke ... FAILED\nstep-log: test result: FAILED. 0 passed; 1 failed; 0 ignored\n";
    let t = setup(ambiguous);
    assert!(!t.lc.has("eject-member"), "{:?}", t.lc.calls.borrow());
    assert_eq!(red_forge_creates(&t).len(), 1, "{}", t.out());

    let disambiguated =
        format!("{ambiguous}step-log: error: test failed, to rerun pass `-p play --test one`\n");
    let t = setup(&disambiguated);
    assert!(
        t.lc.has("eject-member spira-1 sp-a") && !t.lc.has("eject-member spira-1 sp-b"),
        "{:?}",
        t.lc.calls.borrow()
    );
}

#[test_id(t0uerzq)]
#[test]
fn a_unit_cargo_test_with_nested_modules_is_attributed_to_the_member_changing_its_file() {
    let t = T::new(LandMode::Queue);
    lc_batch(&t);
    *t.forge.run.borrow_mut() = Some("77".into());
    *t.forge.rerun_decided.borrow_mut() = Some("run 77 is at attempt 2".into());
    put_manifest(&t, "h1", "crates/play/Cargo.toml", "play");
    put_rs(
        &t,
        "h1",
        "crates/play/src/ops/verdict.rs",
        "#[cfg(test)]\nmod tests {\n    #[test]\n    fn a_check() {}\n}\n",
    );
    t.git.stat("b0", "ta", &[("crates/play/src/lib.rs", 4, 0)]);
    t.git
        .stat("b0", "tb", &[("crates/play/src/ops/verdict.rs", 10, 2)]);
    let red = concat!(
        "red\nfailed-step: gate / Test\n",
        "step-log: test ops::verdict::tests::a_check ... FAILED\n",
        "step-log: ---- ops::verdict::tests::a_check stdout ----\n",
        "step-log: thread 'ops::verdict::tests::a_check' panicked at crates/play/src/lib.rs:42:5:\n",
        "step-log: assertion `left == right` failed\n",
        "step-log: test result: FAILED. 9 passed; 1 failed; 0 ignored\n",
        "step-log: error: test failed, to rerun pass `-p play --lib`\n",
    );
    assert_eq!(pass_on(&t, red), 0, "{}", t.err());
    assert!(
        !t.lc.has("eject-member spira-1 sp-a") && t.lc.has("eject-member spira-1 sp-b"),
        "{:?}",
        t.lc.calls.borrow()
    );
    assert!(note_on(&t, "sp-b").contains("ops::verdict::tests::a_check"));
}

#[test_id(tftssnc)]
#[test]
fn several_failing_cargo_tests_are_rerun_together_up_to_the_cap_and_judged_at_once_above_it() {
    let two_red = concat!(
        "red\nfailed-step: gate / Test\nrun-url: http://r/77\n",
        "step-log: test draft_page::one ... FAILED\n",
        "step-log: test draft_page::two ... FAILED\n",
        "step-log: ---- draft_page::one stdout ----\n",
        "step-log: boom-one\n",
        "step-log: ---- draft_page::two stdout ----\n",
        "step-log: boom-two\n",
        "step-log: failures:\n",
        "step-log:     draft_page::one\n",
        "step-log:     draft_page::two\n",
        "step-log: test result: FAILED. 10 passed; 2 failed; 0 ignored\n",
        "step-log: error: test failed, to rerun pass `-p play --test page`\n",
    );

    // Green on rerun: both flip beads filed, batch lands.
    let t = cargo_play_world("sp-a:ta sp-b:tb");
    assert_eq!(pass_on(&t, two_red), 0, "{}", t.err());
    assert_eq!(count(&t.forge.calls, "workflow-rerun 77 --flip"), 1);
    assert!(
        record(&t).contains("flip_tests=play::page draft_page::one,play::page draft_page::two\n"),
        "{}",
        record(&t)
    );
    assert_eq!(
        pass_on(&t, "green\nhead-sha: h1\nrun-url: http://r/77/2\n"),
        0,
        "{}",
        t.err()
    );
    assert_eq!(count(&t.lib.calls, "file_flip_fix"), 2);
    assert!(t.lib.has("push origin h1:main"));

    // Red twice: each member gets only its own test's lines.
    let t = cargo_play_world("sp-a:ta sp-b:tb");
    // Unrelated nested file of the same leaf name does not collide under `--test page`.
    put_rs(
        &t,
        "h1",
        "crates/play/tests/draft_page/one.rs",
        "#[test]\nfn one() {}\n",
    );
    let split_red = concat!(
        "red\nfailed-step: gate / Test\n",
        "step-log: test one::one ... FAILED\n",
        "step-log: test two::two ... FAILED\n",
        "step-log: ---- one::one stdout ----\n",
        "step-log: boom-one\n",
        "step-log: ---- two::two stdout ----\n",
        "step-log: boom-two\n",
        "step-log: test result: FAILED. 10 passed; 2 failed; 0 ignored\n",
        "step-log: error: test failed, to rerun pass `-p play --test page`\n",
    );
    put_rs(
        &t,
        "h1",
        "crates/play/tests/one.rs",
        "#[test]\nfn one() {}\n",
    );
    put_rs(
        &t,
        "h1",
        "crates/play/tests/two.rs",
        "#[test]\nfn two() {}\n",
    );
    t.git
        .stat("b0", "ta", &[("crates/play/tests/one.rs", 5, 0)]);
    t.git
        .stat("b0", "tb", &[("crates/play/tests/two.rs", 5, 0)]);
    assert_eq!(pass_on(&t, split_red), 0, "{}", t.err());
    assert_eq!(pass_on(&t, split_red), 0, "{}", t.err());
    let eject_note = |id: &str| -> String {
        t.lib
            .calls
            .borrow()
            .iter()
            .find(|c| c.starts_with(&format!("comment {id} Ejected")))
            .cloned()
            .unwrap_or_else(|| panic!("no eject comment for {id}: {:?}", t.lib.calls.borrow()))
    };
    let na = eject_note("sp-a");
    let nb = eject_note("sp-b");
    assert!(na.contains("boom-one") && !na.contains("boom-two"), "{na}");
    assert!(nb.contains("boom-two") && !nb.contains("boom-one"), "{nb}");

    // Above the flip cap (4 named tests) or summary counting more than named: judged at once.
    let four_red = concat!(
        "red\nfailed-step: gate / Test\n",
        "step-log: test a::t0 ... FAILED\n",
        "step-log: test a::t1 ... FAILED\n",
        "step-log: test a::t2 ... FAILED\n",
        "step-log: test a::t3 ... FAILED\n",
        "step-log: test result: FAILED. 0 passed; 4 failed; 0 ignored\n",
        "step-log: error: test failed, to rerun pass `-p play --test page`\n",
    );
    let truncated_red = concat!(
        "red\nfailed-step: gate / Test\n",
        "step-log: test a::t0 ... FAILED\n",
        "step-log: test result: FAILED. 0 passed; 5 failed; 0 ignored\n",
        "step-log: error: test failed, to rerun pass `-p play --test page`\n",
    );
    for red in [four_red, truncated_red] {
        let t = cargo_play_world("sp-a:ta sp-b:tb");
        assert_eq!(pass_on(&t, red), 0, "{red}: {}", t.err());
        assert_eq!(count(&t.forge.calls, "workflow-rerun"), 0, "{red}");
        assert_eq!(red_forge_creates(&t).len(), 1, "{red}");
    }
}

#[test_id(t9emj3r)]
#[test]
fn a_dying_cargo_test_binary_with_no_failure_list_goes_to_the_mender_without_rerun_or_blame() {
    let crash = concat!(
        "red\nfailed-step: gate / Test\nrun-url: http://r/77\n",
        "step-log:      Running crates/play/tests/page.rs (target/debug/deps/page-0123456789abcdef)\n",
        "step-log: running 4 tests\n",
        "step-log: thread 'draft_page::boom' panicked at crates/play/tests/page.rs:188:9:\n",
        "step-log: fatal runtime error: stack overflow\n",
        "step-log: error: test failed, to rerun pass `-p play --test page`\n",
        "step-log: Caused by:\n",
        "step-log:   process didn't exit successfully: `target/debug/deps/page-0123456789abcdef` (signal: 6, SIGABRT: process abort signal)\n",
    );
    for members in ["sp-a:ta sp-b:tb", "sp-a:ta"] {
        let t = cargo_play_world(members);
        t.git
            .stat("b0", "ta", &[("crates/play/tests/page.rs", 5, 1)]);
        assert_eq!(pass_on(&t, crash), 0, "{members}: {}", t.err());
        assert_eq!(count(&t.forge.calls, "workflow-rerun"), 0, "{members}");
        assert!(
            !t.lc.has("eject-member"),
            "{members}: {:?}",
            t.lc.calls.borrow()
        );
        assert_eq!(red_forge_creates(&t).len(), 1, "{members}: {}", t.out());
        let spec = mender_spec(&t);
        assert_eq!(spec["suite"], "play::page", "{members}");
        assert_eq!(spec["github"]["tests"], serde_json::json!([]), "{members}");
    }
}

#[test_id(ta6kps2)]
#[test]
fn a_cargo_compile_clippy_or_format_finding_still_ejects_the_member_whose_file_it_names() {
    let cases = [
        (
            "compile",
            concat!(
                "red\nfailed-step: gate / Test\n",
                "step-log: error[E0308]: mismatched types\n",
                "step-log:   --> crates/play/src/lib.rs:42:5\n",
                "step-log: error: could not compile `play` (test \"page\") due to 1 previous error\n",
            ),
        ),
        (
            "clippy",
            concat!(
                "red\nfailed-step: gate / Clippy\n",
                "step-log: error: unneeded `return` statement\n",
                "step-log:   --> crates/play/src/lib.rs:17:5\n",
                "step-log: error: could not compile `play` (lib) due to 1 previous error\n",
            ),
        ),
        (
            "fmt",
            concat!(
                "red\nfailed-step: gate / Format\n",
                "step-log: Diff in crates/play/src/lib.rs:17:\n",
            ),
        ),
    ];
    for (kind, red) in cases {
        let t = cargo_play_world("sp-a:ta sp-b:tb");
        t.git.stat("b0", "ta", &[("crates/play/src/lib.rs", 3, 1)]);
        t.git
            .stat("b0", "tb", &[("crates/play/src/other.rs", 3, 1)]);
        assert_eq!(pass_on(&t, red), 0, "{kind}: {}", t.err());
        assert_eq!(count(&t.forge.calls, "workflow-rerun"), 0, "{kind}");
        assert!(
            t.lc.has("eject-member spira-1 sp-a") && !t.lc.has("eject-member spira-1 sp-b"),
            "{kind}: {:?}",
            t.lc.calls.borrow()
        );
    }
}
