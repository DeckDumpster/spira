use decider::{Asked, Facts, Outcome};

use super::*;

const NOW_MS: u64 = 5_000_000;

fn config() -> Config {
    Config {
        refresh_max: 5,
        home_repo: "home".into(),
    }
}

fn carry_of(branches: &[(&str, State)]) -> Carry {
    Carry {
        branches: branches
            .iter()
            .map(|(br, state)| {
                (
                    br.to_string(),
                    BranchCarry {
                        state: *state,
                        ..BranchCarry::default()
                    },
                )
            })
            .collect(),
        asking: "a".into(),
        ..Carry::default()
    }
}

fn turn(carried: &Carry, event: &Event, facts: Result<&Facts, &str>) -> Decision<Carry> {
    Decide::default().decide(&Input {
        event,
        now_ms: NOW_MS,
        facts,
        delivered: &[],
        carried,
        config: &config(),
    })
}

fn facts_of(rows: &str, content: &str) -> Facts {
    Facts {
        reads: [
            (ROWS.to_string(), rows.to_string()),
            (CONTENT.to_string(), content.to_string()),
        ]
        .into(),
        ..Facts::default()
    }
}

fn requests(d: &Decision<Carry>) -> Vec<&Request> {
    d.effects
        .iter()
        .filter_map(|e| match e {
            Effect::Request(r) => Some(r),
            _ => None,
        })
        .collect()
}

fn names(d: &Decision<Carry>) -> Vec<&str> {
    requests(d).iter().map(|r| r.name.as_str()).collect()
}

fn leg_of(r: &Request) -> Leg {
    serde_json::from_str(&r.input).expect("a request's input is its leg")
}

fn bead(id: &str) -> BeadRow {
    BeadRow {
        id: id.into(),
        repo: "r".into(),
        handed_on: true,
        priority: 2,
        version: 0,
        ..BeadRow::default()
    }
}

fn branch(id: &str) -> Branch {
    Branch {
        br: format!("spira/{id}"),
        tip: format!("tip-{id}"),
        ..Branch::default()
    }
}

fn snap(branches: Vec<Branch>) -> Snapshot {
    Snapshot {
        forge_enabled: true,
        repos: vec![Repo {
            name: "r".into(),
            path: "r".into(),
            landref: "origin/main".into(),
            base_fq: "refs/remotes/origin/main".into(),
            base_sha: "base1".into(),
            branches,
            ..Repo::default()
        }],
    }
}

fn beads(of: Vec<BeadRow>) -> BTreeMap<String, BeadRow> {
    of.into_iter().map(|b| (b.id.clone(), b)).collect()
}

fn decide(carry: &Carry, branches: Vec<Branch>, of: Vec<BeadRow>) -> (Carry, Vec<Request>) {
    decide_with(carry, &snap(branches), &beads(of), 500, 5)
}

fn state_of(c: &Carry, br: &str) -> Option<State> {
    c.branches.get(br).map(|b| b.state)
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
        version: 0,
        cause: String::new(),
    }
}

fn answered(effect: &str, pr_state: PrState, outcome: Outcome) -> Event {
    Event::Answered {
        asked: Asked {
            name: effect.into(),
            input: serde_json::to_string(&leg(pr_state)).unwrap(),
        },
        outcome,
    }
}

/// What the leg of `a` asks next once `effect` ended with `outcome` in `from`.
fn after(from: State, effect: &str, pr_state: PrState, outcome: Outcome) -> Decision<Carry> {
    turn(
        &carry_of(&[("spira/a", from)]),
        &answered(effect, pr_state, outcome),
        Ok(&Facts::default()),
    )
}

fn ok(body: &str) -> Outcome {
    Outcome::Succeeded(body.into())
}

fn lost() -> Outcome {
    Outcome::TimedOut {
        lost_at_restart: true,
    }
}

#[test_id(t61oj93)]
#[test]
fn a_snapshot_with_the_forge_off_changes_nothing() {
    let mut s = snap(vec![branch("a")]);
    s.forge_enabled = false;
    let c = carry_of(&[("spira/a", State::Pushing)]);
    assert_eq!(
        decide_with(&c, &s, &beads(vec![bead("a")]), 500, 5),
        (c, vec![])
    );
}

#[test_id(tniv6x9)]
#[test]
fn a_handed_on_branch_with_no_pr_is_rebased_under_a_key_of_branch_and_base() {
    let (c, acts) = decide(&Carry::default(), vec![branch("a")], vec![bead("a")]);
    assert_eq!(acts.len(), 1);
    assert_eq!(
        (acts[0].name.as_str(), acts[0].key.as_str()),
        (REBASE, "spira/a/base1")
    );
    assert_eq!(acts[0].deadline_ms, 120_000);
    assert_eq!(leg_of(&acts[0]).tip, "tip-a");
    assert_eq!(state_of(&c, "spira/a"), Some(State::Rebasing));
}

#[test_id(th1qyzi)]
#[test]
fn a_branch_with_no_bead_or_one_not_handed_on_is_ignored() {
    let mut held = bead("b");
    held.handed_on = false;
    let (c, acts) = decide(
        &Carry::default(),
        vec![branch("a"), branch("b")],
        vec![held],
    );
    assert!(acts.is_empty() && c.branches.is_empty());
}

#[test_id(tqi6xo3)]
#[test]
fn a_bead_of_another_repo_or_one_superseded_is_not_rebased() {
    let mut other = bead("a");
    other.repo = "elsewhere".into();
    let mut gone = bead("b");
    gone.superseded = true;
    let (_, acts) = decide(
        &Carry::default(),
        vec![branch("a"), branch("b")],
        vec![other, gone],
    );
    assert!(acts.is_empty());
}

#[test_id(te95wdy)]
#[test]
fn a_branch_not_handed_on_but_merged_on_the_forge_is_delivered_at_its_merge_sha() {
    let mut b = branch("a");
    b.pr_state = PrState::Merged;
    b.merge_sha = Some("m1".into());
    let mut a = bead("a");
    a.handed_on = false;
    let (_, acts) = decide(&Carry::default(), vec![b], vec![a]);
    assert_eq!(acts.len(), 1);
    assert_eq!(
        (
            acts[0].name.as_str(),
            acts[0].key.as_str(),
            acts[0].deadline_ms
        ),
        (DELIVER_PR_MERGED, "a/m1", 5_000)
    );
    assert_eq!(leg_of(&acts[0]).tip, "m1");
}

#[test_id(tonoroh)]
#[test]
fn a_merged_pr_with_no_merge_sha_is_delivered_at_the_base_and_the_branch_is_done() {
    let mut b = branch("a");
    b.pr_state = PrState::Merged;
    let (c, acts) = decide(&Carry::default(), vec![b], vec![bead("a")]);
    assert_eq!(acts[0].key, "a/base1");
    assert_eq!(state_of(&c, "spira/a"), Some(State::Done));
}

#[test_id(tzi9n25)]
#[test]
fn a_closed_unmerged_pr_ends_the_branch_without_a_rebase() {
    let mut b = branch("a");
    b.pr_state = PrState::Closed;
    let (c, acts) = decide(&Carry::default(), vec![b], vec![bead("a")]);
    assert!(acts.is_empty());
    assert_eq!(state_of(&c, "spira/a"), Some(State::Done));
}

#[test_id(tz5facj)]
#[test]
fn a_branch_whose_content_is_already_on_the_base_is_delivered_by_content() {
    let mut b = branch("a");
    b.content_on_base = true;
    let (c, acts) = decide(&Carry::default(), vec![b], vec![bead("a")]);
    assert_eq!(acts.len(), 1);
    assert_eq!(
        (acts[0].name.as_str(), acts[0].key.as_str()),
        (DELIVER_BY_CONTENT, "a/0")
    );
    assert!(c.branches.is_empty());
}

#[test_id(t23bh4h)]
#[test]
fn a_branch_a_live_holder_works_is_left_alone_and_its_carry_kept() {
    let mut b = branch("a");
    b.holder_alive = true;
    let carry = carry_of(&[("spira/a", State::Done)]);
    let (c, acts) = decide(&carry, vec![b], vec![bead("a")]);
    assert!(acts.is_empty());
    assert_eq!(c, carry);
}

#[test_id(try5801)]
#[test]
fn a_branch_mid_leg_waits_for_its_request_and_starts_again_once_that_ended_with_no_answer() {
    let carry = carry_of(&[("spira/a", State::Confining)]);
    let (c, acts) = decide(&carry, vec![branch("a")], vec![bead("a")]);
    assert!(acts.is_empty());
    assert_eq!(state_of(&c, "spira/a"), Some(State::Confining));
    let stale = Carry {
        branches: [(
            "spira/a".to_string(),
            BranchCarry {
                state: State::Confining,
                stale: true,
                ..BranchCarry::default()
            },
        )]
        .into(),
        ..carry
    };
    let (c, acts) = decide(&stale, vec![branch("a")], vec![bead("a")]);
    assert_eq!(
        acts.iter().map(|r| r.name.as_str()).collect::<Vec<_>>(),
        [REBASE]
    );
    assert_eq!(
        c.branches["spira/a"],
        BranchCarry {
            state: State::Rebasing,
            ..BranchCarry::default()
        }
    );
}

#[test_id(t7cammn)]
#[test]
fn a_restarted_leg_of_a_pr_behind_the_base_takes_back_the_refresh_it_counted() {
    let mut b = branch("a");
    b.pr_state = PrState::Open;
    b.behind = true;
    let counted = Carry {
        branches: [(
            "spira/a".to_string(),
            BranchCarry {
                state: State::Rebasing,
                refreshes: 2,
                stale: true,
                ..BranchCarry::default()
            },
        )]
        .into(),
        ..Carry::default()
    };
    let (c, acts) = decide(&counted, vec![b], vec![bead("a")]);
    assert_eq!(acts.len(), 1);
    assert_eq!(c.branches["spira/a"].refreshes, 2);
}

#[test_id(th6zrx5)]
#[test]
fn another_open_pr_makes_a_bare_branch_wait_for_it_by_the_lowest_number() {
    let mut s = snap(vec![branch("a")]);
    s.repos[0].open_prs = [(9, "spira/z"), (5, "spira/y"), (1, "spira/a")]
        .map(|(number, br)| OpenPr {
            number,
            br: br.into(),
        })
        .to_vec();
    let (c, acts) = decide_with(&Carry::default(), &s, &beads(vec![bead("a")]), 500, 5);
    assert!(acts.is_empty());
    assert_eq!(
        c.waits["a"],
        Waits {
            number: 5,
            br: "spira/y".into()
        }
    );
}

#[test_id(tsopco1)]
#[test]
fn an_unreadable_pr_list_holds_a_bare_branch_back() {
    let mut s = snap(vec![branch("a")]);
    s.repos[0].open_prs_unreadable = true;
    let (c, acts) = decide_with(&Carry::default(), &s, &beads(vec![bead("a")]), 500, 5);
    assert!(acts.is_empty() && c.branches.is_empty());
}

#[test_id(tkdh7xo)]
#[test]
fn an_open_pr_behind_the_base_is_rebased_and_counts_a_refresh() {
    let mut b = branch("a");
    b.pr_state = PrState::Open;
    b.behind = true;
    let (c, acts) = decide(&Carry::default(), vec![b.clone()], vec![bead("a")]);
    assert_eq!(
        acts.iter().map(|r| r.name.as_str()).collect::<Vec<_>>(),
        [REBASE]
    );
    assert_eq!(c.branches["spira/a"].refreshes, 1);
    b.behind = false;
    assert!(decide(&Carry::default(), vec![b], vec![bead("a")])
        .1
        .is_empty());
}

fn red_at(head: &str) -> Option<RedRead> {
    Some(RedRead {
        head: head.into(),
        note: "Failing job: infra\nFailing step: terraform fmt\n".into(),
    })
}

#[test_id(tgutnf5)]
#[test]
fn an_open_pr_red_at_the_branch_tip_is_sent_back_with_its_note_and_not_rebased() {
    let mut b = branch("a");
    b.pr_state = PrState::Open;
    b.red = red_at("tip-a");
    let (c, acts) = decide(&Carry::default(), vec![b], vec![bead("a")]);
    assert_eq!(acts.len(), 1);
    assert_eq!(acts[0].name, REOPEN);
    let leg = leg_of(&acts[0]);
    assert!(leg.cause.starts_with("pr-checks-red: "), "{}", leg.cause);
    assert!(leg.cause.contains("Failing step: terraform fmt"));
    assert_eq!(c.branches["spira/a"].state, State::Done);
}

#[test_id(tmkofk1)]
#[test]
fn an_open_pr_red_at_another_head_is_not_sent_back_and_a_red_one_behind_is_rebased() {
    let mut b = branch("a");
    b.pr_state = PrState::Open;
    b.red = red_at("an-older-head");
    assert!(decide(&Carry::default(), vec![b.clone()], vec![bead("a")])
        .1
        .iter()
        .all(|r| r.name != REOPEN));
    b.red = red_at("tip-a");
    b.behind = true;
    let (_, acts) = decide(&Carry::default(), vec![b], vec![bead("a")]);
    assert_eq!(
        acts.iter().map(|r| r.name.as_str()).collect::<Vec<_>>(),
        [REBASE]
    );
}

#[test_id(t4uh6y3)]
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
    let (c, acts) = decide_with(
        &carry,
        &snap(vec![b.clone()]),
        &beads(vec![bead("a")]),
        500,
        5,
    );
    assert_eq!(acts.len(), 1);
    assert_eq!((acts[0].name.as_str(), acts[0].deadline_ms), (ASK, 10_000));
    assert_eq!(acts[0].key, "a: spira/a refreshed 5 times");
    assert_eq!(leg_of(&acts[0]).cause, "a: spira/a refreshed 5 times");
    assert_eq!(state_of(&c, "spira/a"), Some(State::Done));
    let (_, under) = decide_with(&carry, &snap(vec![b]), &beads(vec![bead("a")]), 500, 6);
    assert_eq!(
        under.iter().map(|r| r.name.as_str()).collect::<Vec<_>>(),
        [REBASE]
    );
}

#[test_id(temi1tf)]
#[test]
fn branches_are_taken_by_priority_then_in_the_order_the_snapshot_lists_them() {
    let (mut a, mut b, mut c) = (bead("a"), bead("b"), bead("c"));
    a.priority = 3;
    b.priority = 1;
    c.priority = 1;
    let (_, acts) = decide(
        &Carry::default(),
        vec![branch("a"), branch("b"), branch("c")],
        vec![a, b, c],
    );
    let ids: Vec<_> = acts.iter().map(|r| leg_of(r).id).collect();
    assert_eq!(ids, ["b", "c", "a"]);
}

#[test_id(t0f164t)]
#[test]
fn a_prs_status_keeps_the_time_it_has_had_that_status_since() {
    let mut b = branch("a");
    b.pr_state = PrState::Open;
    b.pr = Some(PrRead {
        number: 3,
        status: PrStatus::Running,
        since: 0,
    });
    let of = beads(vec![bead("a")]);
    let (c, _) = decide_with(&Carry::default(), &snap(vec![b.clone()]), &of, 500, 5);
    assert_eq!(c.prs["a"].since, 500);
    let (c2, _) = decide_with(&c, &snap(vec![b.clone()]), &of, 900, 5);
    assert_eq!(c2.prs["a"].since, 500);
    b.pr = Some(PrRead {
        number: 3,
        status: PrStatus::Green,
        since: 0,
    });
    let (c3, _) = decide_with(&c, &snap(vec![b.clone()]), &of, 900, 5);
    assert_eq!(c3.prs["a"].since, 900);
    let mut not_handed = bead("a");
    not_handed.handed_on = false;
    let (c4, _) = decide_with(&c, &snap(vec![b]), &beads(vec![not_handed]), 900, 5);
    assert!(
        c4.prs.is_empty(),
        "a pull request is carried for a handed-on bead only"
    );
}

#[test_id(teyf75a)]
#[test]
fn a_rebase_that_went_clean_asks_for_the_confine_check_on_the_tip() {
    let d = after(
        State::Rebasing,
        REBASE,
        PrState::None,
        ok(r#"{"outcome":"ok"}"#),
    );
    let asked = requests(&d);
    assert_eq!(asked.len(), 1);
    assert_eq!(
        (
            asked[0].name.as_str(),
            asked[0].key.as_str(),
            asked[0].deadline_ms
        ),
        (CONFINE, "a/tip-a", 60_000)
    );
    assert_eq!(state_of(&d.carry, "spira/a"), Some(State::Confining));
}

#[test_id(t92lc4x)]
#[test]
fn a_rebase_that_conflicted_reopens_the_bead_with_the_conflict_as_its_cause() {
    let body = r#"{"outcome":"conflict","detail":"file x"}"#;
    let d = after(State::Rebasing, REBASE, PrState::None, ok(body));
    let asked = requests(&d);
    assert_eq!(
        (asked[0].name.as_str(), asked[0].key.as_str()),
        (REOPEN, "a/rebase-conflict")
    );
    assert_eq!(leg_of(asked[0]).cause, "rebase-conflict: conflict: file x");
    assert_eq!(state_of(&d.carry, "spira/a"), Some(State::Done));
}

#[test_id(tki1x1v)]
#[test]
fn a_rebase_that_failed_timed_out_or_answered_nonsense_ends_the_branch_quietly_and_a_failure_wakes_a_cadence_on(
) {
    let timed_out = Outcome::TimedOut {
        lost_at_restart: false,
    };
    for (outcome, wakes) in [
        (Outcome::Failed("boom".into()), true),
        (timed_out, true),
        (ok("not json"), false),
    ] {
        let d = after(State::Rebasing, REBASE, PrState::None, outcome);
        assert!(d.effects.is_empty());
        assert_eq!(state_of(&d.carry, "spira/a"), Some(State::Done));
        assert_eq!(d.next_wake_ms, wakes.then_some(NOW_MS + CADENCE_MS));
    }
}

#[test_id(tqjd4ho)]
#[test]
fn a_confine_that_passed_force_pushes_and_one_that_found_a_violation_reopens() {
    let d = after(
        State::Confining,
        CONFINE,
        PrState::None,
        ok(r#"{"status":0,"detail":""}"#),
    );
    let asked = requests(&d);
    assert_eq!(
        (
            asked[0].name.as_str(),
            asked[0].key.as_str(),
            asked[0].deadline_ms
        ),
        (FORCE_PUSH, "spira/a/tip-a", 60_000)
    );
    assert_eq!(state_of(&d.carry, "spira/a"), Some(State::Pushing));
    let d = after(
        State::Confining,
        CONFINE,
        PrState::None,
        ok(r#"{"status":2,"detail":"touched y"}"#),
    );
    let asked = requests(&d);
    assert_eq!(
        (asked[0].name.as_str(), asked[0].key.as_str()),
        (REOPEN, "a/confine-violation")
    );
    assert_eq!(leg_of(asked[0]).cause, "confine-violation: 2 touched y");
    assert_eq!(state_of(&d.carry, "spira/a"), Some(State::Done));
}

#[test_id(taaejqs)]
#[test]
fn a_confine_with_any_other_answer_or_a_failure_is_inconclusive_and_ends_the_branch() {
    for outcome in [
        ok(r#"{"status":5,"detail":""}"#),
        ok("junk"),
        Outcome::Failed("x".into()),
    ] {
        let d = after(State::Confining, CONFINE, PrState::None, outcome);
        assert!(d.effects.is_empty());
        assert_eq!(state_of(&d.carry, "spira/a"), Some(State::Done));
    }
}

#[test_id(teewvb9)]
#[test]
fn a_push_for_a_branch_with_no_pr_creates_one_and_for_one_with_a_pr_arms_its_automerge() {
    let d = after(State::Pushing, FORCE_PUSH, PrState::None, ok(""));
    let asked = requests(&d);
    assert_eq!(
        (
            asked[0].name.as_str(),
            asked[0].key.as_str(),
            asked[0].deadline_ms
        ),
        (PR_CREATE, "r/spira/a", 30_000)
    );
    assert_eq!(state_of(&d.carry, "spira/a"), Some(State::PrOpen));
    let d = after(State::Pushing, FORCE_PUSH, PrState::Open, ok(""));
    assert_eq!(names(&d), [PR_AUTOMERGE]);
}

#[test_id(trszxp3)]
#[test]
fn a_push_that_failed_ends_the_branch_and_wakes_a_cadence_on() {
    let d = after(
        State::Pushing,
        FORCE_PUSH,
        PrState::None,
        Outcome::Failed("lease".into()),
    );
    assert!(d.effects.is_empty());
    assert_eq!(state_of(&d.carry, "spira/a"), Some(State::Done));
    assert_eq!(d.next_wake_ms, Some(NOW_MS + CADENCE_MS));
}

#[test_id(t3lg2kw)]
#[test]
fn a_created_pr_is_armed_whatever_the_answer_and_an_armed_one_ends_the_branch() {
    for outcome in [ok(""), Outcome::Failed("x".into())] {
        let d = after(State::PrOpen, PR_CREATE, PrState::None, outcome);
        assert_eq!(names(&d), [PR_AUTOMERGE]);
        assert_eq!(state_of(&d.carry, "spira/a"), Some(State::PrOpen));
    }
    let d = after(State::PrOpen, PR_AUTOMERGE, PrState::None, ok(""));
    assert!(d.effects.is_empty());
    assert_eq!(state_of(&d.carry, "spira/a"), Some(State::Done));
}

#[test_id(ti8f7om)]
#[test]
fn an_answer_lost_at_a_restart_or_shadowed_asks_for_nothing_and_leaves_the_leg_to_be_looked_at_again(
) {
    for outcome in [lost(), Outcome::Shadowed] {
        let d = after(State::Pushing, FORCE_PUSH, PrState::None, outcome);
        assert!(d.effects.is_empty());
        assert_eq!(d.next_wake_ms, None);
        assert_eq!(
            d.carry.branches["spira/a"],
            BranchCarry {
                state: State::Pushing,
                stale: true,
                ..BranchCarry::default()
            }
        );
    }
}

#[test_id(tt66qoa)]
#[test]
fn a_force_push_lost_at_a_restart_is_looked_at_again_before_another_is_asked_for() {
    let d = after(State::Pushing, FORCE_PUSH, PrState::None, lost());
    assert!(names(&d).is_empty());
    let snapshot = serde_json::to_string(&snap(vec![branch("a")])).unwrap();
    let facts = facts_of(
        r#"[{"bead_id":"a","state":"SUBMITTED"}]"#,
        r#"[{"id":"a","labels":["repo:r"],"priority":2}]"#,
    );
    let look = turn(&d.carry, &Event::Woke, Ok(&facts));
    assert!(
        look.effects
            .iter()
            .any(|e| matches!(e, Effect::Probe(r) if r.name == OBSERVE)),
        "{look:?}"
    );
    assert!(names(&look).is_empty());
    let seen = Event::Answered {
        asked: Asked {
            name: OBSERVE.into(),
            input: String::new(),
        },
        outcome: ok(&snapshot),
    };
    let after_look = turn(&d.carry, &seen, Ok(&facts));
    assert_eq!(
        names(&after_look),
        [REBASE],
        "the leg starts from the top, with no push asked for"
    );
    assert_eq!(
        state_of(&after_look.carry, "spira/a"),
        Some(State::Rebasing)
    );
    assert!(!after_look.carry.branches["spira/a"].stale);
}

#[test_id(thxdqw5)]
#[test]
fn an_outcome_for_unreadable_input_an_unknown_branch_or_a_step_the_state_did_not_ask_for_changes_nothing(
) {
    let before = carry_of(&[("spira/a", State::Pushing)]);
    let facts = Facts::default();
    let junk = Event::Answered {
        asked: Asked {
            name: REBASE.into(),
            input: "junk".into(),
        },
        outcome: ok(r#"{"outcome":"ok"}"#),
    };
    let mut other = leg(PrState::None);
    other.br = "spira/zz".into();
    let unknown = Event::Answered {
        asked: Asked {
            name: REBASE.into(),
            input: serde_json::to_string(&other).unwrap(),
        },
        outcome: ok(r#"{"outcome":"ok"}"#),
    };
    let wrong_step = answered(REBASE, PrState::None, ok(r#"{"outcome":"ok"}"#));
    for event in [junk, unknown, wrong_step] {
        let d = turn(&before, &event, Ok(&facts));
        assert_eq!((d.effects, d.carry), (vec![], before.clone()));
    }
}

#[test_id(tb0ad5n)]
#[test]
fn the_state_table_allows_its_rows_and_refuses_the_rest_naming_the_state() {
    assert_eq!(
        step(State::Start, Trigger::PrOpenOrNone),
        Ok(State::Rebasing)
    );
    let refused = step(State::Pushing, Trigger::RebaseOk).unwrap_err();
    assert!(
        refused.contains("Pushing") && refused.contains("RebaseOk"),
        "{refused}"
    );
    for (from, on, to) in TABLE {
        assert_eq!(step(*from, *on), Ok(*to));
    }
}

#[test_id(t0wtuja)]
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

#[test_id(t7h3lno)]
#[test]
fn a_snapshot_with_nothing_in_it_asks_landing_for_nothing() {
    assert_eq!(
        decide_with(
            &Carry::default(),
            &Snapshot::default(),
            &BTreeMap::new(),
            0,
            5
        ),
        (Carry::default(), vec![])
    );
}

fn observed(body: &str) -> Event {
    Event::Answered {
        asked: Asked {
            name: OBSERVE.into(),
            input: String::new(),
        },
        outcome: ok(body),
    }
}

#[test_id(t93lwuj)]
#[test]
fn a_wake_asks_the_observe_for_the_branches_and_names_the_beads_the_rows_say_are_not_handed_on() {
    let facts = facts_of(
        r#"[{"bead_id":"a","state":"SUBMITTED"},{"bead_id":"b","state":"WORKING"},{"bead_id":"c","state":"REWORK"}]"#,
        "[]",
    );
    let carry = carry_of(&[]);
    for event in [
        Event::Woke,
        Event::Heard {
            tag: LAND_WANTED.into(),
            body: String::new(),
        },
    ] {
        let d = turn(&carry, &event, Ok(&facts));
        let [Effect::Probe(asked)] = d.effects.as_slice() else {
            panic!("{:?}", d.effects)
        };
        assert_eq!((asked.name.as_str(), asked.deadline_ms), (OBSERVE, 60_000));
        let input: ObserveIn = serde_json::from_str(&asked.input).unwrap();
        assert_eq!(input.not_handed, ["b", "c"].map(String::from).into());
        assert_eq!((d.carry, d.next_wake_ms), (carry.clone(), None));
    }
    let unread = turn(&carry, &Event::Woke, Err("the store is down"));
    assert!(
        matches!(unread.effects.as_slice(), [Effect::Probe(r)] if r.input == r#"{"not_handed":[]}"#)
    );
}

#[test_id(t2pphdy)]
#[test]
fn an_event_nobody_declared_is_heard_and_asks_for_nothing() {
    let d = turn(
        &carry_of(&[]),
        &Event::Heard {
            tag: "other.tag".into(),
            body: String::new(),
        },
        Ok(&Facts::default()),
    );
    assert!(d.effects.is_empty() && d.next_wake_ms.is_none());
}

#[test_id(tuive0a)]
#[test]
fn an_observe_naming_a_bead_the_carry_does_not_ask_for_carries_the_ids_unjournaled_and_looks_again()
{
    let snapshot = serde_json::to_string(&snap(vec![branch("a"), branch("b")])).unwrap();
    let facts = facts_of("[]", "[]");
    let d = turn(&carry_of(&[]), &observed(&snapshot), Ok(&facts));
    assert_eq!(d.carry.asking, "a,b");
    assert!(d.effects.contains(&Effect::CarryUnjournaled));
    assert!(
        matches!(d.effects.iter().find(|e| matches!(e, Effect::Probe(_))), Some(Effect::Probe(r)) if r.name == OBSERVE)
    );
    assert!(names(&d).is_empty());
}

#[test_id(taiwcxe)]
#[test]
fn an_observe_with_the_facts_of_every_bead_it_names_decides_from_them() {
    let snapshot =
        serde_json::to_string(&snap(vec![branch("a"), branch("b"), branch("c")])).unwrap();
    let rows = r#"[{"bead_id":"a","state":"SUBMITTED"},{"bead_id":"b","state":"WORKING"},{"bead_id":"c","state":"IN_DELIVERY"}]"#;
    let content = r#"[
        {"id":"a","labels":["repo:r"],"priority":1,"dependencies":[]},
        {"id":"b","labels":["repo:r"],"priority":1},
        {"id":"c","labels":[],"priority":1,"dependencies":[{"dependency_type":"supersedes"}]}
    ]"#;
    let carry = Carry {
        asking: "a,b,c".into(),
        ..Carry::default()
    };
    let d = turn(&carry, &observed(&snapshot), Ok(&facts_of(rows, content)));
    let asked = requests(&d);
    assert_eq!(asked.len(), 1, "{:?}", d.effects);
    assert_eq!(
        (asked[0].name.as_str(), leg_of(asked[0]).id.as_str()),
        (REBASE, "a")
    );
    assert!(d
        .effects
        .iter()
        .all(|e| !matches!(e, Effect::CarryUnjournaled)));
    assert_eq!(state_of(&d.carry, "spira/a"), Some(State::Rebasing));
}

#[test_id(tdkxpqd)]
#[test]
fn a_bead_with_no_repo_label_belongs_to_the_home_repo_and_one_with_a_supersedes_edge_of_either_spelling_is_superseded(
) {
    let states =
        states_of(r#"[{"bead_id":"a","state":"SUBMITTED"},{"bead_id":"b","state":"CLOSED"}]"#)
            .unwrap();
    let got = beads_of(
        r#"[{"id":"a","labels":[]},{"id":"b","labels":["repo:x"],"dependencies":[{"type":"supersedes"}],"priority":0},{"id":"c"},{"id":""}]"#,
        &states,
        "home",
    )
    .unwrap();
    assert_eq!(got["a"].repo, "home");
    assert_eq!(
        (
            got["b"].repo.as_str(),
            got["b"].superseded,
            got["b"].priority
        ),
        ("x", true, 0)
    );
    assert!(
        got["a"].handed_on && got["b"].handed_on,
        "an ended bead is handed on"
    );
    assert!(!got["c"].handed_on, "a bead with no row is not");
    assert_eq!(got.len(), 3);
}

#[test_id(t9lp95u)]
#[test]
fn a_lifecycle_state_is_handed_on_unless_the_builder_still_has_it_or_there_is_no_row() {
    for state in ["SUBMITTED", "CERTIFIED", "IN_DELIVERY", "LANDED"] {
        assert!(handed_on(state), "{state}");
    }
    for state in ["READY", "WORKING", "REWORK", "-", ""] {
        assert!(!handed_on(state), "{state}");
    }
}

#[test_id(tp9aqos)]
#[test]
fn an_observe_that_cannot_be_decided_from_facts_wakes_a_cadence_on_and_changes_nothing() {
    let snapshot = serde_json::to_string(&snap(vec![branch("a")])).unwrap();
    let carry = carry_of(&[("spira/a", State::Done)]);
    let unread = turn(&carry, &observed(&snapshot), Err("the store is down"));
    let unparsed = turn(
        &carry,
        &observed(&snapshot),
        Ok(&facts_of("not rows", "[]")),
    );
    for d in [unread, unparsed] {
        assert!(d.effects.is_empty());
        assert_eq!(
            (d.carry.clone(), d.next_wake_ms),
            (carry.clone(), Some(NOW_MS + CADENCE_MS))
        );
    }
    let off = turn(&carry, &observed("{}"), Ok(&Facts::default()));
    let nonsense = turn(&carry, &observed("nonsense"), Ok(&Facts::default()));
    for d in [off, nonsense] {
        assert_eq!(
            (d.effects, d.carry, d.next_wake_ms),
            (vec![], carry.clone(), None)
        );
    }
}

#[test_id(ts9wc79)]
#[test]
fn an_observe_that_failed_or_timed_out_wakes_a_cadence_on_and_one_lost_or_shadowed_does_not() {
    let observe = |outcome| Event::Answered {
        asked: Asked {
            name: OBSERVE.into(),
            input: String::new(),
        },
        outcome,
    };
    let carry = carry_of(&[]);
    let wake = |outcome| turn(&carry, &observe(outcome), Ok(&Facts::default())).next_wake_ms;
    assert_eq!(wake(Outcome::Failed("x".into())), Some(NOW_MS + CADENCE_MS));
    assert_eq!(
        wake(Outcome::TimedOut {
            lost_at_restart: false
        }),
        Some(NOW_MS + CADENCE_MS)
    );
    assert_eq!(wake(lost()), None);
    assert_eq!(wake(Outcome::Shadowed), None);
}

#[test_id(txjwec4)]
#[test]
fn a_carry_a_predecessor_journaled_without_the_ids_it_asks_for_is_healed_without_journaling_it() {
    let old: Carry = serde_json::from_str(
        r#"{"branches":{"spira/a":{"state":"pushing","refreshes":2,"requeues":0}},"prs":{},"waits":{}}"#,
    )
    .unwrap();
    assert_eq!(old.asking, "");
    let d = turn(
        &old,
        &Event::Woke,
        Err("/asking of the carry is None, not a scalar"), // not a path: a pointer into the carry
    );
    assert_eq!(d.carry.asking, NO_IDS);
    assert_eq!(d.carry.branches, old.branches);
    assert!(d.effects.contains(&Effect::CarryUnjournaled));
    assert!(
        matches!(d.effects.iter().find(|e| matches!(e, Effect::Probe(_))), Some(Effect::Probe(r)) if r.name == OBSERVE)
    );
}

#[test_id(t21none)]
#[test]
fn the_carry_a_predecessor_journaled_reads_back_and_its_new_marks_stay_out_of_its_json() {
    let body = r#"{"branches":{"spira/a":{"state":"rebasing","refreshes":1,"requeues":0}},"prs":{"a":{"number":3,"status":"green","since":9}},"waits":{"b":{"number":1,"br":"spira/x"}}}"#;
    let carry: Carry = serde_json::from_str(body).unwrap();
    assert_eq!(state_of(&carry, "spira/a"), Some(State::Rebasing));
    let written = serde_json::to_value(&carry).unwrap();
    assert!(written["branches"]["spira/a"].get("stale").is_none());
    assert_eq!(
        written["prs"],
        serde_json::from_str::<serde_json::Value>(body).unwrap()["prs"]
    );
}

#[test_id(tnusca9)]
#[test]
fn the_decider_declares_the_causes_that_woke_the_task_and_the_rows_it_keeps_its_carry_in() {
    assert_eq!(<Decide as Decider>::TOPICS, ["ref/#"]);
    assert_eq!(<Decide as Decider>::HEARS, [LAND_WANTED]);
    assert_eq!(
        <Decide as Decider>::FORGE,
        [ForgeKind::PullRequest, ForgeKind::Check]
    );
    assert_eq!(<Decide as Decider>::WATCHES, [Watch::RepoMap]);
    assert_eq!(Decide::min_gap_ms(&config()), 90_000);
    let asks = Decide::default();
    assert!(asks.declares().iter().all(
        |a| matches!(a, Ask::Read { argv, .. } if argv.contains(&Arg::carried("/asking", NO_IDS))) // not a path: a pointer into the carry
    ));
}

#[test_id(trxaqqd)]
#[test]
fn a_refresh_cap_that_is_no_number_is_the_registered_default_and_a_missing_home_repo_is_refused_by_name(
) {
    let configured = |cap: &str| {
        Decide::configure(&Values::of([
            (PR_REFRESH_MAX_KEY, cap),
            (HOME_REPO_KEY, "h"),
        ]))
        .map(|c| c.refresh_max)
    };
    assert_eq!(
        (configured("3"), configured(" 7 "), configured("x")),
        (Ok(3), Ok(7), Ok(PR_REFRESH_MAX))
    );
    let why = Decide::configure(&Values::of([(PR_REFRESH_MAX_KEY, "3")]))
        .err()
        .unwrap();
    assert!(why.contains(HOME_REPO_KEY), "{why}");
}

fn open_at(id: &str, tip: &str, published: Option<&str>) -> Branch {
    Branch {
        pr_state: PrState::Open,
        tip: tip.into(),
        published: published.map(String::from),
        ..branch(id)
    }
}

#[test_id(t5pub01)]
#[test]
fn an_open_pr_not_behind_whose_published_head_differs_from_the_tip_starts_the_leg_without_a_refresh(
) {
    let b = open_at("a", "t2", Some("t1"));
    let (c, acts) = decide(&Carry::default(), vec![b], vec![bead("a")]);
    assert_eq!(
        acts.iter().map(|r| r.name.as_str()).collect::<Vec<_>>(),
        [REBASE]
    );
    assert_eq!(c.branches["spira/a"].refreshes, 0);
    assert_eq!(c.branches["spira/a"].state, State::Rebasing);
}

#[test_id(t5pub02)]
#[test]
fn a_resubmit_at_a_new_tip_with_the_base_unmoved_starts_a_new_leg() {
    let first = open_at("a", "t1", Some("t0"));
    let (c, first_acts) = decide(&Carry::default(), vec![first], vec![bead("a")]);
    let done = Carry {
        branches: [(
            "spira/a".to_string(),
            BranchCarry {
                state: State::Done,
                ..c.branches["spira/a"].clone()
            },
        )]
        .into(),
        ..c
    };
    let second = open_at("a", "t2", Some("t1"));
    let (_, acts) = decide(&done, vec![second], vec![bead("a")]);
    assert_eq!(acts.len(), 1);
    assert_eq!(acts[0].name, REBASE);
    assert_ne!(acts[0].key, first_acts[0].key);
}

#[test_id(t5pub03)]
#[test]
fn an_open_pr_whose_head_is_unread_starts_no_leg_and_records_none() {
    let b = open_at("a", "t2", None);
    let (c, acts) = decide(&Carry::default(), vec![b], vec![bead("a")]);
    assert!(acts.is_empty());
    assert!(c.branches.is_empty());
}

#[test_id(t5pub05)]
#[test]
fn an_open_pr_whose_head_equals_the_tip_starts_no_leg() {
    let b = open_at("a", "t2", Some("t2"));
    assert!(decide(&Carry::default(), vec![b], vec![bead("a")])
        .1
        .is_empty());
}
