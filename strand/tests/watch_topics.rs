// covers: strand/src/check.rs
//! A strand escalation as one chatter report on `watch/strand/event`, against a real broker.
#[macro_use]
extern crate spira_test_id;
#[path = "../../inbox-rules/tests/support/announced.rs"]
#[allow(dead_code)]
mod support;

use serde_json::Value;
use strand::check::{check_into, Classified};
use strand::config::Config;
use strand::model::{Disposition, PartRow, Row};
use support::sink;
use testkit::broker::{Broker, Subscriber};

fn escalate(d: &testkit::TempDir, inbox: &inbox_rules::Sink) -> i32 {
    let cfg = Config { run: Some(d.path().to_path_buf()), strand_grace: 0, ..Config::test_fixture() };
    let row = Row::new("unrostered", "sp-x", Disposition::Escalate, "no persona".into(), "roster it".into());
    let rows = vec![PartRow { part: strand::unrostered::PART.into(), row }];
    let door = Err("no store in this test".to_string());
    check_into(&cfg, &door, &Ok(inbox.clone()), Classified { rows, watching: Vec::new(), live: Vec::new() }, false)
}

const LINE: &str = "[strand] Spira: sp-x is stranded (unrostered): no persona — roster it";

#[test_id(txcdh0d)]
#[test]
fn an_escalation_is_one_unretained_report() {
    let (mut broker, control) = (Broker::up(), testkit::TempDir::new("strand-topic-control"));
    let inbox = sink(&control, &broker, "strand");
    broker.stop();
    assert_eq!(escalate(&control, &inbox), 0, "a stopped broker costs the check nothing");
    let written = std::fs::read_to_string(&inbox.inbox).unwrap();
    assert!(written.ends_with(&format!("Z {LINE}\n")), "{written}");
    broker.restart();

    let d = testkit::TempDir::new("strand-topic");
    let inbox = sink(&d, &broker, "strand");
    let mut live = Subscriber::to_v5(broker.socket(), &["watch/#"]);

    assert_eq!(escalate(&d, &inbox), 0);

    let got = live.recv();
    assert_eq!((got.topic.as_str(), got.retain), ("watch/strand/event", false));
    assert!(got.user_properties.iter().any(|(_, v)| v == "strand"), "{:?}", got.user_properties);
    let value: Value = serde_json::from_slice(&got.payload).unwrap();
    assert_eq!((value["level"].as_str(), value["text"].as_str()), (Some("P2"), Some(LINE)));
    assert!(value["at"].as_u64().is_some_and(|at| at > 0), "{value}");
    assert_eq!(broker.retained("watch/#"), vec![]);
}
