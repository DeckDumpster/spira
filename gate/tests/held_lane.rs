// covers: gate/src/real.rs
//! The gate's red-on-the-base filing of the home repository, through the port the engine files with.

use std::path::PathBuf;

use gate::ports::World;
use spira_config::runes::{partitions, taking};
use testkit::held_lane::HeldLane;

#[macro_use]
extern crate spira_test_id;

#[test_id(tf91n5k)]
#[test]
fn a_base_red_files_one_item_skuld_takes() {
    let mut lane = HeldLane::serving("held-gate");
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

    gate::real::Real::new(home.clone())
        .file_base_red("spira", "t::x::t0aaaaa", "spira's base is red", "output")
        .unwrap();

    let beads: Vec<serde_json::Value> = serde_json::from_str(&lane.beads()).unwrap();
    assert_eq!(beads.len(), 1, "{beads:?}");
    let labels = lane.labels(beads[0]["id"].as_str().unwrap());
    let rostered = partitions(&home, None, "", "").unwrap();
    assert_eq!(taking(&labels, &rostered, ""), ["skuld"], "{labels:?}");
    assert!(
        !labels.iter().any(|l| l.starts_with("delivers:")),
        "{labels:?}"
    );
}
