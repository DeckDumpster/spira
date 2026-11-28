// covers: strand/src/check.rs
//! A strand escalation as one chatter report on `watch/strand/event`, against a real broker.
#[macro_use]
extern crate spira_test_id;

use serde_json::Value;
use spira_pub::report::{Bus, Reporter};
use strand::check::{check_into, Classified};
use strand::config::Config;
use strand::model::{Disposition, PartRow, Row};
use testkit::broker::{Broker, Subscriber};

fn on(broker: &Broker) -> Reporter {
    Reporter { bus: Bus::At(broker.socket().to_path_buf()), name: "strand".into() }
}

fn escalate(d: &testkit::TempDir, writer: &Reporter) -> i32 {
    let cfg = Config { run: Some(d.path().to_path_buf()), strand_grace: 0, ..Config::test_fixture() };
    let row = Row::new("unrostered", "sp-x", Disposition::Escalate, "no persona".into(), "roster it".into());
    let rows = vec![PartRow { part: strand::unrostered::PART.into(), row }];
    let door = Err("no store in this test".to_string());
    check_into(&cfg, &door, writer, Classified { rows, watching: Vec::new(), live: Vec::new() }, false)
}

const LINE: &str = "[strand] Spira: sp-x is stranded (unrostered): no persona — roster it";

#[test_id(txcdh0d)]
#[test]
fn an_escalation_is_one_unretained_report() {
    let (mut broker, control) = (Broker::up(), testkit::TempDir::new("strand-topic-control"));
    broker.stop();
    assert_eq!(escalate(&control, &on(&broker)), 0, "a stopped broker costs the check nothing");
    broker.restart();

    let d = testkit::TempDir::new("strand-topic");
    let writer = on(&broker);
    let mut live = Subscriber::to_v5(broker.socket(), &["watch/#"]);

    assert_eq!(escalate(&d, &writer), 0);

    let got = live.recv();
    assert_eq!((got.topic.as_str(), got.retain), ("watch/strand/event", false));
    assert!(got.user_properties.iter().any(|(_, v)| v == "strand"), "{:?}", got.user_properties);
    let value: Value = serde_json::from_slice(&got.payload).unwrap();
    assert_eq!((value["level"].as_str(), value["text"].as_str()), (Some("P2"), Some(LINE)));
    assert!(value["at"].as_u64().is_some_and(|at| at > 0), "{value}");
    assert_eq!(broker.retained("watch/#"), vec![]);
}

#[test_id(tcqzrxs)]
#[test]
fn an_escalation_the_broker_did_not_take_is_reported_by_a_later_pass_once() {
    let (mut broker, d) = (Broker::up(), testkit::TempDir::new("strand-topic-owed"));
    broker.stop();
    assert_eq!(escalate(&d, &on(&broker)), 0);
    broker.restart();
    let mut live = Subscriber::to_v5(broker.socket(), &["watch/#"]);

    assert_eq!(escalate(&d, &on(&broker)), 0);
    assert_eq!(live.recv().topic, "watch/strand/event");

    assert_eq!(escalate(&d, &on(&broker)), 0);
    on(&broker).report("the end", 1).unwrap();
    assert!(String::from_utf8_lossy(&live.recv().payload).contains("the end"), "a delivered escalation is not said again");
}
