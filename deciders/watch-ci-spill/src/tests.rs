use decider::Facts;

use super::*;

const OK: &str = "jobs:\n  b:\n    steps:\n      - uses: o/provision@v1\n        with:\n          spill: ec2-only\n";

fn step(extra: &str) -> String {
    format!("jobs:\n  b:\n    steps:\n      - uses: o/provision@v1\n        with:\n{extra}")
}

fn bad() -> String {
    step("          spill: ec2\n")
}

fn repo(name: &str, sha: &str, workflows: Option<&str>) -> Repo {
    Repo {
        name: name.into(),
        ref_: Some("refs/landing".into()),
        sha: Some(sha.into()),
        workflows: workflows.map(|t| vec![(".github/workflows/a.yml".into(), t.into())]),
    }
}

fn noref(name: &str) -> Repo {
    Repo {
        name: name.into(),
        ..Repo::default()
    }
}

fn turn(event: Event, carried: &Carry, now_ms: u64) -> Decision<Carry> {
    Decide.decide(&Input {
        event: &event,
        now_ms,
        facts: Ok(&Facts::default()),
        delivered: &[],
        carried,
        config: &(),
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

fn observed(repos: Vec<Repo>, carried: &Carry, now_ms: u64) -> Decision<Carry> {
    let body = serde_json::to_string(&Snapshot { repos }).unwrap();
    turn(answered(OBSERVE, "", Outcome::Succeeded(body)), carried, now_ms)
}

fn published(d: &Decision<Carry>) -> Vec<&Change> {
    d.effects
        .iter()
        .filter_map(|e| match e {
            Effect::Publish(c) => Some(c),
            _ => None,
        })
        .collect()
}

fn asked_input(d: &Decision<Carry>) -> String {
    match &d.effects[..] {
        [Effect::Probe(r)] if r.name == OBSERVE => r.input.clone(),
        other => panic!("one observe probe: {other:?}"),
    }
}

#[test_id(tvshli7)]
#[test]
fn a_provision_step_is_compliant_only_with_spill_ec2_only_quoted_or_commented_or_not() {
    assert!(violations("w.yml", OK).is_empty());
    for v in ["\"ec2-only\"", "'ec2-only'", "ec2-only # why", "\"ec2-only\"  # why"] {
        assert!(violations("w.yml", &step(&format!("          spill: {v}\n"))).is_empty(), "{v}");
    }
    assert_eq!(
        violations("w.yml", &step("          size: big\n")),
        ["w.yml:4: provision has no spill: input; override: spill: ec2-only"]
    );
    assert_eq!(
        violations("w.yml", &step("          spill: ec2\n")),
        ["w.yml:6: provision spill: ec2; override: spill: ec2-only"]
    );
}

#[test_id(tectl3i)]
#[test]
fn only_a_provision_action_at_a_ref_is_a_provision_step() {
    let other = "steps:\n  - uses: o/checkout@v4\n  - uses: o/provisioner@v1\n  - run: provision@\n";
    assert!(violations("w.yml", other).is_empty());
    let commented = "      - uses: o/provision@v2 # pinned\n        with:\n          x: 1\n";
    assert_eq!(violations("w.yml", commented).len(), 1);
}

#[test_id(tio267o)]
#[test]
fn each_step_is_judged_on_its_own_spill_and_a_top_level_key_or_nested_values_do_not_move_it() {
    let next_step = "steps:\n  - uses: o/provision@v1\n  - uses: o/provision@v1\n    with:\n      spill: ec2-only\n";
    assert_eq!(
        violations("w.yml", next_step),
        ["w.yml:2: provision has no spill: input; override: spill: ec2-only"]
    );
    let three = "steps:\n  - uses: o/provision@v1\n    with:\n      spill: ec2\n  - uses: o/provision@v1\n    with:\n      spill: ec2-only\n  - uses: o/provision@v1\n";
    let found = violations("w.yml", three);
    assert_eq!(found.len(), 2);
    assert!(found[0].starts_with("w.yml:4: provision spill: ec2;"));
    assert!(found[1].starts_with("w.yml:8: provision has no spill"));
    assert_eq!(violations("w.yml", "steps:\n  - uses: o/provision@v1\nenv:\n  spill: ec2-only\n").len(), 1);
    let nested = "      steps:\n        - uses: o/provision@v1\n          with:\n            args:\n              - one\n            spill: ec2-only\n";
    assert!(violations("w.yml", nested).is_empty());
}

#[test_id(tbo2znp)]
#[test]
fn a_repo_with_no_landing_ref_holds_one_noref_condition() {
    let held = standing(&Watching::default(), &Snapshot { repos: vec![noref("r1")] });
    assert_eq!(held.len(), 1);
    assert_eq!((held[0].id.as_str(), held[0].subject.as_str()), ("noref", "r1"));
    assert!(held[0].line.contains("no resolvable landing ref"));
}

#[test_id(tjt2apf)]
#[test]
fn a_violation_is_held_on_its_repo_with_the_ref_it_was_read_at_and_never_rebuilt() {
    let snap = Snapshot { repos: vec![repo("r1", "s1", Some(&bad()))] };
    let held = standing(&Watching::default(), &snap);
    assert_eq!(held.len(), 1);
    assert_eq!(held[0].subject, "r1");
    assert!(held[0].line.starts_with("CI SPILL: law-buy-capacity-rather-than-wait: "));
    assert!(held[0].line.ends_with("(at refs/landing)"));
    let watch = Watching { held, ..Watching::default() };
    let moved = Repo { ref_: Some("refs/other".into()), ..repo("r1", "s2", Some(&bad())) };
    let again = standing(&watch, &Snapshot { repos: vec![moved] });
    assert!(again[0].line.ends_with("(at refs/landing)"));
}

#[test_id(tutnyef)]
#[test]
fn a_repo_not_read_this_time_keeps_what_it_held_and_a_read_replaces_it() {
    let held = standing(&Watching::default(), &Snapshot { repos: vec![repo("r1", "s1", Some(&bad()))] });
    let watch = Watching { held: held.clone(), ..Watching::default() };
    assert_eq!(standing(&watch, &Snapshot { repos: vec![repo("r1", "s1", None)] }), held);
    assert!(standing(&watch, &Snapshot { repos: vec![repo("r1", "s2", Some(OK))] }).is_empty());
}

#[test_id(tzzumga)]
#[test]
fn gaining_a_ref_drops_the_noref_condition_and_a_noref_repo_keeps_its_violations() {
    let kept = |id: &str, subject: &str| Standing { id: id.into(), subject: subject.into(), line: "l".into() };
    let watch = Watching { held: vec![kept("noref", "r1"), kept("v", "r2")], ..Watching::default() };
    let held = standing(&watch, &Snapshot { repos: vec![repo("r1", "s1", None), noref("r2")] });
    let ids: Vec<_> = held.iter().map(|h| (h.id.as_str(), h.subject.as_str())).collect();
    assert_eq!(ids, [("noref", "r2"), ("v", "r2")]);
}

#[test_id(tdi44e2)]
#[test]
fn a_sha_is_taken_as_seen_only_for_a_repo_whose_workflows_were_read() {
    let carry = Carry { seen: BTreeMap::from([("r2".into(), "old".into())]), ..Carry::default() };
    let snap = Snapshot { repos: vec![repo("r1", "s1", Some(OK)), repo("r2", "s2", None), noref("r3")] };
    assert_eq!(
        with_seen(&carry, &snap).seen,
        BTreeMap::from([("r1".to_string(), "s1".to_string()), ("r2".to_string(), "old".to_string())])
    );
}

#[test_id(tjtbji5)]
#[test]
fn a_wake_asks_the_observe_with_nothing_seen_and_wakes_a_cadence_later() {
    let d = turn(Event::Woke, &Carry::default(), 5_000);
    assert_eq!(asked_input(&d), "{}");
    assert_eq!(d.next_wake_ms, Some(5_000 + CADENCE_MS));
    let Effect::Probe(r) = &d.effects[0] else { panic!() };
    assert_eq!((r.key.as_str(), r.deadline_ms), (OBSERVE, 30_000));
}

#[test_id(tn1t7uq)]
#[test]
fn a_new_violation_is_published_once_and_its_sha_taken_as_seen_and_the_next_wake_asks_with_it() {
    let d = observed(vec![repo("r1", "s1", Some(&bad()))], &Carry::default(), 1_000);
    let [change] = &published(&d)[..] else { panic!("one publish: {:?}", d.effects) };
    assert_eq!(change.prefix, "watch/ci-spill-guard");
    assert_eq!(d.carry.seen.get("r1").map(String::as_str), Some("s1"));
    assert!(d.carry.watch.seeded);
    assert_eq!(d.carry.watch.held.len(), 1);
    let next = turn(Event::Woke, &d.carry, 2_000);
    let sent = asked_input(&next);
    assert!(sent.contains("\"seen\"") && sent.contains("s1") && sent.contains("published"), "{sent}");
}

#[test_id(tfy7p8m)]
#[test]
fn an_unchanged_sha_is_silent_and_a_fixed_violation_clears_its_condition_once() {
    let first = observed(vec![repo("r1", "s1", Some(&bad()))], &Carry::default(), 1_000);
    let quiet = observed(vec![repo("r1", "s1", None)], &first.carry, 2_000);
    assert_eq!((quiet.effects.len(), &quiet.carry), (0, &first.carry));
    let fixed = observed(vec![repo("r1", "s2", Some(OK))], &first.carry, 3_000);
    let [change] = &published(&fixed)[..] else { panic!("one clear") };
    assert_eq!(change.clear.len(), 1);
    assert_eq!(fixed.carry.seen.get("r1").map(String::as_str), Some("s2"));
    assert!(fixed.carry.watch.held.is_empty());
    let after = observed(vec![repo("r1", "s2", None)], &fixed.carry, 4_000);
    assert!(after.effects.is_empty());
}

#[test_id(tpnaxkd)]
#[test]
fn a_moved_sha_with_no_violation_publishes_nothing_but_is_seen() {
    let d = observed(vec![repo("r1", "s1", Some(OK))], &Carry::default(), 1_000);
    assert!(d.effects.is_empty());
    assert_eq!(d.carry.seen.len(), 1);
}

#[test_id(t8txxbt)]
#[test]
fn a_repo_with_no_landing_ref_is_published_once_and_never_marked_seen() {
    let first = observed(vec![noref("r1")], &Carry::default(), 1_000);
    assert_eq!(published(&first).len(), 1);
    let again = observed(vec![noref("r1")], &first.carry, 2_000);
    assert!(again.effects.is_empty());
    assert!(again.carry.seen.is_empty());
}

#[test_id(t3qdu7n)]
#[test]
fn a_repo_whose_workflows_could_not_be_read_is_not_seen_and_is_asked_for_again_with_nothing_seen() {
    let d = observed(vec![repo("r1", "s1", None)], &Carry::default(), 1_000);
    assert_eq!((d.effects.len(), &d.carry), (0, &Carry::default()));
    assert_eq!(asked_input(&turn(Event::Woke, &d.carry, 2_000)), "{}");
}

#[test_id(tfeq2cu)]
#[test]
fn a_failed_late_lost_or_shadowed_observe_and_an_unreadable_answer_change_nothing() {
    let planted = observed(vec![repo("r1", "s1", Some(&bad()))], &Carry::default(), 1);
    assert!(!planted.effects.is_empty(), "a read that succeeded does act");
    for outcome in [
        Outcome::Failed("git failed".into()),
        Outcome::TimedOut { lost_at_restart: false },
        Outcome::TimedOut { lost_at_restart: true },
        Outcome::Shadowed,
        Outcome::Succeeded("not a snapshot".into()),
    ] {
        let d = turn(answered(OBSERVE, "{}", outcome.clone()), &Carry::default(), 9_000);
        assert_eq!((d.effects, d.carry, d.next_wake_ms), (vec![], Carry::default(), None), "{outcome:?}");
    }
}

#[test_id(tajsaiv)]
#[test]
fn a_publish_lost_at_restart_is_said_again_and_one_that_failed_or_was_shadowed_is_not() {
    let first = observed(vec![repo("r1", "s1", Some(&bad()))], &Carry::default(), 1_000);
    let [change] = &published(&first)[..] else { panic!() };
    let lost = serde_json::to_string(change).unwrap();
    let lost_at_restart = Outcome::TimedOut { lost_at_restart: true };
    let again = turn(answered(PUBLISH, &lost, lost_at_restart.clone()), &first.carry, 2_000);
    assert_eq!(published(&again).len(), 1);
    for outcome in [Outcome::Failed("no".into()), Outcome::TimedOut { lost_at_restart: false }, Outcome::Shadowed] {
        let d = turn(answered(PUBLISH, &lost, outcome.clone()), &first.carry, 2_000);
        assert!(d.effects.is_empty(), "{outcome:?}");
    }
    let moved = observed(vec![repo("r1", "s2", Some(OK))], &first.carry, 3_000);
    let stale = turn(answered(PUBLISH, &lost, lost_at_restart), &moved.carry, 4_000);
    assert!(stale.effects.is_empty(), "what moved on is not said again");
}
