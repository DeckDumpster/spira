// covers: watchtower/src/pressure_topic.rs
//! A watchtower pass over a fixture `/proc/pressure`, against a real broker.
#[macro_use]
extern crate spira_test_id;

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use runtime::ports::{SeededRng, VirtualClock};
use spira_pub::{Options, Publisher};
use testkit::broker::{Broker, Subscriber};
use testkit::TempDir;
use watchtower::pressure_topic::{record_path, run_pass, Lines, Pressure, CPU_LINE_KEY, IO_LINE_KEY, TOPIC};

const LINES: Lines = Lines { cpu: 20.0, io: 30.0 };
/// A publish ends on the CONNACK or PUBACK it waits for; this only stops a broken broker hanging it.
const FAILSAFE: Duration = Duration::from_secs(30);

/// cpu is read from its `some` line and the kernel reports its `full` as zero; io from `full`.
fn psi(dir: &Path, cpu_some: &str, io_full: &str) {
    for (resource, some, full) in [("cpu", cpu_some, "0.00"), ("io", "0.00", io_full)] {
        let text = format!("some avg10=0.00 avg60=0.00 avg300={some} total=0\nfull avg10=0.00 avg60=0.00 avg300={full} total=0\n");
        std::fs::write(dir.join(resource), text).unwrap();
    }
}

fn pressure(broker: &Broker, run: &Path) -> Pressure {
    let mut options = Options::new(broker.socket(), Arc::new(VirtualClock::new(0)), Box::new(SeededRng::new(1)));
    options.connect_deadline = FAILSAFE;
    Pressure::new(Publisher::with("watchtower", options).unwrap(), run).flush_within(FAILSAFE)
}

fn held(broker: &Broker) -> Vec<serde_json::Value> {
    broker.retained(TOPIC).iter().map(|(_, p)| serde_json::from_str(p).unwrap()).collect()
}

#[test_id(t18kdg5)]
#[test]
fn a_pass_over_the_line_publishes_and_an_identical_pass_publishes_nothing() {
    let (broker, d) = (Broker::up(), TempDir::new("psi"));
    psi(d.path(), "1.00", "45.50");
    let p = pressure(&broker, d.path());
    let cfg = |key: &str| match key {
        CPU_LINE_KEY => Ok("20".to_string()),
        IO_LINE_KEY => Ok("45".to_string()),
        other => Err(format!("{other} is not declared")),
    };
    let said = run_pass(Ok(&p), d.path(), &cfg, 100);
    assert_eq!(said.as_deref(), Some("watchtower: pressure topic — published host/pressure (cpu 1 over=false, io 45.5 over=true)"));
    let first = serde_json::json!({"cpu": 1.0, "io": 45.5, "cpu_over": false, "io_over": true, "at": 100});
    assert_eq!(held(&broker), std::slice::from_ref(&first));

    assert_eq!(run_pass(Ok(&p), d.path(), &cfg, 200), None, "no crossing is no line");
    assert_eq!(held(&broker), [first], "a second publish would carry at=200");
    assert!(record_path(d.path()).is_file());
    assert_eq!(std::fs::read_dir(d.path().join("conditions")).unwrap().count(), 1, "one file, overwritten");
}

/// The store's record of who is resident is all a subscriber has to hear of this one going.
#[test_id(tukgij3)]
#[test]
fn the_pressure_publisher_says_it_is_resident() {
    let (broker, d) = (Broker::up(), TempDir::new("psi"));
    psi(d.path(), "1.00", "45.50");
    let mut watching = Subscriber::to_v5(broker.socket(), &[TOPIC]);
    let p = pressure(&broker, d.path());
    p.pass(d.path(), &LINES, 100).unwrap();
    let said = watching.recv().user_properties;
    assert!(said.contains(&("spira-resident".to_string(), "true".to_string())), "{said:?}");
}

#[test_id(th6fnig)]
#[test]
fn a_new_process_connecting_republishes_the_recorded_band() {
    let (mut broker, d) = (Broker::up(), TempDir::new("psi"));
    psi(d.path(), "1.00", "45.50");
    pressure(&broker, d.path()).pass(d.path(), &LINES, 100).unwrap();
    broker.restart();
    assert!(held(&broker).is_empty(), "the broker keeps nothing");
    let mut watching = Subscriber::to_v5(broker.socket(), &[TOPIC]);
    let next = pressure(&broker, d.path());
    next.reconnect_recorded();
    next.pass(d.path(), &LINES, 200).unwrap();
    // The broker holds what the connect queued once a subscriber has it.
    watching.recv();
    assert_eq!(held(&broker)[0]["at"], 100);
}

#[test_id(t560w97)]
#[test]
fn with_the_broker_stopped_a_pass_returns_and_a_later_pass_publishes_the_crossing() {
    let (mut broker, d) = (Broker::up(), TempDir::new("psi"));
    psi(d.path(), "25.00", "0.00");
    broker.stop();
    let p = pressure(&broker, d.path());
    let e = p.pass(d.path(), &LINES, 100).unwrap_err();
    assert!(e.contains(TOPIC), "{e}");
    assert!(!e.contains("did not answer within the deadline"), "a refused socket fails at once: {e}");
    assert!(!record_path(d.path()).exists(), "an unpublished crossing is not recorded as published");
    broker.restart();
    p.pass(d.path(), &LINES, 200).unwrap();
    assert_eq!(held(&broker)[0]["at"], 200);
}

#[test_id(twzrhl2)]
#[test]
fn cpu_some_pressure_over_its_line_is_published_though_cpu_full_is_zero() {
    let (broker, d) = (Broker::up(), TempDir::new("psi"));
    psi(d.path(), "25.00", "0.00");
    let p = pressure(&broker, d.path());
    let cfg = |key: &str| match key {
        CPU_LINE_KEY => Ok("20".to_string()),
        IO_LINE_KEY => Ok("30".to_string()),
        other => Err(format!("{other} is not declared")),
    };
    run_pass(Ok(&p), d.path(), &cfg, 100);
    assert_eq!(held(&broker), [serde_json::json!({"cpu": 25.0, "io": 0.0, "cpu_over": true, "io_over": false, "at": 100})]);
}

#[test_id(t3365zq)]
#[test]
fn a_psi_file_without_the_line_its_resource_is_judged_on_is_refused_naming_it() {
    let (broker, d) = (Broker::up(), TempDir::new("psi"));
    let p = pressure(&broker, d.path());
    for (resource, line, other) in [("cpu", "some", "full"), ("io", "full", "some")] {
        psi(d.path(), "1.00", "1.00");
        std::fs::write(d.path().join(resource), format!("{other} avg300=1.00 total=0\n")).unwrap();
        let e = p.pass(d.path(), &LINES, 100).unwrap_err();
        assert!(e.ends_with(&format!("{resource} has no {line} avg300")), "{e}");
    }
}
