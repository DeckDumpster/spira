//! The pass's incidents of the home repository, through the port the pass files and closes with.

use std::path::PathBuf;

use landing_pass::model::IncidentFiling;
use landing_pass::ports::Lib;
use landing_pass::real::{RealBeads, RealLib, SeamRunner};
use spira_config::runes::{partitions, taking};
use testkit::held_lane::HeldLane;

#[macro_use]
extern crate spira_test_id;

#[test_id(ty73roz)]
#[test]
fn the_base_red_the_unjudged_incident_and_the_reviewer_removal_file_beads_skuld_takes() {
    let mut lane = HeldLane::serving("held-landing");
    lane.store.redeclare("SPIRA_SKULD_LABEL", "draft-x");
    let env = lane.env();
    let env: Vec<(&str, Option<&str>)> = env.iter().map(|(k, v)| (*k, Some(v.as_str()))).collect();
    let _env = testkit::env(&env);
    let home = PathBuf::from(
        env.iter()
            .find(|(k, _)| *k == "SPIRA_HOME")
            .unwrap()
            .1
            .unwrap(),
    );
    let dir = lane.store.dir().path().to_path_buf();
    let out = landing_pass::report::Reporter::stdout(None);
    let lib = RealLib {
        seam: SeamRunner {
            home: dir.clone(),
            out: &out,
        },
        s: landing_pass::model::Settings {
            home_repo: "spira".into(),
            ..landing_pass::model::Settings::for_run(dir)
        },
        beads: RealBeads {
            home: PathBuf::from("absent"),
            timeout: 5,
            home_repo: "spira".into(),
            fixture: None,
            lc_bin: None,
            client: None,
        },
        bus: spira_pub::report::Bus::Off,
    };

    lib.file_incident(&landing_pass::pass::base_red_filing(
        "spira",
        "basefail:spira:test-x.sh",
        "spira's base is red",
        "output",
    ))
    .unwrap();
    let unjudged = lib
        .file_incident(&IncidentFiling {
            clear: spira_store::incident::Clear::By(incident::clear::GATE_UNJUDGED.into()),
            cause: "gate-unjudged".into(),
            repo: "spira".into(),
            reference: "gate-unjudged:spira:deadline".into(),
            title: "spira's gate cannot judge".into(),
            body: "reasons".into(),
        })
        .unwrap();

    assert!(lane.alarms().is_empty(), "{:?}", lane.alarms());
    let beads: Vec<serde_json::Value> = serde_json::from_str(&lane.beads()).unwrap();
    assert_eq!(beads.len(), 2, "{beads:?}");
    lib.file_reviewer_removal("flaky-subject").unwrap();
    let beads: Vec<serde_json::Value> = serde_json::from_str(&lane.beads()).unwrap();
    assert_eq!(beads.len(), 3, "{beads:?}");
    let rostered = partitions(&home, None, "", "").unwrap();
    for bead in &beads {
        let labels = lane.labels(bead["id"].as_str().unwrap());
        assert_eq!(taking(&labels, &rostered, ""), ["skuld"], "{labels:?}");
        assert!(
            !labels.iter().any(|l| l.starts_with("delivers:")),
            "{labels:?}"
        );
    }

    lib.close_incident(&unjudged, "a verdict landed").unwrap();
    assert!(lane.alarms().is_empty(), "{:?}", lane.alarms());
}
