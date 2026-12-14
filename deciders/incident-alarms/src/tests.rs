use decider::Facts;
use serde_json::json;

use super::*;

const NOW: u64 = 1_800_000_000_000;
const CADENCE_MS: u64 = 45_000;
const LATENCY_MS: u64 = ap::TARGET_LATENCY_S * 1000;

fn config() -> Config {
    Config {
        cadence_ms: CADENCE_MS,
    }
}

fn section(kind: &str, name: &str, condition: &str, at: &str) -> serde_json::Value {
    json!({
        "section": {
            "apiVersion": "spira/v1",
            "kind": kind,
            "metadata": {"name": name, "owner": "x", "observedAt": at, "target_latency": "5m", "max_age": "15m"},
            "status": {"conditions": [{
                "type": condition, "status": "True", "reason": "r",
                "lastTransitionTime": at,
            }]},
        },
        "freshness": {"state": "Fresh"},
    })
}

fn wedged() -> serde_json::Value {
    section("Probe", "p", "Wedged", "2026-01-01T00:00:00Z")
}

fn below_floor() -> serde_json::Value {
    section("Lifecycle", "all", "BelowFloor", "2026-01-01T00:00:00Z")
}

/// The store's snapshot holding `sections`.
fn facts(sections: Vec<serde_json::Value>) -> Facts {
    Facts {
        reads: [(
            SECTIONS.to_string(),
            json!({ "sections": sections }).to_string(),
        )]
        .into(),
        ..Facts::default()
    }
}

fn turn_at(
    carried: &Carry,
    event: &Event,
    facts: Result<&Facts, &str>,
    now_ms: u64,
) -> Decision<Carry> {
    Decide::default().decide(&Input {
        event,
        now_ms,
        facts,
        delivered: &[],
        carried,
        config: &config(),
    })
}

fn answer(name: &str, input: &str, outcome: Outcome) -> Event {
    Event::Answered {
        asked: Asked {
            name: name.into(),
            input: input.into(),
        },
        outcome,
    }
}

fn reading_of(reading: &ap::AttemptReading) -> Event {
    answer(
        OBSERVE,
        "",
        Outcome::Succeeded(serde_json::to_string(reading).unwrap()),
    )
}

/// The observe answered with an empty attempt record, over a snapshot holding `sections`.
fn observed_at(carried: &Carry, sections: Vec<serde_json::Value>, now_ms: u64) -> Decision<Carry> {
    let facts = facts(sections);
    turn_at(
        carried,
        &reading_of(&ap::AttemptReading::default()),
        Ok(&facts),
        now_ms,
    )
}

fn observed(carried: &Carry, sections: Vec<serde_json::Value>) -> Decision<Carry> {
    observed_at(carried, sections, NOW)
}

fn answered(carried: &Carry, event: &Event) -> Decision<Carry> {
    turn_at(carried, event, Ok(&Facts::default()), NOW)
}

fn request_of(e: &Effect) -> &Request {
    match e {
        Effect::Request(r) | Effect::Quiet(r) | Effect::Probe(r) => r,
        other => panic!("not a request: {other:?}"),
    }
}

/// Each effect as `<kind> <name>`.
fn asked(d: &Decision<Carry>) -> Vec<String> {
    d.effects
        .iter()
        .map(|e| {
            let kind = match e {
                Effect::Request(_) => "request",
                Effect::Quiet(_) => "quiet",
                Effect::Probe(_) => "probe",
                other => panic!("not a request: {other:?}"),
            };
            format!("{kind} {}", request_of(e).name)
        })
        .collect()
}

fn named<'a>(d: &'a Decision<Carry>, name: &str) -> Vec<&'a Request> {
    d.effects
        .iter()
        .map(request_of)
        .filter(|r| r.name == name)
        .collect()
}

fn sent(r: &Request) -> Send {
    serde_json::from_str(&r.input).unwrap()
}

/// What a publish asks the store: the revision it expects and the section it writes.
struct Publish {
    body: serde_json::Value,
    rev: String,
}

fn published(r: &Request) -> Publish {
    assert_eq!(r.name, PUBLISH);
    let argv = decider::store_argv(&r.input).unwrap();
    assert_eq!(argv[..5], ["section", "publish-status", "--actor", "incident", "--expect-rev"]);
    assert_eq!(argv[6], "--json");
    Publish {
        rev: argv[5].clone(),
        body: serde_json::from_str(&argv[7]).unwrap(),
    }
}

/// A carry that is not the default, so "changes nothing" can tell.
fn held() -> Carry {
    Carry {
        status: "held".into(),
        ..Carry::default()
    }
}

/// The Alarms section as the store holds it once `publish` was published at revision `rev`.
fn alarms_section(publish: &Publish, rev: &str) -> serde_json::Value {
    let mut body = publish.body.clone();
    body["metadata"]["resourceVersion"] = json!(rev);
    json!({ "section": body, "freshness": {"state": "Fresh"} })
}

#[test_id(t1pzhdd)]
#[test]
fn a_wake_asks_the_observe_for_the_attempt_reading_under_its_deadline() {
    let d = turn_at(&held(), &Event::Woke, Ok(&Facts::default()), NOW);
    assert_eq!(asked(&d), ["probe incident.alarms.observe"]);
    assert_eq!(request_of(&d.effects[0]).deadline_ms, OBSERVE_DEADLINE_MS);
    assert_eq!((d.carry, d.next_wake_ms), (held(), None));
}

#[test_id(tcu4jz6)]
#[test]
fn a_changed_status_is_published_as_a_journaled_request_and_a_standing_one_as_a_quiet_write() {
    let first = observed(&Carry::default(), vec![]);
    assert_eq!(asked(&first), ["request store.call"]);
    let publish = request_of(&first.effects[0]);
    assert_eq!(
        (publish.key.as_str(), publish.deadline_ms),
        ("incident.alarms:publish:0", SHORT_DEADLINE_MS)
    );
    assert_eq!(published(publish).rev, "0");
    assert_eq!(published(publish).body["kind"], "Alarms");
    assert!(!first.carry.status.is_empty());
    let standing = observed_at(&first.carry, vec![], NOW + 60_000);
    assert_eq!(
        asked(&standing),
        ["quiet store.call"],
        "a new transition time alone is the standing status"
    );
    assert_eq!(standing.carry, first.carry);
}

#[test_id(tz2ff9x)]
#[test]
fn a_standing_status_is_republished_as_a_quiet_write_once_its_section_reaches_observed_at_plus_300s(
) {
    let first = observed(&Carry::default(), vec![]);
    let section = alarms_section(&published(request_of(&first.effects[0])), "7");
    let inside = observed_at(&first.carry, vec![section.clone()], NOW + 100_000);
    assert_eq!(asked(&inside), Vec::<String>::new());
    assert_eq!(inside.next_wake_ms, Some(NOW + LATENCY_MS + 1000));
    let due = observed_at(&first.carry, vec![section], NOW + LATENCY_MS);
    assert_eq!(asked(&due), ["quiet store.call"]);
    let quiet = request_of(&due.effects[0]);
    assert_eq!(quiet.key, "incident.alarms:publish:7");
    assert_eq!(published(quiet).rev, "7");
    assert_eq!(due.carry, first.carry);
    assert_eq!(due.next_wake_ms, Some(NOW + 2 * LATENCY_MS + 1000));
}

#[test_id(tj2qyhz)]
#[test]
fn a_raised_page_condition_is_paged_once_and_then_stays_quiet() {
    let first = observed(&Carry::default(), vec![wedged()]);
    let pages = named(&first, PAGE);
    assert_eq!(pages.len(), 1, "{:?}", asked(&first));
    assert_eq!(asked(&first)[0], "request incident.alarms.page");
    assert_eq!(
        (pages[0].key.as_str(), pages[0].deadline_ms),
        (
            "incident.alarms:page:page:Probe/p:Wedged",
            STORE_DEADLINE_MS
        )
    );
    let send = sent(pages[0]);
    assert_eq!(
        (send.reference.as_str(), send.kind.as_str()),
        ("page:Probe/p:Wedged", ap::PAGE)
    );
    assert_eq!(send.message.mailbox, "concierge");
    assert_eq!(first.carry.pages.len(), 1);
    assert_eq!(first.carry.pages[0].sent, (NOW / 1000) as i64);
    let again = observed_at(&first.carry, vec![wedged()], NOW + 60_000);
    assert!(named(&again, PAGE).is_empty(), "{:?}", asked(&again));
    assert_eq!(again.carry.pages, first.carry.pages);
}

#[test_id(t7w6mbs)]
#[test]
fn a_condition_not_declared_page_on_raise_pages_nothing_and_the_section_is_still_published() {
    let d = observed(
        &Carry::default(),
        vec![section("Probe", "p", "Deep", "2026-01-01T00:00:00Z")],
    );
    assert_eq!(asked(&d), ["request store.call"]);
    assert!(d.carry.pages.is_empty());
}

#[test_id(tub10bf)]
#[test]
fn a_lifecycle_below_its_goodput_floor_sends_the_operator_no_question() {
    let d = observed(&Carry::default(), vec![below_floor()]);
    assert_eq!(asked(&d), ["request store.call"], "only the section is published");
    let both = observed(&Carry::default(), vec![below_floor(), wedged()]);
    assert_eq!(
        asked(&both),
        ["request incident.alarms.page", "request store.call"],
        "control: a page-on-raise condition in the same snapshot is still paged"
    );
}

#[test_id(tv64ldd)]
#[test]
fn a_lost_page_is_not_asked_again() {
    let first = observed(&Carry::default(), vec![wedged()]);
    let page = named(&first, PAGE)[0];
    let lost = answer(
        &page.name,
        &page.input,
        Outcome::TimedOut {
            lost_at_restart: true,
        },
    );
    assert!(answered(&first.carry, &lost).effects.is_empty());
}

#[test_id(tl3d01q)]
#[test]
fn an_attempt_that_reached_no_one_is_published_as_an_undelivered_alarm() {
    let first = observed(&Carry::default(), vec![]);
    let reading = ap::AttemptReading {
        undelivered: vec![ap::Undelivered {
            reference: "page:Probe/p:Wedged".into(),
            kind: ap::PAGE.into(),
            at: NOW / 1000 - 60,
        }],
        attempts: 2,
        failed: 2,
        ..ap::AttemptReading::default()
    };
    let facts = facts(vec![]);
    let d = turn_at(&first.carry, &reading_of(&reading), Ok(&facts), NOW + 1000);
    assert_eq!(
        asked(&d),
        ["request store.call"],
        "the status changed"
    );
    let status = &published(request_of(&d.effects[0])).body["status"];
    assert_eq!(status["conditions"][0]["status"], "True");
    assert_eq!(status["undelivered"][0]["reference"], "page:Probe/p:Wedged");
    assert_eq!(status["failed_24h"]["value"], 2.0);
    assert_ne!(d.carry.status, first.carry.status);
}

#[test_id(t4d4z7u)]
#[test]
fn a_failed_publish_is_asked_again_a_minute_on_and_any_other_answer_or_event_changes_nothing() {
    let c = held();
    for outcome in [
        Outcome::Failed("rev moved".into()),
        Outcome::TimedOut {
            lost_at_restart: false,
        },
    ] {
        let d = answered(&c, &answer(PUBLISH, "", outcome));
        let failed = Carry { failures: 1, ..c.clone() };
        assert_eq!(
            (d.effects, d.carry, d.next_wake_ms),
            (vec![], failed, decider::retry_at_ms(1, NOW))
        );
    }
    for (name, outcome) in [
        (PUBLISH, Outcome::Succeeded("published".into())),
        (PAGE, Outcome::Failed("x".into())),
        (ATTEMPT, Outcome::Succeeded("recorded".into())),
        (PUBLISH, Outcome::Shadowed),
        ("zzz", Outcome::Succeeded(String::new())),
    ] {
        let d = answered(&c, &answer(name, "", outcome));
        assert_eq!(
            (d.effects, d.carry, d.next_wake_ms),
            (vec![], c.clone(), None)
        );
    }
    let heard = Event::Heard {
        tag: "unit.ran".into(),
        body: String::new(),
    };
    let d = answered(&c, &heard);
    assert_eq!((d.effects, d.carry, d.next_wake_ms), (vec![], c, None));
}

#[test_id(t8w5kkc)]
#[test]
fn a_failed_observe_is_looked_at_again_a_minute_on_and_an_unreadable_snapshot_arms_nothing() {
    let empty = facts(vec![]);
    let garbled = Facts {
        reads: [(SECTIONS.to_string(), "not json".to_string())].into(),
        ..Facts::default()
    };
    let reading = reading_of(&ap::AttemptReading::default());
    for (event, facts) in [
        (
            answer(OBSERVE, "", Outcome::Failed("down".into())),
            Ok(&empty),
        ),
        (reading.clone(), Err("the store did not answer")),
        (reading.clone(), Ok(&garbled)),
        (reading, Ok(&Facts::default())),
    ] {
        let d = turn_at(&held(), &event, facts, NOW);
        let observe_failed = matches!(
            &event,
            Event::Answered { outcome, .. } if outcome.failed()
        );
        let failures = u32::from(observe_failed);
        assert_eq!(
            (d.effects, d.carry, d.next_wake_ms),
            (
                vec![],
                Carry { failures, ..held() },
                decider::retry_at_ms(failures, NOW)
            ),
            "{event:?}"
        );
    }
}

#[test_id(tb3ue5w)]
#[test]
fn a_decider_built_from_its_cadence_declares_the_section_snapshot_and_keeps_that_gap(
) {
    let config = Decide::configure(&Values::of([(CADENCE_KEY, "45")])).unwrap();
    assert_eq!(config, Config { cadence_ms: 45_000 });
    assert_eq!(Decide::min_gap_ms(&config), 45_000);
    assert!(Decide::configure(&Values::of([(CADENCE_KEY, "0")])).is_err());
    assert_eq!(
        Decide::default().declares(),
        [Ask::read(
            SECTIONS,
            vec![Arg::text("section"), Arg::text("snapshot")]
        )]
    );
    let d = Decide::default().decide(&Input {
        event: &answer(OBSERVE, "", Outcome::Failed("down".into())),
        now_ms: NOW,
        facts: Ok(&Facts::default()),
        delivered: &[],
        carried: &Carry::default(),
        config: &config,
    });
    assert_eq!(d.next_wake_ms, decider::retry_at_ms(1, NOW));
}
