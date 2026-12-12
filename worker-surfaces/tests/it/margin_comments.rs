// The margin-comments engine path: its row, composed from its directory's declaration, hears the
// Margin source and asks the running surfaces program to publish a collection, which marks the
// batch done under the run directory; a program that is not running fails the request by name,
// marks nothing, and another task still runs.

use deciders::margin_comments as mc;
use runtime::EventKind;

use crate::{hour_with, other_task_ran_after, START_MS, WORKER};

const CONFIG: &[(&str, &str)] = &[(mc::SWEEP_KEY, "41")];

fn published() -> Vec<(&'static str, EventKind)> {
    let feed = serde_json::json!({
        "through": 40,
        "changes": [{"kind": "published", "seq": 8, "collection_id": "col"}],
    });
    vec![(
        "margin.changed",
        EventKind::new(mc::MARGIN_CHANGED, &feed.to_string()),
    )]
}

fn hour(running: bool, run: &std::path::Path) -> crate::Said {
    hour_with(
        START_MS,
        mc::NAME,
        running,
        run,
        CONFIG,
        Box::new(|_| None),
        published(),
    )
}

#[test_id(tvqjfsb)]
#[test]
fn a_published_collection_is_answered_by_the_running_program_and_its_batch_is_marked_done() {
    let root = testkit::TempDir::new("margin-up");
    let run = root.path().join("run");
    std::fs::create_dir_all(&run).unwrap();
    let said = hour(true, &run);
    let asked: Vec<_> = said.iter().filter(|(n, _, _)| n == mc::PUBLISH).collect();
    assert_eq!(asked.len(), 1, "{said:#?}");
    assert_eq!(asked[0].2.as_deref(), Ok("not a code review"), "{said:#?}");
    assert_eq!(
        runtime_host::sources::margin_changed::resume_point(&run),
        40
    );
}

#[test_id(tzn8y8v)]
#[test]
fn with_the_program_not_running_the_publish_fails_naming_it_marks_nothing_and_another_task_runs() {
    let root = testkit::TempDir::new("margin-down");
    let run = root.path().join("run");
    std::fs::create_dir_all(&run).unwrap();
    let said = hour(false, &run);
    let at = said
        .iter()
        .position(|(n, _, _)| n == mc::PUBLISH)
        .expect("the publish was asked");
    let why = said[at].2.as_ref().unwrap_err();
    assert!(why.contains(WORKER), "{why}");
    assert_eq!(runtime_host::sources::margin_changed::resume_point(&run), 0);
    assert!(other_task_ran_after(&said, at), "{said:#?}");
}
