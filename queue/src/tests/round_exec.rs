//! A pass sent to a repository's named round executor, through `queue round certify`: its
//! identifier and inputs are on the round's record before it is sent, and a certify that finds
//! the pass again takes it up instead of judging it left open.

use super::round::{batch_of, declare_own_testenv, events_of, kv_of, round_world};
use super::round_policy::{
    certificate, digest_of, open, policy_world, register, register_pinned, Doc,
};
use super::*;

fn executor_world() -> (T, String) {
    let t = round_world();
    *t.scripts.executor.borrow_mut() = Some(ExecutorContext {
        driver: "release=1;contract=c1".into(),
        policy: "none".into(),
        network: "default".into(),
        fixture_security: "[\"builtin\"]".into(),
        executor: "exec/one".into(),
    });
    *t.lc.batch_view.borrow_mut() = Some(("OPEN".into(), 0, 0, String::new()));
    *t.scripts.round_vm_results.borrow_mut() = vec![("test-a.sh".into(), "ok".into())];
    assert_eq!(
        t.run(&["round", "open", "--members", "sp-a:ta"]),
        0,
        "{}",
        t.err()
    );
    let batch = batch_of(&t);
    (t, batch)
}

fn left_open(t: &T) {
    *t.lc.batch_view.borrow_mut() = Some(("CI_RUNNING".into(), 1, 1, "suites".into()));
    t.scripts.pass_alive.set(false);
}

fn passes_named(t: &T) -> Vec<String> {
    t.scripts
        .calls
        .borrow()
        .iter()
        .filter(|c| {
            c.starts_with("round-vm ")
                || c.starts_with("repo-round-vm ")
                || c.starts_with("policy-round-vm ")
        })
        .filter_map(|c| c.split(" pass=").nth(1).map(str::to_string))
        .collect()
}

#[test_id(tkehy1m)]
#[test]
fn the_pass_and_its_inputs_are_on_the_round_record_before_the_executor_is_asked() {
    let (t, batch) = executor_world();
    let seen = std::rc::Rc::new(std::cell::RefCell::new(String::new()));
    let (record, at) = (t.qfile("round"), seen.clone());
    *t.scripts.during_vm.borrow_mut() = Some(Box::new(move || {
        *at.borrow_mut() = fs::read_to_string(&record).unwrap_or_default();
    }));
    assert_eq!(t.run(&["round", "certify", &batch]), 0, "{}", t.err());
    let seen = seen.borrow();
    for want in [
        format!("exec-pass={batch}.p1"),
        "exec-in.head=".to_string(),
        "exec-in.base=".to_string(),
        "exec-in.member.sp-a=ta".to_string(),
        "exec-in.driver=release=1;contract=c1".to_string(),
    ] {
        assert!(seen.contains(&want), "{want}: {seen}");
    }
    assert_eq!(passes_named(&t), [format!("{batch}.p1")]);
}

#[test_id(tj26ub1)]
#[test]
fn a_repository_with_no_executor_is_sent_no_pass_identifier_and_records_none() {
    let (t, batch) = executor_world();
    *t.scripts.executor.borrow_mut() = None;
    assert_eq!(t.run(&["round", "certify", &batch]), 0, "{}", t.err());
    assert!(passes_named(&t).is_empty());
    assert!(!kv_of(&t, "round").keys().any(|k| k.starts_with("exec-")));
}

#[test_id(t2nfadl)]
#[test]
fn an_unreachable_executor_is_no_verdict_charges_nobody_and_the_next_certify_asks_for_the_same_pass(
) {
    let (t, batch) = executor_world();
    t.scripts.executor_down.set(true);
    let rc = t.run(&["round", "certify", &batch]);
    assert_eq!(rc, crate::ops::round::FAULT, "{}", t.err());
    assert!(
        !events_of(&t, &batch)
            .iter()
            .any(|e| e.contains("PassIncomplete") || e.contains("Verdict")),
        "{:?}",
        events_of(&t, &batch)
    );
    assert!(t.scripts.ended_passes.borrow().is_empty());
    t.scripts.executor_down.set(false);
    left_open(&t);
    let started = events_of(&t, &batch).len();
    assert_eq!(t.run(&["round", "certify", &batch]), 0, "{}", t.err());
    assert_eq!(
        passes_named(&t),
        vec![format!("{batch}.p1"), format!("{batch}.p1")]
    );
    let after = &events_of(&t, &batch)[started..];
    assert!(
        !after
            .iter()
            .any(|e| e.contains("PassIncomplete") || e.contains("PassStarted")),
        "recovery records no incomplete pass and no new pass start: {after:?}"
    );
}

#[test_id(tuumm7c)]
#[test]
fn a_changed_test_policy_keeps_the_earlier_pass_on_the_record_and_runs_a_new_one() {
    let (t, batch) = executor_world();
    t.scripts.executor_down.set(true);
    t.run(&["round", "certify", &batch]);
    t.scripts.executor_down.set(false);
    left_open(&t);
    assert_eq!(
        t.run(&["round", "certify", &batch, "--place", "host"]),
        0,
        "{}",
        t.err()
    );
    assert_eq!(
        passes_named(&t),
        [format!("{batch}.p1"), format!("{batch}.p2")]
    );
    let out = t.out();
    assert!(
        out.contains("host-only (false then, true now)")
            && out.contains("its evidence is refused for this state"),
        "{out}"
    );
    let rec = kv_of(&t, "round");
    assert_eq!(rec.get("exec-pass"), Some(&format!("{batch}.p2")));
    assert_eq!(
        rec.get(&format!("exec-prior.{batch}.p1.host-only")),
        Some(&"false".to_string())
    );
    assert_eq!(
        *t.scripts.ended_passes.borrow(),
        [format!("{batch}.p1 stop"), format!("{batch}.p2 ack")]
    );
}

#[test_id(t0mzo41)]
#[test]
fn a_changed_driver_contract_names_the_driver_and_runs_a_new_pass() {
    let (t, batch) = executor_world();
    t.scripts.executor_down.set(true);
    t.run(&["round", "certify", &batch]);
    t.scripts.executor_down.set(false);
    left_open(&t);
    *t.scripts.executor.borrow_mut() = Some(ExecutorContext {
        driver: "release=1;contract=c2".into(),
        policy: "none".into(),
        network: "default".into(),
        fixture_security: "[\"builtin\"]".into(),
        executor: "exec/one".into(),
    });
    assert_eq!(t.run(&["round", "certify", &batch]), 0, "{}", t.err());
    assert!(
        t.out().contains("driver (release=1;contract=c1 then"),
        "{}",
        t.out()
    );
    assert_eq!(passes_named(&t).len(), 2);
}

#[test_id(tanptoz)]
#[test]
fn a_judged_pass_is_acknowledged_after_its_verdict_and_an_open_one_is_not() {
    let (t, batch) = executor_world();
    assert_eq!(t.run(&["round", "certify", &batch]), 0, "{}", t.err());
    assert_eq!(
        *t.scripts.ended_passes.borrow(),
        [format!("{batch}.p1 ack")]
    );
    assert_eq!(
        kv_of(&t, "round").get("exec-state").map(String::as_str),
        Some("acked")
    );
    let (t, batch) = executor_world();
    t.scripts.executor_down.set(true);
    t.run(&["round", "certify", &batch]);
    assert!(t.scripts.ended_passes.borrow().is_empty());
}

#[test_id(t7jvmxz)]
#[test]
fn abandoning_a_round_stops_the_pass_it_has_on_the_executor() {
    let (t, batch) = executor_world();
    t.scripts.executor_down.set(true);
    t.run(&["round", "certify", &batch]);
    assert_eq!(
        t.run(&["round", "abandon", &batch, "--reason", "no longer wanted"]),
        0,
        "{}",
        t.err()
    );
    assert_eq!(
        *t.scripts.ended_passes.borrow(),
        [format!("{batch}.p1 stop")]
    );
}

fn snapshot(at: u64, rows: &[&str]) -> String {
    let mut s = format!("# test-registry deny-list at={at} rows={}\n", rows.len());
    for r in rows {
        s.push_str(r);
        s.push('\n');
    }
    s
}

fn serve_snapshot(t: &T, text: String) {
    *t.scripts.deny_list.borrow_mut() = Some(Ok(text));
}

/// A round with an executor and a CI entry whose first certify lost the executor's reply.
fn ci_round_left_open(rows: &[&str], with_ci: bool) -> (T, String) {
    let (t, batch) = executor_world();
    if with_ci {
        declare_own_testenv(&t);
    }
    serve_snapshot(&t, snapshot(t.clock.now(), rows));
    t.scripts.executor_down.set(true);
    t.run(&["round", "certify", &batch]);
    t.scripts.executor_down.set(false);
    left_open(&t);
    (t, batch)
}

fn assert_same_pass_recovered(t: &T, batch: &str, started: usize) {
    assert_eq!(
        passes_named(t),
        [format!("{batch}.p1"), format!("{batch}.p1")]
    );
    assert_eq!(
        kv_of(t, "round").get("exec-pass"),
        Some(&format!("{batch}.p1"))
    );
    let after = &events_of(t, batch)[started..];
    assert!(
        !after
            .iter()
            .any(|e| e.contains("PassIncomplete") || e.contains("PassStarted")),
        "{after:?}"
    );
    assert!(!t.out().contains("deny-list ("), "{}", t.out());
    assert_eq!(
        *t.scripts.ended_passes.borrow(),
        [format!("{batch}.p1 ack")]
    );
}

fn recertify_later(t: &T, batch: &str, rows: &[&str]) -> usize {
    t.clock.now.set(t.clock.now() + 5000);
    serve_snapshot(t, snapshot(t.clock.now(), rows));
    let started = events_of(t, batch).len();
    assert_eq!(t.run(&["round", "certify", batch]), 0, "{}", t.err());
    started
}

#[test_id(tclm001)]
#[test]
fn an_empty_deny_list_taken_later_leaves_a_ci_entry_pass_recoverable() {
    let (t, batch) = ci_round_left_open(&[], true);
    let started = recertify_later(&t, &batch, &[]);
    assert_same_pass_recovered(&t, &batch, started);
}

#[test_id(tclm002)]
#[test]
fn unchanged_deny_rows_taken_later_leave_a_ci_entry_pass_recoverable() {
    let rows = ["deny\ttest-a\tsp-z\t99999", "flaky\ttest-b\tsp-y\t88888"];
    let (t, batch) = ci_round_left_open(&rows, true);
    let started = recertify_later(&t, &batch, &rows);
    assert_same_pass_recovered(&t, &batch, started);
}

/// Guard: the kept snapshot of a round with no CI entry was already recovered on main.
#[test_id(tclm003)]
#[test]
fn a_kept_snapshot_with_the_clock_advanced_leaves_the_pass_recoverable() {
    let (t, batch) = ci_round_left_open(&[], false);
    let started = recertify_later(&t, &batch, &[]);
    assert_same_pass_recovered(&t, &batch, started);
}

#[test_id(t8z38mb)]
#[test]
fn a_profiled_pass_whose_start_reply_was_lost_is_recovered_as_the_same_pass() {
    let (t, doc) = policy_world();
    register_pinned(&t, &doc, true);
    *t.scripts.executor.borrow_mut() = Some(ExecutorContext {
        driver: "release=1;contract=c1".into(),
        policy: "none".into(),
        network: "default".into(),
        fixture_security: "[\"builtin\"]".into(),
        executor: "exec/one".into(),
    });
    *t.lc.batch_view.borrow_mut() = Some(("OPEN".into(), 0, 0, String::new()));
    let batch = open(&t, "sp-a:ta,sp-b:tb");
    t.scripts.executor_down.set(true);
    t.run(&["round", "certify", &batch]);
    t.scripts.executor_down.set(false);
    left_open(&t);
    let started = events_of(&t, &batch).len();
    assert_eq!(t.run(&["round", "certify", &batch]), 0, "{}", t.err());
    assert_same_pass_recovered(&t, &batch, started);
}

fn assert_new_pass_for_changed_rows(first: &[&str], later: &[&str]) {
    let (t, batch) = ci_round_left_open(first, true);
    recertify_later(&t, &batch, later);
    assert_eq!(
        passes_named(&t),
        [format!("{batch}.p1"), format!("{batch}.p2")]
    );
    let out = t.out();
    assert!(
        out.contains("deny-list (") && out.contains("its evidence is refused for this state"),
        "{out}"
    );
    assert_eq!(
        kv_of(&t, "round").get("exec-pass"),
        Some(&format!("{batch}.p2"))
    );
    assert_eq!(
        *t.scripts.ended_passes.borrow(),
        [format!("{batch}.p1 stop"), format!("{batch}.p2 ack")]
    );
}

#[test_id(tclm004)]
#[test]
fn an_added_deny_row_gives_a_new_pass() {
    assert_new_pass_for_changed_rows(&[], &["deny\ttest-a\tsp-z\t99999"]);
}

#[test_id(tclm005)]
#[test]
fn a_changed_deny_row_state_bead_or_until_gives_a_new_pass() {
    let row = "deny\ttest-a\tsp-z\t99999";
    for changed in [
        "flaky\ttest-a\tsp-z\t99999",
        "deny\ttest-a\tsp-q\t99999",
        "deny\ttest-a\tsp-z\t77777",
    ] {
        assert_new_pass_for_changed_rows(&[row], &[changed]);
    }
}

#[test_id(tclm006)]
#[test]
fn a_deny_row_whose_until_has_passed_gives_a_new_pass() {
    assert_new_pass_for_changed_rows(&["deny\ttest-a\tsp-z\t1500"], &[]);
}

/// A repository with registered round checks (one fixture) and a round executor.
fn policy_executor_world() -> (T, Doc, String) {
    let (t, doc) = policy_world();
    *t.scripts.executor.borrow_mut() = Some(ExecutorContext {
        driver: "release=1;contract=c1".into(),
        policy: "none".into(),
        network: "default".into(),
        fixture_security: "[\"builtin\"]".into(),
        executor: "exec/one".into(),
    });
    *t.lc.batch_view.borrow_mut() = Some(("OPEN".into(), 0, 0, String::new()));
    let batch = open(&t, "sp-a:ta,sp-b:tb");
    (t, doc, batch)
}

fn round_checks_identity(doc: &Doc) -> String {
    spira_config::check_policy::read_in(&doc.toml, "spira")
        .unwrap()
        .unwrap()
        .round_identity()
}

/// Whether the round's certificate was already written when the executor was told to release the pass.
fn certified_at_ack(t: &T) -> std::rc::Rc<std::cell::Cell<Option<bool>>> {
    let seen = std::rc::Rc::new(std::cell::Cell::new(None));
    let (cert, at) = (
        gate::cert::path(&t.s().run.join("verdicts"), "spira", super::round::T_ROUND).unwrap(),
        seen.clone(),
    );
    *t.scripts.during_ack.borrow_mut() = Some(Box::new(move || at.set(Some(cert.exists()))));
    seen
}

/// The executor was unreachable, so the pass is on the record and open, as after a lost reply.
fn policy_pass_left_open() -> (T, Doc, String) {
    let (t, doc, batch) = policy_executor_world();
    t.scripts.executor_down.set(true);
    t.run(&["round", "certify", &batch]);
    t.scripts.executor_down.set(false);
    left_open(&t);
    (t, doc, batch)
}

// Red on main: no exec-pass on the record and the policy run is given no pass id.
#[test_id(t0ijaut)]
#[test]
fn a_round_check_pass_and_its_inputs_are_on_the_record_before_the_executor_is_asked_and_bind_the_evidence(
) {
    let (t, doc, batch) = policy_executor_world();
    let seen = std::rc::Rc::new(std::cell::RefCell::new(String::new()));
    let (record, at) = (t.qfile("round"), seen.clone());
    *t.scripts.during_vm.borrow_mut() = Some(Box::new(move || {
        *at.borrow_mut() = fs::read_to_string(&record).unwrap_or_default();
    }));
    assert_eq!(t.run(&["round", "certify", &batch]), 0, "{}", t.err());
    let seen = seen.borrow();
    for want in [
        format!("exec-pass={batch}.p1"),
        format!("exec-in.round-checks={}", round_checks_identity(&doc)),
        format!("exec-in.fixture.data={}", digest_of(&doc)),
        "exec-in.member.sp-a=ta".to_string(),
    ] {
        assert!(seen.contains(&want), "{want}: {seen}");
    }
    assert_eq!(passes_named(&t), [format!("{batch}.p1")]);
    assert!(
        t.scripts
            .calls
            .borrow()
            .iter()
            .any(|c| c.starts_with("policy-round-vm ") && c.ends_with(&format!(" pass={batch}.p1"))),
        "{:?}",
        t.scripts.calls.borrow()
    );
    assert_eq!(
        *t.scripts.ended_passes.borrow(),
        [format!("{batch}.p1 ack")]
    );
    let cert = certificate(&t);
    assert_eq!(cert.policy, round_checks_identity(&doc));
    assert_eq!(cert.fixtures, vec![("data".to_string(), digest_of(&doc))]);
    assert_eq!(cert.rev, "merged-tb");
    assert_eq!(t.run(&["round", "land", &batch]), 0, "{}", t.err());
}

// Red on main: the next certify starts a second pass, named round-<pid>, and nothing is acknowledged.
#[test_id(t2ey7vh)]
#[test]
fn a_round_check_pass_left_open_is_collected_under_its_id_and_acknowledged_after_its_verdict() {
    let (t, _doc, batch) = policy_pass_left_open();
    let started = events_of(&t, &batch).len();
    let certified = certified_at_ack(&t);
    t.io.err.borrow_mut().clear();
    assert_eq!(t.run(&["round", "certify", &batch]), 0, "{}", t.err());
    assert_eq!(
        certified.get(),
        Some(true),
        "the ack came before the certificate"
    );
    assert!(!t.err().contains("unreachable"), "{}", t.err());
    assert_eq!(
        passes_named(&t),
        [format!("{batch}.p1"), format!("{batch}.p1")]
    );
    let all = events_of(&t, &batch);
    assert_eq!(
        all.iter().filter(|e| e.contains("PassStarted")).count(),
        1,
        "{all:?}"
    );
    let after = &events_of(&t, &batch)[started..];
    assert!(
        !after
            .iter()
            .any(|e| e.contains("PassIncomplete") || e.contains("PassStarted")),
        "{after:?}"
    );
    assert_eq!(
        *t.scripts.ended_passes.borrow(),
        [format!("{batch}.p1 ack")]
    );
    assert!(after.iter().any(|e| e.contains("PassGreen")), "{after:?}");
    certificate(&t);
    assert_eq!(t.run(&["round", "land", &batch]), 0, "{}", t.err());
}

// Red on main: the old pass is recovered or never recorded, so no new id and no input is named.
#[test_id(t1qy2tz)]
#[test]
fn a_changed_fixture_digest_or_round_check_runs_a_new_pass_naming_it_and_ends_the_old_one_unacknowledged(
) {
    for (named, change) in [
        (
            "fixture.data (",
            (|t: &T, doc: &Doc| {
                fs::write(&doc.fixture, "corpus v2").unwrap();
                register(t, doc, "true", "make-slow", &digest_of(doc));
            }) as fn(&T, &Doc),
        ),
        ("round-checks (", |t, doc| {
            register(t, doc, "true", "make-other", &digest_of(doc));
        }),
    ] {
        let (t, doc, batch) = policy_pass_left_open();
        change(&t, &doc);
        assert_eq!(
            t.run(&["round", "certify", &batch]),
            0,
            "{named}: {}",
            t.err()
        );
        assert_eq!(
            passes_named(&t),
            [format!("{batch}.p1"), format!("{batch}.p2")],
            "{named}"
        );
        let out = t.out();
        assert!(
            out.contains(named) && out.contains("its evidence is refused for this state"),
            "{named}: {out}"
        );
        assert_eq!(
            *t.scripts.ended_passes.borrow(),
            [format!("{batch}.p1 stop"), format!("{batch}.p2 ack")],
            "{named}"
        );
        assert_eq!(
            kv_of(&t, "round").get("exec-pass"),
            Some(&format!("{batch}.p2"))
        );
    }
}

// Red on main: the green round's re-certify under a changed fixture sends no pass, so names nothing.
#[test_id(tjgxixe)]
#[test]
fn a_green_round_check_round_is_not_sent_again_until_a_registered_input_changes() {
    let (t, doc, batch) = policy_executor_world();
    assert_eq!(t.run(&["round", "certify", &batch]), 0, "{}", t.err());
    assert_eq!(t.run(&["round", "certify", &batch]), 0, "{}", t.err());
    assert_eq!(passes_named(&t), [format!("{batch}.p1")]);
    fs::write(&doc.fixture, "corpus v2").unwrap();
    register(&t, &doc, "true", "make-slow", &digest_of(&doc));
    assert_eq!(t.run(&["round", "certify", &batch]), 0, "{}", t.err());
    assert_eq!(
        passes_named(&t),
        [format!("{batch}.p1"), format!("{batch}.p2")]
    );
    assert!(t.out().contains("fixture.data ("), "{}", t.out());
    assert_eq!(
        *t.scripts.ended_passes.borrow(),
        [format!("{batch}.p1 ack"), format!("{batch}.p2 ack")]
    );
}

/// Changes what the round executor is tied to, leaving the rest as it was.
fn reconfigure(t: &T, change: impl FnOnce(&mut ExecutorContext)) {
    change(t.scripts.executor.borrow_mut().as_mut().unwrap());
}

/// The executor finished p1 and kept its result, and the controller was lost before judging it.
fn controller_lost_after_the_pass() -> (T, String) {
    let (t, batch) = executor_world();
    t.scripts.executor_down.set(true);
    t.run(&["round", "certify", &batch]);
    t.scripts.executor_down.set(false);
    left_open(&t);
    (t, batch)
}

fn assert_superseded(t: &T, batch: &str, named: &str) {
    assert_eq!(
        passes_named(t),
        [format!("{batch}.p1"), format!("{batch}.p2")]
    );
    let out = t.out();
    assert!(
        out.contains(named) && out.contains("its evidence is refused for this state"),
        "{out}"
    );
    assert_eq!(
        *t.scripts.ended_passes.borrow(),
        [format!("{batch}.p1 stop"), format!("{batch}.p2 ack")]
    );
}

#[test_id(t9fiuzt)]
#[test]
fn a_pass_started_under_another_network_profile_is_not_collected() {
    let (t, batch) = controller_lost_after_the_pass();
    reconfigure(&t, |c| c.network = "offline".into());
    assert_eq!(t.run(&["round", "certify", &batch]), 0, "{}", t.err());
    assert_superseded(&t, &batch, "testenv-network (default then, offline now)");
}

#[test_id(ttupvmh)]
#[test]
fn a_pass_started_under_another_fixture_security_profile_is_not_collected() {
    let (t, batch) = controller_lost_after_the_pass();
    reconfigure(&t, |c| c.fixture_security = "[\"--privileged\"]".into());
    assert_eq!(t.run(&["round", "certify", &batch]), 0, "{}", t.err());
    assert_superseded(
        &t,
        &batch,
        "testenv-fixture-security ([\"builtin\"] then, [\"--privileged\"] now)",
    );
}

#[test_id(tn7hzlv)]
#[test]
fn a_pass_on_a_replaced_executor_is_not_collected_and_is_stopped_on_the_one_that_holds_it() {
    let (t, batch) = controller_lost_after_the_pass();
    reconfigure(&t, |c| c.executor = "exec/two".into());
    assert_eq!(t.run(&["round", "certify", &batch]), 0, "{}", t.err());
    assert_superseded(&t, &batch, "executor (exec/one then, exec/two now)");
    assert_eq!(
        *t.scripts.ended_on.borrow(),
        [Some("exec/one".to_string()), Some("exec/two".to_string())]
    );
    assert_eq!(
        kv_of(&t, "round").get(&format!("exec-prior.{batch}.p1.executor")),
        Some(&"exec/one".to_string())
    );
}

#[test_id(tfysah6)]
#[test]
fn a_green_round_earned_under_another_network_profile_is_refused_on_re_certify() {
    let (t, batch) = executor_world();
    assert_eq!(t.run(&["round", "certify", &batch]), 0, "{}", t.err());
    reconfigure(&t, |c| c.network = "offline".into());
    assert_ne!(t.run(&["round", "certify", &batch]), 0, "{}", t.out());
    assert!(
        t.err()
            .contains("testenv-network (default then, offline now)"),
        "{}",
        t.err()
    );
}

#[test_id(t3v8l8s)]
#[test]
fn an_unreadable_network_profile_recovers_nothing_even_when_it_was_unreadable_before() {
    let (t, batch) = executor_world();
    reconfigure(&t, |c| c.network = "unreadable: no such key".into());
    t.scripts.executor_down.set(true);
    t.run(&["round", "certify", &batch]);
    t.scripts.executor_down.set(false);
    left_open(&t);
    assert_eq!(t.run(&["round", "certify", &batch]), 0, "{}", t.err());
    assert_superseded(&t, &batch, "testenv-network (unreadable: no such key then");
}

#[test_id(tkxyt30)]
#[test]
fn an_unreadable_fixture_security_profile_recovers_nothing_even_when_it_was_unreadable_before() {
    let (t, batch) = executor_world();
    reconfigure(&t, |c| {
        c.fixture_security = "unreadable: no such key".into()
    });
    t.scripts.executor_down.set(true);
    t.run(&["round", "certify", &batch]);
    t.scripts.executor_down.set(false);
    left_open(&t);
    assert_eq!(t.run(&["round", "certify", &batch]), 0, "{}", t.err());
    assert_superseded(
        &t,
        &batch,
        "testenv-fixture-security (unreadable: no such key then",
    );
}

#[test_id(tkrz78e)]
#[test]
fn a_pass_under_an_unchanged_profile_and_executor_is_collected_once() {
    let (t, batch) = controller_lost_after_the_pass();
    let started = events_of(&t, &batch).len();
    assert_eq!(t.run(&["round", "certify", &batch]), 0, "{}", t.err());
    assert_same_pass_recovered(&t, &batch, started);
    assert_eq!(*t.scripts.ended_on.borrow(), [Some("exec/one".to_string())]);
}

#[test_id(tl8gmv5)]
#[test]
fn an_unregistered_executor_has_its_pass_refused_and_stopped_and_the_round_run_without_it() {
    let (t, batch) = controller_lost_after_the_pass();
    *t.scripts.executor.borrow_mut() = None;
    assert_eq!(t.run(&["round", "certify", &batch]), 0, "{}", t.err());
    assert_eq!(passes_named(&t), [format!("{batch}.p1")]);
    assert!(
        t.out().contains("executor (exec/one then, none now)"),
        "{}",
        t.out()
    );
    assert_eq!(
        *t.scripts.ended_passes.borrow(),
        [format!("{batch}.p1 stop")]
    );
    assert_eq!(*t.scripts.ended_on.borrow(), [Some("exec/one".to_string())]);
    assert_eq!(t.run(&["round", "certify", &batch]), 0, "{}", t.err());
}

#[test_id(tfz8ii0)]
#[test]
fn a_green_round_whose_executor_was_unregistered_is_refused_on_re_certify() {
    let (t, batch) = executor_world();
    assert_eq!(t.run(&["round", "certify", &batch]), 0, "{}", t.err());
    *t.scripts.executor.borrow_mut() = None;
    assert_ne!(t.run(&["round", "certify", &batch]), 0, "{}", t.out());
    assert!(
        t.err().contains("executor (exec/one then, none now)"),
        "{}",
        t.err()
    );
}

#[test_id(t5mqw3p)]
#[test]
fn an_unreadable_executor_registration_refuses_the_certify_and_keeps_the_pass() {
    let (t, batch) = controller_lost_after_the_pass();
    let before = kv_of(&t, "round");
    *t.scripts.executor_unreadable.borrow_mut() = Some("not an executable file".into());
    assert_ne!(t.run(&["round", "certify", &batch]), 0, "{}", t.out());
    assert!(t.err().contains("not an executable file"), "{}", t.err());
    assert!(t.scripts.ended_passes.borrow().is_empty());
    assert_eq!(kv_of(&t, "round"), before);
    *t.scripts.executor_unreadable.borrow_mut() = None;
    let started = events_of(&t, &batch).len();
    assert_eq!(t.run(&["round", "certify", &batch]), 0, "{}", t.err());
    assert_same_pass_recovered(&t, &batch, started);
}
