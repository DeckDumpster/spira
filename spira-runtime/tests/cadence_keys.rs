//! Its own binary: the process resolves its config once, and this one declares the cadence keys.

#[macro_use]
extern crate spira_test_id;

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
#[test_id(tu2djll)]
#[test]
fn each_renamed_task_ticks_at_the_cadence_its_own_key_declares() {
    let declared: Vec<(&str, String)> = CADENCES
        .iter()
        .map(|(_, key, secs)| (*key, secs.to_string()))
        .collect();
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
}
