//! Its own binary: the process resolves its config once, and this one declares the cadence keys.

#[macro_use]
extern crate spira_test_id;

use spira_runtime::tasks::b::kit::{built, names, Input};
use spira_runtime::tasks::b::reconcile_content::{
    self as content, Carry, Pass, ReconcileContent, Snapshot,
};

/// Each task's cadence key, and the seconds declared for it: none is the shipped default.
const CADENCES: &[(&str, &str, u64)] = &[
    (
        "lifecycle.section",
        "SPIRA_RUNTIME_LIFECYCLE_SECTION_SECS",
        61,
    ),
    ("content.close", "SPIRA_RUNTIME_CONTENT_CLOSE_SECS", 601),
    ("heimdall.watch", "SPIRA_RUNTIME_HEIMDALL_WATCH_SECS", 121),
    ("mail.answers", "SPIRA_RUNTIME_MAIL_ANSWERS_SECS", 62),
];
const FULL_KEY: &str = "SPIRA_RUNTIME_CONTENT_CLOSE_FULL_SECS";
const FULL_SECS: u64 = 21_601;

#[test_id(tu2djll)]
#[test]
fn each_renamed_task_ticks_at_the_cadence_its_own_key_declares() {
    let mut declared: Vec<(&str, String)> = CADENCES
        .iter()
        .map(|(_, key, secs)| (*key, secs.to_string()))
        .collect();
    declared.push((FULL_KEY, FULL_SECS.to_string()));
    let declared: Vec<(&str, &str)> = declared.iter().map(|(k, v)| (*k, v.as_str())).collect();
    let settings = spira_runtime::tasks::d::acceptance::pinned_settings(&declared)
        .expect("settings that declare each new key");

    for (task, key, secs) in CADENCES {
        let row = spira_runtime::tasks::all()
            .find(|t| t.name == *task)
            .unwrap_or_else(|| panic!("no task {task}"));
        assert_eq!(
            (row.cadence_ms)(&settings),
            secs * 1000,
            "{task} ticks at {key}"
        );
    }

    let cfg = built::<ReconcileContent>(&settings).cfg;
    let carry = Carry {
        through_seq: Some(40),
        ..Carry::default()
    };
    let head = Input::Observed(Snapshot {
        pass: Pass::Head,
        through_seq: Some(40),
        ..Snapshot::default()
    });
    let asked = |now_ms| {
        content::decide(&cfg, &carry, &head, now_ms)
            .expect("a head decides")
            .1
    };
    assert!(
        asked(FULL_SECS * 1000 - 1).is_empty(),
        "no full pass inside {FULL_KEY}"
    );
    let due = asked(FULL_SECS * 1000);
    assert_eq!(
        (names(&due), due[0].input.as_str()),
        (vec![content::OBSERVE], "full")
    );
}
