// covers: testenv/src/cap.rs
//! An over-cap kill as one chatter report on `watch/testenv-cap/event`, against a real broker.
#[macro_use]
extern crate spira_test_id;
#[path = "../../inbox-rules/tests/support/announced.rs"]
#[allow(dead_code)]
mod support;

use serde_json::Value;
use support::sink;
use testenv::cap::{report, Breach, Proc};
use testkit::broker::{Broker, Subscriber};

const LINE: &str = "testenv over-cap killed: pid 7 tier=suite wall=100s cap=50s cmd=testenv run";

fn breach() -> Breach {
    let proc = Proc { pid: 7, start_ticks: 1, argv: vec!["testenv".into(), "run".into()], age_secs: 100, ledgered: false };
    Breach { proc, tier: "suite", cap: 50 }
}

#[test_id(t2mcpo5)]
#[test]
fn an_over_cap_kill_is_one_unretained_report() {
    let (mut broker, control) = (Broker::up(), testkit::TempDir::new("testenv-cap-topic-control"));
    let inbox = sink(&control, &broker, "testenv-cap");
    broker.stop();
    report(&inbox, &breach());
    let written = std::fs::read_to_string(&inbox.inbox).unwrap();
    assert!(written.ends_with(&format!("Z {LINE}\n")), "{written}");
    broker.restart();

    let d = testkit::TempDir::new("testenv-cap-topic");
    let inbox = sink(&d, &broker, "testenv-cap");
    let mut live = Subscriber::to_v5(broker.socket(), &["watch/#"]);

    report(&inbox, &breach());

    let got = live.recv();
    assert_eq!((got.topic.as_str(), got.retain), ("watch/testenv-cap/event", false));
    assert!(got.user_properties.iter().any(|(_, v)| v == "testenv-cap"), "{:?}", got.user_properties);
    let value: Value = serde_json::from_slice(&got.payload).unwrap();
    assert_eq!((value["level"].as_str(), value["text"].as_str()), (Some("P2"), Some(LINE)));
    assert!(value["at"].as_u64().is_some_and(|at| at > 0), "{value}");
    assert_eq!(broker.retained("watch/#"), vec![]);
}
