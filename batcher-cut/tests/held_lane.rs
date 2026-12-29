//! The batcher's incidents of the home repository, filed through the `incident.sh` it runs.

use std::path::PathBuf;

use batcher_cut::io::{self, Land, Repo};
use batcher_cut::seeds::Mistake;
use testkit::held_lane::HeldLane;

#[macro_use]
extern crate spira_test_id;

#[test_id(tgnc8gp)]
#[test]
fn a_local_red_an_unverified_land_and_a_sim_mistake_file_beads_and_hold_no_alarm() {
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
    let mistake = |seed, detail: &str| Mistake {
        scenario: "world-a".into(),
        seed,
        promise: "nothing lands twice".into(),
        detail: detail.into(),
    };
    let first = io::file_sim_mistake(&env, &repo, &[mistake(41, "landed twice at t=3")]).unwrap();
    let again = io::file_sim_mistake(&env, &repo, &[mistake(43, "landed twice at t=9")]).unwrap();
    assert_eq!(first, again);
    assert!(lane.alarms().is_empty(), "{:?}", lane.alarms());
    let beads: Vec<serde_json::Value> = serde_json::from_str(&lane.beads()).unwrap();
    assert_eq!(beads.len(), 3, "{beads:?}");
    let item = lane.store.ok(&["content", "show", &first, "--json"]);
    for said in [
        "seed 41: landed twice at t=3",
        "seed 43: landed twice at t=9",
        "sim run spira/sim/scenarios/world-a.toml --seed 43",
    ] {
        assert!(item.contains(said), "{said}: {item}");
    }
}
