use super::*;
use decider::Facts;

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
        config: &(),
    })
}

fn woke(c: &Classified, carried: &State, at_s: i64) -> Decision<State> {
    turn_with(&Event::Woke, Ok(&read(c)), carried, at_s)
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

#[test_id(tyd1b2y)]
#[test]
fn a_fixable_row_gets_its_fix_once_an_episode_and_nothing_is_escalated() {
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
    assert_eq!(
        first.carry.episodes["spira,plan:stale-blocked:sp-a"].acted,
        NOW_S
    );
    let again = woke(&c, &first.carry, NOW_S + 120);
    assert!(
        requests(&again, decider::STORE_CALL).is_empty(),
        "the fix runs once an episode"
    );
    let later = woke(&c, &first.carry, NOW_S + 100_000);
    assert!(later.effects.is_empty(), "{:?}", later.effects);
}

#[test_id(te0ev62)]
#[test]
fn a_snoozed_row_is_left_alone_and_the_read_is_armed_for_the_snooze_end() {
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
        requests(&d, decider::STORE_CALL).is_empty(),
        "{:?}",
        d.effects
    );
    assert_eq!(
        d.next_wake_ms,
        Some(ms(until)),
        "woken when the snooze ends"
    );
}

#[test_id(tnesyy6)]
#[test]
fn a_source_reported_down_reaches_it_with_no_action_and_keeps_what_it_carries() {
    let c = classified(vec![strand(
        "spira,plan",
        STALE_BLOCKED,
        "sp-b",
        Disposition::Act,
    )]);
    let carried = State::default();
    let down = Event::Answered {
        asked: decider::Asked {
            name: format!("{PROGRAM}.{CLASSIFIED}"),
            input: String::new(),
        },
        outcome: decider::Outcome::Failed("source-strand exited: exit status: 2".into()),
    };
    let d = turn_with(
        &down,
        Err("source-strand exited: exit status: 2"),
        &carried,
        NOW_S,
    );
    assert!(d.effects.is_empty(), "{:?}", d.effects);
    assert_eq!(d.carry, carried);
    assert_eq!(d.next_wake_ms, None);
    let positive = woke(&c, &carried, NOW_S);
    assert_eq!(
        requests(&positive, decider::STORE_CALL).len(),
        1,
        "positive control: the same row read is fixed"
    );
}

#[test_id(tn5j63l)]
#[test]
fn an_episode_that_ends_is_dropped_and_a_new_sighting_starts_a_new_one() {
    let c = classified(vec![strand(
        "spira,plan",
        STALE_BLOCKED,
        "sp-e",
        Disposition::Act,
    )]);
    let seen = woke(&c, &State::default(), NOW_S);
    let gone = woke(&classified(vec![]), &seen.carry, NOW_S + 120);
    assert!(gone.carry.episodes.is_empty());
    let back = woke(&c, &gone.carry, NOW_S + 240);
    assert_eq!(requests(&back, decider::STORE_CALL).len(), 1);
    assert_eq!(
        back.carry.episodes["spira,plan:stale-blocked:sp-e"].first,
        NOW_S + 240
    );
}

#[test_id(tnonmar)]
#[test]
fn a_finding_that_names_no_time_arms_nothing() {
    let c = classified(vec![strand(
        "spira,plan",
        STALE_BLOCKED,
        "sp-n",
        Disposition::Act,
    )]);
    assert_eq!(woke(&c, &State::default(), NOW_S).next_wake_ms, None);
}

#[test_id(t2rlx7r)]
#[test]
fn a_pass_that_did_not_look_for_unrostered_beads_keeps_their_episodes() {
    let c = classified(vec![strand(
        UNROSTERED,
        "unrostered",
        "sp-d",
        Disposition::Escalate,
    )]);
    let seen = woke(&c, &State::default(), NOW_S);
    let mut unjudged = classified(vec![]);
    unjudged.unrostered_judged = false;
    let kept = woke(&unjudged, &seen.carry, NOW_S + 120);
    assert_eq!(kept.carry.episodes, seen.carry.episodes);
    let judged = woke(&classified(vec![]), &seen.carry, NOW_S + 240);
    assert!(judged.carry.episodes.is_empty());
}

#[test_id(tkddvmw)]
#[test]
fn an_alarm_an_earlier_release_raised_is_cleared_until_it_is_answered_and_then_forgotten() {
    let key = "unrostered:unrostered:sp-d".to_string();
    let carried = State {
        alarms: [(key.clone(), "[strand] a line".to_string())].into(),
        ..State::default()
    };
    let first = woke(&classified(vec![]), &carried, NOW_S);
    let [clear] = &requests(&first, ALARM)[..] else {
        panic!("{:?}", first.effects)
    };
    assert_eq!(
        serde_json::from_str::<Clear>(&clear.input).unwrap(),
        Clear { key: key.clone() }
    );
    let refused = Event::Answered {
        asked: decider::Asked {
            name: ALARM.into(),
            input: clear.input.clone(),
        },
        outcome: decider::Outcome::Failed("no broker".into()),
    };
    let still = turn_with(&refused, Ok(&Facts::default()), &first.carry, NOW_S);
    assert!(still.carry.alarms.contains_key(&key));
    let again = woke(&classified(vec![]), &still.carry, NOW_S + 120);
    assert_eq!(requests(&again, ALARM).len(), 1);
    let taken = Event::Answered {
        asked: decider::Asked {
            name: ALARM.into(),
            input: clear.input.clone(),
        },
        outcome: decider::Outcome::Succeeded("said".into()),
    };
    let done = turn_with(&taken, Ok(&Facts::default()), &again.carry, NOW_S + 121);
    assert!(done.carry.alarms.is_empty());
    assert!(requests(&woke(&classified(vec![]), &done.carry, NOW_S + 240), ALARM).is_empty());
}
