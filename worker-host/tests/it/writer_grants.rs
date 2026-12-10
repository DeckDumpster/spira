// The writer-grants engine path: its row, composed from its directory's declaration, asks the
// running host program whether an activation is under way when the store's verdict carries an error.

use std::sync::Arc;

use deciders::writer_grants as wg;

use crate::{hour_of, other_task_ran_after, PROGRAM};

/// Pinned away from the shipped default, so a reader that ignores the key is seen.
const INTERVAL_S: &str = "7";
const UNREADABLE: &str =
    r#"{"checked_at":5,"writer":false,"missing":[],"error":"cannot list grants"}"#;

struct Verdict;

impl runtime::facts::FactSource for Verdict {
    fn fetch(&self, _: &str, _: &[decider::Ask]) -> Result<decider::Facts, String> {
        Ok(decider::Facts {
            reads: [(wg::VERDICT.to_string(), UNREADABLE.to_string())].into(),
            ..decider::Facts::default()
        })
    }
}

fn hour(up: bool, activating: bool) -> Vec<(String, Result<String, String>)> {
    let root = testkit::TempDir::new("host-writer-grants");
    let run = root.path().join("run");
    let state = run.join("release");
    std::fs::create_dir_all(&state).unwrap();
    let _held = activating
        .then(|| release::waiting::begin(&state, "abc", &[]).expect("the record is taken"));
    hour_of(
        wg::NAME,
        up,
        &run,
        &[(wg::INTERVAL_KEY, INTERVAL_S)],
        Arc::new(Verdict),
        Box::new(|_| None),
    )
}

fn answers(said: &[(String, Result<String, String>)], name: &str) -> Vec<Result<String, String>> {
    said.iter()
        .filter(|(n, _)| n == name)
        .map(|(_, r)| r.clone())
        .collect()
}

#[test_id(tp3lxu3)]
#[test]
fn the_running_program_says_an_activation_is_under_way_and_the_unreadable_list_holds_nothing() {
    let said = hour(true, true);
    let observed = answers(&said, wg::OBSERVE);
    assert!(!observed.is_empty(), "{said:#?}");
    assert!(
        observed.iter().all(|r| r == &Ok("true".to_string())),
        "{observed:?}"
    );
    assert!(answers(&said, "watch.publish").is_empty(), "{said:#?}");
}

#[test_id(t217uwi)]
#[test]
fn the_running_program_says_none_is_and_the_unreadable_list_is_held_as_a_condition() {
    let said = hour(true, false);
    let observed = answers(&said, wg::OBSERVE);
    assert!(
        observed.iter().all(|r| r == &Ok("false".to_string())),
        "{said:#?}"
    );
    assert!(!answers(&said, "watch.publish").is_empty(), "{said:#?}");
}

#[test_id(t68rfwk)]
#[test]
fn with_the_program_not_running_the_probe_fails_naming_it_nothing_is_held_and_another_row_runs() {
    let said = hour(false, false);
    let probe = said
        .iter()
        .position(|(n, _)| n == wg::OBSERVE)
        .expect("the probe was asked");
    let why = said[probe].1.as_ref().unwrap_err();
    assert!(why.contains(PROGRAM), "{why}");
    assert!(answers(&said, "watch.publish").is_empty(), "{said:#?}");
    assert!(other_task_ran_after(&said, probe), "{said:#?}");
}
