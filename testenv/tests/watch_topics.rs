// covers: testenv/src/cap.rs
//! An over-cap kill as one chatter report on `watch/testenv-cap/event`, against a real broker.
#[macro_use]
extern crate spira_test_id;

use serde_json::Value;
use spira_pub::report::{Bus, Reporter};
use testenv::cap::{report, Breach, Proc};
use testkit::broker::{Broker, Subscriber};

const LINE: &str = "testenv over-cap killed: pid 7 tier=suite wall=100s cap=50s cmd=testenv run";

fn breach() -> Breach {
    let proc = Proc { pid: 7, start_ticks: 1, argv: vec!["testenv".into(), "run".into()], age_secs: 100, ledgered: false };
    Breach { proc, tier: "suite", cap: 50 }
}

fn on(broker: &Broker) -> Reporter {
    Reporter { bus: Bus::At(broker.socket().to_path_buf()), name: "testenv-cap".into() }
}

#[test_id(t2mcpo5)]
#[test]
fn an_over_cap_kill_is_one_unretained_report() {
    let mut broker = Broker::up();
    broker.stop();
    report(&on(&broker), &breach());
    broker.restart();

    let writer = on(&broker);
    let mut live = Subscriber::to_v5(broker.socket(), &["watch/#"]);

    report(&writer, &breach());

    let got = live.recv();
    assert_eq!((got.topic.as_str(), got.retain), ("watch/testenv-cap/event", false));
    assert!(got.user_properties.iter().any(|(_, v)| v == "testenv-cap"), "{:?}", got.user_properties);
    let value: Value = serde_json::from_slice(&got.payload).unwrap();
    assert_eq!((value["level"].as_str(), value["text"].as_str()), (Some("P2"), Some(LINE)));
    assert!(value["at"].as_u64().is_some_and(|at| at > 0), "{value}");
    assert_eq!(broker.retained("watch/#"), vec![]);
}
