#[macro_use]
extern crate spira_test_id;

use testkit::{broker, TempDir};

#[test_id(t7862n3)]
#[test]
#[should_panic(expected = "mosquitto exited before it reported ready")]
fn a_broker_that_exits_before_it_is_ready_fails_the_start_naming_its_status() {
    let dir = TempDir::new("mq-bad");
    let conf = dir.join("mosquitto.conf");
    std::fs::write(&conf, "no_such_setting 1\n").unwrap();
    broker::Process::start(&dir, &conf);
}

#[test_id(th3sq6d)]
#[test]
fn a_broker_slower_to_answer_than_the_client_default_is_still_waited_for() {
    let (broker, dir) = (broker::Broker::up(), TempDir::new("mq-slow"));
    let slow = dir.join("s");
    broker::slow_path(broker.socket(), &slow, std::time::Duration::from_secs(6));
    broker::answered(&slow);
}
