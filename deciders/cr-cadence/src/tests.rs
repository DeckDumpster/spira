use super::*;
use decider::{Asked, Facts};

const STALE: u64 = 14;
const INTERVAL_MS: u64 = 3_600_000;

fn cfg() -> Config {
    Config {
        interval_ms: INTERVAL_MS,
        stale_days: STALE,
    }
}

fn turn(event: Event, carry: &Carry, now_ms: u64) -> Decision<Carry> {
    let facts = Facts::default();
    Decide.decide(&Input {
        event: &event,
        now_ms,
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

fn observed(snap: &Snapshot) -> Event {
    answered(
        OBSERVE,
        "",
        Outcome::Succeeded(serde_json::to_string(snap).unwrap()),
    )
}

fn review(number: u32, state: State, staged_s: u64) -> ReviewObs {
    ReviewObs {
        number,
        kind: Kind::Scheduled,
        state,
        staged_at: staged_s * 1000,
        closed_at: (state == State::Closed).then_some(staged_s * 1000),
    }
}

fn snap(reviews: Vec<ReviewObs>, due_s: u64) -> Snapshot {
    let blocker = reviews
        .iter()
        .find(|r| r.kind == Kind::Scheduled && r.state != State::Closed)
        .map(|r| (r.number, r.state));
    Snapshot {
        reviews,
        due_at: due_s,
        blocker,
    }
}

fn requests(d: &Decision<Carry>, name: &str) -> Vec<Request> {
    d.effects
        .iter()
        .filter_map(|e| match e {
            Effect::Request(r) | Effect::Probe(r) if r.name == name => Some(r.clone()),
            _ => None,
        })
        .collect()
}

fn published(d: &Decision<Carry>) -> Vec<conditions::Change> {
    d.effects
        .iter()
        .filter_map(|e| match e {
            Effect::Publish(c) => Some(c.clone()),
            _ => None,
        })
        .collect()
}

#[test_id(tgp2gd4)]
#[test]
fn a_wake_asks_for_the_reviews_with_the_carry_and_what_it_published_and_arms_no_wake() {
    let mut carry = Carry {
        anchor: Some(5),
        ..Carry::default()
    };
    carry.watch.pass(
        NAME,
        vec![Standing {
            id: "stale/1".into(),
            subject: "cr-001".into(),
            line: "CR 001 open 20 days".into(),
        }],
        1_000,
    );
    let d = turn(Event::Woke, &carry, 9_000);
    let asked = requests(&d, OBSERVE);
    assert_eq!(asked.len(), 1, "{:?}", d.effects);
    let input: serde_json::Value = serde_json::from_str(&asked[0].input).unwrap();
    assert_eq!(input["anchor"], 5);
    assert_eq!(input["prefix"], "watch/cr-cadence");
    assert!(input["published"]["cr-001"].is_object(), "{input}");
    assert_eq!((d.carry, d.next_wake_ms), (carry, None));
}

#[test_id(tv6dj76)]
#[test]
fn a_due_review_with_no_live_one_is_opened_once_per_due_epoch_under_a_key_naming_it() {
    let s = snap(vec![review(1, State::Closed, 0)], 100);
    let d = turn(observed(&s), &Carry::default(), 100_000);
    let opened = requests(&d, OPEN);
    assert_eq!(
        opened.iter().map(|r| r.key.as_str()).collect::<Vec<_>>(),
        ["cr-cadence:open:100"]
    );
    assert_eq!(d.carry.requested, Some(100));
    assert_eq!(d.carry.anchor, Some(100));
    let again = turn(observed(&s), &d.carry, 200_000);
    assert!(requests(&again, OPEN).is_empty());
    assert_eq!(again.carry.anchor, Some(100), "the anchor is kept");
}

#[test_id(tooblt7)]
#[test]
fn a_review_not_yet_due_is_not_opened_and_the_next_wake_is_when_it_falls_due() {
    let d = turn(observed(&snap(vec![], 100)), &Carry::default(), 99_000);
    assert!(requests(&d, OPEN).is_empty());
    assert_eq!(d.next_wake_ms, Some(100_000));
    assert_eq!(d.carry.anchor, Some(99));
}

#[test_id(tmk1c4r)]
#[test]
fn a_live_scheduled_review_blocks_the_next_and_the_wake_is_when_it_goes_stale() {
    let s = snap(vec![review(1, State::Open, 100)], 10);
    let d = turn(observed(&s), &Carry::default(), 200_000);
    assert!(requests(&d, OPEN).is_empty());
    assert_eq!(d.next_wake_ms, Some((100 + STALE * DAY + 1) * 1000));
}

#[test_id(tjhse3p)]
#[test]
fn a_live_review_past_the_limit_is_held_on_its_topic_and_cleared_when_it_closes() {
    let now = 20 * DAY * 1000;
    let d = turn(
        observed(&snap(vec![review(1, State::Open, 0)], u64::MAX / 2000)),
        &Carry::default(),
        now,
    );
    let set = published(&d);
    assert_eq!(set.len(), 1);
    assert_eq!(set[0].set["cr-001"].text, "CR 001 open 20 days");
    let later = turn(
        observed(&snap(vec![review(1, State::Closed, 0)], u64::MAX / 2000)),
        &d.carry,
        now + 1_000,
    );
    assert_eq!(published(&later)[0].clear, ["cr-001"]);
    assert!(later.carry.watch.held.is_empty());
}

#[test_id(t1bvv2t)]
#[test]
fn a_live_review_at_the_limit_is_not_stale() {
    let d = turn(
        observed(&snap(vec![review(1, State::Open, 0)], u64::MAX / 2000)),
        &Carry::default(),
        STALE * DAY * 1000,
    );
    assert!(published(&d).is_empty() && d.carry.watch.held.is_empty());
    assert_eq!(
        d.next_wake_ms,
        Some((STALE * DAY + 1) * 1000),
        "it wakes when it goes stale"
    );
}

#[test_id(tjd72hw)]
#[test]
fn a_staged_review_is_reported_as_an_event_naming_its_number() {
    let d = turn(
        answered(OPEN, "", Outcome::Succeeded("042 unit-x\nmore".into())),
        &Carry::default(),
        5_000,
    );
    let said = published(&d);
    assert_eq!(
        said[0].event.as_ref().map(|r| r.text.as_str()),
        Some("CR 042 staged (scheduled): seal with cr seal --review 042")
    );
    assert_eq!(d.next_wake_ms, None);
}

#[test_id(tkgm464)]
#[test]
fn a_failed_open_is_held_on_all_forgets_the_request_and_wakes_a_cadence_later() {
    let carry = Carry {
        anchor: Some(1),
        requested: Some(100),
        ..Carry::default()
    };
    let d = turn(
        answered(OPEN, "", Outcome::Failed("no network\n".into())),
        &carry,
        7_000,
    );
    assert_eq!(
        published(&d)[0].set["all"].text,
        "cr open --count 1 --scheduled failed: no network"
    );
    assert_eq!(d.carry.requested, None);
    assert_eq!(d.next_wake_ms, Some(7_000 + INTERVAL_MS));
}

#[test_id(tfhsr0d)]
#[test]
fn an_open_that_timed_out_is_held_as_timed_out_and_a_later_success_clears_it() {
    let d = turn(
        answered(
            OPEN,
            "",
            Outcome::TimedOut {
                lost_at_restart: false,
            },
        ),
        &Carry::default(),
        7_000,
    );
    assert!(published(&d)[0].set["all"]
        .text
        .ends_with("failed: timed out"));
    let ok = turn(
        answered(OPEN, "", Outcome::Succeeded("007 u".into())),
        &d.carry,
        9_000,
    );
    assert!(published(&ok).iter().any(|c| c.clear == ["all"]));
    assert!(ok.carry.watch.held.is_empty());
}

#[test_id(t2wc7bi)]
#[test]
fn a_failed_open_stays_held_while_the_review_is_owed_and_goes_when_one_is_live() {
    let failed = turn(
        answered(OPEN, "", Outcome::Failed("down".into())),
        &Carry::default(),
        7_000,
    );
    let owed = turn(observed(&snap(vec![], 0)), &failed.carry, 8_000);
    assert_eq!(owed.carry.watch.held.len(), 1);
    let live = turn(
        observed(&snap(vec![review(2, State::Staged, 7)], 0)),
        &failed.carry,
        8_000,
    );
    assert!(live.carry.watch.held.is_empty());
    assert_eq!(published(&live)[0].clear, ["all"]);
}

#[test_id(tzrag34)]
#[test]
fn a_publish_lost_at_restart_is_said_again_for_what_is_still_held() {
    let d = turn(
        observed(&snap(vec![review(1, State::Open, 0)], u64::MAX / 2000)),
        &Carry::default(),
        20 * DAY * 1000,
    );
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
        20 * DAY * 1000 + 5,
    );
    assert_eq!(
        published(&again)[0].set.keys().collect::<Vec<_>>(),
        ["cr-001"]
    );
    assert_eq!(again.carry, d.carry);
}

#[test_id(tlz4d6j)]
#[test]
fn an_unparsable_or_failed_observe_changes_nothing_where_a_parsed_one_would() {
    let carry = Carry::default();
    let parsed = turn(observed(&snap(vec![], 100)), &carry, 1_000);
    assert_eq!(parsed.carry.anchor, Some(1));
    for outcome in [
        Outcome::Succeeded("nope".into()),
        Outcome::Failed("down".into()),
    ] {
        let d = turn(answered(OBSERVE, "", outcome), &carry, 1_000);
        assert_eq!(
            (d.effects.len(), &d.carry, d.next_wake_ms),
            (0, &carry, None)
        );
    }
}

#[test_id(tiv3cbp)]
#[test]
fn the_config_reads_the_cadence_in_seconds_and_the_stale_age_in_days() {
    let got = Decide::configure(&Values::of([(INTERVAL_KEY, "300"), (STALE_KEY, "14")]));
    assert_eq!(
        got,
        Ok(Config {
            interval_ms: 300_000,
            stale_days: 14
        })
    );
    for (interval, stale) in [("0", "14"), ("300", "0"), ("300", "x")] {
        let refused =
            Decide::configure(&Values::of([(INTERVAL_KEY, interval), (STALE_KEY, stale)]));
        assert!(refused.is_err(), "{interval} {stale}");
    }
}

fn woke_by(topic: &str, carry: &Carry) -> Decision<Carry> {
    let facts = Facts::default();
    Decide.decide(&Input {
        event: &Event::Woke,
        now_ms: 9_000,
        facts: Ok(&facts),
        delivered: &[format!(r#"topic:{{"topic":"{topic}"}}"#)],
        carried: carry,
        config: &cfg(),
    })
}

#[test_id(ty3p7h1)]
#[test]
fn a_landing_republishes_while_a_review_is_open_and_a_failure_waits_for_the_next_one() {
    let open = snap(vec![review(1, State::Open, 0)], 100);
    let quiet = turn(observed(&open), &Carry::default(), 10_000);
    assert!(requests(&quiet, REPUBLISH).is_empty(), "no landing, no republish");

    let landed = woke_by("ref/demo/refs/heads/main", &Carry::default()).carry;
    let d = turn(observed(&open), &landed, 10_000);
    assert_eq!(requests(&d, REPUBLISH).len(), 1, "{:?}", d.effects);

    // A second landing while the first runs is read after it.
    let again = woke_by("ref/demo/refs/heads/main", &d.carry).carry;
    let during = turn(observed(&open), &again, 11_000);
    assert!(requests(&during, REPUBLISH).is_empty());
    let failed = answered(REPUBLISH, "", Outcome::Failed("reader down".into()));
    let after = turn(failed, &during.carry, 12_000);
    assert_eq!(requests(&after, REPUBLISH).len(), 1);
    assert!(published(&after)
        .iter()
        .any(|c| format!("{c:?}").contains("reader down")));
    let ended = turn(
        answered(REPUBLISH, "", Outcome::Failed("reader down".into())),
        &after.carry,
        13_000,
    );
    assert!(requests(&ended, REPUBLISH).is_empty(), "no retry without a landing");
    assert_eq!(ended.next_wake_ms, None);

    let none = snap(vec![review(1, State::Published, 0)], 100);
    let d = turn(observed(&none), &landed, 10_000);
    assert!(requests(&d, REPUBLISH).is_empty());
}
