// The cr-cadence engine path: its row, composed from its directory's declaration, asks the running
// surfaces program for the review records and the epoch the next review is due, and a program that
// is not running fails the read by name while another task still runs.

use deciders::cr_cadence as cadence;
use runtime::ports::VirtualClock;
use runtime::programs::{Message, Programs, Reply};

use crate::{host, hour_of, hour_with, other_task_ran_after, program_env, WORKER};

/// Pinned away from the shipped default, so a key the row does not read is seen.
const CONFIG: &[(&str, &str)] = &[
    (cadence::INTERVAL_KEY, "17"),
    (cadence::STALE_KEY, "9"),
    ("SPIRA_CR_TZ", "UTC"),
    ("SPIRA_CR_OPEN_HOUR", "6"),
];

fn run_dir(root: &testkit::TempDir) -> std::path::PathBuf {
    let run = root.path().join("run");
    std::fs::create_dir_all(run.join("cr")).unwrap();
    run
}

#[test_id(taiz77f)]
#[test]
fn the_running_program_reads_the_review_records_and_the_epoch_the_next_is_due_and_nothing_is_opened_before_it(
) {
    let root = testkit::TempDir::new("cr-cadence-up");
    let said = hour_of(
        cadence::NAME,
        true,
        &run_dir(&root),
        CONFIG,
        Box::new(|_| None),
    );
    let observed: Vec<_> = said
        .iter()
        .filter(|(n, _, _)| n == cadence::OBSERVE)
        .collect();
    assert!(!observed.is_empty(), "{said:#?}");
    assert!(observed.iter().all(|(_, _, r)| r.is_ok()), "{said:#?}");
    let body = observed[0].2.as_ref().unwrap();
    let snap: cadence::Snapshot = serde_json::from_str(body).expect("the answer is a snapshot");
    assert!(snap.reviews.is_empty() && snap.due_at > 0, "{body}");
    assert!(said.iter().all(|(n, _, _)| n != cadence::OPEN), "{said:#?}");
}

#[test_id(t1qpfd6)]
#[test]
fn a_review_falling_due_within_the_run_is_opened_once() {
    let root = testkit::TempDir::new("cr-cadence-due");
    let said = hour_with(
        1_000_014_900_000,
        cadence::NAME,
        true,
        &run_dir(&root),
        CONFIG,
        Box::new(|spec| (spec.name == cadence::OPEN).then(|| Ok("staged".into()))),
        vec![],
    );
    let opened = said.iter().filter(|(n, _, _)| n == cadence::OPEN).count();
    assert_eq!(opened, 1, "{said:#?}");
}

#[test_id(tbkyk49)]
#[test]
fn a_read_long_past_and_allowed_a_millisecond_is_answered_on_the_clock_the_run_is_on() {
    let root = testkit::TempDir::new("cr-cadence-clock");
    let env = program_env(root.path(), &run_dir(&root), CONFIG);
    let clock = VirtualClock::new(1_000_000_000_000);
    let reply = host(VirtualClock::clone(&clock), env, true).ask(&Message {
        program: WORKER.into(),
        fact: cadence::OBSERVE.into(),
        input: String::new(),
        now_ms: 1_000_000_000_000,
        deadline_ms: 1,
    });
    let Reply::Answered(body) = reply else {
        panic!("the read was not answered: {reply:?}");
    };
    let snap: cadence::Snapshot = serde_json::from_str(&body).expect("the answer is a snapshot");
    assert_eq!(
        snap.due_at, 1_000_015_200,
        "the next 06:00 after the now asked"
    );
}

#[test_id(tik31wz)]
#[test]
fn with_the_program_not_running_the_read_fails_naming_it_nothing_is_opened_and_another_task_runs() {
    let root = testkit::TempDir::new("cr-cadence-down");
    let said = hour_of(
        cadence::NAME,
        false,
        &run_dir(&root),
        CONFIG,
        Box::new(|_| None),
    );
    let read = said
        .iter()
        .position(|(n, _, _)| n == cadence::OBSERVE)
        .expect("the read was asked");
    let why = said[read].2.as_ref().unwrap_err();
    assert!(why.contains(WORKER), "{why}");
    assert!(said.iter().all(|(n, _, _)| n != cadence::OPEN), "{said:#?}");
    assert!(other_task_ran_after(&said, read), "{said:#?}");
}
