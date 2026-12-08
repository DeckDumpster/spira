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
use watchtower::pressure_topic::{
    record_path, run_pass, Lines, Pressure, CPU_LINE_KEY, IO_LINE_KEY, TOPIC,
};

const LINES: Lines = Lines {
    cpu: 20.0,
    io: 30.0,
};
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
    let mut options = Options::new(
        broker.socket(),
        Arc::new(VirtualClock::new(0)),
        Box::new(SeededRng::new(1)),
    );
    options.connect_deadline = FAILSAFE;
    Pressure::new(Publisher::with("watchtower", options).unwrap(), run).flush_within(FAILSAFE)
}

fn held(broker: &Broker) -> Vec<serde_json::Value> {
    broker
        .retained(TOPIC)
        .iter()
        .map(|(_, p)| serde_json::from_str(p).unwrap())
        .collect()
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
    let first =
        serde_json::json!({"cpu": 1.0, "io": 45.5, "cpu_over": false, "io_over": true, "at": 100});
    assert_eq!(held(&broker), std::slice::from_ref(&first));

    assert_eq!(
        run_pass(Ok(&p), d.path(), &cfg, 200),
        None,
        "no crossing is no line"
    );
    assert_eq!(
        held(&broker),
        [first],
        "a second publish would carry at=200"
    );
    assert!(record_path(d.path()).is_file());
    assert_eq!(
        std::fs::read_dir(d.path().join("conditions"))
            .unwrap()
            .count(),
        1,
        "one file, overwritten"
    );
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
    assert!(
        said.contains(&("spira-resident".to_string(), "true".to_string())),
        "{said:?}"
    );
}

#[test_id(th6fnig)]
#[test]
fn a_new_process_connecting_republishes_the_recorded_band() {
    let (mut broker, d) = (Broker::up(), TempDir::new("psi"));
    psi(d.path(), "1.00", "45.50");
    pressure(&broker, d.path())
        .pass(d.path(), &LINES, 100)
        .unwrap();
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
    assert!(
        !e.contains("did not answer within the deadline"),
        "a refused socket fails at once: {e}"
    );
    assert!(
        !record_path(d.path()).exists(),
        "an unpublished crossing is not recorded as published"
    );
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
    assert_eq!(
        held(&broker),
        [
            serde_json::json!({"cpu": 25.0, "io": 0.0, "cpu_over": true, "io_over": false, "at": 100})
        ]
    );
}

#[test_id(t3365zq)]
#[test]
fn a_psi_file_without_the_line_its_resource_is_judged_on_is_refused_naming_it() {
    let (broker, d) = (Broker::up(), TempDir::new("psi"));
    let p = pressure(&broker, d.path());
    for (resource, line, other) in [("cpu", "some", "full"), ("io", "full", "some")] {
        psi(d.path(), "1.00", "1.00");
        std::fs::write(
            d.path().join(resource),
            format!("{other} avg300=1.00 total=0\n"),
        )
        .unwrap();
        let e = p.pass(d.path(), &LINES, 100).unwrap_err();
        assert!(
            e.ends_with(&format!("{resource} has no {line} avg300")),
            "{e}"
        );
    }
}

fn unit(root: &Path, name: &str, file: &str, avg10: &str, avg60: &str) {
    let dir = root.join("app.slice").join(name);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join(file), format!("some avg10={avg10} avg60={avg60} avg300=0.00 total=0\nfull avg10=0.00 avg60=0.00 avg300=0.00 total=0\n")).unwrap();
}

fn consumers(broker: &Broker) -> Vec<serde_json::Value> {
    held(broker)[0]["consumers"]
        .as_array()
        .cloned()
        .unwrap_or_default()
}

#[test_id(tm2fa94)]
#[test]
fn an_io_crossing_names_the_units_by_their_own_io_pressure_and_the_item_they_work() {
    let (broker, d, cg) = (Broker::up(), TempDir::new("psi"), TempDir::new("cg"));
    psi(d.path(), "1.00", "45.50");
    unit(
        cg.path(),
        "sccache-dav.service",
        "io.pressure",
        "2.00",
        "2.88",
    );
    unit(
        cg.path(),
        "spira-run-gate.worker-1-sp_2d8qwadn.service",
        "io.pressure",
        "23.07",
        "27.96",
    );
    unit(
        cg.path(),
        "spira-sccache-server.service",
        "io.pressure",
        "13.97",
        "16.18",
    );
    unit(
        cg.path(),
        "spira-run-gate.worker-1-sp_2d8qwadn.service",
        "cpu.pressure",
        "99.00",
        "99.00",
    );
    let p = pressure(&broker, d.path()).units_in(cg.path().to_path_buf());
    p.pass(d.path(), &LINES, 100).unwrap();
    let got = consumers(&broker);
    let units: Vec<_> = got.iter().map(|c| c["unit"].as_str().unwrap()).collect();
    assert_eq!(
        units,
        [
            "spira-run-gate.worker-1-sp_2d8qwadn.service",
            "spira-sccache-server.service",
            "sccache-dav.service"
        ]
    );
    assert_eq!(
        (got[0]["avg10"].as_f64(), got[0]["avg60"].as_f64()),
        (Some(23.07), Some(27.96))
    );
    assert_eq!(got[0]["item"], "sp-8qwadn");
    assert!(got[1].get("item").is_none());
}

#[test_id(tg8any5)]
#[test]
fn a_cpu_only_crossing_ranks_the_units_by_cpu_pressure() {
    let (broker, d, cg) = (Broker::up(), TempDir::new("psi"), TempDir::new("cg"));
    psi(d.path(), "25.00", "0.00");
    unit(cg.path(), "a.service", "io.pressure", "50.00", "50.00");
    unit(cg.path(), "a.service", "cpu.pressure", "1.00", "2.00");
    unit(cg.path(), "b.service", "io.pressure", "0.00", "0.00");
    unit(cg.path(), "b.service", "cpu.pressure", "3.00", "9.00");
    pressure(&broker, d.path())
        .units_in(cg.path().to_path_buf())
        .pass(d.path(), &LINES, 100)
        .unwrap();
    let units: Vec<_> = consumers(&broker)
        .iter()
        .map(|c| c["unit"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(units, ["b.service", "a.service"]);
}

#[test_id(t7nux2k)]
#[test]
fn seven_units_give_five_entries_and_an_unreadable_one_is_left_out_and_counted() {
    let (broker, d, cg) = (Broker::up(), TempDir::new("psi"), TempDir::new("cg"));
    psi(d.path(), "1.00", "45.50");
    for n in 0..7 {
        unit(
            cg.path(),
            &format!("u{n}.service"),
            "io.pressure",
            "1.00",
            &format!("{n}.00"),
        );
    }
    std::fs::write(
        cg.path().join("app.slice/u6.service/io.pressure"),
        "garbage\n",
    )
    .unwrap();
    pressure(&broker, d.path())
        .units_in(cg.path().to_path_buf())
        .pass(d.path(), &LINES, 100)
        .unwrap();
    let units: Vec<_> = consumers(&broker)
        .iter()
        .map(|c| c["unit"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(
        units,
        [
            "u5.service",
            "u4.service",
            "u3.service",
            "u2.service",
            "u1.service"
        ]
    );
    assert_eq!(held(&broker)[0]["unread"], 1);
}

#[test_id(tot06y1)]
#[test]
fn a_fall_back_under_the_line_carries_the_consumers_too() {
    let (broker, d, cg) = (Broker::up(), TempDir::new("psi"), TempDir::new("cg"));
    unit(cg.path(), "a.service", "io.pressure", "1.00", "2.00");
    let p = pressure(&broker, d.path()).units_in(cg.path().to_path_buf());
    psi(d.path(), "1.00", "45.50");
    p.pass(d.path(), &LINES, 100).unwrap();
    psi(d.path(), "1.00", "1.00");
    p.pass(d.path(), &LINES, 200).unwrap();
    assert_eq!(held(&broker)[0]["io_over"], false);
    assert_eq!(consumers(&broker).len(), 1);
}

#[test_id(tii5ond)]
#[test]
fn the_user_manager_cgroup_is_found_under_a_configured_cgroup_root() {
    let d = TempDir::new("self");
    let own = d.path().join("cgroup");
    std::fs::write(
        &own,
        "0::/user.slice/user-7.slice/user@7.service/app.slice/x.service\n",
    )
    .unwrap();
    let root = Path::new("cgroot");
    assert_eq!(
        watchtower::pressure_topic::manager_cgroup(&own, root),
        Some(root.join("user.slice/user-7.slice/user@7.service"))
    );
    std::fs::write(&own, "0::/system.slice/x.service\n").unwrap();
    assert_eq!(watchtower::pressure_topic::manager_cgroup(&own, root), None);
}

#[test_id(tto7w43)]
#[test]
fn a_rise_in_cpu_while_io_stays_over_names_cpu_and_an_io_fall_while_cpu_stays_over_names_io() {
    let (broker, d, cg) = (Broker::up(), TempDir::new("psi"), TempDir::new("cg"));
    unit(cg.path(), "a.service", "io.pressure", "1.00", "9.00");
    unit(cg.path(), "a.service", "cpu.pressure", "1.00", "2.00");
    unit(cg.path(), "b.service", "io.pressure", "1.00", "1.00");
    unit(cg.path(), "b.service", "cpu.pressure", "1.00", "8.00");
    let p = pressure(&broker, d.path()).units_in(cg.path().to_path_buf());
    let first = |c: &[serde_json::Value]| c[0]["unit"].as_str().unwrap().to_string();
    psi(d.path(), "1.00", "45.50");
    p.pass(d.path(), &LINES, 100).unwrap();
    assert_eq!(first(&consumers(&broker)), "a.service");
    psi(d.path(), "25.00", "45.50");
    p.pass(d.path(), &LINES, 200).unwrap();
    assert_eq!(
        first(&consumers(&broker)),
        "b.service",
        "cpu crossed, so cpu.pressure ranks"
    );
    psi(d.path(), "25.00", "1.00");
    p.pass(d.path(), &LINES, 300).unwrap();
    assert_eq!(
        first(&consumers(&broker)),
        "a.service",
        "io fell, so io.pressure ranks"
    );
}
