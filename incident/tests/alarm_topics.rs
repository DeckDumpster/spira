// covers: incident/src/alarm.rs
//! An incident alarm's standing condition as one retained value on `alarm/<reference>`, against a
//! real broker.
#[macro_use]
extern crate spira_test_id;

use incident::alarm::{clear, note};
use serde_json::Value;
use spira_pub::report::{Bus, Reporter};
use testkit::broker::Broker;

const REFERENCE: &str = "incident:dolt/drop";
const TOPIC: &str = "alarm/incident:dolt-drop";

fn on(broker: &Broker) -> Reporter {
    Reporter { bus: Bus::At(broker.socket().to_path_buf()), name: "incident".into() }
}

fn alarms(broker: &Broker) -> Vec<(String, Value)> {
    broker.retained("alarm/#").into_iter().map(|(t, v)| (t, serde_json::from_str(&v).unwrap())).collect()
}

#[test_id(tsvw9na)]
#[test]
fn a_standing_alarm_is_one_retained_value_until_it_is_cleared() {
    let (mut broker, d) = (Broker::up(), testkit::TempDir::new("incident-alarm-topic"));
    let writer = on(&broker);
    let state = d.join("incident-alarms.tsv");

    broker.stop();
    assert!(note(&writer, &state, REFERENCE, "DOLT DROP 3/min").is_err(), "a due alarm the broker did not take is not noted");
    assert_eq!(std::fs::read_to_string(&state).ok(), None, "and is not remembered");
    broker.restart();

    assert_eq!(note(&writer, &state, REFERENCE, "DOLT DROP 3/min"), Ok(true), "so the detector's next call raises it");
    let first = alarms(&broker);
    let [(topic, value)] = first.as_slice() else { panic!("one alarm: {first:?}") };
    assert_eq!((topic.as_str(), value["text"].as_str()), (TOPIC, Some("DOLT DROP 3/min")));
    assert!(value["since"].as_i64().is_some_and(|s| s > 0) && value["at"] == value["since"], "{value}");

    assert_eq!(note(&writer, &state, REFERENCE, "DOLT DROP 9/min"), Ok(false));
    assert_eq!(alarms(&broker), first, "the same condition is the same value");

    broker.stop();
    assert_eq!(note(&writer, &state, REFERENCE, "DOLT DROP 9/min"), Ok(false), "an alarm already taken costs a stopped broker nothing");
    broker.restart();
    assert_eq!(note(&writer, &state, REFERENCE, "DOLT DROP 9/min"), Ok(false));
    assert_eq!(alarms(&broker), first, "a broker that lost the alarm is told by the next call");

    assert_eq!(clear(&writer, &state, REFERENCE), Ok(()));
    assert_eq!(alarms(&broker), vec![]);
    assert_eq!(std::fs::read_to_string(&state).unwrap(), "", "the state entry is dropped");
    assert_eq!(note(&writer, &state, REFERENCE, "DOLT DROP"), Ok(true), "a condition that returns is noted at once");
}

#[test_id(t6gbidb)]
#[test]
fn a_clear_the_broker_never_took_keeps_the_entry_for_another_try() {
    let (mut broker, d) = (Broker::up(), testkit::TempDir::new("incident-alarm-clear"));
    let writer = on(&broker);
    let state = d.join("incident-alarms.tsv");
    note(&writer, &state, REFERENCE, "DOLT DROP").unwrap();
    broker.stop();

    assert!(clear(&writer, &state, REFERENCE).is_err());

    assert!(std::fs::read_to_string(&state).unwrap().starts_with("incident:dolt/drop\t"));
}

#[test_id(tkhjnms)]
#[test]
fn the_command_line_clears_the_alarm_a_detector_names() {
    let (broker, d) = (Broker::up(), testkit::TempDir::new("incident-alarm-cli"));
    let state = d.join("incident-alarms.tsv");
    note(&on(&broker), &state, REFERENCE, "DOLT DROP").unwrap();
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
