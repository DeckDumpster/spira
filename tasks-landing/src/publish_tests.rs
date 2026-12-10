use super::*;

fn names(acts: &[Act]) -> Vec<&str> {
    acts.iter()
        .map(|a| a.effect.as_str())
        .filter(|e| *e != PR_TOPIC)
        .collect()
}

fn find<'a>(acts: &'a [Act], effect: &str) -> &'a Act {
    acts.iter()
        .find(|a| a.effect == effect)
        .unwrap_or_else(|| panic!("no {effect} in {:?}", names(acts)))
}

fn pubd(a: &Act) -> Pub {
    serde_json::from_str(&a.input).expect("an act's input is its Pub")
}

fn repo() -> Repo {
    Repo {
        mode: "queue.local".into(),
        publish_mode: "pr".into(),
        forge_sha: Some("h1".into()),
        head_sha: "h2".into(),
        diverged: Some(false),
        observed_at: 1_000,
        ..Repo::default()
    }
}

fn rec() -> PublishRec {
    PublishRec {
        pr: 7,
        head: "h1".into(),
        branch: "publish/h1".into(),
        opened: 100,
        ..PublishRec::default()
    }
}

fn open_pr(ci: &str, behind: bool, tries: u32) -> Pr {
    Pr::Open {
        ci: ci.into(),
        behind,
        tries,
        fail: String::new(),
    }
}

fn with_pr(ci: &str, behind: bool, tries: u32) -> Repo {
    Repo {
        publish_rec: Some(rec()),
        pr: open_pr(ci, behind, tries),
        ..repo()
    }
}

fn snap(r: Repo) -> Snapshot {
    Snapshot {
        repos: [("r".to_string(), r)].into(),
        world_running: true,
    }
}

fn run_raw(r: Repo) -> (Carry, Vec<Act>) {
    decide(&Carry::default(), &snap(r))
}

fn run(r: Repo) -> (Carry, Vec<Act>) {
    let (c, acts) = run_raw(r);
    (
        c,
        acts.into_iter().filter(|a| a.effect != PR_TOPIC).collect(),
    )
}

fn state(c: &Carry) -> State {
    c.repos.get("r").map_or(State::Idle, |rc| rc.state)
}

fn carry_at(st: State) -> Carry {
    Carry {
        repos: [(
            "r".to_string(),
            RepoCarry {
                state: st,
                ..RepoCarry::default()
            },
        )]
        .into(),
    }
}

fn at_head() -> Pub {
    Pub {
        repo: "r".into(),
        pr: 7,
        head: "h2".into(),
        base: "h1".into(),
        branch: "publish/h2".into(),
        ..Pub::default()
    }
}

#[test_id(t7idz0s)]
#[test]
fn a_world_that_is_not_running_asks_for_nothing_and_unspends_the_repos_it_holds() {
    let mut c = carry_at(State::Idle);
    c.repos.get_mut("r").unwrap().spent = true;
    let mut s = snap(repo());
    s.world_running = false;
    let (next, acts) = decide(&c, &s);
    assert!(acts.is_empty());
    assert!(!next.repos["r"].spent);
}

#[test_id(t8i07go)]
#[test]
fn a_repo_that_is_not_local_or_publishes_nowhere_or_is_stopped_is_left_idle() {
    for r in [
        Repo {
            mode: "queue.pr".into(),
            ..repo()
        },
        Repo {
            unpublished: true,
            ..repo()
        },
        Repo {
            stopped: true,
            ..repo()
        },
    ] {
        let (c, acts) = run(r);
        assert!(acts.is_empty());
        assert_eq!(state(&c), State::Idle);
    }
}

#[test_id(t4s3izb)]
#[test]
fn a_head_the_forge_already_has_and_no_record_means_nothing_to_publish() {
    let (c, acts) = run(Repo {
        forge_sha: Some("h2".into()),
        ..repo()
    });
    assert!(acts.is_empty());
    assert_eq!(state(&c), State::Idle);
}

#[test_id(tvb89gc)]
#[test]
fn a_head_the_forge_lacks_is_pushed_to_a_branch_for_a_pr_and_straight_to_the_forge_in_push_mode() {
    let (c, acts) = run(repo());
    assert_eq!(names(&acts), [PUSH_BRANCH]);
    assert_eq!(acts[0].key, "r/branch/h2");
    assert_eq!(
        (pubd(&acts[0]).head.as_str(), pubd(&acts[0]).base.as_str()),
        ("h2", "h1")
    );
    assert_eq!(state(&c), State::Opening);
    let (c, acts) = run(Repo {
        publish_mode: "push".into(),
        ..repo()
    });
    assert_eq!(names(&acts), [PUSH_FORGE]);
    assert_eq!(acts[0].key, "r/forge/h2");
    assert_eq!(state(&c), State::Opening);
}

#[test_id(t97oi5d)]
#[test]
fn a_head_that_diverged_or_could_not_be_checked_is_refused_and_a_hand_told_once_per_head() {
    for (diverged, why) in [
        (Some(true), "not an ancestor"),
        (None, "could not be checked"),
    ] {
        let r = Repo { diverged, ..repo() };
        let (c, acts) = run(r.clone());
        assert_eq!(names(&acts), [NOTIFY]);
        assert!(pubd(&acts[0]).body.contains(why));
        assert_eq!(state(&c), State::Refused);
        let (_, again) = decide(&c, &snap(r));
        assert!(names(&again).is_empty());
    }
}

#[test_id(thq2vhs)]
#[test]
fn a_new_head_after_a_refusal_is_told_again() {
    let r = Repo {
        diverged: Some(true),
        ..repo()
    };
    let (c, _) = run(r.clone());
    let (_, acts) = decide(
        &c,
        &snap(Repo {
            head_sha: "h3".into(),
            ..r
        }),
    );
    assert_eq!(names(&acts), [NOTIFY]);
}

#[test_id(tq7d3dl)]
#[test]
fn a_failing_fetch_refuses_the_repo_and_the_second_look_notes_the_episode_with_its_count() {
    let failing = Repo {
        fetch_error: Some("remote hung up".into()),
        observed_at: 1_000,
        ..repo()
    };
    let (c, acts) = run(failing.clone());
    assert!(names(&acts).is_empty());
    assert_eq!(state(&c), State::Refused);
    assert_eq!(c.repos["r"].fetch_failing.as_ref().unwrap().since, 1_000);
    let later = Repo {
        trail: Some(Ok(Trail {
            count: 4,
            oldest_arrival: Some(500),
        })),
        observed_at: 2_000,
        ..failing
    };
    let (c, acts) = decide(&c, &snap(later.clone()));
    assert_eq!(names(&acts), [NOTIFY]);
    let body = pubd(&acts[0]).body;
    assert!(
        body.contains("4 commit(s)") && body.contains("remote hung up"),
        "{body}"
    );
    let (_, quiet) = decide(&c, &snap(later));
    assert!(names(&quiet).is_empty());
}

#[test_id(t32l29t)]
#[test]
fn a_fetch_that_recovers_ends_the_episode() {
    let (c, _) = run(Repo {
        fetch_error: Some("x".into()),
        ..repo()
    });
    let (c, _) = decide(&c, &snap(repo()));
    assert!(c.repos.get("r").is_none_or(|rc| rc.fetch_failing.is_none()));
}

#[test_id(tuhhsf9)]
#[test]
fn a_fetch_failure_is_not_held_against_a_repo_whose_last_read_is_kept() {
    let (c, _) = run(Repo {
        fetch_error: Some("x".into()),
        kept: true,
        ..repo()
    });
    assert!(c.repos["r"].fetch_failing.is_none());
}

#[test_id(tuu742l)]
#[test]
fn open_publish_prs_with_no_record_adopt_the_newest_and_close_the_older() {
    let (c, acts) = run(Repo {
        open_publish_prs: vec![3, 9, 5],
        ..repo()
    });
    assert_eq!(state(&c), State::Adopting);
    let adopt = find(&acts, RECORD);
    assert_eq!(pubd(adopt).record["adopt"], "9");
    let closed: Vec<u64> = acts
        .iter()
        .filter(|a| a.effect == PR_CLOSE)
        .map(|a| pubd(a).pr)
        .collect();
    assert_eq!(closed, [3, 5]);
}

#[test_id(t94el6m)]
#[test]
fn a_pr_the_forge_no_longer_has_is_retired_and_the_head_published_again() {
    let r = Repo {
        publish_rec: Some(rec()),
        pr: Pr::Gone,
        pr_word: "MERGED".into(),
        ..repo()
    };
    let (c, acts) = run_raw(r);
    assert_eq!(names(&acts), [RETIRE, PUSH_BRANCH]);
    assert_eq!(pubd(find(&acts, RETIRE)).subject, "Retire");
    assert!(acts.iter().any(|a| a.effect == PR_TOPIC));
    assert_eq!(state(&c), State::Opening);
}

#[test_id(tkkwkva)]
#[test]
fn a_pr_the_forge_cannot_answer_for_or_one_still_pending_is_waited_on_in_silence() {
    for r in [
        Repo {
            publish_rec: Some(rec()),
            pr: Pr::Unknown,
            ..repo()
        },
        with_pr("pending", false, 0),
        with_pr("red", false, 0),
    ] {
        let (c, acts) = run(r);
        assert!(names(&acts).is_empty());
        assert_eq!(state(&c), State::Idle);
    }
}

#[test_id(tzraig9)]
#[test]
fn a_green_pr_is_settled_under_a_key_of_pr_and_head() {
    let (c, acts) = run(with_pr("green", false, 0));
    assert_eq!(names(&acts), [SETTLE]);
    assert_eq!(acts[0].key, "r/7/h1");
    assert_eq!(pubd(&acts[0]).branch, "publish/h1");
    assert_eq!(state(&c), State::Merging);
}

#[test_id(tu1tavz)]
#[test]
fn an_untested_pr_is_rerun_once_then_alarmed_then_parked() {
    let (c, acts) = run(with_pr("untested", false, 0));
    assert_eq!(names(&acts), [RERUN]);
    assert_eq!(pubd(&acts[0]).record["rerun"], "1");
    assert_eq!(state(&c), State::Rerun);
    let (c, acts) = run(with_pr("untested", false, 1));
    assert_eq!(names(&acts), [NOTIFY, RECORD]);
    assert_eq!(pubd(&acts[1]).record["alarmed"], "1");
    assert_eq!(state(&c), State::Alarmed);
    let (c, acts) = run(with_pr("untested", false, 2));
    assert!(names(&acts).is_empty());
    assert_eq!(state(&c), State::Alarmed);
}

#[test_id(tvag47z)]
#[test]
fn a_red_pr_behind_the_head_is_superseded_by_cancelling_its_runs_and_closing_it() {
    let (c, acts) = run(with_pr("red", true, 0));
    assert_eq!(names(&acts), [CANCEL_RUNS, PR_CLOSE]);
    let close = pubd(&acts[1]);
    assert_eq!((close.head.as_str(), close.base.as_str()), ("h2", "h1"));
    assert!(close.title.starts_with("publish: h1"));
    assert_eq!(state(&c), State::Superseding);
}

#[test_id(t50feia)]
#[test]
fn a_pr_with_no_ci_run_and_no_bound_to_judge_it_by_is_waited_on_with_one_page() {
    let (c, acts) = run(with_pr("no_run", false, 0));
    assert_eq!(names(&acts), [NOTIFY]);
    assert!(pubd(&acts[0]).body.contains("SPIRA_PUBLISH_NO_RUN_SECS"));
    let (_, again) = decide(&c, &snap(with_pr("no_run", false, 0)));
    assert!(names(&again).is_empty());
}

#[test_id(tus86oy)]
#[test]
fn a_pr_with_no_ci_run_past_its_bound_has_ci_started_and_a_hand_paged_once() {
    let policy = Policy {
        no_run_secs: Some(60),
        ..Policy::default()
    };
    let (c, acts) = decide_with(
        &policy,
        &Carry::default(),
        &snap(with_pr("no_run", false, 0)),
    );
    assert_eq!(names(&acts), [START_CI, NOTIFY, RECORD]);
    assert_eq!(pubd(find(&acts, START_CI)).record["ci_started"], "1000");
    assert_eq!(state(&c), State::Open);
    let mut r = with_pr("no_run", false, 0);
    r.publish_rec.as_mut().unwrap().ci_started = 900;
    let (c, acts) = decide_with(&policy, &Carry::default(), &snap(r));
    assert!(names(&acts).is_empty());
    assert_eq!(state(&c), State::Alarmed);
}

#[test_id(tq5ulj9)]
#[test]
fn a_pr_with_no_ci_run_inside_its_bound_is_not_yet_acted_on() {
    let policy = Policy {
        no_run_secs: Some(10_000),
        ..Policy::default()
    };
    let (_, acts) = decide_with(
        &policy,
        &Carry::default(),
        &snap(with_pr("no_run", false, 0)),
    );
    assert!(names(&acts).is_empty());
}

#[test_id(trtdrui)]
#[test]
fn a_rerun_is_deferred_while_the_round_holds_the_hypervisor_until_the_deferral_runs_out() {
    let policy = Policy {
        defer_max: 2,
        ..Policy::default()
    };
    let held = |at: u64| Repo {
        round_holds_hypervisor: true,
        observed_at: at,
        ..with_pr("untested", false, 0)
    };
    let (c, acts) = decide_with(&policy, &Carry::default(), &snap(held(1_000)));
    assert!(names(&acts).is_empty());
    assert_eq!(
        (
            state(&c),
            c.repos["r"].deferred_ticks,
            c.repos["r"].deferred_at
        ),
        (State::Deferred, 1, 1_000)
    );
    let limit = 1_000 + deferral_s(&policy);
    let (c, acts) = decide_with(&policy, &c, &snap(held(limit - 1)));
    assert!(names(&acts).is_empty());
    assert_eq!(c.repos["r"].deferred_ticks, 2);
    let (c, acts) = decide_with(&policy, &c, &snap(held(limit)));
    assert_eq!(names(&acts), [RERUN]);
    assert_eq!(c.repos["r"].deferred_ticks, 0);
}

#[test_id(tj4cncm)]
#[test]
fn a_hypervisor_held_by_the_round_does_not_defer_a_push_mode_repo_or_a_policy_that_never_defers() {
    let held = Repo {
        round_holds_hypervisor: true,
        publish_mode: "push".into(),
        ..with_pr("untested", false, 0)
    };
    assert_eq!(names(&run(held).1), [RERUN]);
    let policy = Policy {
        defer_max: 0,
        ..Policy::default()
    };
    let held = Repo {
        round_holds_hypervisor: true,
        ..with_pr("untested", false, 0)
    };
    assert_eq!(
        names(&decide_with(&policy, &Carry::default(), &snap(held)).1),
        [RERUN]
    );
}

#[test_id(tsu3ovx)]
#[test]
fn a_red_head_whose_fix_forward_bead_is_live_is_not_published_again() {
    let r = Repo {
        red_marker: Some("h2".into()),
        fix_forward_live: true,
        ..repo()
    };
    assert!(names(&run(r).1).is_empty());
    let r = Repo {
        red_marker: Some("h2".into()),
        fix_forward_live: false,
        ..repo()
    };
    assert_eq!(names(&run(r).1), [PUSH_BRANCH]);
}

#[test_id(tbz9t15)]
#[test]
fn a_kept_read_already_acted_on_is_not_acted_on_twice_but_one_that_only_notified_is_looked_at_again(
) {
    let r = Repo {
        kept: true,
        ..repo()
    };
    let (c, acts) = run(r.clone());
    assert_eq!(names(&acts), [PUSH_BRANCH]);
    assert!(c.repos["r"].spent);
    let (c, acts) = decide(
        &c,
        &snap(Repo {
            kept: true,
            ..repo()
        }),
    );
    assert!(names(&acts).is_empty());
    assert_eq!(state(&c), State::Opening);
    let refused = Repo {
        diverged: Some(true),
        kept: true,
        ..repo()
    };
    assert!(!run(refused).0.repos["r"].spent);
}

#[test_id(to6dw30)]
#[test]
fn an_open_pr_is_told_to_the_topics_by_its_ci_state() {
    let (_, acts) = run_raw(with_pr("pending", false, 0));
    assert_eq!(acts.iter().filter(|a| a.effect == PR_TOPIC).count(), 1);
}

#[test_id(tkua9ks)]
#[test]
fn a_push_to_the_branch_that_succeeded_asks_for_the_pr_on_the_branch_it_answered() {
    let body = serde_json::to_string(&Pub {
        branch: "publish/h2".into(),
        ..Pub::default()
    })
    .unwrap();
    let (c, acts) = on_outcome(
        &carry_at(State::Opening),
        PUSH_BRANCH,
        true,
        &body,
        &at_head(),
        5,
    );
    assert_eq!(names(&acts), [PR_CREATE]);
    assert_eq!(acts[0].key, "r/h2");
    assert_eq!(pubd(&acts[0]).branch, "publish/h2");
    assert_eq!(state(&c), State::Opening);
}

#[test_id(t9n56i5)]
#[test]
fn a_created_pr_is_recorded_told_as_opened_and_the_task_goes_idle() {
    let body = serde_json::to_string(&Created { pr: 12 }).unwrap();
    let (c, acts) = on_outcome(
        &carry_at(State::Opening),
        PR_CREATE,
        true,
        &body,
        &at_head(),
        5,
    );
    assert_eq!(names(&acts), [RECORD]);
    assert_eq!(
        (
            acts.last().unwrap().key.as_str(),
            pubd(find(&acts, RECORD)).pr
        ),
        ("r/12", 12)
    );
    assert!(acts
        .iter()
        .any(|a| a.effect == PR_TOPIC && a.input.contains("OPENED")));
    assert_eq!(state(&c), State::Idle);
}

#[test_id(ts1xirp)]
#[test]
fn a_forge_push_that_succeeded_ends_the_publish() {
    let (c, acts) = on_outcome(
        &carry_at(State::Opening),
        PUSH_FORGE,
        true,
        "",
        &at_head(),
        5,
    );
    assert!(acts.is_empty());
    assert_eq!(state(&c), State::Idle);
}

#[test_id(tlbesqr)]
#[test]
fn a_failed_push_or_pr_create_refuses_the_repo_and_tells_a_hand_what_failed() {
    for effect in [PUSH_BRANCH, PUSH_FORGE, PR_CREATE] {
        let (c, acts) = on_outcome(
            &carry_at(State::Opening),
            effect,
            false,
            " boom ",
            &at_head(),
            5,
        );
        assert_eq!(names(&acts), [NOTIFY]);
        let n = pubd(&acts[0]);
        assert_eq!(n.body, "boom");
        assert!(n.subject.contains(effect.trim_start_matches("publish.")));
        assert_eq!(state(&c), State::Refused);
    }
}

#[test_id(tsle61t)]
#[test]
fn a_superseded_pr_closed_is_retired_and_the_new_head_pushed_a_close_that_failed_refuses() {
    let (c, acts) = on_outcome(
        &carry_at(State::Superseding),
        PR_CLOSE,
        true,
        "",
        &at_head(),
        5,
    );
    assert_eq!(names(&acts), [RETIRE, PUSH_BRANCH]);
    assert_eq!(pubd(&acts[0]).subject, "Supersede");
    assert_eq!(acts[1].key, "r/branch/h2");
    assert_eq!(state(&c), State::Opening);
    let (c, acts) = on_outcome(
        &carry_at(State::Superseding),
        PR_CLOSE,
        false,
        "no",
        &at_head(),
        5,
    );
    assert!(acts.is_empty());
    assert_eq!(state(&c), State::Refused);
}

#[test_id(tc3wkex)]
#[test]
fn a_close_that_replaced_a_pr_tells_the_topics_it_closed_and_an_adoption_close_does_not() {
    let mut p = at_head();
    p.title = "t".into();
    let (_, acts) = on_outcome(&carry_at(State::Superseding), PR_CLOSE, true, "", &p, 5);
    assert!(acts
        .iter()
        .any(|a| a.effect == PR_TOPIC && a.input.contains("CLOSED")));
    let (_, acts) = on_outcome(
        &carry_at(State::Adopting),
        PR_CLOSE,
        true,
        "",
        &at_head(),
        5,
    );
    assert!(acts.is_empty());
}

#[test_id(tsmg6sw)]
#[test]
fn an_adopted_record_goes_straight_to_settling_and_a_failed_one_refuses() {
    let (c, acts) = on_outcome(&carry_at(State::Adopting), RECORD, true, "", &at_head(), 5);
    assert_eq!(names(&acts), [SETTLE]);
    assert_eq!(state(&c), State::Merging);
    let (c, acts) = on_outcome(&carry_at(State::Adopting), RECORD, false, "", &at_head(), 5);
    assert!(acts.is_empty());
    assert_eq!(state(&c), State::Refused);
}

#[test_id(tml54fw)]
#[test]
fn a_settle_that_merged_is_told_as_merged_and_one_that_failed_tells_a_hand() {
    let merged = serde_json::to_string(&serde_json::json!({ "settled": true })).unwrap();
    let (c, acts) = on_outcome(
        &carry_at(State::Merging),
        SETTLE,
        true,
        &merged,
        &at_head(),
        5,
    );
    assert!(acts
        .iter()
        .any(|a| a.effect == PR_TOPIC && a.input.contains("MERGED")));
    assert_eq!(state(&c), State::Idle);
    let (c, acts) = on_outcome(
        &carry_at(State::Merging),
        SETTLE,
        false,
        "conflict",
        &at_head(),
        5,
    );
    assert_eq!(names(&acts), [NOTIFY]);
    assert!(pubd(&acts[0]).subject.contains("green but not merged"));
    assert_eq!(state(&c), State::Refused);
}

#[test_id(teqh4s3)]
#[test]
fn a_retire_that_failed_tells_a_hand_whatever_the_state() {
    let (c, acts) = on_outcome(
        &carry_at(State::Idle),
        RETIRE,
        false,
        "locked",
        &at_head(),
        5,
    );
    assert_eq!(names(&acts), [NOTIFY]);
    assert_eq!(state(&c), State::Idle);
}

#[test_id(t4yvm5k)]
#[test]
fn an_outcome_lost_at_restart_is_not_a_failure_and_changes_nothing() {
    let before = carry_at(State::Opening);
    let (c, acts) = on_outcome(
        &before,
        PR_CREATE,
        false,
        runtime::engine::LOST_AT_RESTART,
        &at_head(),
        5,
    );
    assert_eq!((c, acts), (before, vec![]));
}

#[test_id(tvhyu7v)]
#[test]
fn the_state_table_allows_its_rows_and_refuses_the_rest_naming_the_state() {
    assert_eq!(step(State::Idle, Trigger::Tick), Ok(State::Observing));
    assert_eq!(step(State::Opening, Trigger::PrCreated), Ok(State::Open));
    assert!(step(State::Idle, Trigger::PrCreated)
        .unwrap_err()
        .contains("Idle"));
    for (from, on, to) in TABLE {
        assert_eq!(step(*from, *on), Ok(*to));
    }
}

#[test_id(t82mr2c)]
#[test]
fn a_settle_reads_the_prs_ci_into_the_act_it_calls_for() {
    assert_eq!(settle(None), Settle::Open);
    assert_eq!(settle(Some(&Pr::Gone)), Settle::Retire);
    assert_eq!(settle(Some(&Pr::Unknown)), Settle::Wait);
    assert_eq!(
        settle(Some(&open_pr("untested", true, 0))),
        Settle::Supersede
    );
    assert_eq!(settle(Some(&open_pr("green", true, 0))), Settle::Wait);
    let p = Policy {
        no_run_secs: Some(50),
        ..Policy::default()
    };
    let mut r = rec();
    r.opened = 100;
    let no_run = open_pr("no_run", false, 0);
    assert_eq!(settle_with(&p, Some(&r), 149, Some(&no_run)), Settle::Wait);
    assert_eq!(
        settle_with(&p, Some(&r), 150, Some(&no_run)),
        Settle::StartCi
    );
    r.ci_started = 140;
    assert_eq!(
        settle_with(&p, Some(&r), 190, Some(&no_run)),
        Settle::Parked
    );
}

#[test_id(tuk0ry7)]
#[test]
fn the_policy_reads_its_bounds_from_the_pins_and_keeps_the_defaults_for_the_rest() {
    let pins = BTreeMap::from([
        (
            "SPIRA_PUBLISH_SETTLE_DEFER_MAX".to_string(),
            " 5 ".to_string(),
        ),
        ("SPIRA_PUBLISH_NO_RUN_SECS".to_string(), "90".to_string()),
    ]);
    assert_eq!(
        Policy::pinned(&pins),
        Policy {
            defer_max: 5,
            no_run_secs: Some(90)
        }
    );
    assert_eq!(Policy::pinned(&BTreeMap::new()), Policy::default());
    let bad = BTreeMap::from([("SPIRA_PUBLISH_NO_RUN_SECS".to_string(), "soon".to_string())]);
    assert_eq!(Policy::pinned(&bad).no_run_secs, None);
}

#[test_id(t9letz8)]
#[test]
fn the_next_look_is_the_earlier_of_the_deferral_end_and_the_no_run_bound_and_never_in_the_past() {
    let policy = Policy {
        defer_max: 2,
        no_run_secs: Some(100),
    };
    let deferred = RepoCarry {
        state: State::Deferred,
        deferred_ticks: 1,
        deferred_at: 1_000,
        ..RepoCarry::default()
    };
    let r = Repo {
        observed_at: 1_010,
        ..repo()
    };
    assert_eq!(
        look_in_s(&policy, &deferred, &r),
        Some(deferral_s(&policy) - 10)
    );
    let waiting = Repo {
        publish_rec: Some(rec()),
        pr: open_pr("no_run", false, 0),
        observed_at: 150,
        ..repo()
    };
    assert_eq!(
        look_in_s(&policy, &RepoCarry::default(), &waiting),
        Some(50)
    );
    let past = Repo {
        observed_at: 5_000,
        ..waiting
    };
    assert_eq!(look_in_s(&policy, &RepoCarry::default(), &past), None);
    assert_eq!(look_in_s(&policy, &RepoCarry::default(), &repo()), None);
}

#[test_id(t0aa4ab)]
#[test]
fn the_next_wake_is_the_soonest_look_or_retry_still_ahead() {
    let mut c = carry_at(State::Idle);
    assert_eq!(next_due(&c, 0), None);
    let rc = c.repos.get_mut("r").unwrap();
    rc.look_at_ms = 500;
    rc.retry_at_ms = 300;
    assert_eq!(next_due(&c, 0), Some(300));
    assert_eq!(next_due(&c, 300), Some(500));
    assert_eq!(next_due(&c, 500), None);
}

#[test_id(tgzqbyc)]
#[test]
fn a_pr_title_names_twelve_characters_of_the_head_and_the_repo() {
    assert_eq!(
        pr_title("0123456789abcdef", "r"),
        "publish: 0123456789ab for r"
    );
    assert_eq!(pr_title("abc", "r"), "publish: abc for r");
}

#[test_id(tpwzbvw)]
#[test]
fn a_publish_record_reads_from_its_fields_and_one_without_a_pr_number_is_none() {
    let kv = |p: &[(&str, &str)]| {
        p.iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    };
    let got = edge::publish_rec(&kv(&[
        ("pr", "#12"),
        ("head", "h"),
        ("rerun", "1"),
        ("opened", "30"),
        ("no_run_paged", ""),
    ]));
    let got = got.unwrap();
    assert_eq!(
        (
            got.pr,
            got.head.as_str(),
            got.rerun,
            got.alarmed,
            got.opened
        ),
        (12, "h", true, false, 30)
    );
    assert!(got.no_run_paged);
    assert_eq!(edge::publish_rec(&kv(&[("head", "h")])), None);
    assert_eq!(edge::publish_rec(&kv(&[("pr", "x")])), None);
}

#[test_id(tvctc02)]
#[test]
fn a_check_status_answer_is_labelled_for_the_probe() {
    assert_eq!(edge::ci_label("green"), "green");
    assert_eq!(edge::ci_label("red\nred-suite: unit"), "red");
    assert_eq!(edge::ci_label("harness_fault"), "untested");
    assert_eq!(edge::ci_label("provision_fault"), "untested");
    assert_eq!(edge::ci_label("pending\nno-run: none yet"), "no_run");
    assert_eq!(edge::ci_label("pending"), "pending");
}

#[test_id(twug7vf)]
#[test]
fn the_forge_prs_are_asked_for_only_by_a_publishing_unstopped_repo_with_a_record_or_a_head_the_forge_lacks(
) {
    assert!(edge::asks_open_prs(true, false, true, true));
    assert!(edge::asks_open_prs(true, false, false, false));
    assert!(!edge::asks_open_prs(true, false, false, true));
    assert!(!edge::asks_open_prs(true, true, true, false));
    assert!(!edge::asks_open_prs(false, false, true, false));
}

#[test_id(tvz358a)]
#[test]
fn a_fix_forward_bead_that_cannot_be_read_is_not_live() {
    assert!(!fix_forward_live(""));
    assert!(!fix_forward_live("not json"));
}

#[test_id(tqq9em4)]
#[test]
fn a_snapshot_with_nothing_in_it_asks_publish_for_nothing() {
    assert!(decide(&Default::default(), &Default::default())
        .1
        .is_empty());
}

mod handler {
    use std::collections::BTreeMap;

    use runtime::event::Mode;
    use runtime::taskrig::TaskRig;

    use crate::publish;

    fn rig(reg: runtime::event::Registration) -> TaskRig {
        TaskRig::new(1, reg.with_mode(Mode::Act)).expect("the rig boots")
    }

    #[test_id(ttxwdd2)]
    #[test]
    fn the_observe_after_a_pr_opens_hands_its_topic_to_the_publisher_in_its_input() {
        let snap = publish::Snapshot {
            repos: [(
                "r".to_string(),
                publish::Repo {
                    mode: "queue.local".into(),
                    publish_mode: "pr".into(),
                    forge_sha: Some("h1".into()),
                    head_sha: "h2".into(),
                    diverged: Some(false),
                    ..Default::default()
                },
            )]
            .into(),
            world_running: true,
        };
        let answer = serde_json::to_string(&snap).unwrap();
        let mut rig = rig(publish::Publish::new(BTreeMap::new()).registration())
            .double(publish::OBSERVE, move |_| Ok(answer.clone()))
            .double(publish::PUSH_BRANCH, |_| {
                Ok(r#"{"repo":"r","branch":"publish/h2"}"#.into())
            })
            .double(publish::PR_CREATE, |_| Ok(r#"{"pr":9}"#.into()))
            .double(publish::RECORD, |_| Ok(String::new()))
            .double(publish::PR_TOPIC, |_| Ok(String::new()));
        let (_, stream, kind) = publish::Publish::boot();
        rig.tick(stream, kind.clone()).unwrap();
        rig.tick(stream, kind).unwrap();
        let tracked: Vec<serde_json::Value> = rig
            .requested()
            .iter()
            .filter(|r| r.name == publish::OBSERVE)
            .map(|r| {
                serde_json::from_str::<serde_json::Value>(&r.input).unwrap()["tracked"].clone()
            })
            .collect();
        assert_eq!(tracked.first(), Some(&serde_json::json!({})), "{tracked:?}");
        assert!(
            tracked.last().is_some_and(|t| t.get("pr/r/9").is_some()),
            "{tracked:?}"
        );
    }

    #[test_id(t02nr7h)]
    #[test]
    fn publish_asks_to_push_a_head_the_forge_lacks_and_then_to_create_the_pr_on_the_branch_answered(
    ) {
        let snap = publish::Snapshot {
            repos: [(
                "r".to_string(),
                publish::Repo {
                    mode: "queue.local".into(),
                    publish_mode: "pr".into(),
                    forge_sha: Some("h1".into()),
                    head_sha: "h2".into(),
                    diverged: Some(false),
                    ..Default::default()
                },
            )]
            .into(),
            world_running: true,
        };
        let answer = serde_json::to_string(&snap).unwrap();
        let mut rig = rig(publish::Publish::new(BTreeMap::new()).registration())
            .double(publish::OBSERVE, move |_| Ok(answer.clone()))
            .double(publish::PUSH_BRANCH, |_| {
                Ok(r#"{"repo":"r","branch":"publish/h2"}"#.into())
            })
            .double(publish::PR_CREATE, |_| Ok(r#"{"pr":9}"#.into()))
            .double(publish::RECORD, |_| Ok(String::new()));
        let (_, stream, kind) = publish::Publish::boot();
        rig.tick(stream, kind).unwrap();
        let asked: Vec<&str> = rig.requested().iter().map(|r| r.name.as_str()).collect();
        assert!(asked.contains(&publish::PUSH_BRANCH), "{asked:?}");
        assert!(asked.contains(&publish::PR_CREATE), "{asked:?}");
        assert!(asked.contains(&publish::RECORD), "{asked:?}");
    }
}
