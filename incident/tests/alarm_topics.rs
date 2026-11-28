// covers: incident/src/alarm.rs
//! An incident alarm's standing condition as one retained value on `alarm/<reference>`, against a
//! real broker.
#[macro_use]
extern crate spira_test_id;
#[path = "../../inbox-rules/tests/support/announced.rs"]
mod support;

use incident::alarm::{clear, note};
use serde_json::Value;
use support::{announced, sink};
use testkit::broker::Broker;

const REFERENCE: &str = "incident:dolt/drop";
const TOPIC: &str = "alarm/incident:dolt-drop";

fn alarms(broker: &Broker) -> Vec<(String, Value)> {
    broker.retained("alarm/#").into_iter().map(|(t, v)| (t, serde_json::from_str(&v).unwrap())).collect()
}

#[test_id(tgi8vhq)]
#[test]
fn a_standing_alarm_is_one_retained_value_until_it_is_cleared() {
    let (mut broker, d) = (Broker::up(), testkit::TempDir::new("incident-alarm-topic"));
    let inbox = sink(&d, &broker, "incident");
    let state = d.join("incident-alarms.tsv");

    broker.stop();
    assert_eq!(note(&inbox, &d.join("control.tsv"), REFERENCE, "DOLT DROP"), Ok(true), "a stopped broker costs the alarm nothing");
    let control = std::fs::read_to_string(&inbox.inbox).unwrap();
    assert!(control.ends_with("Z ALARM DOLT DROP [incident:dolt/drop]\n"), "{control}");
    std::fs::remove_file(&inbox.inbox).unwrap();
    broker.restart();
    assert_eq!(note(&inbox, &d.join("control.tsv"), REFERENCE, "DOLT DROP"), Ok(false));
    assert_eq!(alarms(&broker).len(), 1, "a broker that missed the alarm is told by the next call");
    assert!(!inbox.inbox.exists(), "and the inbox is not told twice");
    broker.restart();

    assert_eq!(note(&inbox, &state, REFERENCE, "DOLT DROP 3/min"), Ok(true));
    let first = alarms(&broker);
    let [(topic, value)] = first.as_slice() else { panic!("one alarm: {first:?}") };
    assert_eq!((topic.as_str(), value["text"].as_str()), (TOPIC, Some("DOLT DROP 3/min")));
    assert!(value["since"].as_i64().is_some_and(|s| s > 0) && value["at"] == value["since"], "{value}");
    assert!(announced(&broker, &inbox).ends_with("Z ALARM DOLT DROP 3/min [incident:dolt/drop]"));

    assert_eq!(note(&inbox, &state, REFERENCE, "DOLT DROP 9/min"), Ok(false));
    assert_eq!(alarms(&broker), first, "the same condition is the same value");

    assert_eq!(clear(&inbox, &state, REFERENCE), Ok(()));
    assert_eq!(alarms(&broker), vec![]);
    assert_eq!(std::fs::read_to_string(&state).unwrap(), "", "the state entry is dropped");
    assert_eq!(note(&inbox, &state, REFERENCE, "DOLT DROP"), Ok(true), "a condition that returns is noted at once");
}

#[test_id(t6gbidb)]
#[test]
fn a_clear_the_broker_never_took_keeps_the_entry_for_another_try() {
    let (mut broker, d) = (Broker::up(), testkit::TempDir::new("incident-alarm-clear"));
    let inbox = sink(&d, &broker, "incident");
    let state = d.join("incident-alarms.tsv");
    note(&inbox, &state, REFERENCE, "DOLT DROP").unwrap();
    broker.stop();

    assert!(clear(&inbox, &state, REFERENCE).is_err());

    assert!(std::fs::read_to_string(&state).unwrap().starts_with("incident:dolt/drop\t"));
}

#[test_id(tkhjnms)]
#[test]
fn the_command_line_clears_the_alarm_a_detector_names() {
    let (broker, d) = (Broker::up(), testkit::TempDir::new("incident-alarm-cli"));
    let state = d.join("incident-alarms.tsv");
    note(&sink(&d, &broker, "incident"), &state, REFERENCE, "DOLT DROP").unwrap();
    let env = spira_config::process::fixture_metrics_env(&d, "", &[("SPIRA_BROKER_SOCKET", broker.socket().to_str().unwrap()), ("SPIRA_RUN", d.path().to_str().unwrap())]);
    std::fs::create_dir_all(d.join("release/bin")).unwrap();
    let run = |args: &[&str]| std::process::Command::new(testkit::bin_exe("incident")).args(args).env_clear().envs(env.clone()).env("SPIRA_RELEASE", d.join("release")).env("HOME", d.path()).output().unwrap();

    let usage = run(&["alarm", "--clear"]);
    assert_eq!(usage.status.code(), Some(2));
    assert_eq!(alarms(&broker).len(), 1);

    let cleared = run(&["alarm", "--clear", REFERENCE]);

    assert!(cleared.status.success(), "{}", String::from_utf8_lossy(&cleared.stderr));
    assert_eq!(alarms(&broker), vec![]);
    assert_eq!(std::fs::read_to_string(&state).unwrap(), "");
}
