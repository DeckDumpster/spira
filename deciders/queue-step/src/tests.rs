use super::*;
use decider::Facts;

pub(super) const NOW: u64 = 5_000_000;

fn round(repo: &str, id: &str, created: u64, fields: &[(&str, &str)]) -> serde_json::Value {
    let round: serde_json::Map<String, serde_json::Value> = fields
        .iter()
        .map(|(k, v)| (k.to_string(), serde_json::json!(v)))
        .collect();
    serde_json::json!({
        "key": format!("batches/{repo}/{id}"),
        "create_rev": { "main": created },
        "value": { "data": { "batch_id": id, "repo": repo, "state": "Open", "round": round } },
    })
}

fn listed(items: Vec<serde_json::Value>) -> String {
    serde_json::json!({ "ok": { "items": items, "list_rev": 9 } }).to_string()
}

fn forge_round(repo: &str, id: &str, extra: &[(&str, &str)]) -> serde_json::Value {
    let mut fields = vec![
        ("forge.phase", "open"),
        ("owner", "batcher"),
        ("branch", "queue/b1"),
        ("head", "head1"),
        ("members", "sp-a:t1 sp-b:t2"),
        ("pr", "41"),
        ("opened", "100"),
    ];
    fields.extend_from_slice(extra);
    round(repo, id, 1, &fields)
}

fn facts_of(batches: &str) -> Facts {
    Facts {
        reads: [
            (IN_DELIVERY.to_string(), "[]".to_string()),
            (BATCHES.to_string(), batches.to_string()),
        ]
        .into(),
        ..Facts::default()
    }
}

fn turn_with(event: Event, carried: &Carry, facts: Result<&Facts, &str>) -> Decision<Carry> {
    Decide::default().decide(&Input {
        event: &event,
        now_ms: NOW,
        facts,
        delivered: &[],
        carried,
        config: &Config::default(),
    })
}

fn turn(event: Event, carried: &Carry, batches: &str) -> Decision<Carry> {
    turn_with(event, carried, Ok(&facts_of(batches)))
}

fn answered(name: &str, input: &str, outcome: Answer) -> Event {
    Event::Answered {
        asked: Asked {
            name: name.into(),
            input: input.into(),
        },
        outcome,
    }
}

pub(super) fn observed(snap: &Snapshot) -> Event {
    answered(
        OBSERVE,
        "",
        Answer::Succeeded(serde_json::to_string(snap).unwrap()),
    )
}

/// What the registry, files and git said of repository `r`.
fn seen(mode: &str) -> Snapshot {
    Snapshot {
        repos: [(
            "r".to_string(),
            Repo {
                mode: mode.into(),
                base_sha: "base1".into(),
                ..Repo::default()
            },
        )]
        .into(),
        world_running: true,
        batches_on_store: true,
    }
}

pub(super) fn requests(d: &Decision<Carry>) -> Vec<&Request> {
    d.effects
        .iter()
        .filter_map(|e| match e {
            Effect::Request(r) | Effect::Probe(r) => Some(r),
            _ => None,
        })
        .collect()
}

pub(super) fn names(d: &Decision<Carry>) -> Vec<&str> {
    requests(d)
        .iter()
        .map(|r| r.name.as_str())
        .filter(|n| *n != PR_TOPIC)
        .collect()
}

pub(super) fn only<'a>(d: &'a Decision<Carry>, name: &str) -> &'a Request {
    let found: Vec<_> = requests(d).into_iter().filter(|r| r.name == name).collect();
    assert_eq!(found.len(), 1, "{name} in {:?}", d.effects);
    found[0]
}

fn forge_ask(d: &Decision<Carry>) -> ForgeAsk {
    serde_json::from_str(&only(d, FORGE_READ).input).expect("the forge read's input is its ask")
}

/// The forge's answer for repository `r`: the pull request's state and the check it shows.
fn forge_said(pr_state: &str, status: Option<&str>) -> Answer {
    let said = RepoAnswer {
        pr_state: Some(pr_state.into()),
        status: status.map(str::to_string),
        ..RepoAnswer::default()
    };
    Answer::Succeeded(
        serde_json::to_string(&ForgeAnswer {
            repos: [("r".to_string(), said)].into(),
        })
        .unwrap(),
    )
}

/// One pass over a store holding batch `b1` of `r`: the observe's answer, then the forge's.
fn pass(
    mode: &str,
    extra: &[(&str, &str)],
    pr_state: &str,
    status: Option<&str>,
) -> Decision<Carry> {
    let batches = listed(vec![forge_round("r", "b1", extra)]);
    let planned = turn(observed(&seen(mode)), &Carry::default(), &batches);
    let input = only(&planned, FORGE_READ).input.clone();
    turn(
        answered(FORGE_READ, &input, forge_said(pr_state, status)),
        &Carry::default(),
        &batches,
    )
}

#[test_id(t0mq3vz)]
#[test]
fn a_wake_asks_the_observe_for_the_open_pull_request_topics_the_carry_holds() {
    let mut carry = Carry::default();
    let mut rc = RepoCarry::default();
    rc.told.say("r", 41, told::OPENED, "", "", 1);
    carry.repos.insert("r".into(), rc);
    let d = turn(Event::Woke, &carry, &listed(vec![]));
    let probe = only(&d, OBSERVE);
    let ask: ObserveIn = serde_json::from_str(&probe.input).unwrap();
    assert_eq!(ask.now_ms, NOW);
    assert!(ask.tracked.contains_key("pr/r/41"), "{:?}", ask.tracked);
    assert!(
        matches!(d.effects[0], Effect::Probe(_)),
        "the observe is a probe"
    );
    assert_eq!(d.carry, carry);
}

#[test_id(t8dhs1c)]
#[test]
fn a_settle_hand_off_asks_for_an_observe_like_a_wake() {
    let d = turn(
        Event::Heard {
            tag: SETTLE_WANTED.into(),
            body: String::new(),
        },
        &Carry::default(),
        &listed(vec![]),
    );
    assert_eq!(names(&d), [OBSERVE]);
}

#[test_id(tg1ke7p)]
#[test]
fn a_wake_with_a_judgement_leg_in_flight_reads_the_unit_too_so_a_lost_unit_ran_still_ends_it() {
    let rc = RepoCarry {
        state: State::Judging,
        leg: Some("r.b1judgement1".into()),
        ..RepoCarry::default()
    };
    let carry = Carry {
        repos: [("r".to_string(), rc)].into(),
        ..Carry::default()
    };
    let d = turn(Event::Woke, &carry, &listed(vec![]));
    assert_eq!(names(&d), [OBSERVE, UNIT_FACTS]);
}

#[test_id(t4wp6xe)]
#[test]
fn a_repo_with_no_open_batch_is_decided_at_once_and_asks_the_forge_nothing() {
    let d = turn(
        observed(&seen("queue.local")),
        &Carry::default(),
        &listed(vec![]),
    );
    assert!(names(&d).is_empty(), "{:?}", d.effects);
    assert_eq!(d.carry, Carry::default());
}

#[test_id(tj2yb9r)]
#[test]
fn an_open_batch_of_the_store_asks_for_the_read_of_its_pull_request_and_its_check() {
    let batches = listed(vec![forge_round("r", "b1", &[])]);
    let d = turn(observed(&seen("queue")), &Carry::default(), &batches);
    assert_eq!(names(&d), [FORGE_READ]);
    let ask = forge_ask(&d);
    let plan = ask.repos["r"].batch.clone();
    assert_eq!(
        plan,
        Some(ForgePlan::Read(Reads {
            pr: "41".into(),
            branch: "queue/b1".into(),
            batcher_owned: true,
            held: None,
            check_when_ended: false,
        }))
    );
    assert!(
        matches!(d.effects[0], Effect::Probe(_)),
        "the forge read is a probe"
    );
    assert_eq!(
        ask.snapshot.repos["r"]
            .open_batch
            .as_ref()
            .map(|b| b.members.clone()),
        Some(vec!["sp-a".to_string(), "sp-b".to_string()])
    );
}

#[test_id(tr5nv0f)]
#[test]
fn a_batch_owing_a_flip_has_the_check_of_its_ended_pull_request_read_and_one_not_owing_has_none() {
    let plan = |extra: &[(&str, &str)]| {
        let batches = listed(vec![forge_round("r", "b1", extra)]);
        let d = turn(observed(&seen("queue")), &Carry::default(), &batches);
        match forge_ask(&d).repos["r"].batch.clone() {
            Some(ForgePlan::Read(reads)) => reads,
            other => panic!("no read planned: {other:?}"),
        }
    };
    let owed = plan(&[("flip_tests", "a;b")]);
    assert!(owed.check_when_ended);
    assert_eq!(owed.check_for(PrState::Merged), CheckRead::Read);
    let plain = plan(&[]);
    assert!(!plain.check_when_ended);
    assert_eq!(plain.check_for(PrState::Merged), CheckRead::Skip);
    assert_eq!(plain.check_for(PrState::Open), CheckRead::Read);
    let rerun = plan(&[("flip_rerun", "1")]);
    assert_eq!(rerun.check_for(PrState::Closed), CheckRead::Read);
}

#[test_id(tz7ud3k)]
#[test]
fn a_batch_the_carry_already_ended_or_settled_is_planned_no_read() {
    let batches = listed(vec![forge_round("r", "b1", &[])]);
    let at = |rc: RepoCarry| {
        let carry = Carry {
            repos: [("r".to_string(), rc)].into(),
            ..Carry::default()
        };
        turn(observed(&seen("queue")), &carry, &batches)
    };
    let ended = at(RepoCarry {
        ended: Some("b1:0".into()),
        ended_state: PrState::Merged,
        ..RepoCarry::default()
    });
    assert!(
        names(&ended).iter().all(|n| *n != FORGE_READ),
        "{:?}",
        ended.effects
    );
    assert_eq!(names(&ended), [RECONCILE]);
    let settled = at(RepoCarry {
        settled: Some("b1:0".into()),
        ..RepoCarry::default()
    });
    assert!(names(&settled).is_empty(), "{:?}", settled.effects);
}

#[test_id(tf3xh8m)]
#[test]
fn a_held_check_of_a_batch_waiting_on_its_owner_is_not_read_again_while_the_pull_request_is_open() {
    let batches = listed(vec![forge_round("r", "b1", &[("owner", "concierge")])]);
    let carry = Carry {
        repos: [(
            "r".to_string(),
            RepoCarry {
                held_check: Some(("b1:0".into(), Check::Green)),
                ..RepoCarry::default()
            },
        )]
        .into(),
        ..Carry::default()
    };
    let d = turn(observed(&seen("queue")), &carry, &batches);
    let Some(ForgePlan::Read(reads)) = forge_ask(&d).repos["r"].batch.clone() else {
        panic!("no read planned");
    };
    assert_eq!(
        reads.check_for(PrState::Open),
        CheckRead::Held(Check::Green)
    );
    assert_eq!(reads.check_for(PrState::Merged), CheckRead::Skip);
}

#[test_id(t9ak2sw)]
#[test]
fn a_green_pull_request_at_an_unmoved_base_asks_to_push_keyed_by_branch_and_head() {
    let d = pass("queue.local", &[], "OPEN", Some("green"));
    let push = only(&d, PUSH);
    assert_eq!(push.key, "r/queue/b1/head1");
    assert_eq!(push.deadline_ms, 60_000);
    assert!(
        !requests(&d).iter().any(|r| r.name == LAND),
        "land waits for the push"
    );
    let step: Step = serde_json::from_str(&push.input).unwrap();
    assert_eq!((step.batch.as_str(), step.head.as_str()), ("b1", "head1"));
    assert_eq!(d.carry.repos["r"].state, State::Pushing);
}

#[test_id(tb6lr4g)]
#[test]
fn a_merged_batch_owing_a_flip_hands_its_check_to_the_verdict_pass_as_a_reconcile() {
    let d = pass(
        "queue",
        &[("flip_tests", "a;b")],
        "MERGED",
        Some("red\nred-suite: unit"),
    );
    let reconcile = only(&d, RECONCILE);
    assert!(reconcile.key.starts_with("b1/flip/"), "{}", reconcile.key);
    assert_eq!(
        d.carry.repos["r"].state,
        State::Waiting,
        "the batch stays open for a later look"
    );
}

#[test_id(tm0pe5j)]
#[test]
fn a_red_check_the_forge_calls_tests_the_flip_rerun_takes_is_a_verdict_flip_in_a_queue_repo() {
    let batches = listed(vec![forge_round("r", "b1", &[])]);
    let planned = turn(observed(&seen("queue")), &Carry::default(), &batches);
    let input = only(&planned, FORGE_READ).input.clone();
    let said = |candidate: bool| {
        let one = RepoAnswer {
            pr_state: Some("OPEN".into()),
            status: Some("red".into()),
            candidate,
            ..RepoAnswer::default()
        };
        let answer = ForgeAnswer {
            repos: [("r".to_string(), one)].into(),
        };
        turn(
            answered(
                FORGE_READ,
                &input,
                Answer::Succeeded(serde_json::to_string(&answer).unwrap()),
            ),
            &Carry::default(),
            &batches,
        )
    };
    assert_eq!(
        names(&said(true)),
        [RECONCILE],
        "a flip is the verdict pass's"
    );
    assert_eq!(
        names(&said(false)),
        [JUDGEMENT],
        "a red that is no flip is judged"
    );
}

#[test_id(tq8nc1d)]
#[test]
fn a_green_check_on_a_moved_base_is_swept_and_a_pending_one_waits() {
    let moved = pass("queue.local", &[], "OPEN", Some("green"));
    assert!(names(&moved).contains(&PUSH));
    let mut snap = seen("queue.local");
    snap.repos.get_mut("r").unwrap().sealed_base = Some("older".into());
    let batches = listed(vec![forge_round("r", "b1", &[])]);
    let planned = turn(observed(&snap), &Carry::default(), &batches);
    let input = only(&planned, FORGE_READ).input.clone();
    let d = turn(
        answered(FORGE_READ, &input, forge_said("OPEN", Some("green"))),
        &Carry::default(),
        &batches,
    );
    assert_eq!(names(&d), [SWEEP]);
    let waiting = pass("queue.local", &[], "OPEN", Some("pending"));
    assert!(names(&waiting).is_empty(), "{:?}", waiting.effects);
}

#[test_id(tu4wy6a)]
#[test]
fn a_push_that_succeeded_asks_to_land_under_the_batch_and_version_and_a_land_closes_each_member() {
    let pushed = pass("queue.local", &[], "OPEN", Some("green"));
    let push = only(&pushed, PUSH);
    let landing = turn(
        answered(PUSH, &push.input, Answer::Succeeded(String::new())),
        &pushed.carry,
        &listed(vec![]),
    );
    let land = only(&landing, LAND);
    assert_eq!(land.key, "b1/0");
    assert_eq!(land.deadline_ms, 5_000);
    let landed = turn(
        answered(LAND, &land.input, Answer::Succeeded(String::new())),
        &landing.carry,
        &listed(vec![]),
    );
    let closed: Vec<&str> = requests(&landed)
        .iter()
        .filter(|r| r.name == decider::STORE_CALL)
        .map(|r| r.key.as_str())
        .collect();
    assert_eq!(closed, ["sp-a/head1", "sp-b/head1"]);
}

#[test_id(tn7za3h)]
#[test]
fn a_land_hands_a_cut_to_both_batchers_and_a_local_repo_a_publish_to_the_publisher() {
    let pushed = pass("queue.local", &[], "OPEN", Some("green"));
    let push = only(&pushed, PUSH);
    let landing = turn(
        answered(PUSH, &push.input, Answer::Succeeded(String::new())),
        &pushed.carry,
        &listed(vec![]),
    );
    let land = only(&landing, LAND);
    let landed = turn(
        answered(LAND, &land.input, Answer::Succeeded(String::new())),
        &landing.carry,
        &listed(vec![]),
    );
    let emitted: Vec<(&str, &str)> = landed
        .effects
        .iter()
        .filter_map(|e| match e {
            Effect::Emit { stream, tag, .. } => Some((stream.as_str(), tag.as_str())),
            _ => None,
        })
        .collect();
    assert_eq!(
        emitted,
        [
            (BATCHER_LOCAL_STREAM, CUT_WANTED),
            (BATCHER_FORGE_STREAM, CUT_WANTED),
            (PUBLISH_STREAM, PUBLISH_WANTED),
        ]
    );
}

#[test_id(tlnd001)]
#[test]
fn a_push_the_remote_already_held_sends_no_not_landed_mail() {
    let pushed = pass("queue.local", &[], "OPEN", Some("green"));
    let push = only(&pushed, PUSH);
    let d = turn(
        answered(
            PUSH,
            &push.input,
            Answer::Succeeded(LANDED_ELSEWHERE.into()),
        ),
        &pushed.carry,
        &listed(vec![]),
    );
    assert!(d.effects.is_empty(), "{:?}", d.effects);
}

#[test_id(ts2gk8t)]
#[test]
fn a_push_that_failed_tells_a_hand_and_one_lost_at_a_restart_is_asked_again_unchanged() {
    let pushed = pass("queue.local", &[], "OPEN", Some("green"));
    let push = only(&pushed, PUSH);
    let refused = turn(
        answered(
            PUSH,
            &push.input,
            Answer::Failed("not a fast-forward".into()),
        ),
        &pushed.carry,
        &listed(vec![]),
    );
    assert_eq!(names(&refused), [NOTIFY]);
    assert_eq!(
        refused.next_wake_ms,
        decider::retry_at_ms(1, NOW),
        "an own request that fails is looked at again a minute later"
    );
    let lost = turn(
        answered(
            PUSH,
            &push.input,
            Answer::TimedOut {
                lost_at_restart: true,
            },
        ),
        &pushed.carry,
        &listed(vec![]),
    );
    let again = only(&lost, PUSH);
    assert_eq!(
        (again.key.as_str(), again.input.as_str()),
        (push.key.as_str(), push.input.as_str())
    );
    assert_eq!(lost.next_wake_ms, None);
}

#[test_id(t8dzqp8)]
#[test]
fn a_look_at_an_open_batch_is_never_given_up_only_spaced_at_the_longest_backoff() {
    let spent = Carry {
        failures: decider::RETRIES,
        ..Carry::default()
    };
    let failed = || answered(OBSERVE, "", Answer::Failed("no registry".into()));
    let open = turn(failed(), &spent, &listed(vec![forge_round("r", "b1", &[])]));
    assert_eq!(open.next_wake_ms, decider::retry_at_ms(decider::RETRIES, NOW));
    let none = turn(failed(), &spent, &listed(vec![]));
    assert_eq!(none.next_wake_ms, None);
    let known = Carry {
        repos: [(
            "r".to_string(),
            RepoCarry {
                batch: Some("b1:1".into()),
                ..RepoCarry::default()
            },
        )]
        .into(),
        ..spent
    };
    let unread = turn_with(failed(), &known, Err("the store is down"));
    assert_eq!(unread.next_wake_ms, decider::retry_at_ms(decider::RETRIES, NOW));
}

#[test_id(tv9ep2b)]
#[test]
fn a_red_check_starts_the_judgement_unit_and_its_unit_ran_records_it_and_asks_for_the_cut() {
    let d = pass("queue.local", &[], "OPEN", Some("red"));
    let leg = only(&d, JUDGEMENT);
    let step: Step = serde_json::from_str(&leg.input).unwrap();
    let ran = UnitRan {
        handle: UnitHandle::of(NAME, &step.unit).unwrap(),
        exit: Exit::Code(0),
        duration_ms: 1,
    };
    let body = serde_json::to_string(&ran).unwrap();
    let ended = turn(
        Event::Heard {
            tag: UNIT_RAN.into(),
            body,
        },
        &d.carry,
        &listed(vec![]),
    );
    assert!(names(&ended).contains(&RECORD), "{:?}", ended.effects);
    assert!(ended
        .effects
        .iter()
        .any(|e| matches!(e, Effect::Emit { tag, .. } if tag == CUT_WANTED)));
    assert_eq!(ended.next_wake_ms, Some(NOW), "the next look is now");
    let foreign = turn(
        Event::Heard {
            tag: UNIT_RAN.into(),
            body: serde_json::to_string(&UnitRan {
                handle: UnitHandle::of("other", "k").unwrap(),
                exit: Exit::Code(0),
                duration_ms: 1,
            })
            .unwrap(),
        },
        &d.carry,
        &listed(vec![]),
    );
    assert!(foreign.effects.is_empty() && foreign.carry == d.carry);
}

#[test_id(tx1rc6n)]
#[test]
fn a_judgement_leg_whose_unit_ran_was_lost_ends_from_what_the_unit_facts_say() {
    let d = pass("queue.local", &[], "OPEN", Some("red"));
    let step: Step = serde_json::from_str(&only(&d, JUDGEMENT).input).unwrap();
    let handle = UnitHandle::of(NAME, &step.unit).unwrap();
    let facts = UnitFacts {
        state: UnitState::Inactive,
        main_pid: None,
        exit: Some(Exit::Code(1)),
        since_ms: None,
    };
    let ended = turn(
        answered(
            UNIT_FACTS,
            &serde_json::to_string(&handle).unwrap(),
            Answer::Succeeded(serde_json::to_string(&facts).unwrap()),
        ),
        &d.carry,
        &listed(vec![]),
    );
    assert_eq!(names(&ended), [NOTIFY], "a failed judgement is told");
    let running = UnitFacts {
        state: UnitState::Active,
        exit: None,
        ..facts
    };
    let still = turn(
        answered(
            UNIT_FACTS,
            &serde_json::to_string(&handle).unwrap(),
            Answer::Succeeded(serde_json::to_string(&running).unwrap()),
        ),
        &d.carry,
        &listed(vec![]),
    );
    assert!(still.effects.is_empty());
}

#[test_id(ty3dm7q)]
#[test]
fn the_store_facts_not_being_readable_leaves_every_repo_alone() {
    let d = turn_with(
        observed(&seen("queue")),
        &Carry::default(),
        Err("the store is down"),
    );
    assert!(d.effects.is_empty(), "{:?}", d.effects);
    assert_eq!(d.carry, Carry::default());
    let garbled = turn(observed(&seen("queue")), &Carry::default(), "not json");
    assert!(garbled.effects.is_empty(), "{:?}", garbled.effects);
}

#[test_id(tb5hw0y)]
#[test]
fn a_request_of_its_own_that_fails_is_looked_at_again_a_minute_later_and_one_lost_at_a_restart_is_not(
) {
    let observe = turn(
        answered(OBSERVE, "", Answer::Failed("no registry".into())),
        &Carry::default(),
        &listed(vec![]),
    );
    assert_eq!(observe.next_wake_ms, decider::retry_at_ms(1, NOW));
    let forge = turn(
        answered(
            FORGE_READ,
            "{}",
            Answer::TimedOut {
                lost_at_restart: false,
            },
        ),
        &Carry::default(),
        &listed(vec![]),
    );
    assert_eq!(forge.next_wake_ms, decider::retry_at_ms(1, NOW));
    let lost = turn(
        answered(
            OBSERVE,
            "",
            Answer::TimedOut {
                lost_at_restart: true,
            },
        ),
        &Carry::default(),
        &listed(vec![]),
    );
    assert_eq!(lost.next_wake_ms, None);
}

#[test_id(tc8vj4u)]
#[test]
fn a_held_batch_stands_on_the_held_row_and_a_publish_lost_at_a_restart_is_said_again() {
    let batches = listed(vec![forge_round("r", "b1", &[("owner", "concierge")])]);
    let planned = turn(observed(&seen("queue")), &Carry::default(), &batches);
    let input = only(&planned, FORGE_READ).input.clone();
    let d = turn(
        answered(FORGE_READ, &input, forge_said("OPEN", Some("green"))),
        &Carry::default(),
        &batches,
    );
    let Some(Effect::Publish(change)) = d.effects.iter().find(|e| matches!(e, Effect::Publish(_)))
    else {
        panic!("the held row is published: {:?}", d.effects);
    };
    assert_eq!(change.prefix, "watch/queue-held");
    let lost = turn(
        answered(
            WATCH_PUBLISH,
            &serde_json::to_string(change).unwrap(),
            Answer::TimedOut {
                lost_at_restart: true,
            },
        ),
        &d.carry,
        &listed(vec![]),
    );
    assert!(
        matches!(lost.effects.as_slice(), [Effect::Publish(_)]),
        "{:?}",
        lost.effects
    );
}

#[test_id(ta0sf9l)]
#[test]
fn the_open_batch_of_a_repo_is_its_oldest_forge_round_with_no_end_and_a_round_that_cannot_be_read_is_named(
) {
    let ended = round(
        "r",
        "b0",
        1,
        &[
            ("forge.phase", "armed"),
            ("ended", "abandoned"),
            ("owner", "batcher"),
        ],
    );
    let plain = round("r", "b2", 3, &[("owner", "batcher")]);
    let newer = forge_round("r", "b3", &[]);
    let mut older = forge_round("r", "b1", &[]);
    older["create_rev"]["main"] = serde_json::json!(0);
    let open = open_batches(&listed(vec![ended, plain, newer, older])).unwrap();
    assert_eq!(open["r"].0.id, "b1");
    assert_eq!(open.len(), 1);
    let mut broken = forge_round("r", "b4", &[]);
    broken["value"]["data"]["round"]["pr"] = serde_json::json!(41);
    let refused = open_batches(&listed(vec![broken])).unwrap_err();
    assert!(
        refused.contains("batches/r/b4") && refused.contains("pr"),
        "{refused}"
    );
}

#[test_id(te4jn1x)]
#[test]
fn it_declares_the_store_reads_it_decides_from_and_hears_the_settle_hand_off_and_a_units_end() {
    let asks = Decide::default().declares().to_vec();
    let facts: Vec<&str> = asks
        .iter()
        .filter_map(|a| match a {
            Ask::Read { fact, .. } => Some(fact.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(facts, [IN_DELIVERY, BATCHES]);
    assert_eq!(Decide::HEARS, [SETTLE_WANTED, UNIT_RAN]);
    let wanted = Decide::configure(&Values::of(KEYS.iter().map(|k| (*k, "7")))).unwrap();
    assert_eq!(wanted.policy.infra_retries, 7);
    assert!(Decide::configure(&Values::of([])).is_err());
}

#[test_id(t2peb5q)]
#[test]
fn a_push_shadowed_under_observe_is_not_asked_again_and_is_looked_at_a_cadence_later() {
    let pushed = pass("queue.local", &[], "OPEN", Some("green"));
    let push = only(&pushed, PUSH);
    let shadowed = turn(
        answered(PUSH, &push.input, Answer::Shadowed),
        &pushed.carry,
        &listed(vec![]),
    );
    assert!(!names(&shadowed).contains(&PUSH), "{:?}", names(&shadowed));
    assert_eq!(shadowed.next_wake_ms, None);
}
