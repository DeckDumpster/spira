//! A process that emits and ends without draining still delivers, and writes no file.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, SystemTime};

use spira_otel::fixture::Collector;
use spira_otel::ops::{self, Op};
use spira_test_id::test_id;

const CHILD: &str = "SPIRA_OTEL_TEST_EMIT_AND_EXIT";

fn op() -> Op {
    Op {
        operation: "gate".into(),
        phase: None,
        subject: "sp-a".into(),
        repo: None,
        start: SystemTime::UNIX_EPOCH,
        duration: Duration::from_millis(5),
        result: "PASS".into(),
        cost: None,
        tests: None,
        place: None,
    }
}

fn jsonl_under(dir: &Path) -> Vec<PathBuf> {
    let mut found = vec![];
    for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let p = e.path();
        if p.is_dir() {
            found.extend(jsonl_under(&p));
        } else if p.extension().is_some_and(|x| x == "jsonl") {
            found.push(p);
        }
    }
    found
}

#[test_id(t8o89du)]
#[test]
fn child_entry() {
    let Ok(endpoint) = std::env::var(CHILD) else {
        return;
    };
    ops::emit(&endpoint, "short", &op());
    std::process::exit(0);
}

#[test_id(tbwbv2v)]
#[test]
fn a_process_that_emits_and_exits_delivers_the_record_and_writes_no_file() {
    let run = testkit::TempDir::new("otel-exit-run");
    let fake = Collector::start();
    let status = Command::new(std::env::current_exe().unwrap())
        .args(["child_entry", "--nocapture"])
        .env(CHILD, fake.addr())
        .env("SPIRA_RUN", run.path())
        .current_dir(run.path())
        .status()
        .unwrap();
    assert!(status.success());
    let events = fake.events();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].service, "short");
    assert_eq!(events[0].body, ops::EVENT);
    assert!(jsonl_under(run.path()).is_empty());
}

#[test_id(t6lyxem)]
#[test]
fn the_file_check_finds_a_planted_file() {
    let run = testkit::TempDir::new("otel-exit-plant");
    std::fs::create_dir_all(run.path().join("otel")).unwrap();
    std::fs::write(run.path().join("otel/svc.logs.2026-01-01.jsonl"), "x").unwrap();
    assert_eq!(jsonl_under(run.path()).len(), 1);
}
