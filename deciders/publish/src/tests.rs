use super::*;
use decider::Facts;

const NOW: u64 = 1_000_000_000;
const R: &str = "r";

fn config() -> Config {
    let pinned = KEYS
        .iter()
        .map(|k| (k.to_string(), "3".to_string()))
        .collect();
    Config::new(pinned)
}

fn facts(batches: &str, open: &str) -> Facts {
    Facts {
        reads: [
            (BATCHES.to_string(), batches.to_string()),
            (OPEN_EFFECTS.to_string(), open.to_string()),
        ]
        .into(),
        ..Facts::default()
    }
}

fn quiet() -> Facts {
    facts("[]", "[]")
}

fn decided(
    config: &Config,
    event: Event,
    carried: &Kept,
    facts: &Facts,
    delivered: &[String],
    now_ms: u64,
) -> Decision<Kept> {
    Decide::default().decide(&Input {
        event: &event,
        now_ms,
        facts: Ok(facts),
        delivered,
        carried,
        config,
    })
}

fn turn_with(event: Event, carried: &Kept, facts: &Facts, delivered: &[String]) -> Decision<Kept> {
    decided(&config(), event, carried, facts, delivered, NOW)
}

fn turn(event: Event, carried: &Kept, facts: &Facts) -> Decision<Kept> {
    turn_with(event, carried, facts, &[])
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

fn repo() -> Repo {
    Repo {
        mode: "queue.local".into(),
        publish_mode: "pr".into(),
        forge_sha: Some("h1".into()),
        head_sha: "h2".into(),
        diverged: Some(false),
        observed_at: 1_000,
        fetch_began: Some(970),
        fetch_process: "p1".into(),
        ..Repo::default()
    }
}

fn observed(r: Repo) -> Event {
    let snap = Snapshot {
        repos: [(R.to_string(), r)].into(),
        world_running: true,
    };
    answered(
        OBSERVE,
        "",
        Answer::Succeeded(serde_json::to_string(&snap).unwrap()),
    )
}

fn requests(d: &Decision<Kept>) -> Vec<&Request> {
    d.effects
        .iter()
        .filter_map(|e| match e {
            Effect::Request(r) => Some(r),
            _ => None,
        })
        .collect()
}

fn names(d: &Decision<Kept>) -> Vec<&str> {
    requests(d)
        .iter()
        .map(|r| r.name.as_str())
        .filter(|n| *n != PR_TOPIC)
        .collect()
}

fn probe(d: &Decision<Kept>) -> ObserveIn {
    let Some(Effect::Probe(r)) = d.effects.first() else {
        panic!("no probe: {:?}", d.effects)
    };
    assert_eq!(r.name, OBSERVE);
    serde_json::from_str(&r.input).unwrap()
}

fn carried_in(state: State) -> Kept {
    carried_with(RepoCarry {
        state,
        ..RepoCarry::default()
    })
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

fn with_pr(ci: &str, behind: bool, tries: u32) -> Repo {
    Repo {
        publish_rec: Some(rec()),
        pr: Pr::Open {
            ci: ci.into(),
            behind,
            tries,
            fail: String::new(),
        },
        ..repo()
    }
}

fn green_pr() -> Repo {
    with_pr("green", false, 0)
}

#[test_id(tf88igl)]
#[test]
fn a_delivered_pull_request_a_hand_off_or_a_due_changes_the_read_the_observe_is_asked_for() {
    let none = Kept::default();
    assert!(!probe(&turn(Event::Woke, &none, &quiet())).read);
    let delivered = vec!["forge:pull_request".to_string()];
    assert!(probe(&turn_with(Event::Woke, &none, &quiet(), &delivered)).read);
    let other = vec!["land/ref".to_string()];
    assert!(!probe(&turn_with(Event::Woke, &none, &quiet(), &other)).read);
    let wanted = Event::Heard {
        tag: PUBLISH_WANTED.into(),
        body: String::new(),
    };
    assert!(probe(&turn(wanted, &none, &quiet())).read);
    let mut due = Kept::default();
    due.repos.insert(
        R.into(),
        RepoCarry {
            retry_at_ms: NOW,
            ..RepoCarry::default()
        },
    );
    assert!(probe(&turn(Event::Woke, &due, &quiet())).read);
    due.repos.get_mut(R).unwrap().retry_at_ms = NOW + 1;
    assert!(!probe(&turn(Event::Woke, &due, &quiet())).read);
}

#[test_id(tpj6cm9)]
#[test]
fn the_observe_is_told_which_reads_were_acted_on_and_which_pull_requests_are_open() {
    let mut told = Told::default();
    told.say(R, 7, pr_topics::OPENED, "", "", 10);
    let mut kept = Kept::default();
    kept.repos.insert(
        R.into(),
        RepoCarry {
            spent: true,
            told,
            ..RepoCarry::default()
        },
    );
    let ask = probe(&turn(Event::Woke, &kept, &quiet()));
    assert_eq!(ask.spent, [R]);
    assert!(ask.tracked.contains_key("pr/r/7"), "{:?}", ask.tracked);
}

#[test_id(telat7l)]
#[test]
fn a_head_the_forge_lacks_is_pushed_and_the_pull_request_is_created_on_the_branch_answered() {
    let d = turn(observed(repo()), &Kept::default(), &quiet());
    assert_eq!(names(&d), [PUSH_BRANCH]);
    let push = requests(&d)[0];
    assert_eq!(push.key, "r/branch/h2");
    assert_eq!(push.deadline_ms, 60_000);
    let pushed_at = asked(&d, PUSH_BRANCH);
    assert_eq!(
        (pushed_at.head.as_str(), pushed_at.base.as_str()),
        ("h2", "h1")
    );
    assert_eq!(d.carry.repos[R].state, State::Opening);
    let pushed = answered(
        PUSH_BRANCH,
        &push.input,
        Answer::Succeeded(r#"{"repo":"r","branch":"publish/h2"}"#.into()),
    );
    let d = turn(pushed, &d.carry, &quiet());
    assert_eq!(names(&d), [PR_CREATE]);
    assert_eq!(requests(&d)[0].key, "r/h2");
    assert_eq!(d.carry.repos[R].state, State::Opening);
    let create: Pub = serde_json::from_str(&requests(&d)[0].input).unwrap();
    assert_eq!(create.branch, "publish/h2");
    let created = answered(
        PR_CREATE,
        &requests(&d)[0].input,
        Answer::Succeeded(r#"{"pr":9}"#.into()),
    );
    let d = turn(created, &d.carry, &quiet());
    assert_eq!(names(&d), [RECORD]);
}

#[test_id(tskykxm)]
#[test]
fn a_round_the_store_lists_for_the_repository_defers_a_rerun_and_one_for_another_repository_does_not(
) {
    let untested = || with_pr("untested", false, 0);
    let round = |repo: &str, state: &str| {
        serde_json::json!([{"batch_id": "b-1", "repo": repo, "state": state}]).to_string()
    };
    let held = turn(
        observed(untested()),
        &Kept::default(),
        &facts(&round(R, "Open"), "[]"),
    );
    assert!(names(&held).is_empty(), "{:?}", names(&held));
    assert_eq!(held.carry.repos[R].state, State::Deferred);
    let free = turn(
        observed(untested()),
        &Kept::default(),
        &facts(&round("elsewhere", "Open"), "[]"),
    );
    assert_eq!(names(&free), [RERUN]);
    let ended = turn(
        observed(untested()),
        &Kept::default(),
        &facts(&round(R, "LANDED"), "[]"),
    );
    assert_eq!(names(&ended), [RERUN]);
}

#[test_id(tghxgbm)]
#[test]
fn a_state_waiting_on_a_push_with_none_in_flight_is_decided_again_and_one_with_it_in_flight_is_left(
) {
    let open = |flying: &str| {
        let open = serde_json::json!([{
            "stream": STREAM,
            "spec": {"name": flying, "input": serde_json::to_string(&Pub::on(R)).unwrap()},
        }])
        .to_string();
        turn(
            observed(repo()),
            &carried_in(State::Opening),
            &facts("[]", &open),
        )
    };
    assert_eq!(names(&open(PUSH_BRANCH)), Vec::<&str>::new());
    assert_eq!(names(&open(PR_CLOSE)), [PUSH_BRANCH]);
}

#[test_id(tcct20l)]
#[test]
fn a_request_the_halt_holds_is_remembered_as_asked_until_it_is_answered() {
    let d = turn(observed(repo()), &Kept::default(), &quiet());
    let push = requests(&d)[0].clone();
    assert_eq!(d.carry.asked.len(), 1);
    assert_eq!(d.carry.asked.values().next().unwrap().effect, PUSH_BRANCH);
    let held = turn(observed(repo()), &d.carry, &quiet());
    assert!(names(&held).is_empty(), "{:?}", names(&held));
    let pushed = answered(PUSH_BRANCH, &push.input, Answer::Failed("no".into()));
    let d = turn(pushed, &d.carry, &quiet());
    let left: Vec<&str> = d.carry.asked.values().map(|f| f.effect.as_str()).collect();
    assert_eq!(left, [NOTIFY]);
}

fn request(d: &Decision<Kept>, name: &str) -> Request {
    requests(d)
        .into_iter()
        .find(|r| r.name == name)
        .unwrap_or_else(|| panic!("no {name} in {:?}", names(d)))
        .clone()
}

fn look_of(d: &Decision<Kept>) -> Request {
    request(d, SETTLE)
}

fn state_in(d: &Decision<Kept>) -> State {
    d.carry.repos.get(R).map(|c| c.state).unwrap_or_default()
}

fn looked(record: Option<&[(&str, &str)]>, state: &str, status: &str) -> String {
    serde_json::to_string(&Looked {
        record: record.map(|r| {
            r.iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect()
        }),
        pr_state: state.into(),
        status: status.into(),
        ..Looked::default()
    })
    .unwrap()
}

const WHOLE: &[(&str, &str)] = &[
    ("pr", "7"),
    ("head", "h1"),
    ("branch", "publish/h1"),
    ("remote", "origin"),
    ("forge_branch", "main"),
];

fn merging(carry: &Kept, look: &Request, body: &str) -> Decision<Kept> {
    turn(
        answered(SETTLE, &look.input, Answer::Succeeded(body.into())),
        carry,
        &quiet(),
    )
}

#[test_id(t89woai)]
#[test]
fn a_look_that_finds_the_pull_request_open_and_green_is_followed_by_the_merge_under_its_own_key() {
    let d = turn(observed(green_pr()), &Kept::default(), &quiet());
    let look = look_of(&d);
    assert_eq!(look.key, "r/7/h1");
    assert_eq!(asked(&d, SETTLE).branch, "publish/h1");
    let phase = |r: &Request| serde_json::from_str::<Pub>(&r.input).unwrap().record[PHASE].clone();
    assert_eq!(phase(&look), LOOK);
    let after = merging(&d.carry, &look, &looked(Some(WHOLE), "OPEN", "green"));
    let merge = look_of(&after);
    assert_eq!(
        (merge.key.as_str(), phase(&merge).as_str()),
        ("r/7/h1/merge", MERGE)
    );
    assert_eq!(after.carry.repos[R].state, State::Merging);
}

#[test_id(tfufryj)]
#[test]
fn a_look_that_finds_no_record_another_pull_request_a_closed_one_or_a_pending_check_merges_nothing()
{
    let d = turn(observed(green_pr()), &Kept::default(), &quiet());
    let look = look_of(&d);
    let other = [
        ("pr", "8"),
        ("head", "h1"),
        ("branch", "b"),
        ("remote", "o"),
        ("forge_branch", "m"),
    ];
    for body in [
        looked(None, "", ""),
        looked(Some(&other), "OPEN", "green"),
        looked(Some(WHOLE), "MERGED", ""),
        looked(Some(WHOLE), "OPEN", "pending"),
        looked(Some(WHOLE), "OPEN", "red\nred-suite: unit"),
    ] {
        let after = merging(&d.carry, &look, &body);
        assert!(names(&after).is_empty(), "{body}: {:?}", names(&after));
        assert_eq!(state_in(&after), State::Idle, "{body}");
    }
}

#[test_id(taewjjl)]
#[test]
fn a_record_missing_a_field_is_a_fault_left_for_a_hand_and_mailed_and_retried_a_cadence_later() {
    let d = turn(observed(green_pr()), &Kept::default(), &quiet());
    let look = look_of(&d);
    let mut part = WHOLE.to_vec();
    part.retain(|(k, _)| *k != "remote");
    let after = turn(
        answered(
            SETTLE,
            &look.input,
            Answer::Succeeded(looked(Some(&part), "OPEN", "green")),
        ),
        &d.carry,
        &quiet(),
    );
    assert_eq!(names(&after), [NOTIFY]);
    let note: Pub = serde_json::from_str(&requests(&after)[0].input).unwrap();
    assert!(note.body.contains("has no remote"), "{}", note.body);
    assert_eq!(after.carry.repos[R].state, State::Refused);
}

#[test_id(tmzpqsp)]
#[test]
fn a_busy_queue_lock_in_either_phase_is_looked_at_again_in_the_minimum_gap_without_a_failure() {
    let d = turn(observed(green_pr()), &Kept::default(), &quiet());
    let look = look_of(&d);
    let busy_look = serde_json::to_string(&Looked {
        busy: true,
        ..Looked::default()
    })
    .unwrap();
    let after = merging(&d.carry, &look, &busy_look);
    assert!(names(&after).is_empty());
    assert_eq!(after.carry.repos[R].retry_at_ms, NOW + MIN_GAP_MS);
    assert_eq!(after.next_wake_ms, Some(NOW + MIN_GAP_MS));
    let merged = merging(&d.carry, &look, &looked(Some(WHOLE), "OPEN", "green"));
    let merge = look_of(&merged);
    let busy_merge = serde_json::to_string(&Settled {
        busy: true,
        ..Settled::default()
    })
    .unwrap();
    let after = merging(&merged.carry, &merge, &busy_merge);
    assert_eq!(after.carry.repos[R].retry_at_ms, NOW + MIN_GAP_MS);
}

#[test_id(tlqups4)]
#[test]
fn a_merge_that_settled_tells_the_pull_request_merged_and_one_that_failed_is_mailed_and_retried() {
    let d = turn(observed(green_pr()), &Kept::default(), &quiet());
    let merged = merging(
        &d.carry,
        &look_of(&d),
        &looked(Some(WHOLE), "OPEN", "green"),
    );
    let merge = look_of(&merged);
    let ok = merging(&merged.carry, &merge, r#"{"settled":true}"#);
    assert_eq!(ok.carry.repos[R].state, State::Idle);
    let topics = requests(&ok)
        .into_iter()
        .find(|r| r.name == PR_TOPIC)
        .expect("the merged state is told");
    assert!(topics.input.contains("MERGED"), "{}", topics.input);
    let failed = turn(
        answered(
            SETTLE,
            &merge.input,
            Answer::Failed("would not fast-forward".into()),
        ),
        &merged.carry,
        &quiet(),
    );
    assert_eq!(names(&failed), [NOTIFY]);
    assert!(asked(&failed, NOTIFY)
        .subject
        .contains("green but not merged"));
    assert_eq!(state_in(&failed), State::Refused);
    assert_eq!(failed.carry.repos[R].retry_at_ms, 0);
    assert_eq!(failed.next_wake_ms, decider::retry_at_ms(1, NOW));
}

#[test_id(t8lzywo)]
#[test]
fn a_request_lost_at_restart_is_not_a_failure_and_asks_for_no_retry() {
    let d = turn(observed(repo()), &Kept::default(), &quiet());
    let push = requests(&d)[0].clone();
    let lost = turn(
        answered(
            PUSH_BRANCH,
            &push.input,
            Answer::TimedOut {
                lost_at_restart: true,
            },
        ),
        &d.carry,
        &quiet(),
    );
    assert!(lost.effects.is_empty(), "{:?}", lost.effects);
    assert_eq!(lost.carry.repos, d.carry.repos);
    assert!(lost.carry.asked.is_empty());
    assert_eq!(lost.next_wake_ms, None);
}

#[test_id(tdzij2l)]
#[test]
fn an_observe_that_failed_or_a_store_that_did_not_answer_decides_nothing_and_looks_again_a_minute_later(
) {
    let kept = Kept::default();
    let failed = turn(
        answered(OBSERVE, "", Answer::Failed("no".into())),
        &kept,
        &quiet(),
    );
    assert!(failed.effects.is_empty());
    assert_eq!(failed.next_wake_ms, decider::retry_at_ms(1, NOW));
    let d = Decide::default().decide(&Input {
        event: &observed(repo()),
        now_ms: NOW,
        facts: Err("the store is down"),
        delivered: &[],
        carried: &kept,
        config: &config(),
    });
    assert!(d.effects.is_empty());
    assert_eq!(d.next_wake_ms, decider::retry_at_ms(1, NOW));
}

#[test_id(ti3xlxd)]
#[test]
fn an_observe_of_a_repo_the_forge_could_not_answer_arms_a_retry_and_a_kept_read_does_not() {
    let unanswered = Repo {
        unanswered: true,
        ..repo()
    };
    let d = turn(observed(unanswered), &Kept::default(), &quiet());
    assert_eq!(d.carry.repos[R].retry_at_ms, 0);
    assert_eq!(d.next_wake_ms, decider::retry_at_ms(1, NOW));
}

#[test_id(t2lbbga)]
#[test]
fn a_round_of_a_local_repository_the_observe_left_out_still_defers_a_rerun() {
    let untested = with_pr("untested", false, 0);
    let observed_with = |local: &[&str]| {
        let seen = Observed {
            snapshot: Snapshot {
                repos: [(R.to_string(), untested.clone())].into(),
                world_running: true,
            },
            local: local.iter().map(|l| l.to_string()).collect(),
        };
        answered(
            OBSERVE,
            "",
            Answer::Succeeded(serde_json::to_string(&seen).unwrap()),
        )
    };
    let round = serde_json::json!([{"batch_id": "b-1", "repo": "left-out", "state": "Open"}]);
    let facts = facts(&round.to_string(), "[]");
    let held = turn(observed_with(&[R, "left-out"]), &Kept::default(), &facts);
    assert!(names(&held).is_empty(), "{:?}", names(&held));
    assert_eq!(held.carry.repos[R].state, State::Deferred);
    let unlisted = turn(observed_with(&[R]), &Kept::default(), &facts);
    assert_eq!(names(&unlisted), [RERUN]);
}

#[test_id(tqyz6fa)]
#[test]
fn an_adopted_pull_request_is_looked_at_and_merged_on_the_head_and_branch_the_record_holds() {
    let adopting = Repo {
        open_publish_prs: vec![7],
        ..repo()
    };
    let d = turn(observed(adopting), &Kept::default(), &quiet());
    assert_eq!(names(&d), [RECORD]);
    let adopted = answered(
        RECORD,
        &requests(&d)[0].input,
        Answer::Succeeded("{}".into()),
    );
    let looking = turn(adopted, &d.carry, &quiet());
    let look = look_of(&looking);
    assert_eq!(look.key, "r/7/");
    let merging = merging(&looking.carry, &look, &looked(Some(WHOLE), "OPEN", "green"));
    let merge = look_of(&merging);
    let asked: Pub = serde_json::from_str(&merge.input).unwrap();
    assert_eq!(
        (
            merge.key.as_str(),
            asked.head.as_str(),
            asked.branch.as_str()
        ),
        ("r/7/h1/merge", "h1", "publish/h1")
    );
}

#[test_id(tsktiny)]
#[test]
fn a_look_that_failed_is_mailed_as_not_merged_and_retried_a_cadence_later() {
    let d = turn(observed(green_pr()), &Kept::default(), &quiet());
    let look = look_of(&d);
    let failed = turn(
        answered(
            SETTLE,
            &look.input,
            Answer::Failed("the forge is down".into()),
        ),
        &d.carry,
        &quiet(),
    );
    assert_eq!(names(&failed), [NOTIFY]);
    let note: Pub = serde_json::from_str(&requests(&failed)[0].input).unwrap();
    assert!(
        note.subject.contains("green but not merged"),
        "{}",
        note.subject
    );
    assert_eq!(failed.carry.repos[R].state, State::Refused);
    assert_eq!(failed.carry.repos[R].retry_at_ms, 0);
}

fn pins(pairs: &[(&str, &str)]) -> Config {
    Config::new(
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect(),
    )
}

fn turn_in(
    config: &Config,
    event: Event,
    carried: &Kept,
    facts: &Facts,
    now_ms: u64,
) -> Decision<Kept> {
    decided(config, event, carried, facts, &[], now_ms)
}

fn asked(d: &Decision<Kept>, name: &str) -> Pub {
    serde_json::from_str(&request(d, name).input).unwrap()
}

fn topics(d: &Decision<Kept>) -> Vec<String> {
    requests(d)
        .into_iter()
        .filter(|r| r.name == PR_TOPIC)
        .map(|r| r.input.clone())
        .collect()
}

fn round_open() -> Facts {
    facts(
        &serde_json::json!([{"batch_id": "b-1", "repo": R, "state": "Open"}]).to_string(),
        "[]",
    )
}

fn at_head() -> Pub {
    Pub {
        repo: R.into(),
        pr: 7,
        head: "h2".into(),
        base: "h1".into(),
        branch: "publish/h2".into(),
        ..Pub::default()
    }
}

fn outcome(effect: &str, p: &Pub, answer: Answer) -> Event {
    answered(effect, &serde_json::to_string(p).unwrap(), answer)
}

fn carried_with(rc: RepoCarry) -> Kept {
    Kept {
        repos: [(R.to_string(), rc)].into(),
        ..Kept::default()
    }
}

#[test_id(ts6ooic)]
#[test]
fn a_world_that_is_not_running_asks_for_nothing_and_unspends_the_repos_it_holds() {
    let kept = carried_with(RepoCarry {
        spent: true,
        ..RepoCarry::default()
    });
    let halted = Snapshot {
        repos: [(R.to_string(), repo())].into(),
        world_running: false,
    };
    let d = turn(
        answered(
            OBSERVE,
            "",
            Answer::Succeeded(serde_json::to_string(&halted).unwrap()),
        ),
        &kept,
        &quiet(),
    );
    assert!(requests(&d).is_empty(), "{:?}", names(&d));
    assert!(!d.carry.repos.get(R).is_some_and(|c| c.spent));
}

#[test_id(teirrro)]
#[test]
fn a_repo_that_is_not_local_or_publishes_nowhere_or_is_stopped_is_left_idle_asking_for_nothing() {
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
        let d = turn(observed(r.clone()), &carried_in(State::Refused), &quiet());
        assert!(names(&d).is_empty(), "{r:?}: {:?}", names(&d));
        assert_eq!(state_in(&d), State::Idle, "{r:?}");
    }
}

#[test_id(tbrt4x8)]
#[test]
fn a_head_the_forge_already_has_and_no_record_leaves_the_repo_idle_asking_for_nothing() {
    let at_forge = Repo {
        forge_sha: Some("h2".into()),
        ..repo()
    };
    let d = turn(observed(at_forge), &carried_in(State::Refused), &quiet());
    assert!(names(&d).is_empty(), "{:?}", names(&d));
    assert_eq!(state_in(&d), State::Idle);
}

#[test_id(thjncky)]
#[test]
fn a_head_the_forge_lacks_is_pushed_straight_to_the_forge_in_push_mode() {
    let push_mode = Repo {
        publish_mode: "push".into(),
        ..repo()
    };
    let d = turn(observed(push_mode), &Kept::default(), &quiet());
    assert_eq!(names(&d), [PUSH_FORGE]);
    assert_eq!(requests(&d)[0].key, "r/forge/h2");
    assert_eq!(state_in(&d), State::Opening);
}

#[test_id(t43iuuv)]
#[test]
fn a_head_that_diverged_or_could_not_be_checked_is_refused_and_a_hand_told_once_per_head() {
    for (diverged, why) in [
        (Some(true), "not an ancestor"),
        (None, "could not be checked"),
    ] {
        let r = Repo { diverged, ..repo() };
        let d = turn(observed(r.clone()), &Kept::default(), &quiet());
        assert_eq!(names(&d), [NOTIFY]);
        assert!(asked(&d, NOTIFY).body.contains(why));
        assert_eq!(state_in(&d), State::Refused);
        let again = turn(observed(r), &d.carry, &quiet());
        assert!(names(&again).is_empty(), "{:?}", names(&again));
    }
}

#[test_id(tk7cm3q)]
#[test]
fn a_new_head_after_a_refusal_is_told_again() {
    let r = Repo {
        diverged: Some(true),
        ..repo()
    };
    let d = turn(observed(r.clone()), &Kept::default(), &quiet());
    let moved = Repo {
        head_sha: "h3".into(),
        ..r
    };
    let d = turn(observed(moved), &d.carry, &quiet());
    assert_eq!(names(&d), [NOTIFY]);
}

#[test_id(tspbtp0)]
#[test]
fn a_failing_fetch_refuses_the_repo_and_the_second_look_notes_the_episode_with_its_count() {
    let failing = Repo {
        fetch_error: Some("remote hung up".into()),
        observed_at: 1_000,
        ..repo()
    };
    let d = turn(observed(failing.clone()), &Kept::default(), &quiet());
    assert!(names(&d).is_empty(), "{:?}", names(&d));
    assert_eq!(state_in(&d), State::Refused);
    assert_eq!(
        d.carry.repos[R].fetch_failing.as_ref().unwrap().since,
        1_000
    );
    let later = Repo {
        trail: Some(Ok(Trail {
            count: 4,
            oldest_arrival: Some(500),
        })),
        observed_at: 2_000,
        fetch_began: Some(1_970),
        ..failing
    };
    let d = turn(observed(later.clone()), &d.carry, &quiet());
    assert_eq!(names(&d), [NOTIFY]);
    let body = asked(&d, NOTIFY).body;
    assert!(
        body.contains("4 commit(s)") && body.contains("remote hung up"),
        "{body}"
    );
    let quiet_again = turn(observed(later), &d.carry, &quiet());
    assert!(names(&quiet_again).is_empty(), "{:?}", names(&quiet_again));
}

#[test_id(tlzp23o)]
#[test]
fn a_fetch_that_recovers_ends_the_episode() {
    let failing = carried_with(RepoCarry {
        state: State::Refused,
        fetch_failing: Some(FetchFailing {
            since: 1_000,
            first: "x".into(),
            noted: None,
            ..FetchFailing::default()
        }),
        ..RepoCarry::default()
    });
    let d = turn(observed(repo()), &failing, &quiet());
    assert!(d
        .carry
        .repos
        .get(R)
        .is_none_or(|rc| rc.fetch_failing.is_none()));
}

#[test_id(tfkq7vf)]
#[test]
fn a_fetch_failure_refuses_a_repo_whose_last_read_is_kept_but_opens_no_episode() {
    let kept_read = Repo {
        fetch_error: Some("x".into()),
        kept: true,
        ..repo()
    };
    let d = turn(observed(kept_read), &Kept::default(), &quiet());
    assert_eq!(state_in(&d), State::Refused);
    assert!(d.carry.repos[R].fetch_failing.is_none());
}

const ARCHIVE_NOTES: &str = "publish.archive_notes";

/// The input of each request named `name`.
fn inputs(d: &Decision<Kept>, name: &str) -> Vec<serde_json::Value> {
    requests(d)
        .iter()
        .filter(|r| r.name == name)
        .map(|r| serde_json::from_str(&r.input).unwrap())
        .collect()
}

fn failed_fetch(at: u64, count: u64) -> Repo {
    Repo {
        fetch_error: Some("remote hung up".into()),
        trail: Some(Ok(Trail {
            count,
            oldest_arrival: Some(1),
        })),
        observed_at: at,
        fetch_began: Some(at - 30),
        ..repo()
    }
}

fn recovered(at: u64) -> Repo {
    Repo {
        observed_at: at,
        ..repo()
    }
}

/// Runs the reads in turn and answers the last decision, with every notice's episode on the way.
fn reads(carry: &Kept, repos: &[Repo]) -> (Decision<Kept>, Vec<serde_json::Value>) {
    let mut d = turn(observed(repos[0].clone()), carry, &quiet());
    let mut noted: Vec<_> = inputs(&d, NOTIFY);
    for r in &repos[1..] {
        d = turn(observed(r.clone()), &d.carry, &quiet());
        noted.extend(inputs(&d, NOTIFY));
    }
    let episodes = noted.iter().map(|n| n["episode"].clone()).collect();
    (d, episodes)
}

#[test_id(tglgqe2)]
#[test]
fn a_successful_fetch_asks_for_the_ended_episodes_notice_to_be_archived() {
    let (d, noted) = reads(
        &Kept::default(),
        &[
            failed_fetch(1_000, 4),
            failed_fetch(2_000, 4),
            failed_fetch(3_000, 5),
            recovered(4_000),
        ],
    );
    assert_eq!(noted.len(), 1, "{noted:?}");
    let asked = inputs(&d, ARCHIVE_NOTES);
    assert_eq!(asked.len(), 1, "{:?}", names(&d));
    assert_eq!(asked[0]["repo"], R);
    assert!(asked[0]["episode"].as_str().is_some_and(|e| !e.is_empty()));
    assert_eq!(asked[0]["episode"], noted[0]);
}

#[test_id(t6n4h9k)]
#[test]
fn an_episode_that_ended_without_mail_asks_for_no_archive() {
    let (d, noted) = reads(
        &Kept::default(),
        &[failed_fetch(1_000, 4), recovered(2_000)],
    );
    assert!(noted.is_empty(), "{noted:?}");
    assert!(inputs(&d, ARCHIVE_NOTES).is_empty(), "{:?}", names(&d));
}

#[test_id(t34007k)]
#[test]
fn a_later_episodes_end_asks_for_its_own_notice_alone() {
    let (first, first_noted) = reads(
        &Kept::default(),
        &[
            failed_fetch(1_000, 4),
            failed_fetch(2_000, 4),
            recovered(3_000),
        ],
    );
    let done = turn(
        archive_answer(&first, Answer::Succeeded("archived 1".into())),
        &first.carry,
        &quiet(),
    );
    let (second, second_noted) = reads(
        &done.carry,
        &[
            failed_fetch(4_000, 4),
            failed_fetch(5_000, 4),
            recovered(6_000),
        ],
    );
    assert_ne!(first_noted, second_noted);
    let (a, b) = (
        inputs(&first, ARCHIVE_NOTES),
        inputs(&second, ARCHIVE_NOTES),
    );
    assert_eq!((a.len(), b.len()), (1, 1), "{:?}", names(&second));
    assert_eq!(a[0]["episode"], first_noted[0]);
    assert_eq!(b[0]["episode"], second_noted[0]);
}

/// The answer to the archive request `d` made.
fn archive_answer(d: &Decision<Kept>, outcome: Answer) -> Event {
    answered(ARCHIVE_NOTES, &request(d, ARCHIVE_NOTES).input, outcome)
}

#[test_id(t9d762t)]
#[test]
fn an_archive_that_failed_or_was_lost_is_asked_again_until_it_succeeds() {
    let (d, _) = reads(
        &Kept::default(),
        &[
            failed_fetch(1_000, 4),
            failed_fetch(2_000, 4),
            recovered(3_000),
        ],
    );
    let wanted = inputs(&d, ARCHIVE_NOTES);
    let mut carry = d.carry.clone();
    for outcome in [
        Answer::Failed("no room".into()),
        Answer::TimedOut {
            lost_at_restart: true,
        },
    ] {
        carry = turn(archive_answer(&d, outcome), &carry, &quiet()).carry;
        let again = turn(observed(recovered(4_000)), &carry, &quiet());
        assert_eq!(inputs(&again, ARCHIVE_NOTES), wanted, "{:?}", names(&again));
    }
    let done = archive_answer(&d, Answer::Succeeded("archived 1".into()));
    let carry = turn(done, &carry, &quiet()).carry;
    let after = turn(observed(recovered(5_000)), &carry, &quiet());
    assert!(
        inputs(&after, ARCHIVE_NOTES).is_empty(),
        "{:?}",
        names(&after)
    );
}

#[test_id(t7vsoq6)]
#[test]
fn a_recovery_that_asks_only_for_the_archive_leaves_the_read_unspent() {
    let idle = Repo {
        forge_sha: Some("h2".into()),
        ..recovered(3_000)
    };
    let (d, _) = reads(
        &Kept::default(),
        &[failed_fetch(1_000, 4), failed_fetch(2_000, 4), idle],
    );
    assert_eq!(names(&d), [ARCHIVE_NOTES]);
    assert!(!d.carry.repos[R].spent);
}

#[test_id(t9qdwt0)]
#[test]
fn open_publish_prs_with_no_record_adopt_the_newest_and_close_the_older() {
    let d = turn(
        observed(Repo {
            open_publish_prs: vec![3, 9, 5],
            ..repo()
        }),
        &Kept::default(),
        &quiet(),
    );
    assert_eq!(state_in(&d), State::Adopting);
    assert_eq!(asked(&d, RECORD).record["adopt"], "9");
    let closed: Vec<u64> = requests(&d)
        .into_iter()
        .filter(|r| r.name == PR_CLOSE)
        .map(|r| serde_json::from_str::<Pub>(&r.input).unwrap().pr)
        .collect();
    assert_eq!(closed, [3, 5]);
}

#[test_id(t3c6brr)]
#[test]
fn a_pr_the_forge_no_longer_has_is_retired_told_as_it_ended_and_the_head_published_again() {
    let gone = Repo {
        publish_rec: Some(rec()),
        pr: Pr::Gone,
        pr_word: "MERGED".into(),
        ..repo()
    };
    let d = turn(observed(gone), &Kept::default(), &quiet());
    assert_eq!(names(&d), [RETIRE, PUSH_BRANCH]);
    assert_eq!(asked(&d, RETIRE).subject, "Retire");
    assert!(
        topics(&d).iter().any(|t| t.contains("MERGED")),
        "{:?}",
        topics(&d)
    );
    assert_eq!(state_in(&d), State::Opening);
}

#[test_id(tnd5et4)]
#[test]
fn a_pr_the_forge_cannot_answer_for_or_one_pending_or_red_is_waited_on_in_silence() {
    for r in [
        Repo {
            publish_rec: Some(rec()),
            pr: Pr::Unknown,
            ..repo()
        },
        with_pr("pending", false, 0),
        with_pr("red", false, 0),
    ] {
        let d = turn(observed(r.clone()), &carried_in(State::Refused), &quiet());
        assert!(names(&d).is_empty(), "{r:?}: {:?}", names(&d));
        assert_eq!(state_in(&d), State::Idle, "{r:?}");
    }
}

#[test_id(tica13u)]
#[test]
fn an_untested_pr_is_rerun_once_then_alarmed_then_parked() {
    let d = turn(
        observed(with_pr("untested", false, 0)),
        &Kept::default(),
        &quiet(),
    );
    assert_eq!(names(&d), [RERUN]);
    assert_eq!(asked(&d, RERUN).record["rerun"], "1");
    assert_eq!(state_in(&d), State::Rerun);
    let d = turn(
        observed(with_pr("untested", false, 1)),
        &Kept::default(),
        &quiet(),
    );
    assert_eq!(names(&d), [NOTIFY, RECORD]);
    assert_eq!(asked(&d, RECORD).record["alarmed"], "1");
    assert_eq!(state_in(&d), State::Alarmed);
    let d = turn(
        observed(with_pr("untested", false, 2)),
        &Kept::default(),
        &quiet(),
    );
    assert!(names(&d).is_empty(), "{:?}", names(&d));
    assert_eq!(state_in(&d), State::Alarmed);
}

#[test_id(tedzxfu)]
#[test]
fn a_red_pr_behind_the_head_is_superseded_by_cancelling_its_runs_and_closing_it() {
    let d = turn(
        observed(with_pr("red", true, 0)),
        &Kept::default(),
        &quiet(),
    );
    assert_eq!(names(&d), [CANCEL_RUNS, PR_CLOSE]);
    let close = asked(&d, PR_CLOSE);
    assert_eq!((close.head.as_str(), close.base.as_str()), ("h2", "h1"));
    assert_eq!(close.title, "publish: h1 for r");
    assert_eq!(state_in(&d), State::Superseding);
}

#[test_id(tvyzfl1)]
#[test]
fn an_untested_pr_behind_the_head_is_superseded_and_a_green_one_behind_it_is_settled() {
    let d = turn(
        observed(with_pr("untested", true, 0)),
        &Kept::default(),
        &quiet(),
    );
    assert_eq!(names(&d), [CANCEL_RUNS, PR_CLOSE]);
    let d = turn(
        observed(with_pr("green", true, 0)),
        &Kept::default(),
        &quiet(),
    );
    assert_eq!(names(&d), [SETTLE]);
}

#[test_id(t6hlhi3)]
#[test]
fn a_closed_prs_title_names_twelve_characters_of_its_head_and_the_repo() {
    let mut r = with_pr("red", true, 0);
    r.publish_rec.as_mut().unwrap().head = "0123456789abcdef".into();
    let d = turn(observed(r), &Kept::default(), &quiet());
    assert_eq!(asked(&d, PR_CLOSE).title, "publish: 0123456789ab for r");
}

#[test_id(tpjp5md)]
#[test]
fn a_pr_with_no_ci_run_and_no_bound_to_judge_it_by_is_waited_on_with_one_page() {
    let unbound = pins(&[]);
    let no_run = || with_pr("no_run", false, 0);
    let d = turn_in(
        &unbound,
        observed(no_run()),
        &Kept::default(),
        &quiet(),
        NOW,
    );
    assert_eq!(names(&d), [NOTIFY]);
    assert!(asked(&d, NOTIFY).body.contains("SPIRA_PUBLISH_NO_RUN_SECS"));
    let again = turn_in(&unbound, observed(no_run()), &d.carry, &quiet(), NOW);
    assert!(names(&again).is_empty(), "{:?}", names(&again));
}

#[test_id(t5u8726)]
#[test]
fn a_no_run_bound_that_does_not_parse_is_unresolved_and_one_that_does_is_judged_by() {
    let no_run = || with_pr("no_run", false, 0);
    let soon = pins(&[("SPIRA_PUBLISH_NO_RUN_SECS", "soon")]);
    let d = turn_in(&soon, observed(no_run()), &Kept::default(), &quiet(), NOW);
    assert_eq!(names(&d), [NOTIFY]);
    assert!(asked(&d, NOTIFY).body.contains("does not resolve"));
    let bound = pins(&[("SPIRA_PUBLISH_NO_RUN_SECS", "90")]);
    let d = turn_in(&bound, observed(no_run()), &Kept::default(), &quiet(), NOW);
    assert_eq!(names(&d), [START_CI, NOTIFY, RECORD]);
}

#[test_id(t0ss53k)]
#[test]
fn a_pr_whose_workflow_the_repo_does_not_have_is_mailed_once_and_never_rerun() {
    let missing = || {
        let mut r = with_pr("missing_workflow", false, 0);
        if let Pr::Open { fail, .. } = &mut r.pr {
            *fail = "Gate".into();
        }
        r
    };
    let d = turn(observed(missing()), &Kept::default(), &quiet());
    assert_eq!(names(&d), [NOTIFY]);
    let mail = asked(&d, NOTIFY);
    assert!(mail.subject.contains(&format!("{R} has no workflow Gate")));
    let again = turn(observed(missing()), &d.carry, &quiet());
    assert!(names(&again).is_empty(), "{:?}", names(&again));
}

#[test_id(tf5bh18)]
#[test]
fn a_pr_with_no_ci_run_past_its_bound_has_ci_started_and_a_hand_paged_once_and_arms_no_wake() {
    let bound = pins(&[("SPIRA_PUBLISH_NO_RUN_SECS", "60")]);
    let d = turn_in(
        &bound,
        observed(with_pr("no_run", false, 0)),
        &Kept::default(),
        &quiet(),
        NOW,
    );
    assert_eq!(names(&d), [START_CI, NOTIFY, RECORD]);
    assert_eq!(asked(&d, START_CI).record["ci_started"], "1000");
    assert_eq!(state_in(&d), State::Open);
    assert_eq!(d.next_wake_ms, None);
    let mut started = with_pr("no_run", false, 0);
    started.publish_rec.as_mut().unwrap().ci_started = 900;
    let d = turn_in(&bound, observed(started), &Kept::default(), &quiet(), NOW);
    assert!(names(&d).is_empty(), "{:?}", names(&d));
    assert_eq!(state_in(&d), State::Alarmed);
}

#[test_id(ta8t93p)]
#[test]
fn a_pr_with_no_ci_run_inside_its_bound_is_not_acted_on_and_wakes_the_task_when_the_bound_ends() {
    let bound = pins(&[("SPIRA_PUBLISH_NO_RUN_SECS", "10000")]);
    let d = turn_in(
        &bound,
        observed(with_pr("no_run", false, 0)),
        &Kept::default(),
        &quiet(),
        NOW,
    );
    assert!(names(&d).is_empty(), "{:?}", names(&d));
    assert_eq!(d.next_wake_ms, Some(NOW + (100 + 10_000 - 1_000) * 1000));
}

#[test_id(txyle6b)]
#[test]
fn a_no_run_bound_is_reached_at_the_second_it_ends() {
    let bound = pins(&[("SPIRA_PUBLISH_NO_RUN_SECS", "50")]);
    let at = |observed_at: u64| Repo {
        observed_at,
        ..with_pr("no_run", false, 0)
    };
    let before = turn_in(&bound, observed(at(149)), &Kept::default(), &quiet(), NOW);
    assert!(names(&before).is_empty(), "{:?}", names(&before));
    assert_eq!(before.next_wake_ms, Some(NOW + 1_000));
    let reached = turn_in(&bound, observed(at(150)), &Kept::default(), &quiet(), NOW);
    assert_eq!(names(&reached), [START_CI, NOTIFY, RECORD]);
}

#[test_id(tln4yql)]
#[test]
fn a_rerun_is_deferred_while_the_round_holds_the_hypervisor_until_the_deferral_runs_out() {
    let cfg = pins(&[("SPIRA_PUBLISH_SETTLE_DEFER_MAX", "2")]);
    let span = deferral_s(&cfg.policy);
    let held = |at: u64| Repo {
        observed_at: at,
        ..with_pr("untested", false, 0)
    };
    let d = turn_in(
        &cfg,
        observed(held(1_000)),
        &Kept::default(),
        &round_open(),
        NOW,
    );
    assert!(names(&d).is_empty(), "{:?}", names(&d));
    let rc = &d.carry.repos[R];
    assert_eq!(
        (rc.state, rc.deferred_ticks, rc.deferred_at),
        (State::Deferred, 1, 1_000)
    );
    assert_eq!(d.next_wake_ms, Some(NOW + span * 1000));
    let limit = 1_000 + span;
    let d = turn_in(
        &cfg,
        observed(held(limit - 1)),
        &d.carry,
        &round_open(),
        NOW,
    );
    assert!(names(&d).is_empty(), "{:?}", names(&d));
    assert_eq!(d.carry.repos[R].deferred_ticks, 2);
    assert_eq!(d.next_wake_ms, Some(NOW + 1_000));
    let d = turn_in(&cfg, observed(held(limit)), &d.carry, &round_open(), NOW);
    assert_eq!(names(&d), [RERUN]);
    assert_eq!(d.carry.repos[R].deferred_ticks, 0);
}

#[test_id(tbicqtb)]
#[test]
fn a_pinned_deferral_bound_is_read_through_its_whitespace_and_an_unpinned_one_is_the_default() {
    let span_of = |cfg: &Config| {
        let d = turn_in(
            cfg,
            observed(with_pr("untested", false, 0)),
            &Kept::default(),
            &round_open(),
            NOW,
        );
        d.next_wake_ms.map(|at| (at - NOW) / 1000)
    };
    let half_cadence_s = CADENCE_MS / 2000;
    assert_eq!(
        span_of(&pins(&[("SPIRA_PUBLISH_SETTLE_DEFER_MAX", " 5 ")])),
        Some(5 * half_cadence_s)
    );
    assert_eq!(span_of(&pins(&[])), Some(3 * half_cadence_s));
}

#[test_id(tegocda)]
#[test]
fn a_hypervisor_held_by_the_round_does_not_defer_a_push_mode_repo_or_a_policy_that_never_defers() {
    let push_mode = Repo {
        publish_mode: "push".into(),
        ..with_pr("untested", false, 0)
    };
    let d = turn(observed(push_mode), &Kept::default(), &round_open());
    assert_eq!(names(&d), [RERUN]);
    let never = pins(&[("SPIRA_PUBLISH_SETTLE_DEFER_MAX", "0")]);
    let d = turn_in(
        &never,
        observed(with_pr("untested", false, 0)),
        &Kept::default(),
        &round_open(),
        NOW,
    );
    assert_eq!(names(&d), [RERUN]);
}

#[test_id(t6ypify)]
#[test]
fn a_red_head_whose_fix_forward_bead_is_live_is_not_published_again() {
    let red = |live: bool| Repo {
        red_marker: Some("h2".into()),
        fix_forward_live: live,
        ..repo()
    };
    let d = turn(observed(red(true)), &carried_in(State::Refused), &quiet());
    assert!(names(&d).is_empty(), "{:?}", names(&d));
    assert_eq!(state_in(&d), State::Idle);
    let d = turn(observed(red(false)), &Kept::default(), &quiet());
    assert_eq!(names(&d), [PUSH_BRANCH]);
}

#[test_id(txchp5o)]
#[test]
fn a_kept_read_already_acted_on_is_not_acted_on_twice_but_one_that_only_notified_is_looked_at_again(
) {
    let kept_read = || Repo {
        kept: true,
        ..repo()
    };
    let d = turn(observed(kept_read()), &Kept::default(), &quiet());
    assert_eq!(names(&d), [PUSH_BRANCH]);
    assert!(d.carry.repos[R].spent);
    let d = turn(observed(kept_read()), &d.carry, &quiet());
    assert!(names(&d).is_empty(), "{:?}", names(&d));
    assert_eq!(state_in(&d), State::Opening);
    let refused = Repo {
        diverged: Some(true),
        kept: true,
        ..repo()
    };
    let d = turn(observed(refused), &Kept::default(), &quiet());
    assert_eq!(names(&d), [NOTIFY]);
    assert!(!d.carry.repos[R].spent);
}

#[test_id(tcu6u7t)]
#[test]
fn an_open_pr_is_told_to_the_topics_once_by_its_ci_state() {
    let d = turn(
        observed(with_pr("pending", false, 0)),
        &Kept::default(),
        &quiet(),
    );
    assert_eq!(topics(&d).len(), 1);
}

#[test_id(tpzonkg)]
#[test]
fn a_created_pr_is_recorded_told_as_opened_and_the_task_goes_idle() {
    let created = outcome(
        PR_CREATE,
        &at_head(),
        Answer::Succeeded(r#"{"pr":12}"#.into()),
    );
    let d = turn(created, &carried_in(State::Opening), &quiet());
    assert_eq!(names(&d), [RECORD]);
    let record = requests(&d).into_iter().find(|r| r.name == RECORD).unwrap();
    assert_eq!(record.key, "r/12");
    assert_eq!(asked(&d, RECORD).pr, 12);
    assert!(
        topics(&d).iter().any(|t| t.contains("OPENED")),
        "{:?}",
        topics(&d)
    );
    assert_eq!(state_in(&d), State::Idle);
}

#[test_id(td2pwpg)]
#[test]
fn a_forge_push_that_succeeded_ends_the_publish() {
    let pushed = outcome(PUSH_FORGE, &at_head(), Answer::Succeeded(String::new()));
    let d = turn(pushed, &carried_in(State::Opening), &quiet());
    assert!(requests(&d).is_empty(), "{:?}", names(&d));
    assert_eq!(state_in(&d), State::Idle);
}

#[test_id(t3v20bt)]
#[test]
fn a_failed_push_or_pr_create_refuses_the_repo_tells_a_hand_what_failed_and_retries_a_minute_later()
{
    for effect in [PUSH_BRANCH, PUSH_FORGE, PR_CREATE] {
        let failed = outcome(effect, &at_head(), Answer::Failed(" boom ".into()));
        let d = turn(failed, &carried_in(State::Opening), &quiet());
        assert_eq!(names(&d), [NOTIFY], "{effect}");
        let note = asked(&d, NOTIFY);
        assert_eq!(note.body, "boom");
        assert!(note.subject.contains(effect.trim_start_matches("publish.")));
        assert_eq!(state_in(&d), State::Refused, "{effect}");
        assert_eq!(d.next_wake_ms, decider::retry_at_ms(1, NOW), "{effect}");
    }
}

#[test_id(tgdr2b2)]
#[test]
fn a_superseded_pr_closed_is_retired_and_the_new_head_pushed_a_close_that_failed_refuses() {
    let closed = outcome(PR_CLOSE, &at_head(), Answer::Succeeded(String::new()));
    let d = turn(closed, &carried_in(State::Superseding), &quiet());
    assert_eq!(names(&d), [RETIRE, PUSH_BRANCH]);
    assert_eq!(asked(&d, RETIRE).subject, "Supersede");
    assert_eq!(requests(&d)[1].key, "r/branch/h2");
    assert_eq!(state_in(&d), State::Opening);
    let refused = outcome(PR_CLOSE, &at_head(), Answer::Failed("no".into()));
    let d = turn(refused, &carried_in(State::Superseding), &quiet());
    assert!(names(&d).is_empty(), "{:?}", names(&d));
    assert_eq!(state_in(&d), State::Refused);
}

#[test_id(tbr0wnn)]
#[test]
fn a_close_that_replaced_a_pr_tells_the_topics_it_closed_and_an_adoption_close_does_not() {
    let titled = Pub {
        title: "t".into(),
        ..at_head()
    };
    let closed = outcome(PR_CLOSE, &titled, Answer::Succeeded(String::new()));
    let d = turn(closed, &carried_in(State::Superseding), &quiet());
    assert!(
        topics(&d).iter().any(|t| t.contains("CLOSED")),
        "{:?}",
        topics(&d)
    );
    let adopted = outcome(PR_CLOSE, &at_head(), Answer::Succeeded(String::new()));
    let d = turn(adopted, &carried_in(State::Adopting), &quiet());
    assert!(requests(&d).is_empty(), "{:?}", names(&d));
}

#[test_id(ti9ryna)]
#[test]
fn an_adopted_record_goes_straight_to_settling_and_a_failed_one_refuses() {
    let recorded = outcome(RECORD, &at_head(), Answer::Succeeded(String::new()));
    let d = turn(recorded, &carried_in(State::Adopting), &quiet());
    assert_eq!(names(&d), [SETTLE]);
    assert_eq!(state_in(&d), State::Merging);
    let failed = outcome(RECORD, &at_head(), Answer::Failed(String::new()));
    let d = turn(failed, &carried_in(State::Adopting), &quiet());
    assert!(names(&d).is_empty(), "{:?}", names(&d));
    assert_eq!(state_in(&d), State::Refused);
}

const LOCK_HELD: &str = r#"{"busy":true}"#;

fn lock_held() -> Answer {
    Answer::Succeeded(LOCK_HELD.into())
}

fn gone() -> Repo {
    Repo {
        publish_rec: Some(rec()),
        pr: Pr::Gone,
        pr_word: "MERGED".into(),
        ..repo()
    }
}

/// The retirement PR 7's gone record asks for, answered with `answer`.
fn retired(carried: &Kept, answer: Answer) -> Decision<Kept> {
    turn(outcome(RETIRE, &at_head(), answer), carried, &quiet())
}

/// The next pass after `carried`, seeing the record still naming the gone PR, and the answer to
/// the retirement it asks.
fn redriven(carried: &Kept, answer: Answer) -> [Decision<Kept>; 2] {
    let pass = turn(observed(gone()), carried, &quiet());
    let input = request(&pass, RETIRE).input;
    let answered = turn(answered(RETIRE, &input, answer), &pass.carry, &quiet());
    [pass, answered]
}

fn mails(turns: &[&Decision<Kept>]) -> Vec<Pub> {
    turns
        .iter()
        .flat_map(|d| requests(d))
        .filter(|r| r.name == NOTIFY)
        .map(|r| serde_json::from_str(&r.input).unwrap())
        .collect()
}

#[test_id(t0s6s1h)]
#[test]
fn a_retire_refused_by_a_held_lock_mails_nobody_and_is_due_again_in_the_minimum_gap() {
    for state in [
        State::Idle,
        State::Observing,
        State::Opening,
        State::Refused,
    ] {
        let d = retired(&carried_in(state), lock_held());
        assert!(names(&d).is_empty(), "{state:?}: {:?}", names(&d));
        assert_eq!(state_in(&d), state, "{state:?}");
        assert_eq!(d.carry.repos[R].retry_at_ms, NOW + MIN_GAP_MS, "{state:?}");
        assert_eq!(d.next_wake_ms, Some(NOW + MIN_GAP_MS), "{state:?}");
    }
}

#[test_id(tex8hts)]
#[test]
fn a_retire_refused_by_a_held_lock_is_asked_again_by_the_pass_that_still_sees_the_record() {
    let held = retired(&Kept::default(), lock_held());
    let pass = turn(observed(gone()), &held.carry, &quiet());
    assert_eq!(asked(&pass, RETIRE).pr, 7);
    assert!(mails(&[&held, &pass]).is_empty());
}

#[test_id(tn6fulx)]
#[test]
fn a_held_retirement_is_redriven_while_the_publish_it_came_with_is_still_in_flight() {
    let first = turn(observed(gone()), &Kept::default(), &quiet());
    let input = request(&first, RETIRE).input;
    let held = turn(
        answered(RETIRE, &input, lock_held()),
        &first.carry,
        &quiet(),
    );
    let pass = turn(observed(gone()), &held.carry, &quiet());
    assert_eq!(state_in(&pass), State::Opening);
    assert_eq!(names(&pass), [RETIRE]);
    assert!(mails(&[&first, &held, &pass]).is_empty());
    let asked_again = turn(observed(gone()), &pass.carry, &quiet());
    assert!(names(&asked_again).is_empty(), "{:?}", names(&asked_again));
}

#[test_id(tnkdzvd)]
#[test]
fn a_retire_that_succeeds_after_a_held_lock_mails_nobody() {
    let held = retired(&Kept::default(), lock_held());
    let [pass, done] = redriven(&held.carry, Answer::Succeeded("{}".into()));
    assert!(mails(&[&held, &pass, &done]).is_empty());
}

#[test_id(t7exaaj)]
#[test]
fn a_retire_that_keeps_failing_is_mailed_once_on_its_first_failure() {
    let first = retired(&Kept::default(), Answer::Failed("cannot open".into()));
    let [pass, again] = redriven(&first.carry, Answer::Failed("cannot remove".into()));
    let sent = mails(&[&first, &pass, &again]);
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert_eq!(mails(&[&first]), sent);
    assert_eq!(sent[0].subject, "publish PR 7 for r not retired");
    assert_eq!(sent[0].body, "cannot open");
}

#[test_id(t8vq5gy)]
#[test]
fn a_retire_lost_or_timed_out_is_mailed_once() {
    for lost_at_restart in [true, false] {
        let answer = || Answer::TimedOut { lost_at_restart };
        let first = retired(&Kept::default(), answer());
        assert_eq!(mails(&[&first]).len(), 1, "{lost_at_restart}");
        assert!(mails(&[&retired(&first.carry, answer())]).is_empty());
    }
}

#[test_id(togdr0a)]
#[test]
fn a_held_lock_between_two_failures_neither_mails_nor_starts_a_new_episode() {
    let failed = || Answer::Failed("cannot open".into());
    let first = retired(&Kept::default(), failed());
    let held = retired(&first.carry, lock_held());
    let again = retired(&held.carry, failed());
    assert_eq!(mails(&[&first, &held, &again]).len(), 1);
}

#[test_id(tkinmoa)]
#[test]
fn a_retire_that_succeeds_ends_the_episode_and_a_later_failure_mails_again() {
    let failed = || Answer::Failed("cannot open".into());
    let first = retired(&Kept::default(), failed());
    let done = retired(&first.carry, Answer::Succeeded("{}".into()));
    let later = retired(&done.carry, failed());
    assert_eq!(mails(&[&later]).len(), 1);
}

#[test_id(twuruts)]
#[test]
fn a_record_that_no_longer_names_the_pr_ends_the_episode_and_a_later_failure_mails_again() {
    let failed = || Answer::Failed("cannot open".into());
    let first = retired(&Kept::default(), failed());
    let moved = turn(observed(repo()), &first.carry, &quiet());
    let later = retired(&moved.carry, failed());
    assert_eq!(mails(&[&first]).len(), 1);
    assert_eq!(mails(&[&later]).len(), 1);
}

#[test_id(trcdszc)]
#[test]
fn an_outcome_the_state_does_not_wait_on_is_forgotten_and_asks_for_nothing() {
    let input = serde_json::to_string(&at_head()).unwrap();
    let mut kept = carried_in(State::Idle);
    kept.asked.insert(
        flight_key(PR_CREATE, &input),
        Flight {
            repo: R.into(),
            effect: PR_CREATE.into(),
            at_ms: NOW,
        },
    );
    let created = answered(PR_CREATE, &input, Answer::Succeeded(r#"{"pr":12}"#.into()));
    let d = turn(created, &kept, &quiet());
    assert!(requests(&d).is_empty(), "{:?}", names(&d));
    assert_eq!(state_in(&d), State::Idle);
    assert!(d.carry.asked.is_empty());
}

#[test_id(tvn5l5y)]
#[test]
fn the_next_wake_is_the_soonest_look_or_retry_still_ahead() {
    let kept = carried_with(RepoCarry {
        look_at_ms: NOW + 500,
        retry_at_ms: NOW + 300,
        ..RepoCarry::default()
    });
    let cfg = config();
    let woke_at = |now: u64| turn_in(&cfg, Event::Woke, &kept, &quiet(), now).next_wake_ms;
    assert_eq!(woke_at(NOW), Some(NOW + 300));
    assert_eq!(woke_at(NOW + 300), Some(NOW + 500));
    assert_eq!(woke_at(NOW + 500), None);
}

#[test_id(thhpese)]
#[test]
fn an_observe_with_no_repository_in_it_asks_for_nothing_and_keeps_the_dues_already_armed() {
    let kept = carried_with(RepoCarry {
        retry_at_ms: NOW + 300,
        ..RepoCarry::default()
    });
    let empty = Snapshot {
        repos: BTreeMap::new(),
        world_running: true,
    };
    let d = turn(
        answered(
            OBSERVE,
            "",
            Answer::Succeeded(serde_json::to_string(&empty).unwrap()),
        ),
        &kept,
        &quiet(),
    );
    assert!(d.effects.is_empty(), "{:?}", d.effects);
    assert_eq!(d.next_wake_ms, Some(NOW + 300));
}

#[test_id(tcoj6gm)]
#[test]
fn a_request_shadowed_under_observe_is_not_asked_again_and_is_looked_at_a_cadence_later() {
    let d = turn(observed(repo()), &Kept::default(), &quiet());
    let push = requests(&d)[0].clone();
    let shadowed = turn(
        answered(PUSH_BRANCH, &push.input, Answer::Shadowed),
        &d.carry,
        &quiet(),
    );
    assert!(
        requests(&shadowed).iter().all(|r| r.name != PUSH_BRANCH),
        "{:?}",
        shadowed.effects
    );
    assert!(
        shadowed
            .carry
            .asked
            .values()
            .all(|f| f.effect != PUSH_BRANCH),
        "{:?}",
        shadowed.carry.asked
    );
    assert_eq!(shadowed.next_wake_ms, None);
}

fn plan() -> Pub {
    Pub {
        remote: "origin".into(),
        branch: "main".into(),
        key: "r/forge/h2".into(),
        ..at_head()
    }
}

fn pushed(outcome: Push, why: &str, command: &str) -> Answer {
    Answer::Succeeded(
        serde_json::to_string(&Pushed {
            outcome,
            why: why.into(),
            command: command.into(),
        })
        .unwrap(),
    )
}

fn pushing() -> Kept {
    carried_with(RepoCarry {
        state: State::Opening,
        pushing: Some(plan()),
        ..RepoCarry::default()
    })
}

#[test_id(t91bgh4)]
#[test]
fn a_direct_update_is_planned_with_its_remote_branch_expected_revision_and_head() {
    let r = Repo {
        publish_mode: "push".into(),
        remote: "origin".into(),
        forge_branch: "main".into(),
        ..repo()
    };
    let d = turn(observed(r), &Kept::default(), &quiet());
    let p = asked(&d, PUSH_FORGE);
    assert_eq!(
        (
            p.remote.as_str(),
            p.branch.as_str(),
            p.base.as_str(),
            p.head.as_str()
        ),
        ("origin", "main", "h1", "h2")
    );
}

#[test_id(takw59x)]
#[test]
fn a_dropped_plan_mails_nothing_and_observes_again_at_once() {
    let d = turn(
        outcome(
            PUSH_FORGE,
            &plan(),
            pushed(Push::Dropped, "the remote moved", ""),
        ),
        &pushing(),
        &quiet(),
    );
    assert!(names(&d).is_empty(), "{:?}", names(&d));
    assert_eq!(state_in(&d), State::Idle);
    assert!(d.carry.repos.get(R).is_none_or(|rc| rc.pushing.is_none()));
    assert!(probe_of(&d).read, "the forge is read again, not remembered");
}

fn probe_of(d: &Decision<Kept>) -> ObserveIn {
    let Some(Effect::Probe(r)) = d.effects.iter().find(|e| matches!(e, Effect::Probe(_))) else {
        panic!("no probe: {:?}", d.effects)
    };
    serde_json::from_str(&r.input).unwrap()
}

#[test_id(tps324d)]
#[test]
fn a_held_plan_mails_nothing_and_is_planned_again_when_the_hold_is_lifted() {
    let d = turn(
        outcome(
            PUSH_FORGE,
            &plan(),
            pushed(Push::Held, "publish lane stopped", ""),
        ),
        &pushing(),
        &quiet(),
    );
    assert!(names(&d).is_empty(), "{:?}", names(&d));
    let lifted = Repo {
        publish_mode: "push".into(),
        kept: true,
        ..repo()
    };
    let d = turn(observed(lifted), &d.carry, &quiet());
    assert_eq!(names(&d), [PUSH_FORGE]);
}

#[test_id(t23ygzp)]
#[test]
fn a_busy_queue_lock_is_tried_again_after_the_minimum_gap_with_no_mail() {
    let d = turn(
        outcome(
            PUSH_FORGE,
            &plan(),
            pushed(Push::Busy, "the lock is held", ""),
        ),
        &pushing(),
        &quiet(),
    );
    assert!(names(&d).is_empty(), "{:?}", names(&d));
    assert_eq!(d.carry.repos[R].retry_at_ms, NOW + MIN_GAP_MS);
    assert_eq!(state_in(&d), State::Idle);
}

#[test_id(tlm5biv)]
#[test]
fn missing_evidence_is_mailed_once_per_head_naming_the_command_that_produces_it() {
    let missing = || {
        outcome(
            PUSH_FORGE,
            &plan(),
            pushed(
                Push::Missing,
                "no full-suite local-pass record",
                "queue hand-land --evidence-full-suite",
            ),
        )
    };
    let d = turn(missing(), &pushing(), &quiet());
    assert_eq!(names(&d), [NOTIFY]);
    let note = asked(&d, NOTIFY);
    assert!(
        note.body.contains("queue hand-land --evidence-full-suite") && note.body.contains("h2"),
        "{note:?}"
    );
    assert_eq!(d.carry.repos[R].retry_at_ms, 0);
    let again = turn(missing(), &pushing_with(&d), &quiet());
    assert!(names(&again).is_empty(), "{:?}", names(&again));
    let moved = Pub {
        head: "h3".into(),
        ..plan()
    };
    let new_head = turn(
        outcome(
            PUSH_FORGE,
            &moved,
            pushed(
                Push::Missing,
                "no full-suite local-pass record",
                "queue hand-land --evidence-full-suite",
            ),
        ),
        &pushing_with(&d),
        &quiet(),
    );
    assert_eq!(names(&new_head), [NOTIFY]);
}

fn pushing_with(d: &Decision<Kept>) -> Kept {
    let mut kept = d.carry.clone();
    kept.repos.get_mut(R).unwrap().state = State::Opening;
    kept
}

#[test_id(tvkthcm)]
#[test]
fn a_timed_out_update_is_reconciled_against_the_remote_before_anything_is_mailed() {
    let d = turn(
        outcome(
            PUSH_FORGE,
            &plan(),
            Answer::TimedOut {
                lost_at_restart: false,
            },
        ),
        &pushing(),
        &quiet(),
    );
    assert_eq!(names(&d), [PUSH_FORGE], "no mail, the plan is asked again");
    let again = asked(&d, PUSH_FORGE);
    assert_eq!((again.head.as_str(), again.base.as_str()), ("h2", "h1"));
    assert!(requests(&d)[0].key.ends_with(":reconcile"));
    assert!(d.carry.repos[R].pushing.is_some(), "still unknown");

    let still = turn(
        outcome(
            PUSH_FORGE,
            &again,
            Answer::TimedOut {
                lost_at_restart: false,
            },
        ),
        &pushing_with(&d),
        &quiet(),
    );
    assert_eq!(
        names(&still),
        [NOTIFY],
        "a reconcile that cannot settle it is mailed"
    );
}

#[test_id(t4vpclz)]
#[test]
fn an_update_of_unknown_outcome_is_read_against_the_remote_before_a_new_plan_is_made() {
    let r = Repo {
        publish_mode: "push".into(),
        remote: "origin".into(),
        forge_branch: "main".into(),
        forge_sha: Some("h2".into()),
        head_sha: "h2".into(),
        ..repo()
    };
    let lost = carried_with(RepoCarry {
        state: State::Idle,
        pushing: Some(plan()),
        ..RepoCarry::default()
    });
    let d = turn(observed(r), &lost, &quiet());
    assert_eq!(
        names(&d),
        [PUSH_FORGE],
        "the remote already holds h2: it is settled, not idle"
    );
    assert_eq!(asked(&d, PUSH_FORGE).base, "h1");
}

/// A failed fetch `process` began at `began` and finished observing at `observed_at`.
fn failed(process: &str, began: u64, observed_at: u64, why: &str, count: u64) -> Repo {
    Repo {
        fetch_error: Some(why.into()),
        fetch_began: Some(began),
        fetch_process: process.into(),
        trail: Some(Ok(Trail {
            count,
            oldest_arrival: Some(500),
        })),
        observed_at,
        ..repo()
    }
}

/// Each look in turn over the carry the last left; answers the mails each sent and the carry.
fn looks(looks: &[Repo]) -> (Vec<usize>, Kept) {
    let mut carry = Kept::default();
    let mails = looks
        .iter()
        .map(|r| {
            let d = turn(observed(r.clone()), &carry, &quiet());
            carry = d.carry.clone();
            names(&d).iter().filter(|n| **n == NOTIFY).count()
        })
        .collect();
    (mails, carry)
}

fn episode(carry: &Kept) -> &FetchFailing {
    carry.repos[R].fetch_failing.as_ref().expect("an episode")
}

#[test_id(twwz4l9)]
#[test]
fn two_fetches_that_ran_side_by_side_and_failed_together_send_no_mail() {
    for second in [
        failed("p1", 970, 1_000, "deadline", 13),
        failed("p1", 970, 1_003, "deadline", 13),
        failed("p1", 1_000, 1_030, "deadline", 13),
    ] {
        let (mails, carry) = looks(&[failed("p1", 970, 1_000, "deadline", 13), second]);
        assert_eq!(mails, [0, 0]);
        assert_eq!(episode(&carry).since, 1_000);
    }
}

#[test_id(ta1le7e)]
#[test]
fn a_fetch_that_keeps_failing_is_mailed_once_however_the_message_and_count_change() {
    let first = failed("p1", 970, 1_000, "first words", 4);
    let second = failed("p1", 2_000, 2_030, "later words", 7);
    let d = turn(observed(first), &Kept::default(), &quiet());
    let d = turn(observed(second), &d.carry, &quiet());
    assert_eq!(names(&d), [NOTIFY]);
    let body = asked(&d, NOTIFY).body;
    for part in [
        "7 commit(s)",
        "First failure: first words",
        "Latest failure: later words",
    ] {
        assert!(body.contains(part), "{body}");
    }
    let third = turn(
        observed(failed("p1", 3_000, 3_030, "other words", 9)),
        &d.carry,
        &quiet(),
    );
    assert!(names(&third).is_empty(), "{:?}", names(&third));
}

#[test_id(tlxrmh1)]
#[test]
fn a_restarted_runtimes_first_failure_is_not_the_redrive_and_its_second_is() {
    let before = failed("p1", 970, 1_000, "deadline", 4);
    let (mails, carry) = looks(&[before.clone(), failed("p2", 2_000, 2_030, "deadline", 4)]);
    assert_eq!(mails, [0, 0]);
    assert_eq!(episode(&carry).since, 1_000);
    let (mails, _) = looks(&[
        before,
        failed("p2", 2_000, 2_030, "deadline", 4),
        failed("p2", 2_030, 2_060, "deadline", 4),
        failed("p2", 3_000, 3_030, "deadline", 4),
        failed("p2", 4_000, 4_030, "deadline", 5),
    ]);
    assert_eq!(mails, [0, 0, 0, 1, 0]);
}

#[test_id(tmsoc0p)]
#[test]
fn a_fetch_that_recovers_between_two_failures_sends_no_mail_and_starts_a_new_episode() {
    let (mails, carry) = looks(&[
        failed("p1", 970, 1_000, "deadline", 4),
        Repo {
            observed_at: 2_000,
            ..repo()
        },
        failed("p1", 3_000, 3_030, "deadline", 4),
    ]);
    assert_eq!(mails, [0, 0, 0]);
    assert_eq!(episode(&carry).since, 3_030);
}

#[test_id(tvk4yq8)]
#[test]
fn a_failure_during_a_release_activation_is_not_mailed_and_one_that_outlasts_it_is() {
    let during = |began, at| Repo {
        fetch_in_activation: true,
        ..failed("p1", began, at, "deadline", 4)
    };
    let (mails, carry) = looks(&[during(970, 1_000), during(1_010, 1_040)]);
    assert_eq!(mails, [0, 0]);
    assert_eq!(episode(&carry).since, 1_000);
    let (mails, _) = looks(&[
        during(970, 1_000),
        during(1_010, 1_040),
        failed("p1", 3_000, 3_030, "deadline", 4),
    ]);
    assert_eq!(mails, [0, 0, 1]);
}

#[test_id(tde60dy)]
#[test]
fn a_failed_fetch_with_no_begin_stamp_is_a_defect_that_refuses_the_repo_and_counts_for_nothing() {
    let unstamped = Repo {
        fetch_began: None,
        ..failed("p1", 0, 1_000, "deadline", 4)
    };
    let d = turn(observed(unstamped.clone()), &Kept::default(), &quiet());
    assert_eq!(state_in(&d), State::Refused);
    assert!(d.carry.repos[R].fetch_failing.is_none());
    let (mails, _) = looks(&[failed("p1", 970, 1_000, "deadline", 4), unstamped]);
    assert_eq!(mails, [0, 0]);
}
