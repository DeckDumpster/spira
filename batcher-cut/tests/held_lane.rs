//! The batcher's incidents of the home repository, filed through the `incident.sh` it runs.

use std::path::PathBuf;

use batcher_cut::io::{self, Land, Repo};
use testkit::held_lane::HeldLane;

#[macro_use]
extern crate spira_test_id;

#[test_id(tgnc8gp)]
#[test]
fn a_local_red_and_an_unverified_land_are_held_as_alarms_and_a_green_landing_clears_the_red() {
    let lane = HeldLane::serving("held-batcher");
    let dir = lane.store.dir();
    let bin = dir.join("stub-bin");
    std::fs::create_dir_all(&bin).unwrap();
    testkit::write_exe(
        bin.join("incident.sh"),
        &format!(
            "#!/bin/sh\nexec {} \"$@\"\n",
            testkit::bin_exe("incident").display()
        ),
    );
    let mut env = lane.env();
    for (k, v) in env.iter_mut() {
        if *k == "PATH" {
            *v = format!("{}:{v}", bin.display());
        }
    }
    let env: Vec<(&str, Option<&str>)> = env.iter().map(|(k, v)| (*k, Some(v.as_str()))).collect();
    let _env = testkit::env(&env);
    let run = dir.join("run");
    let env = io::lifecycle_tests_env(&run);
    let repo = Repo {
        name: "spira".into(),
        path: PathBuf::from("repo"),
        base: "local/main".into(),
        forge: PathBuf::from("forge"),
        land: Land::Local,
    };

    io::file_land_unverified_incident(&env, &repo, "abc123", "land refused").unwrap();
    io::file_local_red_incident(
        &env,
        &repo,
        &["t1".into()],
        "round-1",
        "output",
        "unattributed",
    )
    .unwrap();
    assert_eq!(lane.alarms().len(), 2, "{:?}", lane.alarms());
    assert_eq!(lane.beads().trim(), "[]");

    io::close_superseded_reds(&repo, "round-2", "def456");

    let held: Vec<String> = lane.alarms().into_iter().map(|(t, _)| t).collect();
    assert_eq!(held, ["alarm/land-unverified:spira:abc123"]);
}
