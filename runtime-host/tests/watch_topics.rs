//! The watch rows' carried conditions on a real broker: what a new process says of them, by
//! what the broker already holds.
#[macro_use]
extern crate spira_test_id;

use std::sync::Arc;
use std::time::Duration;

use ports::{SeededRng, VirtualClock};
use runtime_host::watch_topics::WatchTopics;
use serde_json::{json, Value};
use spira_pub::{Options, Publisher};
use testkit::broker::{retain, Broker, Subscriber};

const FAILSAFE: Duration = Duration::from_secs(30);

const ROWS: [&str; 18] = [
    "watch/brain-dirty",
    "watch/wake-audit",
    "watch/writer-grants",
    "watch/skuld-drafts",
    "watch/asks",
    "watch/design-asks",
    "watch/publish-backlog",
    "watch/cr-cadence",
    "watch/submission-provision",
    "watch/asks-verify",
    "watch/off-box",
    "watch/ci-spill",
    "watch/store-unit",
    "watch/intake-gh",
    "watch/intake-filings",
    "watch/persona-ops",
    "mail/concierge",
    "mail/steward",
];

fn topics(socket: &std::path::Path) -> WatchTopics {
    let mut options = Options::new(
        socket,
        Arc::new(VirtualClock::new(0)),
        Box::new(SeededRng::new(1)),
    );
    options.connect_deadline = FAILSAFE;
    WatchTopics::new(Publisher::with("watch-topics-test", options).unwrap())
}

fn carried(prefix: &str, value: &Value) -> String {
    json!({"prefix": prefix, "published": {"all": value}}).to_string()
}

fn condition(prefix: &str) -> Value {
    json!({"since": 1, "at": 2, "line": format!("{prefix} holds")})
}

/// Subscribes to everything under both prefixes, past what the broker already holds.
fn watching(broker: &Broker) -> Subscriber {
    let mut sub = Subscriber::to(broker.socket(), &["watch/#", "mail/#"]);
    retain(
        broker.socket(),
        &[("watch/aaa-before/all".into(), "1".into())],
    );
    while sub.recv().topic != "watch/aaa-before/all" {}
    sub
}

/// The topics said since `sub` was opened, up to a marker said through `said`.
fn said_until_marker(sub: &mut Subscriber, topics: &WatchTopics) -> Vec<(String, String)> {
    topics.track(&carried("watch/zzz-after", &json!({"marker": true})));
    let mut seen = Vec::new();
    loop {
        let got = sub.recv();
        if got.topic == "watch/zzz-after/all" {
            return seen;
        }
        seen.push((got.topic, String::from_utf8(got.payload).unwrap()));
    }
}

#[test_id(tkx6g2q)]
#[test]
fn a_new_process_does_not_say_a_carried_condition_the_broker_already_holds() {
    let broker = Broker::up();
    let held: Vec<(String, String)> = ROWS
        .iter()
        .map(|p| (format!("{p}/all"), condition(p).to_string()))
        .collect();
    retain(broker.socket(), &held);
    let mut sub = watching(&broker);
    let fresh = topics(broker.socket());
    for prefix in ROWS {
        fresh.track(&carried(prefix, &condition(prefix)));
    }
    assert_eq!(said_until_marker(&mut sub, &fresh), Vec::new());
}

#[test_id(tkx6g3r)]
#[test]
fn a_new_process_says_a_carried_condition_the_broker_holds_differently_or_not_at_all() {
    let broker = Broker::up();
    let (differs, absent) = ("watch/asks", "watch/off-box");
    retain(
        broker.socket(),
        &[(format!("{differs}/all"), condition("stale").to_string())],
    );
    let mut sub = watching(&broker);
    let fresh = topics(broker.socket());
    for prefix in [differs, absent] {
        fresh.track(&carried(prefix, &condition(prefix)));
    }
    let mut said = said_until_marker(&mut sub, &fresh);
    said.sort();
    assert_eq!(
        said,
        vec![
            (format!("{differs}/all"), condition(differs).to_string()),
            (format!("{absent}/all"), condition(absent).to_string()),
        ]
    );
}

#[test_id(tkx6g4s)]
#[test]
fn a_carried_condition_is_said_once_the_broker_that_was_down_at_start_comes_up() {
    let mut broker = Broker::up();
    broker.stop();
    let fresh = topics(broker.socket());
    let prefix = "watch/wake-audit";
    fresh.track(&carried(prefix, &condition(prefix)));
    broker.restart();
    let mut sub = Subscriber::to(broker.socket(), &["watch/#"]);
    let want = (
        "watch/wake-audit/all".to_string(),
        condition(prefix).to_string(),
    );
    let got = loop {
        let got = sub.recv();
        if got.topic == want.0 {
            break (got.topic, String::from_utf8(got.payload).unwrap());
        }
    };
    assert_eq!(got, want);
}

#[test_id(tkx6g5t)]
#[test]
fn a_condition_skipped_as_held_is_said_again_to_a_broker_that_lost_its_store() {
    let mut broker = Broker::up();
    let prefix = "watch/wake-audit";
    retain(
        broker.socket(),
        &[(format!("{prefix}/all"), condition(prefix).to_string())],
    );
    let fresh = topics(broker.socket());
    fresh.track(&carried(prefix, &condition(prefix)));
    fresh.track(&carried("watch/marker", &json!(1)));
    fresh.flush(FAILSAFE).unwrap();
    broker.restart();
    let mut sub = Subscriber::to(broker.socket(), &["watch/#"]);
    let got = loop {
        let got = sub.recv();
        if got.topic == format!("{prefix}/all") {
            break String::from_utf8(got.payload).unwrap();
        }
    };
    assert_eq!(got, condition(prefix).to_string());
}
