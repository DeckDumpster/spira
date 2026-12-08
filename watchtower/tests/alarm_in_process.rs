// covers: watchtower/src/incident.rs
//! A held alarm is raised and cleared inside the calling process, against a real broker.
//! The only test in its binary: it points this process's config at its fixture before the first
//! config read.
#[macro_use]
extern crate spira_test_id;

use testkit::broker::Broker;
use testkit::TempDir;
use watchtower::incident::{alarm_outcome, clear, AlarmOutcome, Finding};

const REFERENCE: &str = "incident:x";
const TOPIC: &str = "alarm/incident:x";
const FIRST: u64 = 1_800_000_000;

#[test_id(tgxg1lv)]
#[test]
fn a_held_condition_starts_no_program_is_noted_once_and_still_clears() {
    let (broker, d) = (Broker::up(), TempDir::new("alarm-in-process"));
    let env = spira_config::process::fixture_metrics_env(
        &d,
        "",
        &[
            ("SPIRA_BROKER_SOCKET", broker.socket().to_str().unwrap()),
            ("SPIRA_RUN", d.path().to_str().unwrap()),
        ],
    );
    let release = spira_config::process::fixture_release(&d, true);
    let mut vars: Vec<(&str, Option<&str>)> =
        env.iter().map(|(k, v)| (*k, Some(v.as_str()))).collect();
    let marker = d.join("started");
    let script = d.join("incident.sh");
    testkit::write_exe(
        &script,
        &format!("#!/bin/sh\necho started >> {}\n", marker.display()),
    );
    vars.extend([
        ("SPIRA_RELEASE", release.to_str()),
        ("SPIRA_DB", None),
        ("SPIRA_INCIDENT_SH", script.to_str()),
    ]);
    let _env = testkit::env(&vars);
    let state = d.join("incident-alarms.tsv");
    let f = Finding::new("", "spira", "HELD: x", "body").reference(REFERENCE);

    let outcomes: Vec<AlarmOutcome> = (0..10)
        .map(|i| spira_config::vtime::with_now_for_test(FIRST + i * 60, || alarm_outcome(&f)))
        .collect();

    let starts = |marker: &std::path::Path| {
        std::fs::read_to_string(marker)
            .unwrap_or_default()
            .lines()
            .count()
    };
    assert_eq!(starts(&marker), 0, "a held condition starts no program");
    assert_eq!(outcomes[0], AlarmOutcome::Noted);
    assert!(
        outcomes[1..].iter().all(|o| *o == AlarmOutcome::Deduped),
        "{outcomes:?}"
    );
    assert_eq!(
        std::fs::read_to_string(&state).unwrap(),
        format!("{REFERENCE}\t{FIRST}\t{FIRST}\tHELD: x\n")
    );
    let retained = broker.retained("alarm/#");
    assert_eq!(
        retained.iter().map(|(t, _)| t.as_str()).collect::<Vec<_>>(),
        [TOPIC],
        "{retained:?}"
    );

    assert_eq!(clear(REFERENCE), Ok(()));

    assert_eq!(broker.retained("alarm/#"), vec![]);
    assert_eq!(std::fs::read_to_string(&state).unwrap(), "");
    assert_eq!(starts(&marker), 0, "a clear starts no program");
}
