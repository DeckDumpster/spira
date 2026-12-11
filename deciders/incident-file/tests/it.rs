//! `incident.file` through the scheduler's own call path: the task composed from its decider's
//! directory alone, the unfiled rows handed over as a declared fact, the lanes look and the
//! filing pass answered by doubles.

use std::sync::Arc;

use deciders::incident_file as incident;

use super::{names, registered, rig_of, Given};

const DECLARATION: &str = include_str!("../task.toml");
const ROW: &str = include_str!("../row.toml");

fn woken(rows: serde_json::Value, lanes_now: Option<&'static str>) -> (Vec<String>, Vec<String>) {
    let given = Arc::new(Given::of(&[(incident::INCIDENTS, &rows.to_string())]));
    let (declared, reg) = registered::<incident::Decide>(
        DECLARATION,
        ROW,
        &[(incident::BATCH_KEY, "7"), (incident::MAP_KEY, "map-x")],
    );
    assert_eq!(declared.stream.as_deref(), Some("task.incident.file"));
    let (rig, stream, tick) = rig_of(&declared, reg, given);
    let mut rig = rig
        .double(incident::OBSERVE, move |_| {
            let lanes = incident::Lanes([("row-0".to_string(), lanes_now.map(String::from))].into());
            Ok(serde_json::to_string(&lanes).unwrap())
        })
        .double(incident::RUN, |_| {
            Ok(serde_json::to_string(&incident::Passed { line: "filed 1".into(), claimed: 1, failed: 0 }).unwrap())
        });
    rig.tick(&stream, tick).expect("the wake runs");
    rig.advance(0).expect("the turn runs");
    let inputs = rig.requested().iter().map(|r| r.input.clone()).collect();
    (names(&rig), inputs)
}

fn row(state: &str, lanes: Option<&str>) -> serde_json::Value {
    serde_json::json!([{ "key": "row-0", "state": state, "lanes": lanes, "reference": "r", "title": "t", "body": "b" }])
}

#[test_id(tp5y3ge)]
#[test]
fn the_task_registers_from_its_directory_alone_and_a_pending_row_is_filed_with_the_pinned_batch_and_map() {
    let (asked, inputs) = woken(row("pending", None), None);
    assert_eq!(asked, [incident::RUN]);
    let pinned: std::collections::BTreeMap<String, String> = serde_json::from_str(&inputs[0]).unwrap();
    assert_eq!((pinned[incident::BATCH_KEY].as_str(), pinned[incident::MAP_KEY].as_str()), ("7", "map-x"));
}

#[test_id(tq9v1hk)]
#[test]
fn a_refused_row_is_looked_at_for_the_lanes_its_repository_admits_now_and_filed_only_when_they_differ() {
    let (asked, inputs) = woken(row("refused", Some("then")), Some("now"));
    assert_eq!(asked, [incident::OBSERVE, incident::RUN]);
    let look: incident::Look = serde_json::from_str(&inputs[0]).unwrap();
    assert_eq!(look.rows.len(), 1);
    assert_eq!(woken(row("refused", Some("then")), Some("then")).0, [incident::OBSERVE]);
}

#[test_id(tx6a8ud)]
#[test]
fn no_unfiled_row_asks_for_nothing() {
    assert!(woken(serde_json::json!([]), None).0.is_empty());
}
