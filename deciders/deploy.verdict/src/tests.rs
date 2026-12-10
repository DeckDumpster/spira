use super::*;
use decider::{Asked, Facts};

const GIVEUP: u64 = 600;

fn cfg() -> Config {
    Config {
        deploy_giveup_secs: GIVEUP,
    }
}

fn turn(event: Event, carry: &Carry, now_s: u64) -> Decision<Carry> {
    let facts = Facts::default();
    Decide.decide(&Input {
        event: &event,
        now_ms: now_s * 1000,
        facts: Ok(&facts),
        delivered: &[],
        carried: carry,
        config: &cfg(),
    })
}

fn answered(name: &str, input: &str, outcome: Outcome) -> Event {
    Event::Answered {
        asked: Asked {
            name: name.into(),
            input: input.into(),
        },
        outcome,
    }
}

fn look(snap: &Snapshot, carry: &Carry, now_s: u64) -> Decision<Carry> {
    let body = serde_json::to_string(snap).unwrap();
    turn(
        answered(OBSERVE, "", Outcome::Succeeded(body)),
        carry,
        now_s,
    )
}

fn run(conclusion: &str, id: u64) -> Run {
    Run {
        conclusion: conclusion.into(),
        secs: 125,
        url: "http://run".into(),
        id,
        sha: "feedfacefeedface".into(),
        failed: vec!["step x failed".into()],
        unread: None,
    }
}

fn queued(sha: &str, at: u64) -> Carry {
    let mut c = Carry::default();
    c.repos.insert(
        "r".into(),
        RepoCarry {
            deploys: vec![Deploy {
                sha: sha.into(),
                at,
            }],
            ..Default::default()
        },
    );
    c
}

fn obs(sha: &str, run: DeployRun) -> Snapshot {
    Snapshot {
        repos: vec![(
            "r".into(),
            RepoObs {
                runs: [(sha.to_string(), run)].into(),
                slug: "o/r".into(),
                ..Default::default()
            },
        )],
    }
}

fn tip(t: &str) -> Snapshot {
    Snapshot {
        repos: vec![(
            "r".into(),
            RepoObs {
                tip: Some(t.into()),
                ..Default::default()
            },
        )],
    }
}

fn notes(d: &Decision<Carry>) -> Vec<(String, Note)> {
    d.effects
        .iter()
        .filter_map(|e| match e {
            Effect::Request(r) if r.name == OPERATOR_NOTE => {
                Some((r.key.clone(), serde_json::from_str(&r.input).unwrap()))
            }
            _ => None,
        })
        .collect()
}

fn published(d: &Decision<Carry>) -> Vec<Change> {
    d.effects
        .iter()
        .filter_map(|e| match e {
            Effect::Publish(c) => Some(c.clone()),
            _ => None,
        })
        .collect()
}

fn red_deploy() -> Decision<Carry> {
    look(
        &obs("abcdefghijk", DeployRun::Completed(run("failure", 5))),
        &queued("abcdefghijk", 0),
        10,
    )
}

#[test_id(tdi9rr5)]
#[test]
fn a_wake_asks_the_forge_with_the_carry_says_again_what_it_holds_and_wakes_at_the_give_up() {
    let held = red_deploy().carry;
    let d = turn(Event::Woke, &held, 20);
    let probe = d
        .effects
        .iter()
        .find_map(|e| match e {
            Effect::Probe(r) if r.name == OBSERVE => Some(r.input.clone()),
            _ => None,
        })
        .expect("the observe is asked");
    assert_eq!(serde_json::from_str::<Carry>(&probe).unwrap(), held);
    let again = d
        .effects
        .iter()
        .find_map(|e| match e {
            Effect::Request(r) if r.name == PUBLISH => Some(r.clone()),
            _ => None,
        })
        .expect("what is held is said again");
    assert_eq!(again.key, "watch/deploy-verdict/20000/held");
    let said: serde_json::Value = serde_json::from_str(&again.input).unwrap();
    assert_eq!(said["prefix"], "watch/deploy-verdict");
    assert!(said["published"]["r"]["text"]
        .as_str()
        .unwrap()
        .starts_with("DEPLOY FAILED [r] abcdefghi:"));
    assert_eq!(d.carry, held);
    let mut two = queued("a", 100);
    two.repos.get_mut("r").unwrap().deploys.push(Deploy {
        sha: "b".into(),
        at: 50,
    });
    let waiting = turn(Event::Woke, &two, 200);
    assert_eq!(waiting.next_wake_ms, Some((50 + GIVEUP + 1) * 1000));
    assert_eq!(waiting.effects.len(), 1, "nothing held, nothing said again");
    let past = turn(Event::Woke, &two, 50 + GIVEUP + 1);
    assert_eq!(past.next_wake_ms, Some((100 + GIVEUP + 1) * 1000));
}

#[test_id(tfna26u)]
#[test]
fn a_green_deploy_is_judged_and_told_to_nobody() {
    let d = look(
        &obs("abc", DeployRun::Completed(run("success", 5))),
        &queued("abc", 0),
        10,
    );
    assert!(notes(&d).is_empty() && published(&d).is_empty());
    assert_eq!(d.carry.repos["r"].judged, vec!["abc".to_string()]);
    assert!(d.carry.repos["r"].deploys.is_empty());
    assert_eq!(d.next_wake_ms, None);
}

#[test_id(t54yrfk)]
#[test]
fn a_red_deploy_notes_the_operator_under_a_key_of_its_note_and_holds_a_condition() {
    let d = red_deploy();
    let said = notes(&d);
    assert_eq!(said.len(), 1);
    assert_eq!(said[0].1.subject, "DEPLOY FAILED [r] abcdefghi");
    assert!(said[0].1.body.contains("failure in 2m5s"));
    assert!(
        said[0].0.starts_with("deploy.verdict:note:10:"),
        "{}",
        said[0].0
    );
    let set = &published(&d)[0].set;
    assert!(
        set["r"].text.contains("step x failed http://run"),
        "{set:?}"
    );
    assert_eq!(
        d.carry.repos["r"].deploy_red.as_ref().unwrap().lines,
        ["step x failed"]
    );
}

#[test_id(tpl4oxd)]
#[test]
fn a_later_green_run_replaces_an_earlier_red_and_clears_it() {
    let mut c = red_deploy().carry;
    c.repos.get_mut("r").unwrap().deploys.push(Deploy {
        sha: "b".into(),
        at: 11,
    });
    let d = look(&obs("b", DeployRun::Completed(run("success", 6))), &c, 20);
    assert!(d.carry.repos["r"].deploy_red.is_none());
    assert_eq!(published(&d)[0].clear, ["r"]);
}

#[test_id(tk2oty1)]
#[test]
fn an_older_run_judged_late_notes_but_does_not_replace_a_newer_verdict() {
    let mut c = queued("old", 0);
    c.repos.get_mut("r").unwrap().deploy_run_judged = 9;
    let d = look(&obs("old", DeployRun::Completed(run("failure", 3))), &c, 10);
    assert!(d.carry.repos["r"].deploy_red.is_none());
    assert_eq!(notes(&d).len(), 1);
    assert!(published(&d).is_empty());
}

#[test_id(tf2w8w7)]
#[test]
fn an_unreadable_failure_is_held_with_why_instead_of_lines() {
    let mut r = run("failure", 5);
    r.unread = Some("403".into());
    let d = look(&obs("a", DeployRun::Completed(r)), &queued("a", 0), 10);
    assert_eq!(
        d.carry.repos["r"].deploy_red.as_ref().unwrap().lines,
        ["the run's failure lines could not be read: 403"]
    );
}

#[test_id(trf68gv)]
#[test]
fn a_commit_with_no_run_yet_stays_queued_and_wakes_at_the_give_up_then_is_not_live() {
    let s = obs("a", DeployRun::NotYet);
    let d = look(&s, &queued("a", 0), GIVEUP);
    assert!(notes(&d).is_empty());
    assert_eq!(d.carry.repos["r"].deploys.len(), 1);
    assert_eq!(d.next_wake_ms, Some((GIVEUP + 1) * 1000));
    let d = look(&s, &queued("a", 0), GIVEUP + 1);
    let said = notes(&d);
    assert_eq!(said[0].1.subject, "NOT LIVE [r] a");
    assert!(said[0]
        .1
        .body
        .contains("no completed deploy.yml run for a after 601s"));
    assert_eq!(d.carry.repos["r"].judged, vec!["a".to_string()]);
    assert_eq!(d.next_wake_ms, None);
}

#[test_id(tjbbtb0)]
#[test]
fn a_repo_with_no_deploy_workflow_is_not_live_at_once_with_its_declared_text() {
    let mut s = obs("a", DeployRun::NoWorkflow);
    s.repos[0].1.declared.insert("a".into(), "run make".into());
    let d = look(&s, &queued("a", 0), 1);
    let said = notes(&d);
    assert_eq!(said[0].1.subject, "NOT LIVE [r] a");
    assert!(said[0].1.body.contains("no deploy.yml on o/r"));
    assert!(said[0].1.body.contains("Declared deploy: run make"));
}

#[test_id(t15vi0m)]
#[test]
fn a_question_the_forge_did_not_answer_leaves_the_commit_queued() {
    let s = Snapshot {
        repos: vec![("r".into(), RepoObs::default())],
    };
    let d = look(&s, &queued("a", 0), 10);
    assert!(notes(&d).is_empty());
    assert_eq!(d.carry.repos["r"].deploys.len(), 1);
    assert_eq!(d.next_wake_ms, Some((GIVEUP + 1) * 1000));
}

#[test_id(tmmgnpr)]
#[test]
fn the_home_repo_gets_no_deploy_verdict_and_drops_a_commit_past_the_give_up() {
    let mut s = obs("a", DeployRun::NotYet);
    s.repos[0].1.home = true;
    let d = look(&s, &queued("a", 0), 10);
    assert!(notes(&d).is_empty() && d.carry.repos["r"].judged.is_empty());
    assert_eq!(d.carry.repos["r"].deploys.len(), 1);
    let d = look(&s, &queued("a", 0), GIVEUP + 1);
    assert!(d.carry.repos["r"].deploys.is_empty() && d.carry.repos["r"].judged.is_empty());
}

#[test_id(t6u3qrz)]
#[test]
fn a_tip_move_queues_the_new_tip_but_the_first_tip_seen_or_one_judged_queues_nothing() {
    let first = look(&tip("t1"), &Carry::default(), 5).carry;
    assert!(first.repos["r"].deploys.is_empty());
    assert_eq!(first.repos["r"].tip, "t1");
    let moved = look(&tip("t2"), &first, 9);
    assert_eq!(
        moved.carry.repos["r"].deploys,
        vec![Deploy {
            sha: "t2".into(),
            at: 9
        }]
    );
    assert_eq!(moved.next_wake_ms, Some((9 + GIVEUP + 1) * 1000));
    let mut judged = first;
    judged.repos.get_mut("r").unwrap().judged.push("t3".into());
    assert!(look(&tip("t3"), &judged, 9).carry.repos["r"]
        .deploys
        .is_empty());
    let again = look(&tip("t4"), &moved.carry, 10).carry;
    let requeued = look(&tip("t2"), &again, 11).carry;
    assert_eq!(requeued.repos["r"].deploys.len(), 2, "t2 is already queued");
}

#[test_id(t22zsek)]
#[test]
fn only_the_newest_sixty_four_judged_commits_are_remembered() {
    let mut c = Carry::default();
    c.repos.insert(
        "r".into(),
        RepoCarry {
            judged: (0..64).map(|i| format!("j{i}")).collect(),
            deploys: vec![Deploy {
                sha: "n".into(),
                at: 0,
            }],
            ..Default::default()
        },
    );
    let d = look(&obs("n", DeployRun::Completed(run("success", 1))), &c, 1);
    let j = &d.carry.repos["r"].judged;
    assert_eq!((j.len(), j[0].as_str(), j[63].as_str()), (64, "j1", "n"));
}

#[test_id(tuytrki)]
#[test]
fn a_repo_the_snapshot_no_longer_lists_is_forgotten_and_its_condition_cleared() {
    let d = look(&Snapshot::default(), &red_deploy().carry, 15);
    assert!(d.carry.repos.is_empty());
    assert_eq!(published(&d)[0].clear, ["r"]);
}

#[test_id(toz5v48)]
#[test]
fn a_red_acceptance_run_is_held_until_a_newer_green_one_and_told_to_nobody() {
    let mut s = tip("t");
    s.repos[0].1.acceptance = Some(DeployRun::Completed(run("failure", 7)));
    let d = look(&s, &Carry::default(), 50);
    assert!(notes(&d).is_empty());
    let held = &d.carry.watch.held;
    assert_eq!(held.len(), 1);
    assert!(held[0].line.starts_with("ACCEPTANCE RED [r] feedfacef:"));
    assert_eq!(published(&d).len(), 1);
    let same = look(&s, &d.carry, 60);
    assert_eq!(same.carry.watch.held, d.carry.watch.held);
    assert!(published(&same).is_empty());
    let mut older = s.clone();
    older.repos[0].1.acceptance = Some(DeployRun::Completed(run("success", 7)));
    assert_eq!(
        look(&older, &d.carry, 65).carry.watch.held.len(),
        1,
        "no newer run"
    );
    s.repos[0].1.acceptance = Some(DeployRun::Completed(run("success", 8)));
    let green = look(&s, &d.carry, 70);
    assert!(green.carry.watch.held.is_empty());
    assert_eq!(published(&green)[0].clear, ["r"]);
}

#[test_id(tbt06nt)]
#[test]
fn a_red_line_is_cut_before_its_url() {
    let mut r = run("failure", 5);
    r.failed = vec!["x".repeat(5_000)];
    let d = look(
        &obs("abcdefghijkl", DeployRun::Completed(r)),
        &queued("abcdefghijkl", 0),
        10,
    );
    let line = &d.carry.watch.held[0].line;
    assert!(
        line.ends_with(" http://run") && line.len() <= LINE_BYTES + 8,
        "{line}"
    );
    let mut bare = run("failure", 6);
    bare.failed = vec![];
    let d = look(&obs("b", DeployRun::Completed(bare)), &queued("b", 0), 10);
    assert!(d.carry.watch.held[0]
        .line
        .contains("no failure annotation on the run"));
}

#[test_id(trb6yna)]
#[test]
fn a_publish_lost_at_restart_is_said_again_for_what_is_still_held() {
    let d = red_deploy();
    let lost = serde_json::to_string(&published(&d)[0]).unwrap();
    let again = turn(
        answered(
            PUBLISH,
            &lost,
            Outcome::TimedOut {
                lost_at_restart: true,
            },
        ),
        &d.carry,
        11,
    );
    assert_eq!(published(&again)[0].set.keys().collect::<Vec<_>>(), ["r"]);
    assert_eq!(again.carry, d.carry);
}

#[test_id(trigif6)]
#[test]
fn a_failed_or_unparsable_observe_changes_nothing_where_a_parsed_one_would() {
    let carry = queued("a", 0);
    assert_ne!(look(&tip("t"), &carry, 5).carry, carry);
    for outcome in [
        Outcome::Succeeded("[".into()),
        Outcome::Failed("down".into()),
        Outcome::TimedOut {
            lost_at_restart: false,
        },
    ] {
        let d = turn(answered(OBSERVE, "", outcome), &carry, 5);
        assert_eq!(
            (d.effects.len(), &d.carry, d.next_wake_ms),
            (0, &carry, None)
        );
    }
}

#[test_id(tcu4xw6)]
#[test]
fn the_give_up_is_read_in_seconds_and_must_be_positive() {
    assert_eq!(
        Decide::configure(&Values::of([(GIVEUP_KEY, "900")])),
        Ok(Config {
            deploy_giveup_secs: 900
        })
    );
    assert!(Decide::configure(&Values::of([(GIVEUP_KEY, "0")])).is_err());
}
