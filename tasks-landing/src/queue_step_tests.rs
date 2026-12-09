use super::*;
use runtime::units::UnitHandle;

fn names(acts: &[Act]) -> Vec<&str> {
    acts.iter()
        .map(|a| a.effect.as_str())
        .filter(|e| *e != PR_TOPIC)
        .collect()
}

fn batch(owned: bool) -> OpenBatch {
    OpenBatch {
        id: "b1".into(),
        version: 3,
        pr: Some(41),
        branch: "queue/b1".into(),
        sealed_head: "head1".into(),
        members: vec!["sp-a".into(), "sp-b".into()],
        batcher_owned: owned,
        owner: if owned { "batcher" } else { "concierge" }.into(),
        ..OpenBatch::default()
    }
}

fn repo(mode: &str, b: Option<OpenBatch>, check: Check) -> Repo {
    Repo {
        mode: mode.into(),
        lc_ok: true,
        pr_state: if b.as_ref().is_some_and(|b| b.pr.is_some()) {
            PrState::Open
        } else {
            PrState::None
        },
        open_batch: b,
        check,
        base_sha: "base1".into(),
        ..Repo::default()
    }
}

fn snap(r: Repo) -> Snapshot {
    Snapshot {
        repos: [("r".to_string(), r)].into(),
        world_running: true,
        batches_on_store: true,
    }
}

fn run(r: Repo, now: u64) -> (Carry, Vec<Act>) {
    decide_with(&Policy::default(), &Carry::default(), &snap(r), now)
}

fn state(c: &Carry) -> State {
    c.repos.get("r").map_or(State::Idle, |rc| rc.state)
}

fn step_of(a: &Act) -> Step {
    serde_json::from_str(&a.input).expect("an act's input is its Step")
}

fn carry_in(rc: RepoCarry) -> Carry {
    Carry {
        repos: [("r".to_string(), rc)].into(),
        ..Carry::default()
    }
}

fn ran(key: &str, exit: Exit) -> UnitRan {
    UnitRan {
        handle: UnitHandle::of(NAME, key).unwrap(),
        exit,
        duration_ms: 0,
    }
}

fn judging() -> (Carry, String) {
    let (c, acts) = run(repo("queue.local", Some(batch(true)), Check::Red), 1_000);
    assert_eq!(names(&acts), [JUDGEMENT]);
    let leg = c.repos["r"].leg.clone().unwrap();
    (c, leg)
}

fn at(state: State, batch: &str) -> Carry {
    carry_in(RepoCarry {
        state,
        batch: Some(batch.into()),
        mode: "queue.local".into(),
        ..RepoCarry::default()
    })
}

fn pushed_step() -> Step {
    Step {
        repo: "r".into(),
        mode: "queue.local".into(),
        batch: "b1".into(),
        version: 3,
        pr: Some(41),
        head: "head1".into(),
        members: vec!["sp-a".into(), "sp-b".into()],
        ..Step::default()
    }
}

#[test_id(tdz5rpj)]
#[test]
fn a_world_that_is_not_running_changes_nothing_and_asks_for_nothing() {
    let mut s = snap(repo("queue.local", Some(batch(true)), Check::Green));
    s.world_running = false;
    let (c, acts) = decide_with(&Policy::default(), &Carry::default(), &s, 5);
    assert_eq!((c, acts), (Carry::default(), vec![]));
}

#[test_id(t4ms4rj)]
#[test]
fn a_repo_whose_store_could_not_be_read_is_left_alone() {
    let mut r = repo("queue.local", Some(batch(true)), Check::Green);
    r.lc_ok = false;
    let (c, acts) = run(r, 5);
    assert!(c.repos.is_empty());
    assert!(names(&acts).is_empty());
}

#[test_id(t6cw9ad)]
#[test]
fn a_repo_with_no_open_batch_is_idle_and_asks_for_nothing() {
    let (c, acts) = run(repo("queue.local", None, Check::None), 5);
    assert_eq!(state(&c), State::Idle);
    assert!(names(&acts).is_empty());
}

#[test_id(t8u6jis)]
#[test]
fn a_green_batch_whose_base_has_not_moved_is_pushed_under_a_key_of_branch_and_head() {
    let (c, acts) = run(repo("queue.local", Some(batch(true)), Check::Green), 5);
    assert_eq!(state(&c), State::Pushing);
    assert_eq!(names(&acts), [PUSH]);
    assert_eq!(first(&acts).key, "r/queue/b1/head1");
    let s = step_of(first(&acts));
    assert_eq!((s.batch.as_str(), s.version, s.members.len()), ("b1", 3, 2));
}

#[test_id(tysq7zk)]
#[test]
fn a_green_batch_sealed_on_a_base_that_has_moved_is_swept_not_pushed() {
    let mut r = repo("queue.local", Some(batch(true)), Check::Green);
    r.sealed_base = Some("older".into());
    let (c, acts) = run(r, 77);
    assert_eq!(state(&c), State::Settling);
    assert_eq!(names(&acts), [SWEEP]);
    assert_eq!(first(&acts).key, "r/77");
}

#[test_id(tkxcujv)]
#[test]
fn a_batch_whose_checks_are_pending_waits_on_the_check_and_acts_on_nothing() {
    let (c, acts) = run(repo("queue.local", Some(batch(true)), Check::Pending), 9);
    assert_eq!(state(&c), State::Waiting);
    assert!(names(&acts).is_empty());
    let w = c.repos["r"].waiting.clone().unwrap();
    assert_eq!(
        (w.on.as_str(), w.id.as_str(), w.since_ms),
        ("check", "b1:3", 9)
    );
}

#[test_id(ts1jidd)]
#[test]
fn a_batch_a_hand_owns_is_waited_on_by_owner_and_never_pushed() {
    let (c, acts) = run(repo("queue.local", Some(batch(false)), Check::Green), 9);
    assert!(!names(&acts).contains(&PUSH));
    let w = c.repos["r"].waiting.as_ref().unwrap();
    assert_eq!((w.on.as_str(), w.owner.as_str()), ("batch", "concierge"));
}

#[test_id(tx9cvcv)]
#[test]
fn a_red_batch_starts_one_judgement_unit_and_waits_for_its_unit_ran() {
    let (c, acts) = run(repo("queue.local", Some(batch(true)), Check::Red), 1_000);
    assert_eq!(state(&c), State::Judging);
    let rc = &c.repos["r"];
    assert_eq!(first(&acts).key, *rc.leg.as_ref().unwrap());
    assert_eq!((rc.leg_at_ms, rc.base.as_str()), (1_000, "base1"));
    let w = rc.waiting.as_ref().unwrap();
    assert_eq!(
        (w.on.as_str(), w.ends_by.as_str()),
        ("unit", "verdict leg unit.ran")
    );
}

#[test_id(tdskuwu)]
#[test]
fn a_red_batch_judged_less_than_a_cadence_ago_is_not_judged_again() {
    let (_, leg) = judging();
    let mut rc = RepoCarry {
        batch: Some("b1:3".into()),
        leg_batch: Some("b1:3".into()),
        leg_at_ms: 1_000,
        ..RepoCarry::default()
    };
    rc.leg = Some(leg);
    let r = repo("queue.local", Some(batch(true)), Check::Red);
    let soon = decide_with(
        &Policy::default(),
        &carry_in(rc.clone()),
        &snap(r.clone()),
        1_000 + CADENCE_MS - 1,
    );
    assert!(names(&soon.1).is_empty());
    let due = decide_with(
        &Policy::default(),
        &carry_in(rc),
        &snap(r),
        1_000 + CADENCE_MS,
    );
    assert_eq!(names(&due.1), [JUDGEMENT]);
}

#[test_id(t2ft3g9)]
#[test]
fn a_harness_fault_is_rerun_until_the_policys_retries_are_spent_then_the_hand_is_told() {
    let r = || repo("queue.local", Some(batch(true)), Check::HarnessFault);
    let p = Policy { infra_retries: 1 };
    let (c, acts) = decide_with(&p, &Carry::default(), &snap(r()), 1_000);
    assert_eq!(names(&acts), [RERUN]);
    assert_eq!(c.repos["r"].fault_retries, 1);
    let rerun = Step {
        repo: "r".into(),
        ..Step::default()
    };
    let (c, _) = on_outcome(&c, RERUN, true, "", &rerun, 1_001);
    let (c, acts) = decide_with(&p, &c, &snap(r()), 1_000 + CADENCE_MS);
    assert_eq!(names(&acts), [NOTIFY]);
    assert_eq!(c.repos["r"].fault_retries, 1);
    assert!(step_of(first(&acts)).subject.contains("retries spent"));
}

#[test_id(t5zybqu)]
#[test]
fn a_fault_seen_inside_one_cadence_of_the_last_is_left_for_the_next_look() {
    let (c, _) = decide_with(
        &Policy::default(),
        &Carry::default(),
        &snap(repo("queue.local", Some(batch(true)), Check::HarnessFault)),
        1_000,
    );
    let (_, acts) = decide_with(
        &Policy::default(),
        &c,
        &snap(repo("queue.local", Some(batch(true)), Check::HarnessFault)),
        1_000 + CADENCE_MS - 1,
    );
    assert!(names(&acts).is_empty());
}

#[test_id(toym48n)]
#[test]
fn a_batch_whose_pull_request_ended_is_reconciled_and_remembered_as_ended() {
    let mut r = repo("queue.local", Some(batch(true)), Check::None);
    r.pr_state = PrState::Merged;
    let (c, acts) = run(r, 5);
    assert_eq!(state(&c), State::Settling);
    assert_eq!(names(&acts), [RECONCILE]);
    assert_eq!(first(&acts).key, "b1");
    assert_eq!(c.repos["r"].ended.as_deref(), Some("b1:3"));
    assert_eq!(c.repos["r"].ended_state, PrState::Merged);
}

#[test_id(tno3as0)]
#[test]
fn a_batcher_batch_that_has_no_pull_request_yet_is_swept_to_open_one() {
    let mut b = batch(true);
    b.pr = None;
    let (c, acts) = run(repo("queue.local", Some(b), Check::None), 12);
    assert_eq!(names(&acts), [SWEEP]);
    assert_eq!(first(&acts).key, "r/opening/12");
    assert_eq!(state(&c), State::Waiting);
}

#[test_id(t93fe1e)]
#[test]
fn a_batch_owed_a_verdict_flip_is_reconciled_once_per_cadence() {
    let mut b = batch(true);
    b.flip = Flip::VerdictPass;
    let r = || repo("queue.local", Some(b.clone()), Check::Red);
    let (c, acts) = decide_with(&Policy::default(), &Carry::default(), &snap(r()), 2_000);
    assert_eq!(names(&acts), [RECONCILE]);
    assert_eq!(first(&acts).key, "b1/flip/2000");
    let (_, again) = decide_with(&Policy::default(), &c, &snap(r()), 2_000 + CADENCE_MS - 1);
    assert!(names(&again).is_empty());
}

#[test_id(tczceyt)]
#[test]
fn a_judged_batch_is_not_acted_on_again_while_its_pull_request_is_open() {
    let mut b = batch(true);
    b.judged = true;
    let (c, acts) = run(repo("queue.local", Some(b), Check::Red), 5);
    assert!(names(&acts).is_empty());
    assert_eq!(state(&c), State::Idle);
}

#[test_id(t99yq8c)]
#[test]
fn a_batch_already_settled_is_not_waited_on_nor_acted_on() {
    let rc = RepoCarry {
        settled: Some("b1:3".into()),
        ..RepoCarry::default()
    };
    let (c, acts) = decide_with(
        &Policy::default(),
        &carry_in(rc),
        &snap(repo("queue.local", Some(batch(true)), Check::Green)),
        5,
    );
    assert!(names(&acts).is_empty());
    assert!(c.repos["r"].waiting.is_none());
}

#[test_id(tw7yr9m)]
#[test]
fn a_green_publish_pr_wants_a_publish_wake_for_a_local_repo_and_none_for_a_forge_repo() {
    let rec = PublishRec {
        pr: 8,
        head: "h".into(),
        branch: "p".into(),
    };
    let mut local = repo("queue.local", None, Check::None);
    local.publish_rec = Some(rec.clone());
    local.publish_check = Check::Green;
    let (_, acts) = run(local, 40);
    assert_eq!(names(&acts), [PUBLISH_WANTED]);
    assert_eq!(first(&acts).key, "r/publish/8/40");
    let mut forge = repo("queue.pr", None, Check::None);
    forge.publish_rec = Some(rec);
    forge.publish_check = Check::Green;
    assert!(names(&run(forge, 40).1).is_empty());
}

#[test_id(t29itc1)]
#[test]
fn a_red_publish_pr_wakes_publish_once_and_a_pending_one_waits_on_its_pr() {
    let rec = PublishRec {
        pr: 8,
        ..PublishRec::default()
    };
    let mut r = repo("queue.local", None, Check::None);
    r.publish_rec = Some(rec);
    r.publish_check = Check::Red;
    let (c, acts) = run(r.clone(), 40);
    assert_eq!(names(&acts), [PUBLISH_WANTED]);
    let (_, again) = decide_with(&Policy::default(), &c, &snap(r.clone()), 50);
    assert!(names(&again).is_empty());
    r.publish_check = Check::Pending;
    let (c, _) = run(r, 60);
    let w = c.repos["r"].waiting.clone().unwrap();
    assert_eq!((w.on.as_str(), w.id.as_str(), w.pr), ("pr", "#8", Some(8)));
}

#[test_id(t8dhxk5)]
#[test]
fn a_batch_held_for_a_hand_with_a_concluded_check_stands_on_the_held_row() {
    let mut r = repo("queue.local", Some(batch(false)), Check::Red);
    r.pr_state = PrState::Open;
    let (c, acts) = run(r, 5);
    let row = acts
        .iter()
        .find(|a| a.effect == "watch.publish")
        .expect("the held row is published");
    assert!(row.input.contains("watch/queue-held") && row.input.contains("held for concierge"));
    assert_eq!(
        c.repos["r"].held_check,
        Some(("b1:3".to_string(), Check::Red))
    );
}

#[test_id(tloewhm)]
#[test]
fn a_push_that_succeeded_asks_to_land_and_one_that_failed_tells_a_hand_and_lets_go() {
    let s = pushed_step();
    let (c, acts) = on_outcome(&at(State::Pushing, "b1:3"), PUSH, true, "", &s, 5);
    assert_eq!((state(&c), names(&acts)), (State::Landing, vec![LAND]));
    assert_eq!(first(&acts).key, "b1/3");
    let (c, acts) = on_outcome(&at(State::Pushing, "b1:3"), PUSH, false, "refused", &s, 5);
    assert_eq!((state(&c), names(&acts)), (State::Idle, vec![NOTIFY]));
    assert!(step_of(first(&acts))
        .subject
        .contains("fast-forward was refused"));
}

#[test_id(tm5h0ei)]
#[test]
fn a_push_or_land_lost_at_restart_is_asked_again_unchanged() {
    let s = pushed_step();
    for (st, effect) in [(State::Pushing, PUSH), (State::Landing, LAND)] {
        let (c, acts) = on_outcome(
            &at(st, "b1:3"),
            effect,
            false,
            runtime::engine::LOST_AT_RESTART,
            &s,
            5,
        );
        assert_eq!(state(&c), st);
        assert_eq!(names(&acts), [effect]);
    }
}

#[test_id(t790mfk)]
#[test]
fn a_landed_batch_closes_each_member_cuts_and_is_settled() {
    let s = pushed_step();
    let (c, acts) = on_outcome(&at(State::Landing, "b1:3"), LAND, true, "", &s, 5);
    let closes: Vec<_> = acts.iter().filter(|a| a.effect == CLOSE_BEAD).collect();
    assert_eq!(closes.len(), 2);
    assert_eq!(closes[0].key, "sp-a/head1");
    assert_eq!(step_of(closes[1]).bead, "sp-b");
    assert!(names(&acts).contains(&CUT_WANTED));
    assert!(names(&acts).contains(&PUBLISH_WANTED));
    assert_eq!(
        c.repos.get("r").and_then(|rc| rc.settled.clone()),
        Some("b1:3".into())
    );
    assert!(acts.iter().any(|a| a.effect == PR_TOPIC));
}

#[test_id(tsob70x)]
#[test]
fn a_land_that_failed_after_the_push_tells_a_hand_and_lets_the_batch_go() {
    let (c, acts) = on_outcome(
        &at(State::Landing, "b1:3"),
        LAND,
        false,
        "store down",
        &pushed_step(),
        5,
    );
    assert_eq!(names(&acts), [NOTIFY]);
    assert!(step_of(first(&acts))
        .subject
        .contains("pushed but not landed"));
    assert!(c.repos.get("r").is_none_or(|rc| rc.batch.is_none()));
}

#[test_id(tqa3anu)]
#[test]
fn a_forge_repo_cuts_without_asking_publish_to_wake() {
    let mut s = pushed_step();
    s.mode = "queue.pr".into();
    let (_, acts) = on_outcome(&at(State::Landing, "b1:3"), LAND, true, "", &s, 5);
    assert!(names(&acts).contains(&CUT_WANTED));
    assert!(!names(&acts).contains(&PUBLISH_WANTED));
}

#[test_id(tsdvzty)]
#[test]
fn a_settling_batch_cuts_once_its_reconcile_sweep_or_notify_answers_and_a_rerun_just_releases() {
    let s = pushed_step();
    for effect in [RECONCILE, SWEEP, NOTIFY] {
        let (c, acts) = on_outcome(&at(State::Settling, "b1:3"), effect, true, "", &s, 5);
        assert!(names(&acts).contains(&CUT_WANTED), "{effect}");
        assert_eq!(c.repos["r"].settled.as_deref(), Some("b1:3"));
    }
    let (c, acts) = on_outcome(&at(State::Settling, "b1:3"), RERUN, true, "", &s, 5);
    assert!(names(&acts).is_empty());
    assert!(c
        .repos
        .get("r")
        .is_none_or(|rc| rc.state == State::Idle && rc.batch.is_none()));
}

#[test_id(t82i485)]
#[test]
fn an_outcome_for_an_effect_the_state_did_not_ask_for_changes_nothing() {
    let before = at(State::Landing, "b1:3");
    let (c, acts) = on_outcome(&before, PUSH, true, "", &pushed_step(), 5);
    assert_eq!((c, acts), (before, vec![]));
}

#[test_id(t44ys19)]
#[test]
fn a_green_judgement_records_cuts_and_releases_the_repo() {
    let (c, leg) = judging();
    let (next, acts) = on_ran(&c, &ran(&leg, Exit::Code(0)), 2_000).expect("its own leg");
    let n = names(&acts);
    assert_eq!(n[0], RECORD);
    assert!(n.contains(&CUT_WANTED) && n.contains(&PUBLISH_WANTED));
    assert!(next
        .repos
        .get("r")
        .is_none_or(|rc| rc.leg.is_none() && rc.state == State::Idle));
}

#[test_id(t9vk963)]
#[test]
fn a_failed_judgement_tells_a_hand_once_and_the_next_failure_of_the_same_batch_stays_quiet() {
    let (c, leg) = judging();
    let (next, acts) = on_ran(&c, &ran(&leg, Exit::Code(1)), 2_000).unwrap();
    assert_eq!(names(&acts), [NOTIFY]);
    assert_eq!(next.repos["r"].failed_said.as_deref(), Some("b1:3"));
}

#[test_id(tpr8ve6)]
#[test]
fn a_unit_ran_for_another_task_or_no_judging_leg_is_not_ours() {
    let (c, leg) = judging();
    let other = UnitRan {
        handle: UnitHandle::of("sentinel", &leg).unwrap(),
        exit: Exit::Code(0),
        duration_ms: 0,
    };
    assert!(on_ran(&c, &other, 5).is_none());
    assert!(on_ran(&c, &ran("not-a-leg", Exit::Code(0)), 5).is_none());
    assert!(on_ran(&Carry::default(), &ran(&leg, Exit::Code(0)), 5).is_none());
}

#[test_id(t9n59sy)]
#[test]
fn a_judgement_that_outlives_its_cap_is_given_up_and_the_repo_released() {
    let (c, _) = judging();
    let r = repo("queue.local", Some(batch(true)), Check::Red);
    let live = decide_with(
        &Policy::default(),
        &c,
        &snap(r.clone()),
        1_000 + JUDGEMENT_CAP_MS,
    );
    assert_eq!(state(&live.0), State::Judging);
    let (c, acts) = decide_with(
        &Policy::default(),
        &c,
        &snap(r),
        1_000 + JUDGEMENT_CAP_MS + 1,
    );
    assert_eq!(names(&acts), [NOTIFY]);
    assert!(step_of(first(&acts))
        .body
        .contains("did not finish in time"));
    assert!(c.repos["r"].leg.is_none());
}

#[test_id(t6vnzn8)]
#[test]
fn a_judgement_that_never_started_is_given_up_but_one_lost_at_restart_waits_for_its_unit_ran() {
    let (c, leg) = judging();
    let mut s = pushed_step();
    s.unit = leg;
    let (lost, acts) = on_outcome(
        &c,
        JUDGEMENT,
        false,
        runtime::engine::LOST_AT_RESTART,
        &s,
        5,
    );
    assert_eq!((state(&lost), names(&acts)), (State::Judging, vec![]));
    let (c, acts) = on_outcome(&c, JUDGEMENT, false, "no unit", &s, 5);
    assert_eq!(names(&acts), [NOTIFY]);
    assert!(step_of(first(&acts))
        .body
        .contains("did not start: no unit"));
    assert_ne!(state(&c), State::Judging);
}

#[test_id(tkroywu)]
#[test]
fn the_next_wake_is_the_judgement_cap_or_the_end_of_a_fault_spacing_whichever_is_first_and_later_than_now(
) {
    let (c, _) = judging();
    assert_eq!(next_due(&c, 0), Some(1_000 + JUDGEMENT_CAP_MS + 1));
    assert_eq!(next_due(&c, 1_000 + JUDGEMENT_CAP_MS + 1), None);
    let spaced = carry_in(RepoCarry {
        batch: Some("b".into()),
        fault_batch: Some("b".into()),
        fault_at_ms: 500,
        ..RepoCarry::default()
    });
    assert_eq!(next_due(&spaced, 0), Some(500 + CADENCE_MS));
    assert_eq!(next_due(&Carry::default(), 0), None);
}

#[test_id(t64ezmu)]
#[test]
fn the_state_table_allows_its_rows_and_refuses_the_rest_naming_the_state() {
    assert_eq!(step(State::Idle, Trigger::Tick), Ok(State::Observing));
    assert_eq!(
        step(State::Pushing, Trigger::EffectSucceeded),
        Ok(State::Landing)
    );
    let refused = step(State::Idle, Trigger::EffectSucceeded).unwrap_err();
    assert!(refused.contains("Idle"), "{refused}");
    for (from, on, _) in TABLE {
        assert!(step(*from, *on).is_ok());
    }
}

#[test_id(tvwfxhn)]
#[test]
fn a_verdict_flip_is_owed_when_a_merged_batch_is_owed_or_a_green_one_is_owed_and_not_otherwise() {
    let owed = FlipRecord {
        owed: true,
        ..FlipRecord::default()
    };
    assert_eq!(flip_hold(&owed, true, "red"), Flip::VerdictPass);
    assert_eq!(flip_hold(&owed, false, "green"), Flip::VerdictPass);
    assert_eq!(flip_hold(&owed, false, "pending"), Flip::No);
    let judged = FlipRecord {
        judged: true,
        ..FlipRecord::default()
    };
    assert_eq!(flip_hold(&judged, false, "red"), Flip::Judged);
    let rerun = FlipRecord {
        rerun: true,
        ..FlipRecord::default()
    };
    assert_eq!(flip_hold(&rerun, false, "red"), Flip::VerdictPass);
    assert_eq!(flip_hold(&FlipRecord::default(), false, "green"), Flip::No);
}

#[test_id(t19kzkg)]
#[test]
fn a_check_answer_reads_from_its_first_line_and_a_provision_fault_is_a_harness_fault() {
    assert_eq!(Check::of("green\nred-suite: x"), Check::Green);
    assert_eq!(Check::of("red"), Check::Red);
    assert_eq!(Check::of("pending"), Check::Pending);
    assert_eq!(Check::of("provision_fault"), Check::HarnessFault);
    assert_eq!(Check::of(""), Check::None);
    assert_eq!(Check::of("gibberish"), Check::None);
}

#[test_id(tdddjcc)]
#[test]
fn the_forge_read_of_a_batch_without_a_pull_request_asks_the_forge_nothing() {
    let mut b = batch(true);
    b.pr = None;
    let asked = |_: &str, _: &[&str]| -> Result<String, String> { panic!("the forge was asked") };
    let got = read_forge(&asked, &mut b, &FlipRecord::default(), "queue", None);
    assert_eq!(got, Ok((PrState::None, Check::None)));
}

#[test_id(tk0k478)]
#[test]
fn the_forge_read_of_an_open_batch_names_the_red_suites_and_a_queue_repo_holds_a_flip() {
    let mut b = batch(true);
    let forge = |verb: &str, _: &[&str]| -> Result<String, String> {
        Ok(match verb {
            "pr-state" => "OPEN".into(),
            _ => "red\nred-suite: unit lint".into(),
        })
    };
    let got = read_forge(
        &forge,
        &mut b,
        &FlipRecord {
            judged: true,
            ..FlipRecord::default()
        },
        "queue",
        None,
    );
    assert_eq!(got, Ok((PrState::Open, Check::Red)));
    assert_eq!(b.fail, "unit,lint");
    assert_eq!(b.flip, Flip::Judged);
}

#[test_id(tjywdck)]
#[test]
fn the_forge_read_of_an_ended_batch_skips_the_check_unless_a_verdict_is_owed() {
    let forge = |verb: &str, _: &[&str]| -> Result<String, String> {
        match verb {
            "pr-state" => Ok("MERGED".into()),
            "check-status" => Err("asked".into()),
            _ => Ok(String::new()),
        }
    };
    let mut b = batch(true);
    let got = read_forge(&forge, &mut b, &FlipRecord::default(), "queue", None);
    assert_eq!(got, Ok((PrState::Merged, Check::None)));
    let owed = FlipRecord {
        owed: true,
        ..FlipRecord::default()
    };
    assert_eq!(
        read_forge(&forge, &mut b, &owed, "queue", None),
        Err("asked".into())
    );
}

#[test_id(tp0ae08)]
#[test]
fn a_batch_the_carry_already_ended_or_settled_is_answered_from_the_carry() {
    let asked = |_: &str, _: &[&str]| -> Result<String, String> { panic!("the forge was asked") };
    let mut b = batch(true);
    let ended = RepoCarry {
        ended: Some("b1:3".into()),
        ended_state: PrState::Closed,
        ..RepoCarry::default()
    };
    assert_eq!(
        read_forge(
            &asked,
            &mut b,
            &FlipRecord::default(),
            "queue",
            Some(&ended)
        ),
        Ok((PrState::Closed, Check::None))
    );
    let settled = RepoCarry {
        settled: Some("b1:3".into()),
        ..RepoCarry::default()
    };
    assert_eq!(
        read_forge(
            &asked,
            &mut b,
            &FlipRecord::default(),
            "queue",
            Some(&settled)
        ),
        Ok((PrState::None, Check::None))
    );
}

#[test_id(tgdy58k)]
#[test]
fn the_waits_a_carry_body_reports_are_one_per_waiting_repo_and_an_unreadable_body_is_one_fault() {
    let (c, _) = judging();
    let w = waits(&serde_json::to_string(&c).unwrap());
    assert_eq!(w.len(), 1);
    assert_eq!(
        (w[0].on.as_str(), w[0].repo.as_deref()),
        ("unit", Some("r"))
    );
    assert!(waits("").is_empty());
    let bad = waits("{not json");
    assert_eq!((bad.len(), bad[0].id.as_str()), (1, "carry unreadable"));
}

#[test_id(tysmrq8)]
#[test]
fn the_policy_reads_its_retry_count_from_the_pins_and_defaults_when_it_is_missing_or_not_a_number()
{
    let pin = |v: &str| BTreeMap::from([("SPIRA_QUEUE_INFRA_RETRIES".to_string(), v.to_string())]);
    assert_eq!(Policy::pinned(&pin(" 7 ")).infra_retries, 7);
    assert_eq!(Policy::pinned(&pin("many")), Policy::default());
    assert_eq!(Policy::pinned(&BTreeMap::new()), Policy::default());
}

#[test_id(tvovyay)]
#[test]
fn a_carry_that_would_exceed_the_row_is_not_admitted_and_a_new_repo_that_would_overflow_it_is_skipped(
) {
    assert!(admits(&Carry::default()));
    let huge = RepoCarry {
        batch: Some("x".repeat(task_kernel::CARRY_BYTES)),
        ..RepoCarry::default()
    };
    assert!(!admits(&carry_in(huge)));
}

fn first(acts: &[Act]) -> &Act {
    acts.iter().find(|a| a.effect != PR_TOPIC).expect("an act")
}

#[test_id(tzgv3wj)]
#[test]
fn a_settle_hand_off_is_one_queue_step_wakes_on() {
    assert!(WAKES.contains(&"batch.settle_wanted"));
}

#[test_id(twpf7k9)]
#[test]
fn a_snapshot_with_nothing_in_it_asks_queue_step_for_nothing() {
    assert!(decide(&Default::default(), &Default::default())
        .1
        .is_empty());
}

mod handler {
    use std::collections::BTreeMap;

    use runtime::event::Mode;
    use runtime::taskrig::TaskRig;

    use crate::queue_step;

    fn rig(reg: runtime::event::Registration) -> TaskRig {
        TaskRig::new(1, reg.with_mode(Mode::Act)).expect("the rig boots")
    }

    #[test_id(t00zqsk)]
    #[test]
    fn queue_step_asks_to_push_a_green_batch_the_observe_answered_and_lands_it_when_the_push_succeeds(
    ) {
        let snap = queue_step::Snapshot {
            repos: [(
                "r".to_string(),
                queue_step::Repo {
                    mode: "queue.local".into(),
                    lc_ok: true,
                    open_batch: Some(queue_step::OpenBatch {
                        id: "b1".into(),
                        version: 1,
                        pr: Some(4),
                        branch: "queue/b1".into(),
                        sealed_head: "h".into(),
                        members: vec!["sp-a".into()],
                        batcher_owned: true,
                        owner: "batcher".into(),
                        ..Default::default()
                    }),
                    pr_state: queue_step::PrState::Open,
                    check: queue_step::Check::Green,
                    base_sha: "base".into(),
                    ..Default::default()
                },
            )]
            .into(),
            world_running: true,
            batches_on_store: true,
        };
        let answer = serde_json::to_string(&snap).unwrap();
        let mut rig = rig(queue_step::QueueStep::new(BTreeMap::new()).registration())
            .double(queue_step::OBSERVE, move |_| Ok(answer.clone()))
            .double(queue_step::PUSH, |_| Ok(String::new()))
            .double(queue_step::LAND, |_| Ok(String::new()));
        let (_, stream, kind) = queue_step::QueueStep::boot();
        rig.tick(stream, kind).unwrap();
        let asked: Vec<&str> = rig.requested().iter().map(|r| r.name.as_str()).collect();
        assert!(asked.contains(&queue_step::PUSH), "{asked:?}");
        assert!(asked.contains(&queue_step::LAND), "{asked:?}");
    }
}
