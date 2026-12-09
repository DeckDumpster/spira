use super::*;

fn names(acts: &[Act]) -> Vec<&str> {
    acts.iter().map(|a| a.effect.as_str()).collect()
}

fn leg_of_act(a: &Act) -> Leg {
    serde_json::from_str(&a.input).expect("an act's input is its Leg")
}

fn bead(id: &str) -> BeadRow {
    BeadRow {
        id: id.into(),
        repo: "r".into(),
        handed_on: true,
        priority: 2,
        version: 4,
        ..BeadRow::default()
    }
}

fn branch(id: &str) -> Branch {
    Branch {
        br: format!("spira/{id}"),
        tip: format!("tip-{id}"),
        bead: Some(bead(id)),
        ..Branch::default()
    }
}

fn snap(branches: Vec<Branch>) -> Snapshot {
    Snapshot {
        forge_enabled: true,
        at: 500,
        repos: vec![Repo {
            name: "r".into(),
            path: "r".into(),
            landref: "origin/main".into(),
            base_fq: "refs/remotes/origin/main".into(),
            base_sha: "base1".into(),
            branches,
            ..Repo::default()
        }],
        in_flight: None,
    }
}

fn state_of(c: &Carry, br: &str) -> Option<State> {
    c.branches.get(br).map(|b| b.state)
}

fn carry_with(br: &str, state: State) -> Carry {
    Carry {
        branches: [(
            br.to_string(),
            BranchCarry {
                state,
                ..BranchCarry::default()
            },
        )]
        .into(),
        ..Carry::default()
    }
}

fn leg(pr_state: PrState) -> Leg {
    Leg {
        repo: "r".into(),
        path: "r".into(),
        landref: "origin/main".into(),
        base_fq: "refs/remotes/origin/main".into(),
        base_sha: "base1".into(),
        br: "spira/a".into(),
        id: "a".into(),
        tip: "tip-a".into(),
        pr_state,
        version: 4,
        cause: String::new(),
    }
}

fn input(l: &Leg) -> String {
    serde_json::to_string(l).unwrap()
}

fn outcome(from: State, effect: &str, ok: bool, body: &str, pr: PrState) -> (Carry, Vec<Act>) {
    on_outcome(
        &carry_with("spira/a", from),
        effect,
        &input(&leg(pr)),
        ok,
        body,
    )
}

#[test_id(t5ncs6g)]
#[test]
fn a_snapshot_with_the_forge_off_changes_nothing() {
    let mut s = snap(vec![branch("a")]);
    s.forge_enabled = false;
    let c = carry_with("spira/a", State::Pushing);
    assert_eq!(decide(&c, &s), (c, vec![]));
}

#[test_id(tbjxijg)]
#[test]
fn a_handed_on_branch_with_no_pr_is_rebased_under_a_key_of_branch_and_base() {
    let (c, acts) = decide(&Carry::default(), &snap(vec![branch("a")]));
    assert_eq!(names(&acts), [REBASE]);
    assert_eq!(acts[0].key, "spira/a/base1");
    assert_eq!(leg_of_act(&acts[0]).tip, "tip-a");
    assert_eq!(state_of(&c, "spira/a"), Some(State::Rebasing));
}

#[test_id(tolr3nr)]
#[test]
fn a_branch_with_no_bead_or_one_not_handed_on_is_ignored() {
    let mut orphan = branch("a");
    orphan.bead = None;
    let mut held = branch("b");
    held.bead.as_mut().unwrap().handed_on = false;
    let (c, acts) = decide(&Carry::default(), &snap(vec![orphan, held]));
    assert!(acts.is_empty() && c.branches.is_empty());
}

#[test_id(tj7eq16)]
#[test]
fn a_bead_of_another_repo_or_one_superseded_is_not_rebased() {
    let mut other = branch("a");
    other.bead.as_mut().unwrap().repo = "elsewhere".into();
    let mut gone = branch("b");
    gone.bead.as_mut().unwrap().superseded = true;
    assert!(decide(&Carry::default(), &snap(vec![other, gone]))
        .1
        .is_empty());
}

#[test_id(tmsju78)]
#[test]
fn a_branch_not_handed_on_but_merged_on_the_forge_is_delivered_at_its_merge_sha() {
    let mut b = branch("a");
    b.bead.as_mut().unwrap().handed_on = false;
    b.pr_state = PrState::Merged;
    b.merge_sha = Some("m1".into());
    let (_, acts) = decide(&Carry::default(), &snap(vec![b]));
    assert_eq!(names(&acts), [DELIVER_PR_MERGED]);
    assert_eq!(acts[0].key, "a/m1");
    assert_eq!(leg_of_act(&acts[0]).tip, "m1");
}

#[test_id(t34pi3v)]
#[test]
fn a_merged_pr_with_no_merge_sha_is_delivered_at_the_base_and_the_branch_is_done() {
    let mut b = branch("a");
    b.pr_state = PrState::Merged;
    let (c, acts) = decide(&Carry::default(), &snap(vec![b]));
    assert_eq!(acts[0].key, "a/base1");
    assert_eq!(state_of(&c, "spira/a"), Some(State::Done));
}

#[test_id(t4hzmxx)]
#[test]
fn a_closed_unmerged_pr_ends_the_branch_without_a_rebase() {
    let mut b = branch("a");
    b.pr_state = PrState::Closed;
    let (c, acts) = decide(&Carry::default(), &snap(vec![b]));
    assert!(acts.is_empty());
    assert_eq!(state_of(&c, "spira/a"), Some(State::Done));
}

#[test_id(tlq7r7v)]
#[test]
fn a_branch_whose_content_is_already_on_the_base_is_delivered_by_content() {
    let mut b = branch("a");
    b.content_on_base = true;
    let (c, acts) = decide(&Carry::default(), &snap(vec![b]));
    assert_eq!(names(&acts), [DELIVER_BY_CONTENT]);
    assert_eq!(acts[0].key, "a/4");
    assert!(c.branches.is_empty());
}

#[test_id(tc0kebh)]
#[test]
fn a_branch_a_live_holder_works_is_left_alone_and_its_carry_kept() {
    let mut b = branch("a");
    b.holder_alive = true;
    let carry = carry_with("spira/a", State::Done);
    let (c, acts) = decide(&carry, &snap(vec![b]));
    assert!(acts.is_empty());
    assert_eq!(c, carry);
}

#[test_id(tyv2toq)]
#[test]
fn a_branch_mid_leg_is_kept_while_its_leg_is_in_flight_and_restarted_when_it_is_not() {
    let carry = carry_with("spira/a", State::Confining);
    let mut s = snap(vec![branch("a")]);
    s.in_flight = Some(["spira/a".to_string()].into());
    let (c, acts) = decide(&carry, &s);
    assert!(acts.is_empty());
    assert_eq!(state_of(&c, "spira/a"), Some(State::Confining));
    s.in_flight = Some(Default::default());
    let (c, acts) = decide(&carry, &s);
    assert_eq!(names(&acts), [REBASE]);
    assert_eq!(state_of(&c, "spira/a"), Some(State::Rebasing));
}

#[test_id(teqrkgt)]
#[test]
fn another_open_pr_makes_a_bare_branch_wait_for_it_by_the_lowest_number() {
    let mut s = snap(vec![branch("a")]);
    s.repos[0].open_prs = vec![
        OpenPr {
            number: 9,
            br: "spira/z".into(),
        },
        OpenPr {
            number: 5,
            br: "spira/y".into(),
        },
        OpenPr {
            number: 1,
            br: "spira/a".into(),
        },
    ];
    let (c, acts) = decide(&Carry::default(), &s);
    assert!(acts.is_empty());
    assert_eq!(
        c.waits["a"],
        Waits {
            number: 5,
            br: "spira/y".into()
        }
    );
}

#[test_id(tvdeoxz)]
#[test]
fn an_unreadable_pr_list_holds_a_bare_branch_back() {
    let mut s = snap(vec![branch("a")]);
    s.repos[0].open_prs_unreadable = true;
    let (c, acts) = decide(&Carry::default(), &s);
    assert!(acts.is_empty() && c.branches.is_empty());
}

#[test_id(t6x0a74)]
#[test]
fn an_open_pr_behind_the_base_is_rebased_and_counts_a_refresh() {
    let mut b = branch("a");
    b.pr_state = PrState::Open;
    b.behind = true;
    let (c, acts) = decide(&Carry::default(), &snap(vec![b.clone()]));
    assert_eq!(names(&acts), [REBASE]);
    assert_eq!(c.branches["spira/a"].refreshes, 1);
    b.behind = false;
    assert!(decide(&Carry::default(), &snap(vec![b])).1.is_empty());
}

#[test_id(tmnewgo)]
#[test]
fn an_open_pr_that_has_been_refreshed_to_the_cap_asks_a_hand_instead() {
    let mut b = branch("a");
    b.pr_state = PrState::Open;
    b.behind = true;
    let carry = Carry {
        branches: [(
            "spira/a".to_string(),
            BranchCarry {
                refreshes: 5,
                ..BranchCarry::default()
            },
        )]
        .into(),
        ..Carry::default()
    };
    let (c, acts) = decide_with(&carry, &snap(vec![b.clone()]), 5);
    assert_eq!(names(&acts), [ASK]);
    assert_eq!(leg_of_act(&acts[0]).cause, "a: spira/a refreshed 5 times");
    assert_eq!(state_of(&c, "spira/a"), Some(State::Done));
    assert_eq!(names(&decide_with(&carry, &snap(vec![b]), 6).1), [REBASE]);
}

#[test_id(tp3s2cz)]
#[test]
fn branches_are_taken_by_priority_then_by_the_earlier_close() {
    let mut a = branch("a");
    a.bead.as_mut().unwrap().priority = 3;
    let mut b = branch("b");
    b.bead.as_mut().unwrap().priority = 1;
    b.bead.as_mut().unwrap().closed_at_ms = Some(20);
    let mut c = branch("c");
    c.bead.as_mut().unwrap().priority = 1;
    c.bead.as_mut().unwrap().closed_at_ms = Some(10);
    let (_, acts) = decide(&Carry::default(), &snap(vec![a, b, c]));
    let ids: Vec<_> = acts.iter().map(|a| leg_of_act(a).id).collect();
    assert_eq!(ids, ["c", "b", "a"]);
}

#[test_id(tia7ihw)]
#[test]
fn a_prs_status_keeps_the_time_it_has_had_that_status_since() {
    let mut b = branch("a");
    b.pr_state = PrState::Open;
    b.pr = Some(PrRead {
        number: 3,
        status: PrStatus::Running,
        since: 500,
    });
    let (c, _) = decide(&Carry::default(), &snap(vec![b.clone()]));
    assert_eq!(c.prs["a"].since, 500);
    let mut later = snap(vec![b.clone()]);
    later.at = 900;
    let (c2, _) = decide(&c, &later);
    assert_eq!(c2.prs["a"].since, 500);
    b.pr = Some(PrRead {
        number: 3,
        status: PrStatus::Green,
        since: 900,
    });
    let mut changed = snap(vec![b]);
    changed.at = 900;
    let (c3, _) = decide(&c, &changed);
    assert_eq!(c3.prs["a"].since, 900);
}

#[test_id(tco3hqi)]
#[test]
fn a_rebase_that_went_clean_asks_for_the_confine_check_on_the_tip() {
    let (c, acts) = outcome(
        State::Rebasing,
        REBASE,
        true,
        r#"{"outcome":"ok"}"#,
        PrState::None,
    );
    assert_eq!(names(&acts), [CONFINE]);
    assert_eq!(acts[0].key, "a/tip-a");
    assert_eq!(state_of(&c, "spira/a"), Some(State::Confining));
}

#[test_id(tftp9lz)]
#[test]
fn a_rebase_that_conflicted_reopens_the_bead_with_the_conflict_as_its_cause() {
    let body = r#"{"outcome":"conflict","detail":"file x"}"#;
    let (c, acts) = outcome(State::Rebasing, REBASE, true, body, PrState::None);
    assert_eq!(names(&acts), [REOPEN]);
    assert_eq!(acts[0].key, "a/rebase-conflict");
    assert_eq!(
        leg_of_act(&acts[0]).cause,
        "rebase-conflict: conflict: file x"
    );
    assert_eq!(state_of(&c, "spira/a"), Some(State::Done));
}

#[test_id(tjzfjnx)]
#[test]
fn a_rebase_that_failed_or_answered_nonsense_ends_the_branch_quietly() {
    for (ok, body) in [(false, "boom"), (true, "not json")] {
        let (c, acts) = outcome(State::Rebasing, REBASE, ok, body, PrState::None);
        assert!(acts.is_empty());
        assert_eq!(state_of(&c, "spira/a"), Some(State::Done));
    }
}

#[test_id(t4thm5k)]
#[test]
fn a_confine_that_passed_force_pushes_and_one_that_found_a_violation_reopens() {
    let (c, acts) = outcome(
        State::Confining,
        CONFINE,
        true,
        r#"{"status":0,"detail":""}"#,
        PrState::None,
    );
    assert_eq!(names(&acts), [FORCE_PUSH]);
    assert_eq!(acts[0].key, "spira/a/tip-a");
    assert_eq!(state_of(&c, "spira/a"), Some(State::Pushing));
    let (c, acts) = outcome(
        State::Confining,
        CONFINE,
        true,
        r#"{"status":2,"detail":"touched y"}"#,
        PrState::None,
    );
    assert_eq!(names(&acts), [REOPEN]);
    assert_eq!(leg_of_act(&acts[0]).cause, "confine-violation: 2 touched y");
    assert_eq!(state_of(&c, "spira/a"), Some(State::Done));
}

#[test_id(td6uegm)]
#[test]
fn a_confine_with_any_other_answer_or_a_failure_is_inconclusive_and_ends_the_branch() {
    for (ok, body) in [
        (true, r#"{"status":5,"detail":""}"#),
        (true, "junk"),
        (false, "x"),
    ] {
        let (c, acts) = outcome(State::Confining, CONFINE, ok, body, PrState::None);
        assert!(acts.is_empty(), "{body}");
        assert_eq!(state_of(&c, "spira/a"), Some(State::Done));
    }
}

#[test_id(tv4dtms)]
#[test]
fn a_push_for_a_branch_with_no_pr_creates_one_and_for_one_with_a_pr_arms_its_automerge() {
    let (c, acts) = outcome(State::Pushing, FORCE_PUSH, true, "", PrState::None);
    assert_eq!(
        (names(&acts), acts[0].key.as_str()),
        (vec![PR_CREATE], "r/spira/a")
    );
    assert_eq!(state_of(&c, "spira/a"), Some(State::PrOpen));
    let (_, acts) = outcome(State::Pushing, FORCE_PUSH, true, "", PrState::Open);
    assert_eq!(names(&acts), [PR_AUTOMERGE]);
}

#[test_id(tugdpu2)]
#[test]
fn a_push_that_failed_ends_the_branch() {
    let (c, acts) = outcome(State::Pushing, FORCE_PUSH, false, "lease", PrState::None);
    assert!(acts.is_empty());
    assert_eq!(state_of(&c, "spira/a"), Some(State::Done));
}

#[test_id(tzwomky)]
#[test]
fn a_created_pr_is_armed_whatever_the_answer_and_an_armed_one_ends_the_branch() {
    for ok in [true, false] {
        let (c, acts) = outcome(State::PrOpen, PR_CREATE, ok, "", PrState::None);
        assert_eq!(names(&acts), [PR_AUTOMERGE]);
        assert_eq!(state_of(&c, "spira/a"), Some(State::PrOpen));
    }
    let (c, acts) = outcome(State::PrOpen, PR_AUTOMERGE, true, "", PrState::None);
    assert!(acts.is_empty());
    assert_eq!(state_of(&c, "spira/a"), Some(State::Done));
}

#[test_id(tghgbx3)]
#[test]
fn an_outcome_lost_at_restart_unreadable_input_or_for_an_unknown_branch_changes_nothing() {
    let before = carry_with("spira/a", State::Rebasing);
    let l = input(&leg(PrState::None));
    let lost = on_outcome(&before, REBASE, &l, false, runtime::engine::LOST_AT_RESTART);
    assert_eq!(lost, (before.clone(), vec![]));
    assert_eq!(
        on_outcome(&before, REBASE, "junk", true, "{}"),
        (before.clone(), vec![])
    );
    let mut other = leg(PrState::None);
    other.br = "spira/zz".into();
    assert_eq!(
        on_outcome(&before, REBASE, &input(&other), true, r#"{"outcome":"ok"}"#),
        (before, vec![])
    );
}

#[test_id(tf94mzw)]
#[test]
fn an_outcome_for_an_effect_the_state_did_not_ask_for_changes_nothing() {
    let before = carry_with("spira/a", State::Pushing);
    let got = on_outcome(
        &before,
        REBASE,
        &input(&leg(PrState::None)),
        true,
        r#"{"outcome":"ok"}"#,
    );
    assert_eq!(got, (before, vec![]));
}

#[test_id(t9sozif)]
#[test]
fn the_state_table_allows_its_rows_and_refuses_the_rest_naming_the_state() {
    assert_eq!(
        step(State::Start, Trigger::PrOpenOrNone),
        Ok(State::Rebasing)
    );
    let refused = step(State::Pushing, Trigger::RebaseOk).unwrap_err();
    assert!(
        refused.contains("pushing") && refused.contains("RebaseOk"),
        "{refused}"
    );
    for (from, on, to) in TABLE {
        assert_eq!(step(*from, *on), Ok(*to));
    }
}

#[test_id(tu1l4mn)]
#[test]
fn the_exit_codes_name_each_way_a_leg_ends_and_nothing_for_a_step_that_goes_on() {
    assert_eq!(exit_code(State::Start, Trigger::PrMerged), Some(7));
    assert_eq!(exit_code(State::Confining, Trigger::Violation), Some(2));
    assert_eq!(exit_code(State::PrOpen, Trigger::PrArmed), Some(0));
    assert_eq!(exit_code(State::Rebasing, Trigger::RebaseOk), None);
}

#[test_id(tuezepq)]
#[test]
fn every_row_that_ends_a_branch_has_an_exit_code() {
    for (from, on, to) in TABLE {
        assert_eq!(
            *to == State::Done,
            exit_code(*from, *on).is_some(),
            "{from:?} {on:?}"
        );
    }
}

#[test_id(t6ob2bi)]
#[test]
fn pr_checks_read_as_unread_running_green_or_red() {
    assert_eq!(checks_status(""), PrStatus::Unread);
    assert_eq!(
        checks_status("COMPLETED SUCCESS\nIN_PROGRESS"),
        PrStatus::Running
    );
    assert_eq!(
        checks_status("COMPLETED SUCCESS\nCOMPLETED SKIPPED\nCOMPLETED NEUTRAL"),
        PrStatus::Green
    );
    assert_eq!(
        checks_status("COMPLETED SUCCESS\nCOMPLETED FAILURE"),
        PrStatus::Red
    );
    assert_eq!(checks_status("COMPLETED"), PrStatus::Red);
}

#[test_id(th6me61)]
#[test]
fn the_landing_task_boots_with_a_tick_on_its_own_stream() {
    let (name, stream, kind) = Landing::boot();
    assert_eq!(
        (name, stream, kind.tag.as_str()),
        ("landing/boot", STREAM, TICK)
    );
}

#[test_id(t8rrq8u)]
#[test]
fn a_snapshot_with_nothing_in_it_asks_landing_for_nothing() {
    assert!(decide(&Default::default(), &Default::default())
        .1
        .is_empty());
}

mod handler {
    use std::collections::BTreeMap;

    use runtime::event::Mode;
    use runtime::taskrig::TaskRig;

    use crate::landing;

    fn rig(reg: runtime::event::Registration) -> TaskRig {
        TaskRig::new(1, reg.with_mode(Mode::Act)).expect("the rig boots")
    }

    #[test_id(tj67q1k)]
    #[test]
    fn landing_asks_to_rebase_a_handed_on_branch_the_observe_answered_and_goes_on_to_confine_it() {
        let snap = landing::Snapshot {
            forge_enabled: true,
            at: 1,
            repos: vec![landing::Repo {
                name: "r".into(),
                path: "r".into(),
                base_sha: "b".into(),
                branches: vec![landing::Branch {
                    br: "spira/a".into(),
                    tip: "t".into(),
                    bead: Some(landing::BeadRow {
                        id: "a".into(),
                        repo: "r".into(),
                        handed_on: true,
                        ..Default::default()
                    }),
                    ..Default::default()
                }],
                ..Default::default()
            }],
            in_flight: None,
        };
        let answer = serde_json::to_string(&snap).unwrap();
        let mut rig = rig(landing::Landing::new(BTreeMap::new()).registration())
            .double(landing::OBSERVE, move |_| Ok(answer.clone()))
            .double(landing::REBASE, |_| Ok(r#"{"outcome":"ok"}"#.into()))
            .double(landing::CONFINE, |_| {
                Ok(r#"{"status":2,"detail":"x"}"#.into())
            })
            .double(landing::REOPEN, |_| Ok(String::new()));
        let (_, stream, kind) = landing::Landing::boot();
        rig.tick(stream, kind).unwrap();
        let asked: Vec<&str> = rig.requested().iter().map(|r| r.name.as_str()).collect();
        for effect in [landing::REBASE, landing::CONFINE, landing::REOPEN] {
            assert!(asked.contains(&effect), "{effect} not in {asked:?}");
        }
    }
}
