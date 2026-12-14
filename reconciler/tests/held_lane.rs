//! The hold sweep's incident of the home repository, filed by a pass with no host.

use reconciler::hold_sweep::{Filing, FilingKind};
use reconciler::{Config, Seams};
use testkit::held_lane::HeldLane;

#[macro_use]
extern crate spira_test_id;

#[test_id(tmiwonr)]
#[test]
fn the_hold_sweeps_harness_defect_incident_is_held_as_an_alarm_with_no_bead() {
    let lane = HeldLane::serving("held-reconciler");
    let env = lane.env();
    let env: Vec<(&str, Option<&str>)> = env.iter().map(|(k, v)| (*k, Some(v.as_str()))).collect();
    let _env = testkit::env(&env);
    let cfg = Config::from_process(Seams::bare()).unwrap();

    let filed = cfg.file_bead(&Filing {
        kind: FilingKind::Incident {
            reference: "incident:hold-harness-defect:sp-1",
        },
        title: "a hold the harness cannot resolve",
        body: "evidence",
        repo: "spira",
    });

    assert_eq!(filed, Ok("incident:hold-harness-defect:sp-1".into()));
    let held: Vec<String> = lane.alarms().into_iter().map(|(t, _)| t).collect();
    assert_eq!(held, ["alarm/incident:hold-harness-defect:sp-1"]);
    assert_eq!(lane.beads().trim(), "[]");
}
