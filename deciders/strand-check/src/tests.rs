use super::*;
use decider::{Asked, Facts};

const GRACE_S: i64 = 900;
const NOW_S: i64 = 1_000_000;

fn ms(s: i64) -> u64 {
    s as u64 * 1000
}

fn strand(part: &str, kind: &str, id: &str, disp: Disposition) -> Strand {
    Strand {
        part: part.into(),
        kind: kind.into(),
        id: id.into(),
        disp,
        detail: format!("{kind} detail"),
        action: format!("{kind} action"),
    }
}

fn classified(strands: Vec<Strand>) -> Classified {
    Classified {
        strands,
        unrostered_judged: true,
        snooze_end_s: None,
        diagnosis_lapse_s: None,
        pause_end_s: None,
    }
}

fn read(c: &Classified) -> Facts {
    Facts {
        published: [(CLASSIFIED.to_string(), serde_json::to_string(c).unwrap())].into(),
        ..Facts::default()
    }
}

fn turn_with(
    event: &Event,
    facts: Result<&Facts, &str>,
    carried: &State,
    at_s: i64,
) -> Decision<State> {
    Decide.decide(&Input {
        event,
        now_ms: ms(at_s),
        facts,
        delivered: &[],
        carried,
        config: &Config { grace_s: GRACE_S },
    })
}

fn woke(c: &Classified, carried: &State, at_s: i64) -> Decision<State> {
    turn_with(&Event::Woke, Ok(&read(c)), carried, at_s)
}

fn answer(d: &Decision<State>, name: &str, outcome: Outcome, at_s: i64) -> Decision<State> {
    let input = requests(d, name)[0].input.clone();
    let event = Event::Answered {
        asked: Asked {
            name: name.into(),
            input,
        },
        outcome,
    };
    turn_with(&event, Ok(&Facts::default()), &d.carry, at_s)
}

fn requests<'a>(d: &'a Decision<State>, name: &str) -> Vec<&'a Request> {
    d.effects
        .iter()
        .filter_map(|e| match e {
            Effect::Request(r) if r.name == name => Some(r),
            _ => None,
        })
        .collect()
}

fn escalations(d: &Decision<State>) -> Vec<Escalation> {
    requests(d, ESCALATE)
        .iter()
        .map(|r| serde_json::from_str(&r.input).unwrap())
        .collect()
}

fn escalated(how: &str) -> Outcome {
    Outcome::Succeeded(serde_json::to_string(&Raised::Escalated { said: how.into() }).unwrap())
}

// covers: UC-ops-detection-remediation-21
#[test_id(tyd1b2y)]
#[test]
fn a_fixable_row_gets_its_fix_once_and_escalates_when_the_fix_did_not_clear_it() {
    let c = classified(vec![strand(
        "spira,plan",
        STALE_BLOCKED,
        "sp-a",
        Disposition::Act,
    )]);
    let first = woke(&c, &State::default(), NOW_S);
    let fixes = requests(&first, decider::STORE_CALL);
    assert_eq!(fixes.len(), 1, "{:?}", first.effects);
    assert_eq!(
        decider::store_argv(&fixes[0].input).unwrap(),
        ["content", "recompute-blocked"]
    );
    assert!(escalations(&first).is_empty());
    assert_eq!(
        first.carry.episodes["spira,plan:stale-blocked:sp-a"].acted,
        NOW_S
    );
    let again = woke(&c, &first.carry, NOW_S + 120);
    assert!(
        requests(&again, decider::STORE_CALL).is_empty(),
        "the fix runs once an episode"
    );
    let [esc] = &escalations(&again)[..] else {
        panic!("{:?}", again.effects)
    };
    assert_eq!(
        esc.detail,
        "stale-blocked detail (the mechanical fix ran and did not clear it)"
    );
}

// covers: UC-ops-detection-remediation-21
#[test_id(tr8u24f)]
#[test]
fn a_row_past_the_grace_is_escalated_once_and_a_second_turn_over_the_episode_does_not_escalate_it_again(
) {
    let c = classified(vec![strand(
        "spira,plan",
        "stuck",
        "sp-b",
        Disposition::Escalate,
    )]);
    let seen = woke(&c, &State::default(), NOW_S);
    assert!(
        escalations(&seen).is_empty(),
        "a row first seen waits out the grace"
    );
    let inside = woke(&c, &seen.carry, NOW_S + GRACE_S - 1);
    assert!(
        escalations(&inside).is_empty(),
        "one second inside the grace"
    );
    let past = woke(&c, &inside.carry, NOW_S + GRACE_S);
    assert_eq!(
        escalations(&past),
        [Escalation {
            part: "spira,plan".into(),
            kind: "stuck".into(),
            id: "sp-b".into(),
            title: "Spira: sp-b is stranded (stuck)".into(),
            detail: "stuck detail".into(),
            action: "stuck action".into(),
            first: NOW_S,
        }]
    );
    let before_answer = woke(&c, &past.carry, NOW_S + GRACE_S + 120);
    assert!(
        escalations(&before_answer).is_empty(),
        "an escalation is out for it"
    );
    let marked = answer(&past, ESCALATE, escalated("mailed"), NOW_S + GRACE_S + 1);
    assert_eq!(
        marked.carry.episodes["spira,plan:stuck:sp-b"].escalated,
        NOW_S + GRACE_S + 1
    );
    assert_eq!(requests(&marked, RECORD).len(), 1, "the mark is recorded");
    let after = woke(&c, &marked.carry, NOW_S + GRACE_S + 600);
    assert!(escalations(&after).is_empty(), "{:?}", after.effects);
}

#[test_id(txtdgoo)]
#[test]
fn an_escalation_that_was_withheld_or_failed_is_asked_again_on_the_next_turn() {
    let c = classified(vec![strand(
        "spira,plan",
        "stuck",
        "sp-b",
        Disposition::Escalate,
    )]);
    let seen = woke(&c, &State::default(), NOW_S - GRACE_S);
    let past = woke(&c, &seen.carry, NOW_S);
    for outcome in [
        Outcome::Succeeded(
            serde_json::to_string(&Raised::Withheld {
                why: "pending".into(),
            })
            .unwrap(),
        ),
        Outcome::Failed("mail exited 1".into()),
    ] {
        let unmarked = answer(&past, ESCALATE, outcome, NOW_S + 1);
        assert_eq!(
            unmarked.carry.episodes["spira,plan:stuck:sp-b"].escalated,
            0
        );
        assert_eq!(
            unmarked.next_wake_ms,
            Some(ms(NOW_S + 1) + EVERY_MS),
            "a refused escalation is asked again a cadence later"
        );
        assert_eq!(
            escalations(&woke(&c, &unmarked.carry, NOW_S + 120)).len(),
            1
        );
    }
    let said = answer(&past, ESCALATE, escalated("mailed"), NOW_S + 1);
    assert_eq!(said.next_wake_ms, None);
}

#[test_id(te0ev62)]
#[test]
fn a_snoozed_row_is_left_alone_until_the_snooze_ends() {
    let until = NOW_S + 3_000;
    let mut snoozed = classified(vec![strand(
        "spira,plan",
        "held",
        "sp-c",
        Disposition::Info,
    )]);
    snoozed.snooze_end_s = Some(until);
    let d = woke(&snoozed, &State::default(), NOW_S);
    assert!(
        requests(&d, ESCALATE).is_empty() && requests(&d, decider::STORE_CALL).is_empty(),
        "{:?}",
        d.effects
    );
    assert_eq!(
        d.next_wake_ms,
        Some(ms(until)),
        "woken when the snooze ends"
    );
    let woken = classified(vec![strand(
        "spira,plan",
        "deferred-unescalated",
        "sp-c",
        Disposition::Escalate,
    )]);
    let ended = woke(&woken, &d.carry, until);
    assert!(
        escalations(&ended).is_empty(),
        "the ended snooze starts its own grace"
    );
    let past = woke(&woken, &ended.carry, until + GRACE_S);
    assert_eq!(escalations(&past).len(), 1, "{:?}", past.effects);
}

#[test_id(tnesyy6)]
#[test]
fn a_source_reported_down_reaches_it_with_no_action_and_keeps_what_it_carries() {
    let c = classified(vec![strand(
        "spira,plan",
        "stuck",
        "sp-b",
        Disposition::Escalate,
    )]);
    let carried = woke(&c, &State::default(), NOW_S - GRACE_S).carry;
    let down = Event::Answered {
        asked: Asked {
            name: format!("{PROGRAM}.{CLASSIFIED}"),
            input: String::new(),
        },
        outcome: Outcome::Failed("source-strand exited: exit status: 2".into()),
    };
    let d = turn_with(
        &down,
        Err("source-strand exited: exit status: 2"),
        &carried,
        NOW_S,
    );
    assert!(d.effects.is_empty(), "{:?}", d.effects);
    assert_eq!(d.carry, carried);
    assert_eq!(
        d.next_wake_ms,
        Some(ms(NOW_S) + EVERY_MS),
        "it reads again a pass later"
    );
    let positive = woke(&c, &carried, NOW_S);
    assert_eq!(
        escalations(&positive).len(),
        1,
        "positive control: the same row read escalates"
    );
}

#[test_id(tkddvmw)]
#[test]
fn an_unrostered_row_is_raised_inside_the_grace_held_while_it_stands_and_cleared_when_it_ends() {
    let c = classified(vec![strand(
        UNROSTERED,
        "unrostered",
        "sp-d",
        Disposition::Escalate,
    )]);
    let k = "unrostered:unrostered:sp-d".to_string();
    let raised = woke(&c, &State::default(), NOW_S);
    let alarm = |d: &Decision<State>| -> Vec<Alarm> {
        requests(d, ALARM)
            .iter()
            .map(|r| serde_json::from_str(&r.input).unwrap())
            .collect()
    };
    let line = alarm_line(
        UNROSTERED,
        "unrostered",
        "sp-d",
        "unrostered detail",
        "unrostered action",
    );
    assert_eq!(
        alarm(&raised),
        [Alarm::Hold {
            key: k.clone(),
            line: line.clone(),
            since: NOW_S
        }]
    );
    assert!(
        escalations(&raised).is_empty(),
        "an unrostered row is an alarm, not a mail"
    );
    let marked = answer(&raised, ALARM, Outcome::Succeeded(String::new()), NOW_S + 1);
    assert_eq!(marked.carry.episodes[&k].escalated, NOW_S + 1);
    let held = woke(&c, &marked.carry, NOW_S + 120);
    assert_eq!(
        alarm(&held),
        [Alarm::Hold {
            key: k.clone(),
            line,
            since: NOW_S
        }]
    );
    let gone = woke(&classified(vec![]), &held.carry, NOW_S + 240);
    assert_eq!(alarm(&gone), [Alarm::Clear { key: k.clone() }]);
    let cleared = answer(&gone, ALARM, Outcome::Succeeded(String::new()), NOW_S + 241);
    assert!(cleared.carry.alarms.is_empty());
}

#[test_id(tn5j63l)]
#[test]
fn an_unescalated_episode_that_ends_has_its_case_closed_and_a_new_sighting_starts_a_new_episode() {
    let c = classified(vec![strand(
        "spira,plan",
        "stuck",
        "sp-b",
        Disposition::Escalate,
    )]);
    let seen = woke(&c, &State::default(), NOW_S);
    let gone = woke(&classified(vec![]), &seen.carry, NOW_S + 120);
    let ended: Ended = serde_json::from_str(&requests(&gone, ENDED)[0].input).unwrap();
    assert_eq!(ended, [("spira,plan:stuck:sp-b".to_string(), NOW_S)]);
    let back = woke(&c, &gone.carry, NOW_S + 240);
    assert_eq!(
        back.carry.episodes["spira,plan:stuck:sp-b"].first,
        NOW_S + 240
    );
}

#[test_id(tgrcarm)]
#[test]
fn a_standing_unescalated_finding_arms_the_end_of_its_grace_and_no_interval() {
    let c = classified(vec![strand("spira,plan", "stuck", "sp-g", Disposition::Escalate)]);
    let seen = woke(&c, &State::default(), NOW_S);
    assert_eq!(seen.next_wake_ms, Some(ms(NOW_S + GRACE_S)));
    let later = woke(&c, &seen.carry, NOW_S + 300);
    assert_eq!(later.next_wake_ms, Some(ms(NOW_S + GRACE_S)));
}

#[test_id(tpsearm)]
#[test]
fn a_standing_finding_arms_a_pause_end_that_comes_before_its_grace_end() {
    let mut c = classified(vec![strand("spira,plan", "stuck", "sp-p", Disposition::Escalate)]);
    c.pause_end_s = Some(NOW_S + 60);
    assert_eq!(
        woke(&c, &State::default(), NOW_S).next_wake_ms,
        Some(ms(NOW_S + 60))
    );
}

#[test_id(tnonmar)]
#[test]
fn a_finding_that_names_no_time_arms_nothing() {
    let c = classified(vec![strand(
        "spira,plan",
        "stale-blocked",
        "sp-n",
        Disposition::Act,
    )]);
    let acted = woke(&c, &State::default(), NOW_S);
    assert_eq!(acted.next_wake_ms, None, "the fix ran: nothing names a time");
    let escalated = woke(&c, &acted.carry, NOW_S + 120);
    assert_eq!(escalations(&escalated).len(), 1);
    assert_eq!(escalated.next_wake_ms, None);
}

#[test_id(tclhklv)]
#[test]
fn an_unrostered_row_escalates_inside_the_grace_and_a_stuck_row_does_not() {
    let mut r = strand("spira,plan", "unrostered", "sp-x", Disposition::Escalate);
    let mut e = Episode {
        first: NOW_S,
        ..Episode::default()
    };
    assert_eq!(
        step(&r, &e, NOW_S, GRACE_S),
        Step::Skip,
        "a row of another partition waits out the grace"
    );
    r.part = UNROSTERED.into();
    let detail = "unrostered detail".to_string();
    assert_eq!(
        step(&r, &e, NOW_S, GRACE_S),
        Step::Escalate {
            detail: detail.clone()
        }
    );
    e.escalated = 5;
    assert_eq!(
        step(&r, &e, NOW_S, GRACE_S),
        Step::Hold { detail },
        "escalated once, held while it stands"
    );
}

#[test_id(t576zgl)]
#[test]
fn the_alarm_line_names_the_row_and_its_action() {
    let l = alarm_line(UNROSTERED, "unrostered", "sp-x", "no\npersona", "roster it");
    assert_eq!(
        l,
        "[strand] Spira: sp-x is stranded (unrostered): no persona — roster it"
    );
}

#[test_id(t2rlx7r)]
#[test]
fn titles() {
    assert_eq!(
        title_for("spira,plan", "stuck", "sp-1"),
        "Spira: sp-1 is stranded (stuck)"
    );
    assert_eq!(
        title_for("spira,plan", "starved", "-"),
        "Spira: the [spira,plan] queue is stranded (starved)"
    );
    assert_eq!(
        title_for("-", "starved", "-"),
        "Spira: the plan is stranded (starved)"
    );
}
