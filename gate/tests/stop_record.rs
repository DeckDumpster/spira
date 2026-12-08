//! The record testenv writes when a signal stops a run, read back by the gate. testenv is the
//! subject, so a real supervisor is signalled by a real `kill`.

#[macro_use]
extern crate spira_test_id;
use gate::publish::gate_payload;
use gate::stopped::Stopped;
use gate::telemetry::GateRun;
use std::io::{BufRead, BufReader};
use std::process::{Command, Stdio};

/// The sender is this test's child, so it ran in this test's cgroup.
fn own_unit() -> String {
    let text =
        std::fs::read_to_string(std::path::Path::new(system_paths::PROC).join("self/cgroup"))
            .unwrap();
    let path = text
        .lines()
        .find_map(|l| l.strip_prefix("0::"))
        .expect("a unified cgroup line")
        .trim()
        .trim_end_matches('/');
    path.rsplit('/').next().unwrap().to_string()
}

#[test_id(tml07ax)]
#[test]
fn the_record_testenv_writes_for_a_stop_names_the_sender_in_the_gate_payload() {
    let dir = testkit::TempDir::new("gate-stopped");
    let record = dir.join("record");
    let mut supervisor = Command::new(testkit::bin_exe("testenv"))
        .arg("sandbox-supervise")
        .arg(&record)
        .args(["sh", "-c", "echo ready; exec cat"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let _held_open_until_the_signal_ends_the_child = supervisor.stdin.take().unwrap();
    let mut ready = String::new();
    BufReader::new(supervisor.stdout.take().unwrap())
        .read_line(&mut ready)
        .unwrap();
    assert_eq!(ready.trim(), "ready");
    let mut killer = Command::new("kill")
        .args(["-TERM", &supervisor.id().to_string()])
        .spawn()
        .unwrap();
    supervisor.wait().unwrap();
    killer.wait().unwrap();
    let recorded = std::fs::read_to_string(&record).unwrap();

    let stopped =
        Stopped::parse(recorded.lines().next().unwrap()).expect("testenv's record parses");
    let in_verdict =
        Stopped::parse_verdict(&stopped.verdict_field()).expect("its verdict field parses");
    let killed_by = &gate_payload(&GateRun::default(), Some(&in_verdict))["killed_by"];

    assert_eq!(
        *killed_by,
        serde_json::json!({"sig": 15, "by_pid": killer.id(), "cmd": "kill", "cgroup": own_unit()}),
        "{recorded}"
    );
}
