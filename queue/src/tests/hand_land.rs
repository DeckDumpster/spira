//! `queue hand-land`: the one way to land out of turn, and `land-local`'s refusal to be another.

use super::round::round_world;
use super::*;

const TIP: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const T_ROUND: &str = "3333333333333333333333333333333333333333";

/// A round `hand-1` of sp-a and sp-b is open on b0, and sp-z's tip descends from b0 with a
/// round-GREEN tree.
fn world() -> T {
    let t = round_world();
    assert_eq!(
        t.run(&[
            "round",
            "open",
            "--members",
            "sp-a:ta,sp-b:tb",
            "--name",
            "hand-1"
        ]),
        0,
        "{}",
        t.err()
    );
    t.git.ancestor("b0", TIP);
    t.git.trees.borrow_mut().insert(TIP.into(), T1.into());
    t.certify("spira", T1, gate::cert::Source::Round, "-");
    t.lc_row("sp-z", "SUBMITTED", TIP, 100);
    t
}

fn hand_land(t: &T, extra: &[&str]) -> i32 {
    let mut argv = vec![
        "hand-land",
        "sp-z",
        "--tip",
        TIP,
        "--by",
        "concierge",
        "--reason",
        "the fix cannot wait",
        "--evidence",
        "cargo test -p queue ok",
        "--evidence-tip",
        TIP,
    ];
    argv.extend_from_slice(extra);
    t.run(&argv)
}

fn state(t: &T, id: &str) -> String {
    t.lc.bead_row(id).map(|r| r.state).unwrap_or_default()
}

#[test_id(t0cdy6c)]
#[test]
fn land_local_under_an_open_round_exits_3_naming_the_round_and_the_verb() {
    let t = world();
    assert_eq!(
        t.run(&[
            "land-local",
            "--head",
            TIP,
            "--members",
            &format!("sp-z:{TIP}")
        ]),
        3
    );
    let e = t.err();
    assert!(
        e.contains("a round is open on b0 (hand-1, phase")
            && e.contains("members sp-a,sp-b")
            && e.contains("queue hand-land"),
        "{e}"
    );
    assert_eq!(t.landed_ref().as_deref(), Some("b0"), "nothing moved");
}

#[test_id(thp5daa)]
#[test]
fn land_local_with_no_round_open_still_lands() {
    let t = round_world();
    t.git.ancestor("b0", TIP);
    t.git.trees.borrow_mut().insert(TIP.into(), T1.into());
    t.certify("spira", T1, gate::cert::Source::Round, "-");
    assert_eq!(
        t.run(&[
            "land-local",
            "--head",
            TIP,
            "--members",
            &format!("sp-z:{TIP}")
        ]),
        0,
        "{}",
        t.err()
    );
    assert_eq!(t.landed_ref().as_deref(), Some(TIP));
}

#[test_id(tfvnrvq)]
#[test]
fn a_dry_run_prints_the_round_its_green_passes_and_the_cost_and_changes_nothing() {
    let t = world();
    t.certify("spira", T_ROUND, gate::cert::Source::Round, "-");
    assert_eq!(hand_land(&t, &["--dry-run"]), 0, "{}", t.err());
    let o = t.out();
    assert!(
        o.contains("round hand-1 phase")
            && o.contains("members sp-a,sp-b")
            && o.contains("1 green pass(es)"),
        "{o}"
    );
    assert!(
        o.contains(
            "round hand-1 will be voided: 2 member(s) re-queued, 1 green pass(es) discarded"
        ),
        "{o}"
    );
    assert!(o.contains(&format!("tip {TIP} contains local/main")), "{o}");
    assert_eq!(t.landed_ref().as_deref(), Some("b0"));
    assert!(t.qfile("round").exists() && !t.qfile("cut-hold").exists());
    assert!(!t.landing_log().contains("HAND-LAND"));
}

#[test_id(td3vsxn)]
#[test]
fn a_dry_run_with_wait_says_the_landing_waits_and_with_no_round_says_none_is_open() {
    let t = world();
    assert_eq!(hand_land(&t, &["--dry-run", "--round", "wait"]), 0);
    assert!(
        t.out().contains("landing waits for round hand-1"),
        "{}",
        t.out()
    );
    let none = round_world();
    none.git.ancestor("b0", TIP);
    assert_eq!(hand_land(&none, &["--dry-run"]), 0);
    assert!(none.out().contains("no round open"), "{}", none.out());
}

#[test_id(tjpx1bn)]
#[test]
fn a_dry_run_names_the_config_keys_the_tip_adds_and_retires() {
    let t = world();
    t.git.stat(
        "b0",
        TIP,
        &[
            ("spira/conf.d/SPIRA_NEW", 3, 0),
            ("spira/conf.d/SPIRA_OLD", 0, 3),
            ("src/a.rs", 1, 1),
        ],
    );
    t.git
        .files
        .borrow_mut()
        .insert(format!("{TIP}:spira/conf.d/SPIRA_NEW"), "x".into());
    t.git
        .files
        .borrow_mut()
        .insert("b0:spira/conf.d/SPIRA_OLD".into(), "x".into());
    assert_eq!(hand_land(&t, &["--dry-run"]), 0, "{}", t.err());
    assert!(
        t.out().contains("adds: SPIRA_NEW; retires: SPIRA_OLD"),
        "{}",
        t.out()
    );
}

#[test_id(t7jgb0s)]
#[test]
fn a_hand_landing_needs_a_round_policy() {
    let t = world();
    assert_eq!(hand_land(&t, &[]), 2);
    assert!(
        t.err().contains("--round wait|subvert is required"),
        "{}",
        t.err()
    );
    assert_eq!(hand_land(&t, &["--round", "later"]), 2);
}

#[test_id(t7sblrp)]
#[test]
fn subvert_voids_the_round_with_the_cause_lands_and_hands_the_members_back() {
    let t = world();
    assert_eq!(hand_land(&t, &["--round", "subvert"]), 0, "{}", t.err());
    let log = t.landing_log();
    let abandon = log
        .lines()
        .find(|l| l.contains("ROUND-ABANDON"))
        .unwrap_or_default();
    assert!(
        abandon.contains("cause=hand-landing by=concierge bead=sp-z"),
        "{log}"
    );
    assert!(
        abandon.contains(" by=concierge reason=cause=hand-landing"),
        "the event itself names the hand landing's actor: {log}"
    );
    let recs = t.round_events();
    assert!(
        recs.iter()
            .any(|r| r.attr("by") == Some(&spira_otel::logs::Attr::Str("concierge".into()))),
        "{recs:?}"
    );
    assert!(
        log.contains("HAND-LAND") && log.contains("round=subvert") && log.contains("voided=hand-1"),
        "{log}"
    );
    assert_eq!(t.landed_ref().as_deref(), Some(TIP));
    assert!(!t.qfile("round").exists(), "the round is closed");
    for id in ["sp-a", "sp-b"] {
        assert_eq!(state(&t, id), "CERTIFIED", "{id} is back as it was");
    }
    assert!(
        t.out().contains("member sp-a: ")
            && t.out().contains(" in the round, returned as CERTIFIED"),
        "{}",
        t.out()
    );
    assert!(
        !t.qfile("cut-hold").exists(),
        "the cut hold is lifted when the landing is done"
    );
}

#[test_id(tbu057k)]
#[test]
fn subvert_takes_a_leased_round_under_its_holders_token() {
    let t = world();
    t.lc.leases.borrow_mut().insert(
        "spira/hand-1".into(),
        Ok(Some(RoundLease {
            holder: Some("batcher".into()),
            token: "7-1".into(),
            ttl_left_secs: 60,
        })),
    );
    assert_eq!(hand_land(&t, &["--round", "subvert"]), 0, "{}", t.err());
    assert_eq!(t.landed_ref().as_deref(), Some(TIP));
}

#[test_id(tauymxm)]
#[test]
fn wait_holds_the_cut_until_the_round_ends_then_lands_in_that_gap() {
    let t = world();
    let hold = t.qfile("cut-hold");
    let seen = std::rc::Rc::new(Cell::new(0u32));
    let ended = std::rc::Rc::new(Cell::new(false));
    let (s, e, h) = (seen.clone(), ended.clone(), hold.clone());
    let lc: *const FLc = &t.lc;
    *t.clock.on_sleep.borrow_mut() = Some(Box::new(move || {
        assert!(h.exists(), "the cut is held for every moment of the wait");
        s.set(s.get() + 1);
        if s.get() == 3 {
            // SAFETY: the world outlives the verb that sleeps.
            unsafe { &*lc }
                .batch_states
                .borrow_mut()
                .insert("hand-1".into(), ("LANDED".into(), "9".into()));
            e.set(true);
        }
    }));
    assert_eq!(hand_land(&t, &["--round", "wait"]), 0, "{}", t.err());
    assert!(
        ended.get() && seen.get() == 3,
        "it waited for the round and no longer"
    );
    assert_eq!(t.landed_ref().as_deref(), Some(TIP));
    assert!(!hold.exists(), "released after the landing");
    assert!(t.out().contains("waiting for round hand-1"), "{}", t.out());
    assert!(!t.lc.has("abandon-batch"), "wait voids nothing");
}

#[test_id(t10on99)]
#[test]
fn wait_gives_up_at_the_rounds_bound_lands_nothing_and_lifts_the_hold() {
    let t = world();
    assert_eq!(hand_land(&t, &["--round", "wait"]), 1);
    assert!(
        t.err().contains("round hand-1 is still open after"),
        "{}",
        t.err()
    );
    assert_eq!(t.landed_ref().as_deref(), Some("b0"));
    assert!(!t.qfile("cut-hold").exists());
}

#[test_id(tg3d25h)]
#[test]
fn a_cut_already_held_by_another_hand_landing_refuses() {
    let t = world();
    let other = spira_config::cut_hold::CutHold {
        owner: "hand-land sp-q".into(),
        reason: "r".into(),
        pid: std::process::id(),
        since: 1_000,
        until: 99_999,
    };
    spira_config::cut_hold::place(&t.s().queue_dir, "spira", &other).unwrap();
    assert_eq!(hand_land(&t, &["--round", "subvert"]), 1);
    assert!(t.err().contains("hand-land sp-q"), "{}", t.err());
    assert!(t.qfile("round").exists(), "the round was left alone");
}

#[test_id(tq00sfw)]
#[test]
fn a_tip_that_does_not_contain_the_landing_ref_is_refused_before_anything_is_touched() {
    let t = world();
    t.git.set("refs/heads/local/main", "b1");
    assert_eq!(hand_land(&t, &["--round", "subvert"]), 1);
    assert!(
        t.err().contains("does not contain local/main"),
        "{}",
        t.err()
    );
    assert!(t.qfile("round").exists() && !t.lc.has("abandon-batch"));
}

fn harness(t: &mut T) -> testkit::TempDir {
    t.lib.s.home_repo = "spira".into();
    release_in_force(t);
    t.git.set("HEAD", TIP);
    let bins = testkit::TempDir::new("queue-hand-land-bins");
    fs::create_dir_all(bins.path().join("target/release")).unwrap();
    testkit::write_exe(bins.path().join("target/release/release"), "#!/bin/sh\n");
    bins
}

#[test_id(t4yneaf)]
#[test]
fn a_new_release_is_read_through_after_it_is_activated() {
    let mut t = world();
    let bins = harness(&mut t);
    let wt = bins.path().display().to_string();
    assert_eq!(
        hand_land(&t, &["--round", "subvert", "--worktree", &wt]),
        0,
        "{}",
        t.err()
    );
    assert!(release_argv(&t).iter().any(|a| a.starts_with("activate ")));
    assert!(t.lc.has("fresh-read show sp-z") && t.lc.has("fresh-read content show sp-z"));
    assert!(t.landing_log().contains("verify=ok"), "{}", t.landing_log());
}

#[test_id(tzzcgh1)]
#[test]
fn a_release_whose_content_read_is_refused_is_rolled_back_and_the_read_is_named() {
    let mut t = world();
    let bins = harness(&mut t);
    *t.lc.fresh_refused.borrow_mut() = Some((
        "content show",
        "content door: SPIRA_NEW is not declared".into(),
    ));
    let wt = bins.path().display().to_string();
    assert_eq!(hand_land(&t, &["--round", "subvert", "--worktree", &wt]), 3);
    let e = t.err();
    assert!(
        e.contains("content read") && e.contains("content door: SPIRA_NEW is not declared"),
        "{e}"
    );
    assert!(
        e.contains("local/main stays at") && e.contains("queue rollback-local spira"),
        "{e}"
    );
    let activations = release_argv(&t)
        .iter()
        .filter(|a| a.starts_with("activate "))
        .count();
    assert_eq!(
        activations,
        2,
        "the new release, then the one it replaced: {:?}",
        release_argv(&t)
    );
    assert!(
        release_argv(&t)
            .iter()
            .any(|a| a.starts_with("activate r1 ")),
        "{:?}",
        release_argv(&t)
    );
    assert_eq!(
        t.landed_ref().as_deref(),
        Some(TIP),
        "the landing ref stays moved"
    );
    assert!(
        t.landing_log().contains("verify=failed"),
        "{}",
        t.landing_log()
    );
}

const MISMATCH: &str = "round-vm run: refusing binaries: tree sha 3033 does not match expected cdc7 — nothing installed";

fn round_vm_refuses_its_tree(t: &T) {
    *t.scripts.round_vm.borrow_mut() = RunOut {
        rc: 2,
        out: String::new(),
        err: MISMATCH.into(),
    };
}

fn open_round_for_certify() -> (T, String) {
    let t = round_world();
    assert_eq!(
        t.run(&["round", "open", "--members", "sp-a:ta,sp-b:tb"]),
        0,
        "{}",
        t.err()
    );
    let batch =
        t.lc.batch_states
            .borrow()
            .keys()
            .next()
            .cloned()
            .unwrap_or_else(|| "hand".into());
    let batch = fs::read_to_string(t.qfile("round"))
        .unwrap()
        .lines()
        .find_map(|l| l.strip_prefix("batch_id=").map(String::from))
        .unwrap_or(batch);
    (t, batch)
}

#[test_id(tx6stms)]
#[test]
fn a_pass_refused_for_its_tree_after_the_base_moved_says_so_and_rebuilds_instead_of_faulting() {
    let (t, batch) = open_round_for_certify();
    t.git.set("refs/heads/local/main", "b1");
    t.git.ancestor("b0", "b1");
    t.git
        .bases
        .borrow_mut()
        .insert(("b1".into(), "merged-tb".into()), "b0".into());
    t.git.log.borrow_mut().push(RangeCommit {
        sha: "b1b1b1b1b1b1".into(),
        parents: vec!["b0".into()],
        subject: "sp-ixhu8a: landed by hand".into(),
    });
    round_vm_refuses_its_tree(&t);
    assert_eq!(
        t.run(&["round", "certify", &batch]),
        crate::ops::LAND_BASE_MOVED
    );
    let e = t.err();
    assert!(
        e.contains("base moved from b0 to b1 by b1b1b1b sp-ixhu8a: landed by hand"),
        "{e}"
    );
    assert!(!e.contains("round-vm exited 2"), "not a harness fault: {e}");
    assert!(
        e.contains("re-merged"),
        "the round was rebuilt on the new base: {e}"
    );
    assert!(
        t.landing_log().contains("QUEUE ROUND-REMERGE"),
        "{}",
        t.landing_log()
    );
}

#[test_id(t3anwb5)]
#[test]
fn a_pass_refused_for_its_tree_with_the_base_unmoved_stays_a_round_fault() {
    let (t, batch) = open_round_for_certify();
    round_vm_refuses_its_tree(&t);
    assert_eq!(t.run(&["round", "certify", &batch]), 4);
    let e = t.err();
    assert!(!e.contains("base moved from"), "{e}");
    assert!(!t.landing_log().contains("QUEUE ROUND-REMERGE"));
}

#[test_id(t9915hl)]
#[test]
fn wait_refuses_a_tip_that_the_round_it_waited_for_landed_past() {
    let t = world();
    let lc: *const FLc = &t.lc;
    let git: *const FGit = &t.git;
    *t.clock.on_sleep.borrow_mut() = Some(Box::new(move || {
        // SAFETY: the world outlives the verb that sleeps.
        unsafe { &*lc }
            .batch_states
            .borrow_mut()
            .insert("hand-1".into(), ("LANDED".into(), "9".into()));
        unsafe { &*git }.set("refs/heads/local/main", "b9");
    }));
    assert_eq!(hand_land(&t, &["--round", "wait"]), 1);
    let e = t.err();
    assert!(
        e.contains("moved to b9 while this waited") && e.contains("rebase the tip"),
        "{e}"
    );
    assert_eq!(t.landed_ref().as_deref(), Some("b9"), "this landed nothing");
    assert!(!t.qfile("cut-hold").exists());
    assert!(
        t.landing_log().contains("verify=refused: base moved"),
        "{}",
        t.landing_log()
    );
}

fn uncertified_world() -> T {
    let t = world();
    t.git.trees.borrow_mut().insert(
        TIP.into(),
        "9999999999999999999999999999999999999999".into(),
    );
    t.git.ancestor("b0", "b0");
    t
}

#[test_id(towgpll)]
#[test]
fn subvert_lands_an_uncertified_tip_on_the_verbs_own_evidence_with_no_environment() {
    let t = uncertified_world();
    assert_eq!(hand_land(&t, &["--round", "subvert"]), 0, "{}", t.err());
    assert_eq!(t.landed_ref().as_deref(), Some(TIP));
    assert!(
        t.landing_log().contains("QUEUE UNGATED") && t.landing_log().contains("by=concierge"),
        "{}",
        t.landing_log()
    );
    assert!(t.out().contains("verify: "), "{}", t.out());
}

#[test_id(t5ianmz)]
#[test]
fn a_landing_that_cannot_be_admitted_exits_before_the_round_is_touched() {
    let t = uncertified_world();
    let rc = t.run(&[
        "hand-land",
        "sp-z",
        "--tip",
        TIP,
        "--by",
        "nobody",
        "--reason",
        "r",
        "--evidence",
        "e",
        "--evidence-tip",
        TIP,
        "--round",
        "subvert",
    ]);
    assert_eq!(rc, 1, "{}", t.err());
    assert!(t.err().contains("cannot be landed ungated"), "{}", t.err());
    assert!(t.qfile("round").exists(), "the round was left alone");
    assert!(!t.lc.has("abandon-batch"));
    assert_eq!(t.landed_ref().as_deref(), Some("b0"));
}

#[test_id(txw0sjv)]
#[test]
fn a_certified_bead_at_an_older_tip_is_landed_at_the_tip_given_and_the_line_names_both() {
    let t = uncertified_world();
    t.lc.rows
        .borrow_mut()
        .as_mut()
        .unwrap()
        .retain(|r| r.bead_id != "sp-z");
    t.lc_row("sp-z", "CERTIFIED", "older0000", 100);
    assert_eq!(hand_land(&t, &["--round", "subvert"]), 0, "{}", t.err());
    assert!(
        t.out().contains(&format!("sp-z is CERTIFIED at older0000; no resubmit needed; the landing records {TIP} as its tip")),
        "{}",
        t.out()
    );
    assert!(
        t.out().contains("member sp-a: "),
        "the round was voided first: {}",
        t.out()
    );
}

#[test_id(t7kg9rv)]
#[test]
fn the_verbs_own_flags_win_over_a_conflicting_ungated_environment() {
    let t = uncertified_world();
    t.var("SPIRA_LAND_UNGATED", "env reason");
    t.var("SPIRA_LAND_UNGATED_BY", "nobody");
    t.var("SPIRA_LAND_UNGATED_EVIDENCE", "no-such-rev");
    assert_eq!(hand_land(&t, &["--round", "subvert"]), 0, "{}", t.err());
    let log = t.landing_log();
    assert!(
        log.contains("by=concierge") && !log.contains("env reason"),
        "{log}"
    );
}

#[test_id(tbh6xqm)]
#[test]
fn a_landing_refused_after_the_round_was_voided_says_so_and_what_state_the_bead_is_in() {
    let t = uncertified_world();
    assert_eq!(
        hand_land(&t, &["--round", "subvert", "--worktree", "no such;dir"]),
        1
    );
    assert!(
        t.err()
            .contains("round hand-1 was voided and nothing landed; sp-z is "),
        "{}",
        t.err()
    );
}

fn certified_harness_world() -> (T, testkit::TempDir) {
    let mut t = round_world();
    t.lib.s.home_repo = "spira".into();
    release_in_force(&t);
    t.git.set("HEAD", TIP);
    t.git.ancestor("b0", TIP);
    t.git.trees.borrow_mut().insert(TIP.into(), T1.into());
    t.certify("spira", T1, gate::cert::Source::Round, "-");
    t.lc_row("sp-z", "CERTIFIED", TIP, 100);
    (t, testkit::TempDir::new("queue-hand-land-none"))
}

fn build_calls(t: &T) -> Vec<String> {
    t.scripts
        .calls
        .borrow()
        .iter()
        .filter(|c| c.starts_with("build_release "))
        .cloned()
        .collect()
}

#[test_id(t59avjv)]
#[test]
fn a_certified_harness_bead_with_no_round_open_lands_on_a_build_of_the_tip_it_makes_itself() {
    let (t, _keep) = certified_harness_world();
    assert_eq!(hand_land(&t, &["--round", "wait"]), 0, "{}", t.err());
    assert_eq!(t.landed_ref().as_deref(), Some(TIP));
    assert!(t.out().contains("sp-z landed at"), "{}", t.out());
    let builds = build_calls(&t);
    assert_eq!(builds.len(), 1, "{builds:?}");
    assert!(
        builds[0].contains("/worktree/") && builds[0].ends_with(" sp-z"),
        "{builds:?}"
    );
    assert!(release_argv(&t).iter().any(|a| a.starts_with("activate ")));
}

#[test_id(tu70tur)]
#[test]
fn a_hand_landing_given_a_worktree_builds_nothing() {
    let (t, _keep) = certified_harness_world();
    let bins = testkit::TempDir::new("queue-hand-land-bins");
    fs::create_dir_all(bins.path().join("target/release")).unwrap();
    testkit::write_exe(bins.path().join("target/release/release"), "#!/bin/sh\n");
    let wt = bins.path().display().to_string();
    assert_eq!(
        hand_land(&t, &["--round", "wait", "--worktree", &wt]),
        0,
        "{}",
        t.err()
    );
    assert!(build_calls(&t).is_empty());
}

#[test_id(tl6bugv)]
#[test]
fn a_hand_landing_of_a_release_tree_builds_nothing() {
    let (t, _keep) = certified_harness_world();
    let rel = t.s().releases.clone().unwrap();
    t.git.ancestor("r0", TIP);
    t.git.trees.borrow_mut().insert("r0".into(), T1.into());
    fs::create_dir_all(rel.join("r0/bin")).unwrap();
    testkit::write_exe(rel.join("r0/bin/release"), "#!/bin/sh\n");
    assert_eq!(hand_land(&t, &["--dry-run"]), 0, "{}", t.err());
    assert!(!t.out().contains("will build the release"), "{}", t.out());
    assert_eq!(hand_land(&t, &["--round", "wait"]), 0, "{}", t.err());
    assert!(build_calls(&t).is_empty());
    assert_eq!(t.landed_ref().as_deref(), Some(TIP));
}

#[test_id(tkwu8t2)]
#[test]
fn a_refused_landing_step_exits_non_zero_and_says_the_bead_did_not_land() {
    let (t, _keep) = certified_harness_world();
    *t.scripts.build_refused.borrow_mut() =
        Some("cargo build --profile release failed (rc=101)".into());
    let rc = hand_land(&t, &["--round", "wait"]);
    assert_ne!(rc, 0, "{}", t.out());
    assert!(
        t.err().contains("sp-z did not land") && t.err().contains("rc=101"),
        "{}",
        t.err()
    );
    assert_eq!(t.landed_ref().as_deref(), Some("b0"));
    assert_eq!(state(&t, "sp-z"), "CERTIFIED");
}

#[test_id(t9ob7hc)]
#[test]
fn a_landing_the_gate_refuses_exits_non_zero_and_says_the_bead_did_not_land() {
    let (t, _keep) = certified_harness_world();
    let rc = hand_land(&t, &["--round", "wait", "--worktree", "no such;dir"]);
    assert_ne!(rc, 0);
    assert!(t.err().contains("sp-z did not land"), "{}", t.err());
}

#[test_id(t5t5o3l)]
#[test]
fn a_dry_run_says_a_build_will_be_needed_and_its_last_measured_duration() {
    let (t, _keep) = certified_harness_world();
    let secs = t.s().run.join("release-build-secs");
    fs::create_dir_all(secs.parent().unwrap()).unwrap();
    fs::write(&secs, "412\n").unwrap();
    assert_eq!(hand_land(&t, &["--dry-run"]), 0, "{}", t.err());
    assert!(
        t.out().contains("will build the release from the tip")
            && t.out().contains("last build took 412s"),
        "{}",
        t.out()
    );
    assert!(build_calls(&t).is_empty());
}

#[test_id(to6fz3z)]
#[test]
fn a_build_that_succeeds_records_its_duration_for_the_next_dry_run() {
    let (t, _keep) = certified_harness_world();
    assert_eq!(hand_land(&t, &["--round", "wait"]), 0, "{}", t.err());
    assert_eq!(
        fs::read_to_string(t.s().run.join("release-build-secs")).unwrap(),
        "0\n"
    );
}

#[test_id(t8xqjts)]
#[test]
fn a_hand_land_clears_its_beads_registry_rows() {
    let t = world();
    *t.scripts.clear_landed.borrow_mut() = Some(Ok(vec!["test:t0aaaaa".into()]));
    assert_eq!(hand_land(&t, &["--round", "subvert"]), 0, "{}", t.err());
    assert!(
        t.scripts
            .calls
            .borrow()
            .iter()
            .any(|c| c == "clear-landed sp-z"),
        "{:?}",
        t.scripts.calls.borrow()
    );
    assert!(
        t.out()
            .contains("landing cleared registry row(s) test:t0aaaaa"),
        "{}",
        t.out()
    );
}

fn publish_after_hand_landing(t: &T) -> i32 {
    t.git.set("refs/remotes/origin/main", "f0");
    t.git.ancestor("f0", TIP);
    t.lc.rows
        .borrow_mut()
        .as_mut()
        .unwrap()
        .retain(|r| r.bead_id != "sp-z");
    t.lc_row("sp-z", "LANDED", TIP, 200);
    *t.git.log.borrow_mut() = vec![RangeCommit {
        sha: TIP.into(),
        parents: vec!["b0".into()],
        subject: "sp-z: the fix".into(),
    }];
    t.run(&["publish"])
}

fn full_suite_recorded(t: &T) -> bool {
    spira_config::local_pass::check(
        &t.s().run,
        spira_config::local_pass::Kind::FullSuite,
        TIP,
        None,
        "t",
        "0",
    )
    .is_ok()
}

#[test_id(tgw6ce9)]
#[test]
fn an_ungated_hand_landing_with_the_full_suite_flag_publishes_with_no_override() {
    let t = uncertified_world();
    assert_eq!(
        hand_land(&t, &["--round", "subvert", "--evidence-full-suite"]),
        0,
        "{}",
        t.err()
    );
    assert!(full_suite_recorded(&t));
    assert_eq!(publish_after_hand_landing(&t), 0, "{}", t.err());
    assert!(fs::read_to_string(t.qfile("publish"))
        .unwrap()
        .contains(&format!("members=sp-z:{TIP}")));
}

#[test_id(tj700ey)]
#[test]
fn an_ungated_hand_landing_without_the_flag_records_nothing_and_publish_names_the_gap() {
    let t = uncertified_world();
    assert_eq!(hand_land(&t, &["--round", "subvert"]), 0, "{}", t.err());
    assert!(!full_suite_recorded(&t));
    assert!(t.out().contains("--evidence-full-suite"), "{}", t.out());
    assert_ne!(publish_after_hand_landing(&t), 0);
    assert!(
        t.err().contains("no full-suite local-pass record"),
        "{}",
        t.err()
    );
}

#[test_id(tzj9300)]
#[test]
fn a_hand_landing_certified_by_a_round_records_the_pass_without_the_flag() {
    let t = world();
    assert_eq!(hand_land(&t, &["--round", "subvert"]), 0, "{}", t.err());
    assert!(full_suite_recorded(&t));
}

#[test_id(ta9vu15)]
#[test]
fn a_refused_hand_landing_records_no_pass() {
    let t = uncertified_world();
    let rc = t.run(&[
        "hand-land",
        "sp-z",
        "--tip",
        TIP,
        "--by",
        "nobody",
        "--reason",
        "r",
        "--evidence",
        "e",
        "--evidence-tip",
        TIP,
        "--evidence-full-suite",
        "--round",
        "subvert",
    ]);
    assert_eq!(rc, 1, "{}", t.err());
    assert!(!full_suite_recorded(&t));
}

#[test_id(ty45jvg)]
#[test]
fn a_failed_release_build_under_subvert_leaves_the_round_voided_and_lands_nothing() {
    let mut t = world();
    t.lib.s.home_repo = "spira".into();
    release_in_force(&t);
    *t.scripts.watched.borrow_mut() = Some(t.qfile("cut-hold"));
    *t.scripts.build_refused.borrow_mut() =
        Some("selective clean of /build/9 failed (exit status: 124)".into());
    assert_ne!(hand_land(&t, &["--round", "subvert"]), 0, "{}", t.out());
    assert_eq!(
        *t.scripts.watched_at_build.borrow(),
        [true],
        "the cut hold is held across the build"
    );
    assert!(!t.qfile("cut-hold").exists(), "the hold is lifted");
    let e = t.err();
    assert!(
        e.contains("selective clean")
            && e.contains("round hand-1 was voided and nothing landed")
            && e.contains("sp-z did not land"),
        "{e}"
    );
    assert!(
        !t.qfile("round").exists() && t.lc.has("abandon-batch"),
        "the round was voided"
    );
    assert_eq!(t.landed_ref().as_deref(), Some("b0"));
}

#[test_id(tw8e2ka)]
#[test]
fn a_failed_release_build_under_wait_never_holds_the_cut_and_voids_no_round() {
    let mut t = world();
    t.lib.s.home_repo = "spira".into();
    release_in_force(&t);
    *t.scripts.watched.borrow_mut() = Some(t.qfile("cut-hold"));
    *t.scripts.build_refused.borrow_mut() =
        Some("selective clean of /build/9 failed (exit status: 124)".into());
    assert_ne!(hand_land(&t, &["--round", "wait"]), 0, "{}", t.out());
    assert_eq!(
        *t.scripts.watched_at_build.borrow(),
        [false],
        "the cut hold is not held across the build"
    );
    assert!(!t.qfile("cut-hold").exists());
    assert!(
        t.err().contains("selective clean") && t.err().contains("sp-z did not land"),
        "{}",
        t.err()
    );
    assert!(
        t.qfile("round").exists() && !t.lc.has("abandon-batch"),
        "nothing was voided for a build that failed"
    );
    assert_eq!(t.landed_ref().as_deref(), Some("b0"));
}

#[test_id(tn4c7pd)]
#[test]
fn subvert_has_voided_the_round_and_holds_the_cut_when_the_build_starts() {
    let mut t = world();
    t.lib.s.home_repo = "spira".into();
    release_in_force(&t);
    t.git.set("HEAD", TIP);
    let at_build = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    let (seen, lc, hold, round) = (
        at_build.clone(),
        &t.lc as *const FLc,
        t.qfile("cut-hold"),
        t.qfile("round"),
    );
    // SAFETY: the world outlives the verb that builds.
    *t.scripts.on_build.borrow_mut() = Some(Box::new(move || {
        seen.borrow_mut().push((
            unsafe { &*lc }.has("abandon-batch"),
            hold.exists(),
            round.exists(),
        ))
    }));
    assert_eq!(hand_land(&t, &["--round", "subvert"]), 0, "{}", t.err());
    assert_eq!(
        *at_build.borrow(),
        [(true, true, false)],
        "voided, held, round gone at build start"
    );
    assert_eq!(t.landed_ref().as_deref(), Some(TIP));
    assert!(!t.qfile("cut-hold").exists());
}

#[test_id(ttun9f9)]
#[test]
fn a_text_only_tip_lands_on_the_release_in_forces_binaries_and_builds_none() {
    let mut t = round_world();
    t.lib.s.home_repo = "spira".into();
    release_in_force_at(&t, "b0");
    t.git.set("HEAD", TIP);
    t.git.ancestor("b0", TIP);
    t.git.stat("b0", TIP, &[("docs/notes.md", 1, 0)]);
    t.git.trees.borrow_mut().insert(TIP.into(), T1.into());
    t.certify("spira", T1, gate::cert::Source::Round, "-");
    t.lc_row("sp-z", "CERTIFIED", TIP, 100);
    assert_eq!(hand_land(&t, &["--dry-run"]), 0, "{}", t.err());
    assert!(!t.out().contains("will build the release"), "{}", t.out());
    assert_eq!(hand_land(&t, &["--round", "wait"]), 0, "{}", t.err());
    assert!(build_calls(&t).is_empty(), "{:?}", build_calls(&t));
    assert_eq!(t.landed_ref().as_deref(), Some(TIP));
    let rel = release_argv(&t).join("\n");
    let bins = t.s().releases.clone().unwrap().join("b0/bin");
    assert!(
        rel.contains(&format!("--bin-dir {}", bins.display())),
        "{rel}"
    );
}

#[test_id(t8fvhai)]
#[test]
fn a_base_that_moved_during_the_build_refuses_before_any_round_is_voided() {
    let mut t = world();
    t.lib.s.home_repo = "spira".into();
    release_in_force(&t);
    let git: *const FGit = &t.git;
    // SAFETY: the world outlives the verb that builds.
    *t.scripts.on_build.borrow_mut() = Some(Box::new(move || {
        unsafe { &*git }.set("refs/heads/local/main", "b9")
    }));
    assert_eq!(hand_land(&t, &["--round", "wait"]), 1, "{}", t.out());
    assert!(
        t.err().contains("moved to b9") && t.err().contains("rebase the tip"),
        "{}",
        t.err()
    );
    assert!(
        t.qfile("round").exists() && !t.lc.has("abandon-batch"),
        "the round was left alone"
    );
    assert!(!t.qfile("cut-hold").exists());
}

fn synced_tree(t: &T) -> PathBuf {
    let calls: Vec<String> = t
        .scripts
        .calls
        .borrow()
        .iter()
        .filter_map(|c| c.strip_prefix("boundary-sync "))
        .map(str::to_string)
        .collect();
    assert_eq!(calls.len(), 1, "{calls:?}");
    PathBuf::from(&calls[0])
}

fn tree_at(t: &T, tree: &Path, sha: &str) {
    assert_eq!(
        t.git
            .refs
            .borrow()
            .get(&format!("{}:HEAD", tree.display()))
            .map(String::as_str),
        Some(sha),
        "{}",
        tree.display()
    );
}

#[test_id(tbs2k9m)]
#[test]
fn a_text_only_hand_landing_with_no_worktree_syncs_the_boundary_from_a_tree_at_the_tip() {
    let mut t = round_world();
    t.lib.s.home_repo = "spira".into();
    release_in_force_at(&t, "b0");
    t.git.set("HEAD", TIP);
    t.git.ancestor("b0", TIP);
    t.git.stat("b0", TIP, &[("docs/notes.md", 1, 0)]);
    t.git.trees.borrow_mut().insert(TIP.into(), T1.into());
    t.certify("spira", T1, gate::cert::Source::Round, "-");
    t.lc_row("sp-z", "CERTIFIED", TIP, 100);
    assert_eq!(hand_land(&t, &["--round", "wait"]), 0, "{}", t.err());
    assert!(build_calls(&t).is_empty());
    tree_at(&t, &synced_tree(&t), TIP);
}

#[test_id(tbs4q7w)]
#[test]
fn a_hand_landing_that_built_the_tip_syncs_the_boundary_from_the_build_tree() {
    let (t, _keep) = certified_harness_world();
    assert_eq!(hand_land(&t, &["--round", "wait"]), 0, "{}", t.err());
    assert_eq!(build_calls(&t).len(), 1);
    let tree = synced_tree(&t);
    assert!(
        build_calls(&t)[0].contains(&tree.display().to_string()),
        "{tree:?}"
    );
    tree_at(&t, &tree, TIP);
}

#[test_id(tbs7d3c)]
#[test]
fn a_boundary_sync_that_cannot_check_out_the_head_says_so_and_never_reads_the_registered_path() {
    let mut t = round_world();
    t.lib.s.home_repo = "spira".into();
    release_in_force_at(&t, "b0");
    t.git.set("HEAD", TIP);
    t.git.ancestor("b0", TIP);
    t.git.stat("b0", TIP, &[("docs/notes.md", 1, 0)]);
    t.git.trees.borrow_mut().insert(TIP.into(), T1.into());
    t.certify("spira", T1, gate::cert::Source::Round, "-");
    t.lc_row("sp-z", "CERTIFIED", TIP, 100);
    *t.git.add_refused.borrow_mut() = Some(TIP.into());
    hand_land(&t, &["--round", "wait"]);
    assert!(
        t.err()
            .contains("boundary.sh sync failed (cannot check out"),
        "{}",
        t.err()
    );
    assert!(!t
        .scripts
        .calls
        .borrow()
        .iter()
        .any(|c| c.starts_with("boundary-sync")));
}

const SECRET: &str = "sentinel-secret-9f3a";

fn scheduler_env() -> Vec<(String, String)> {
    [
        ("AWS_ACCESS_KEY_ID", "sched-key-id"),
        ("AWS_SECRET_ACCESS_KEY", SECRET),
        ("SPIRA_RELEASE", "sched/release"),
        ("SPIRA_RUN", "sched/run"),
    ]
    .map(|(k, v)| (k.to_string(), v.to_string()))
    .to_vec()
}

fn with_scheduler_env(t: &T) {
    super::AMBIENT.with(|a| a.borrow_mut().clear());
    super::SEEN.with(|s| s.borrow_mut().clear());
    *t.env.scheduler.borrow_mut() = Some(Ok(scheduler_env()));
}

fn steps_run_in_the_schedulers_environment(steps: &[&str]) {
    let seen = super::SEEN.with(|s| s.borrow().clone());
    for step in steps {
        let envs: Vec<_> = seen.iter().filter(|(s, _)| s == step).collect();
        assert!(!envs.is_empty(), "{step} never ran: {seen:?}");
        for (_, env) in envs {
            assert_eq!(env, &scheduler_env(), "{step} ran in another environment");
        }
    }
}

fn needs_a_release_world() -> (T, testkit::TempDir) {
    let (t, keep) = certified_harness_world();
    with_scheduler_env(&t);
    (t, keep)
}

#[test_id(tfw3k8e)]
#[test]
fn a_subvert_hand_landing_builds_verifies_and_activates_in_the_schedulers_environment() {
    let (t, _keep) = needs_a_release_world();
    assert_eq!(hand_land(&t, &["--round", "subvert"]), 0, "{}", t.err());
    steps_run_in_the_schedulers_environment(&[
        "build",
        "release verify",
        "release activate",
        "fresh-read",
    ]);
    assert_eq!(t.landed_ref().as_deref(), Some(TIP));
}

#[test_id(tm2z7qc)]
#[test]
fn a_wait_hand_landing_with_no_round_open_runs_its_steps_in_the_schedulers_environment() {
    let (t, _keep) = certified_harness_world();
    with_scheduler_env(&t);
    assert_eq!(hand_land(&t, &["--round", "wait"]), 0, "{}", t.err());
    steps_run_in_the_schedulers_environment(&[
        "build",
        "release verify",
        "release activate",
        "fresh-read",
    ]);
    assert_eq!(t.landed_ref().as_deref(), Some(TIP));
}

#[test_id(tr9d1xn)]
#[test]
fn a_scheduler_environment_that_cannot_be_read_refuses_before_anything_is_touched() {
    let (t, _keep) = needs_a_release_world();
    *t.env.scheduler.borrow_mut() = Some(Err(
        "spira-runtime-prod.service has no running process".into()
    ));
    assert_ne!(hand_land(&t, &["--round", "subvert"]), 0);
    assert!(t.err().contains("cannot read the scheduler's environment: spira-runtime-prod.service has no running process"), "{}", t.err());
    assert_eq!(t.landed_ref().as_deref(), Some("b0"));
    assert!(!t.lc.has("abandon-batch"), "no round was voided");
    assert!(build_calls(&t).is_empty() && !t.qfile("cut-hold").exists());
    assert!(
        super::SEEN.with(|s| s.borrow().is_empty()),
        "no step ran in any environment"
    );
}

fn hand_land_samples(t: &T, extra: &[&str]) -> Vec<(Option<String>, f64)> {
    let (_, got) = spira_otel::metrics::fixture::capture(|s| {
        crate::telemetry::run(s, Some("hand-land"), || hand_land(t, extra))
    });
    got.iter()
        .filter(|c| c.name == crate::telemetry::HAND_LAND)
        .map(|c| (c.label("repo").map(String::from), c.value))
        .collect()
}

#[test_id(tk5s0uv)]
#[test]
fn a_landed_hand_landing_pushes_one_seconds_sample_for_its_repo_and_a_refused_one_none() {
    let (t, _keep) = needs_a_release_world();
    let landed = hand_land_samples(&t, &["--round", "subvert"]);
    assert_eq!(landed.len(), 1, "{landed:?}");
    assert_eq!(landed[0].0.as_deref(), Some("spira"));
    let (refused, _k) = needs_a_release_world();
    *refused.env.scheduler.borrow_mut() = Some(Err("unreadable".into()));
    assert_eq!(hand_land_samples(&refused, &["--round", "subvert"]), []);
}

#[test_id(tz4b8hj)]
#[test]
fn a_hand_landing_prints_and_logs_no_line_holding_the_backup_secret() {
    let (t, _keep) = needs_a_release_world();
    assert_eq!(hand_land(&t, &["--round", "subvert"]), 0, "{}", t.err());
    let recs = t.round_events();
    for (what, text) in [
        ("out", t.out()),
        ("err", t.err()),
        ("landing log", t.landing_log()),
        ("records", format!("{recs:?}")),
    ] {
        assert!(!text.contains(SECRET), "{what} holds the secret");
    }
    assert!(
        !t.out().is_empty() && t.landing_log().contains("HAND-LAND"),
        "positive control: the verb printed and logged"
    );
}

const SNAPSHOT: &str = "5555555555555555555555555555555555555555";
const SNAPSHOT_TREE: &str = "6666666666666666666666666666666666666666";

fn bind_release(t: &T, release: &str, commit: &str, tree: &str) {
    ::release::bind::save(
        &::release::deploy::state_dir(&t.s().run),
        &::release::bind::Binding {
            release: release.into(),
            commit: commit.into(),
            tree: tree.into(),
        },
    )
    .unwrap();
}

/// Release `r0` is in force, is no commit of the harness repository, and is bound to `SNAPSHOT`,
/// whose tree is the one recorded. `TIP` descends from `SNAPSHOT` by a text change.
fn bound_world() -> T {
    let mut t = round_world();
    t.lib.s.home_repo = "spira".into();
    release_in_force_at(&t, "r0");
    t.git.set("HEAD", TIP);
    t.git.ancestor("b0", TIP);
    t.git.ancestor(SNAPSHOT, TIP);
    t.git.stat(SNAPSHOT, TIP, &[("docs/notes.md", 1, 0)]);
    t.git
        .trees
        .borrow_mut()
        .insert(SNAPSHOT.into(), SNAPSHOT_TREE.into());
    t.git.trees.borrow_mut().insert(TIP.into(), T1.into());
    bind_release(&t, "r0", SNAPSHOT, SNAPSHOT_TREE);
    t
}

fn lent(t: &T) -> Result<Option<PathBuf>, String> {
    t.with_world(|w| crate::ops::land::lent_bins(w, t.s(), "spira", Path::new("repo"), TIP))
}

fn by_tree(t: &T) -> Result<Option<PathBuf>, String> {
    t.with_world(|w| crate::ops::land::tree_bins(w, t.s(), "spira", Path::new("repo"), TIP))
}

#[test_id(t6mzf9o)]
#[test]
fn a_text_only_tip_lands_on_the_binaries_of_a_release_bound_to_its_ancestor() {
    let t = bound_world();
    t.certify("spira", T1, gate::cert::Source::Round, "-");
    t.lc_row("sp-z", "CERTIFIED", TIP, 100);
    assert_eq!(hand_land(&t, &["--dry-run"]), 0, "{}", t.err());
    assert!(!t.out().contains("will build the release"), "{}", t.out());
    assert_eq!(hand_land(&t, &["--round", "wait"]), 0, "{}", t.err());
    assert!(build_calls(&t).is_empty(), "{:?}", build_calls(&t));
    assert_eq!(t.landed_ref().as_deref(), Some(TIP));
    let bins = t.s().releases.clone().unwrap().join("r0/bin");
    let rel = release_argv(&t).join("\n");
    assert!(
        rel.contains(&format!("--bin-dir {}", bins.display())),
        "{rel}"
    );
    let said = t.err();
    assert!(
        said.contains("r0's tested binaries") && said.contains(&format!("bound to {SNAPSHOT}")),
        "{said}"
    );
}

#[test_id(tt8dtnv)]
#[test]
fn a_head_with_the_tree_of_a_bound_commit_lands_on_that_releases_binaries_with_no_build() {
    let t = bound_world();
    t.git
        .trees
        .borrow_mut()
        .insert(TIP.into(), SNAPSHOT_TREE.into());
    t.git.stat(SNAPSHOT, TIP, &[("src/main.rs", 1, 0)]);
    t.certify("spira", SNAPSHOT_TREE, gate::cert::Source::Round, "-");
    t.lc_row("sp-z", "CERTIFIED", TIP, 100);

    let bins = by_tree(&t).unwrap().unwrap();
    assert_eq!(bins, t.s().releases.clone().unwrap().join("r0/bin"));
    assert_eq!(hand_land(&t, &["--dry-run"]), 0, "{}", t.err());
    assert!(!t.out().contains("will build the release"), "{}", t.out());
}

#[test_id(td75ius)]
#[test]
fn a_text_only_tip_with_no_binding_is_refused_as_before() {
    let t = bound_world();
    ::release::bind::delete(&::release::deploy::state_dir(&t.s().run), "r0").unwrap();
    assert_eq!(
        lent(&t).unwrap_err(),
        "the release in force (r0) is not a commit of this repository"
    );
    assert!(by_tree(&t).unwrap_err().contains("no release has"));
}

#[test_id(tpe9dln)]
#[test]
fn a_binding_whose_commit_has_another_tree_than_recorded_lends_nothing_and_names_the_binding() {
    let t = bound_world();
    t.git.trees.borrow_mut().insert(
        SNAPSHOT.into(),
        "7777777777777777777777777777777777777777".into(),
    );
    for why in [lent(&t).unwrap_err(), by_tree(&t).unwrap_err()] {
        assert!(
            why.contains("the binding of release r0") && why.contains(SNAPSHOT_TREE),
            "{why}"
        );
    }
}

#[test_id(tqw8auo)]
#[test]
fn a_binding_whose_commit_no_longer_resolves_lends_nothing_and_names_the_binding() {
    let t = bound_world();
    bind_release(&t, "r0", "gone", SNAPSHOT_TREE);
    for why in [lent(&t).unwrap_err(), by_tree(&t).unwrap_err()] {
        assert!(
            why.contains("the binding of release r0") && why.contains("gone"),
            "{why}"
        );
    }
}

#[test_id(tiwowkh)]
#[test]
fn a_bound_successor_that_touches_a_non_text_path_lends_nothing() {
    let t = bound_world();
    t.git.stat(SNAPSHOT, TIP, &[("src/main.rs", 1, 0)]);
    let why = lent(&t).unwrap_err();
    assert!(
        why.contains("touches non-text paths") && why.contains(SNAPSHOT),
        "{why}"
    );
}

#[test_id(t8xd1s8)]
#[test]
fn a_bound_commit_that_is_not_an_ancestor_of_the_head_lends_nothing() {
    let t = bound_world();
    t.git.anc.borrow_mut().clear();
    let why = lent(&t).unwrap_err();
    assert!(why.contains("is not an ancestor of"), "{why}");
}

#[test_id(ttiiv07)]
#[test]
fn a_submitted_text_only_tip_lands_by_lint_on_the_binaries_of_a_bound_release() {
    let mut t = T::new(LandMode::QueueLocal);
    t.lib.s.home_repo = "spira".into();
    t.lib.s.text_only.push("README.md".into());
    text_branch(&t, &[("README.md", 1, 0)]);
    release_in_force_at(&t, "r0");
    t.git.ancestor(SNAPSHOT, "t1");
    t.git.stat(SNAPSHOT, "t1", &[("README.md", 1, 0)]);
    t.git
        .trees
        .borrow_mut()
        .insert(SNAPSHOT.into(), SNAPSHOT_TREE.into());
    bind_release(&t, "r0", SNAPSHOT, SNAPSHOT_TREE);

    assert_eq!(t.run(&["submit", "spira/sp-a"]), 0, "{}", t.err());

    assert_eq!(t.landed_ref().as_deref(), Some("t1"));
    assert!(
        t.out()
            .contains("sp-a is text-only: lands by lint, no round"),
        "{}",
        t.out()
    );
    assert!(!t.err().contains("cannot land by lint"), "{}", t.err());
    let calls = t.scripts.calls.borrow().join("\n");
    assert!(!calls.contains("gate "), "{calls}");
}

#[test_id(tjrw9q6)]
#[test]
fn a_hand_landing_of_the_home_repository_whose_runtime_is_managed_apart_builds_nothing() {
    let (mut t, _keep) = certified_harness_world();
    t.lib.s.home_ships_release = Some(false);
    let before = fs::read_link(t.s().releases.clone().unwrap().join("current")).unwrap();
    assert_eq!(hand_land(&t, &["--dry-run"]), 0, "{}", t.err());
    assert!(!t.out().contains("will build the release"), "{}", t.out());
    assert_eq!(hand_land(&t, &["--round", "wait"]), 0, "{}", t.err());
    assert!(build_calls(&t).is_empty(), "{:?}", build_calls(&t));
    assert!(release_argv(&t).is_empty(), "{:?}", release_argv(&t));
    assert_eq!(t.landed_ref().as_deref(), Some(TIP));
    assert_eq!(
        fs::read_link(t.s().releases.clone().unwrap().join("current")).unwrap(),
        before
    );
}

#[test_id(tft3ttp)]
#[test]
fn a_hand_landing_of_the_home_repository_with_the_key_unregistered_is_refused_naming_it() {
    let (mut t, _keep) = certified_harness_world();
    t.lib.s.home_ships_release = None;
    assert_ne!(hand_land(&t, &["--round", "wait"]), 0);
    assert!(
        t.err().contains("SPIRA_HOME_REPO_SHIPS_RELEASE"),
        "{}",
        t.err()
    );
    assert_ne!(t.landed_ref().as_deref(), Some(TIP));
}
