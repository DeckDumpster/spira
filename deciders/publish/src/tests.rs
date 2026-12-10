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

fn turn_with(event: Event, carried: &Kept, facts: &Facts, delivered: &[String]) -> Decision<Kept> {
    Decide::default().decide(&Input {
        event: &event,
        now_ms: NOW,
        facts: Ok(facts),
        delivered,
        carried,
        config: &config(),
    })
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
    Kept {
        repos: [(
            R.to_string(),
            RepoCarry {
                state,
                ..RepoCarry::default()
            },
        )]
        .into(),
        ..Kept::default()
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

fn green_pr() -> Repo {
    Repo {
        publish_rec: Some(rec()),
        pr: Pr::Open {
            ci: "green".into(),
            behind: false,
            tries: 0,
            fail: String::new(),
        },
        ..repo()
    }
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
    assert_eq!(d.carry.repos[R].state, State::Opening);
    let pushed = answered(
        PUSH_BRANCH,
        &push.input,
        Answer::Succeeded(r#"{"repo":"r","branch":"publish/h2"}"#.into()),
    );
    let d = turn(pushed, &d.carry, &quiet());
    assert_eq!(names(&d), [PR_CREATE]);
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
    let untested = || Repo {
        publish_rec: Some(rec()),
        pr: Pr::Open {
            ci: "untested".into(),
            behind: false,
            tries: 0,
            fail: String::new(),
        },
        ..repo()
    };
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

fn look_of(d: &Decision<Kept>) -> Request {
    let r = requests(d)
        .into_iter()
        .find(|r| r.name == SETTLE)
        .unwrap_or_else(|| panic!("no settle: {:?}", names(d)))
        .clone();
    r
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
        assert_eq!(
            after
                .carry
                .repos
                .get(R)
                .map(|c| c.state)
                .unwrap_or_default(),
            State::Idle,
            "{body}"
        );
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
    assert_eq!(failed.carry.repos[R].retry_at_ms, NOW + CADENCE_MS);
    assert_eq!(failed.next_wake_ms, Some(NOW + CADENCE_MS));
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
    assert_eq!(lost.carry.repos[R].retry_at_ms, 0);
    assert_eq!(lost.next_wake_ms, None);
}

#[test_id(tdzij2l)]
#[test]
fn an_observe_that_failed_or_a_store_that_did_not_answer_decides_nothing_and_looks_again_a_cadence_later(
) {
    let kept = Kept::default();
    let failed = turn(
        answered(OBSERVE, "", Answer::Failed("no".into())),
        &kept,
        &quiet(),
    );
    assert!(failed.effects.is_empty());
    assert_eq!(failed.next_wake_ms, Some(NOW + CADENCE_MS));
    let d = Decide::default().decide(&Input {
        event: &observed(repo()),
        now_ms: NOW,
        facts: Err("the store is down"),
        delivered: &[],
        carried: &kept,
        config: &config(),
    });
    assert!(d.effects.is_empty());
    assert_eq!(d.next_wake_ms, Some(NOW + CADENCE_MS));
}

#[test_id(ti3xlxd)]
#[test]
fn an_observe_of_a_repo_the_forge_could_not_answer_arms_a_retry_and_a_kept_read_does_not() {
    let unanswered = Repo {
        unanswered: true,
        ..repo()
    };
    let d = turn(observed(unanswered), &Kept::default(), &quiet());
    assert_eq!(d.carry.repos[R].retry_at_ms, NOW + CADENCE_MS);
    assert_eq!(d.next_wake_ms, Some(NOW + CADENCE_MS));
}

#[test_id(t2lbbga)]
#[test]
fn a_round_of_a_local_repository_the_observe_left_out_still_defers_a_rerun() {
    let untested = Repo {
        publish_rec: Some(rec()),
        pr: Pr::Open {
            ci: "untested".into(),
            behind: false,
            tries: 0,
            fail: String::new(),
        },
        ..repo()
    };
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
    assert_eq!(failed.carry.repos[R].retry_at_ms, NOW + CADENCE_MS);
}
