//! The batcher's incidents of the home repository, filed through the `incident.sh` it runs.

use std::path::{Path, PathBuf};

use batcher_cut::io::{self, Land, Repo};
use batcher_cut::seeds::Mistake;
use spira_config::runes::{bucket_match, rune_predicate, split_csv};
use testkit::held_lane::HeldLane;

#[macro_use]
extern crate spira_test_id;

#[test_id(tgnc8gp)]
#[test]
fn a_local_red_an_unverified_land_and_a_sim_mistake_file_beads_and_hold_no_alarm() {
    let mut lane = HeldLane::serving("held-batcher");
    lane.store.redeclare("SPIRA_SKULD_LABEL", "draft-x");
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
    let home = PathBuf::from(&env.iter().find(|(k, _)| *k == "SPIRA_HOME").unwrap().1);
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

    let unlanded =
        || io::file_land_unverified_incident(&env, &repo, "abc123", "land refused").unwrap();
    let local_red = || {
        io::file_local_red_incident(
            &env,
            &repo,
            &["t1".into()],
            "round-1",
            "output",
            "unattributed",
        )
        .unwrap()
    };
    let deploy = || io::file_deploy_fault_incident(&env, &repo, "abc123").unwrap();
    let orphan = || io::file_orphan_round_incident(&env, &repo, "round-1", "why").unwrap();
    let filings: [&dyn Fn() -> String; 4] = [&unlanded, &local_red, &deploy, &orphan];
    let mut ids = Vec::new();
    for file in filings {
        let id = file();
        assert_eq!(file(), id);
        ids.push(id);
    }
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
    assert_eq!(beads.len(), 5, "{beads:?}");
    let local_red_id = ids[1].clone();
    ids.push(first.clone());
    for id in &ids {
        let labels = lane.labels(id);
        assert_eq!(claimers(&home, &labels), ["skuld"], "{id}: {labels:?}");
        assert!(
            !labels.iter().any(|l| l.starts_with("delivers:")),
            "{labels:?}"
        );
    }
    let item = lane.store.ok(&["content", "show", &first, "--json"]);
    for said in [
        "seed 41: landed twice at t=3",
        "seed 43: landed twice at t=9",
        "sim run spira/sim/scenarios/world-a.toml --seed 43",
    ] {
        assert!(item.contains(said), "{said}: {item}");
    }

    io::close_superseded_reds(&repo, "round-2", "deadbeef");
    // The row moves before the close is answered; the store's close_reason is written after it.
    let row = lane.store.ok(&["show", &local_red_id, "--json"]);
    let row: serde_json::Value = serde_json::from_str(&row).unwrap();
    assert_eq!(row["bead"]["state"], "DROPPED", "{row}");
}

/// The rostered personas whose shipped rune takes an item carrying `labels`.
fn claimers(home: &Path, labels: &[String]) -> Vec<String> {
    let labels: Vec<&str> = labels.iter().map(String::as_str).collect();
    spira_config::process::cfg("SPIRA_RUNES")
        .unwrap()
        .split_whitespace()
        .filter(|rune| {
            let p = rune_predicate(home, rune).unwrap();
            let inc = split_csv(&p.labels);
            !inc.is_empty() && bucket_match(&labels, &inc, &split_csv(&p.exclude_labels), &[], rune)
        })
        .map(str::to_string)
        .collect()
}
