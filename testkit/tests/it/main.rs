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
