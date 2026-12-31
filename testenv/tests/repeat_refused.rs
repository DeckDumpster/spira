//! testenv's repeat-refused filing, through the `incident.sh` it runs.

use std::path::PathBuf;

use spira_config::runes::{bucket_match, rune_predicate, split_csv};
use spira_test_id::test_id;
use testkit::held_lane::HeldLane;

#[test_id(tmxryhn)]
#[test]
fn a_repeat_refused_item_is_one_open_item_a_rostered_persona_takes() {
    let mut lane = HeldLane::serving("held-repeat");
    lane.store.redeclare("SPIRA_SKULD_LABEL", "draft-x");
    let dir = lane.store.dir();
    let incident = dir.join("incident.sh");
    testkit::write_exe(
        &incident,
        &format!(
            "#!/bin/sh\nexec {} \"$@\"\n",
            testkit::bin_exe("incident").display()
        ),
    );
    let env = lane.env();
    let home = PathBuf::from(&env.iter().find(|(k, _)| *k == "SPIRA_HOME").unwrap().1);
    let env: Vec<(&str, Option<&str>)> = env.iter().map(|(k, v)| (*k, Some(v.as_str()))).collect();
    let _env = testkit::env(&env);

    let file =
        || testenv::run::file_repeat_refused(&incident, "draft-x", "spira", "spira/sp-x", "body");
    file();
    file();

    let beads: Vec<serde_json::Value> = serde_json::from_str(&lane.beads()).unwrap();
    assert_eq!(beads.len(), 1, "{beads:?}");
    let labels = lane.labels(beads[0]["id"].as_str().unwrap());
    let labels: Vec<&str> = labels.iter().map(String::as_str).collect();
    let claimers: Vec<String> = spira_config::process::cfg("SPIRA_RUNES")
        .unwrap()
        .split_whitespace()
        .filter(|rune| {
            let p = rune_predicate(&home, rune).unwrap();
            let inc = split_csv(&p.labels);
            !inc.is_empty() && bucket_match(&labels, &inc, &split_csv(&p.exclude_labels), &[], rune)
        })
        .map(str::to_string)
        .collect();
    assert_eq!(claimers, ["skuld"], "{labels:?}");
    assert!(
        !labels.iter().any(|l| l.starts_with("delivers:")),
        "{labels:?}"
    );
}
