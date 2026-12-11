// The requests of sentinel-call that leave the store, asked through the service's own effect
// path: answered by the running host program, and failing by naming it when it is not running
// while a request no program serves still runs.

use deciders::sentinel_call as sc;

use crate::reconcile::{ask, world, World};
use crate::{OTHER_TASK, PROGRAM};

const CLAIMS: &str = r#"{"rev":4,"beads":[]}"#;

fn requests(w: &World) -> Vec<(&'static str, String)> {
    let hold = spira_config::holds::Hold {
        id: "h1".into(),
        placed_by: "t".into(),
        placed_at_ms: 1,
        bead: "b".into(),
        release: spira_config::holds::Release::PressureClear,
    };
    spira_config::holds::place(&w.run, &hold).unwrap();
    vec![
        (
            sc::OBSERVE,
            serde_json::json!({ "claimable": CLAIMS, "recheck": ["builder"] }).to_string(),
        ),
        (
            sc::PREEMPT_LOG,
            serde_json::json!({ "at_ms": 5_000, "rune": "builder", "bead": "sp-one", "express": "sp-two" })
                .to_string(),
        ),
        (
            sc::METRIC,
            serde_json::json!({ "rune": "builder", "result": "started" }).to_string(),
        ),
        (
            sc::HOLD_LIFT,
            serde_json::json!({ "id": "h1", "band": {
                "cpu": 0.1, "io": 0.1, "cpu_over": false, "io_over": false, "at": 5
            }, "at_ms": 5_000 })
            .to_string(),
        ),
    ]
}

#[test_id(tq5wn2h)]
#[test]
fn the_running_program_answers_the_observe_the_preemption_log_the_metric_and_the_hold_lift() {
    let w = world(true);
    for (name, input) in requests(&w) {
        let said = ask(&w, name, &input);
        assert!(
            !said.as_ref().is_err_and(|e| e.contains("not running")),
            "{name}: the program was asked: {said:?}"
        );
    }
    let logged = std::fs::read_to_string(w.run.join("lane-preemptions")).unwrap();
    assert_eq!(logged, "5\tbuilder\tsp-one\tsp-two\n");
    assert!(spira_config::holds::standing(&w.run).unwrap().is_empty());
}

#[test_id(tb9ke4s)]
#[test]
fn with_the_program_not_running_each_request_fails_naming_it_and_a_request_no_program_serves_still_runs(
) {
    let w = world(false);
    for (name, input) in requests(&w) {
        let why = ask(&w, name, &input).unwrap_err();
        assert!(why.contains(PROGRAM), "{name}: {why}");
    }
    assert!(!w.run.join("lane-preemptions").exists());
    assert_eq!(spira_config::holds::standing(&w.run).unwrap().len(), 1);
    let other = format!("{OTHER_TASK}.observe");
    let ran = ask(&w, &other, "");
    assert!(
        !ran.as_ref().is_err_and(|e| e.contains(PROGRAM)),
        "{other}: {ran:?}"
    );
}
