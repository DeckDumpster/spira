//! `World::task_reads_undeclared` against a spira-lc double on a socket and the real task table.

use std::os::unix::net::UnixListener;
use std::sync::{Arc, Mutex};

use runtime::RuntimeError;
use spira_runtime::watchers::wake_audit::Undeclared;
use spira_runtime::world::World;

fn world_told(answer: &'static str) -> (testkit::TempDir, World, Arc<Mutex<Vec<String>>>) {
    let dir = testkit::TempDir::new("world-task-reads");
    let path = dir.path().join("lc.sock");
    let listener = UnixListener::bind(&path).unwrap();
    let sent = Arc::new(Mutex::new(vec![]));
    let log = sent.clone();
    std::thread::spawn(move || {
        runtime::socket::answer(&listener, &|argv| {
            log.lock().unwrap().push(argv.join(" "));
            Ok::<_, RuntimeError>(answer.to_string())
        })
    });
    (
        dir,
        World {
            lc_socket: path,
            ..World::default()
        },
        sent,
    )
}

#[test_id(tk4vw8r)]
#[test]
fn a_prefix_read_outside_its_rows_declared_reads_is_named_and_a_declared_or_unrowed_one_is_not() {
    let (_dir, world, sent) = world_told(
        r#"{"claim-count":["lifecycle/","asks/"],"overrides":["mends/"],"store-watch":["x/"],"wake-audit":["task-reads/"]}"#,
    );
    let found: Vec<Undeclared> =
        serde_json::from_str(&world.task_reads_undeclared().unwrap()).unwrap();
    let said: Vec<(&str, &str)> = found
        .iter()
        .map(|u| (u.task.as_str(), u.prefix.as_str()))
        .collect();
    assert_eq!(said, [("claim-count", "asks/"), ("overrides", "mends/")]);
    assert_eq!(*sent.lock().unwrap(), ["task-reads"]);
}

#[test_id(t0zhm6s)]
#[test]
fn an_unparsable_answer_is_an_error_and_not_nothing_undeclared() {
    let (_dir, world, _) = world_told("not json");
    assert!(world.task_reads_undeclared().is_err());
}

#[test_id(tlkw4ud)]
#[test]
fn a_prefix_a_row_declares_as_a_look_is_not_reported() {
    use spira_runtime::tasks::{self, Reads, Task};
    let (_dir, world, _) = world_told("{}");
    let base = *tasks::all().next().unwrap();
    let row = Task {
        reads: Reads::Looks {
            wakes: &["lifecycle/"],
            looks: &["events/"],
        },
        ..base
    };
    let read = [(
        row.name.to_string(),
        vec!["events/".to_string(), "lifecycle/".to_string()],
    )]
    .into_iter()
    .collect();
    let found: Vec<Undeclared> =
        serde_json::from_str(&world.undeclared_in(&read, [row].iter()).unwrap()).unwrap();
    assert!(found.is_empty(), "{found:?}");
    let plain = Task {
        reads: Reads::Only(&["lifecycle/"]),
        ..base
    };
    let found: Vec<Undeclared> =
        serde_json::from_str(&world.undeclared_in(&read, [plain].iter()).unwrap()).unwrap();
    assert_eq!(found.len(), 1, "without the look, events/ is reported");
}

#[test_id(tfswn2p)]
#[test]
fn the_live_reads_of_sift_watch_transitions_and_readiness_dependents_are_all_declared() {
    let (_dir, world, _) = world_told("{}");
    let strs = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    let read = [
        ("hel.reap_terminal".to_string(), strs(&["deliveries/"])),
        (
            "readiness-dependents".to_string(),
            strs(&["planning/", "readiness/"]),
        ),
        (
            "sift".to_string(),
            strs(&[
                "deliveries/",
                "lifecycle/",
                "locks/lifecycle/",
                "planning/",
                "readiness/",
            ]),
        ),
        (
            "watch.transitions".to_string(),
            strs(&[
                "batches/",
                "batches/deckdumpster/",
                "batches/spira/",
                "deliveries/",
                "planning/",
            ]),
        ),
    ]
    .into_iter()
    .collect();
    let found: Vec<Undeclared> = serde_json::from_str(
        &world
            .undeclared_in(&read, spira_runtime::tasks::all())
            .unwrap(),
    )
    .unwrap();
    assert!(found.is_empty(), "{found:?}");
}

#[test_id(tj9wbrg)]
#[test]
fn the_live_reads_of_batcher_forge_are_all_declared() {
    let (_dir, world, _) = world_told("{}");
    let strs = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    let read = [(
        "batcher.forge".to_string(),
        strs(&["batches/", "lifecycle/", "planning/", "readiness/"]),
    )]
    .into_iter()
    .collect();
    let found: Vec<Undeclared> = serde_json::from_str(
        &world
            .undeclared_in(&read, spira_runtime::tasks::all())
            .unwrap(),
    )
    .unwrap();
    assert!(found.is_empty(), "{found:?}");
}

#[test_id(t1kaue6)]
#[test]
fn the_live_reads_of_the_rows_that_file_incidents_are_all_declared() {
    let (_dir, world, _) = world_told("{}");
    let five: Vec<String> = [
        "incidents/",
        "lifecycle/",
        "locks/lifecycle/",
        "planning/",
        "readiness/",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    let read = [
        "incident.file",
        "watch.refusals",
        "watch.sop_lint",
        "watch.throughput",
    ]
    .iter()
    .map(|t| (t.to_string(), five.clone()))
    .collect();
    let found: Vec<Undeclared> = serde_json::from_str(
        &world
            .undeclared_in(&read, spira_runtime::tasks::all())
            .unwrap(),
    )
    .unwrap();
    assert!(found.is_empty(), "{found:?}");
}

#[test_id(tg13x57)]
#[test]
fn the_live_reads_of_asks_are_all_declared() {
    let (_dir, world, _) = world_told("{}");
    let read = [(
        "asks".to_string(),
        ["planning/", "lifecycle/", "readiness/"]
            .iter()
            .map(|s| s.to_string())
            .collect(),
    )]
    .into_iter()
    .collect();
    let found: Vec<Undeclared> = serde_json::from_str(
        &world
            .undeclared_in(&read, spira_runtime::tasks::all())
            .unwrap(),
    )
    .unwrap();
    assert!(found.is_empty(), "{found:?}");
}

#[test_id(tvw5knn)]
#[test]
fn the_live_reads_of_sentinel_pass_are_all_declared() {
    let (_dir, world, _) = world_told("{}");
    let read = [(
        "sentinel-pass".to_string(),
        [
            "facts/sp-l7w209/",
            "lifecycle/",
            "locks/lifecycle/",
            "planning/",
            "readiness/",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect(),
    )]
    .into_iter()
    .collect();
    let found: Vec<Undeclared> = serde_json::from_str(
        &world
            .undeclared_in(&read, spira_runtime::tasks::all())
            .unwrap(),
    )
    .unwrap();
    assert!(found.is_empty(), "{found:?}");
}

#[test_id(tlbcvqg)]
#[test]
fn asks_wakes_on_planning_and_lifecycle_only_and_readiness_is_a_look() {
    let row = spira_runtime::tasks::all()
        .into_iter()
        .find(|t| t.name == "asks")
        .unwrap();
    assert_eq!(row.reads.prefixes(), ["planning/", "lifecycle/"]);
    assert_eq!(row.reads.looks(), ["readiness/"]);
}

#[test_id(tyc7y03)]
#[test]
fn the_live_reads_of_cockpit_tier_60s_gh_closeout_and_skuld_drafts_are_all_declared() {
    let (_dir, world, _) = world_told("{}");
    let strs = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    let read = [
        (
            "cockpit-tier-60s".to_string(),
            strs(&[
                "deliveries/",
                "lifecycle/",
                "readiness/",
                "batches/",
                "planning/",
                "asks/",
                "edges/",
                "stays/",
                "telemetry/sections/",
                "locks/lifecycle/",
            ]),
        ),
        (
            "intake.gh_closeout".to_string(),
            strs(&[
                "deliveries/",
                "gh-closeout/",
                "lifecycle/",
                "locks/lifecycle/",
                "readiness/",
            ]),
        ),
        (
            "skuld-drafts".to_string(),
            strs(&["lifecycle/", "locks/lifecycle/", "planning/"]),
        ),
    ]
    .into_iter()
    .collect();
    let found: Vec<Undeclared> = serde_json::from_str(
        &world
            .undeclared_in(&read, spira_runtime::tasks::all())
            .unwrap(),
    )
    .unwrap();
    assert!(found.is_empty(), "{found:?}");
}

#[test_id(tm6fldu)]
#[test]
fn the_reconciler_hold_sweep_read_of_history_is_declared() {
    let (_dir, world, _) = world_told("{}");
    let strs = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    let read = [(
        "reconciler".to_string(),
        strs(&["lifecycle/", "locks/lifecycle/", "history/"]),
    )]
    .into_iter()
    .collect();
    let found: Vec<Undeclared> = serde_json::from_str(
        &world
            .undeclared_in(&read, spira_runtime::tasks::all())
            .unwrap(),
    )
    .unwrap();
    assert!(found.is_empty(), "{found:?}");
}

#[test_id(tz85u0y)]
#[test]
fn the_duties_planning_read_and_the_asks_moot_lifecycle_read_are_declared_in_the_real_table() {
    let (_dir, world, _) = world_told("{}");
    let read = [
        ("duties".to_string(), vec!["planning/".to_string()]),
        ("asks.moot".to_string(), vec!["lifecycle/".to_string()]),
    ]
    .into_iter()
    .collect();
    let found: Vec<Undeclared> = serde_json::from_str(
        &world
            .undeclared_in(&read, spira_runtime::tasks::all())
            .unwrap(),
    )
    .unwrap();
    assert!(found.is_empty(), "{found:?}");
}

#[test_id(taj9b8p)]
#[test]
fn the_duties_and_asks_moot_rows_wake_on_the_prefixes_they_decide_from_and_not_on_their_looks() {
    let wakes = |name: &str| {
        spira_runtime::tasks::all()
            .find(|t| t.name == name)
            .unwrap()
            .reads
            .prefixes()
    };
    assert_eq!(wakes("duties"), ["lifecycle/", "duties/", "batches/"]);
    assert_eq!(wakes("asks.moot"), ["planning/"]);
}

#[test_id(tafyx8k)]
#[test]
fn the_live_reads_of_landing_are_all_declared() {
    let (_dir, world, _) = world_told("{}");
    let read = [(
        "landing".to_string(),
        [
            "deliveries/",
            "lifecycle/",
            "locks/lifecycle/",
            "planning/",
            "readiness/",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect(),
    )]
    .into_iter()
    .collect();
    let found: Vec<Undeclared> = serde_json::from_str(
        &world
            .undeclared_in(&read, spira_runtime::tasks::all())
            .unwrap(),
    )
    .unwrap();
    assert!(found.is_empty(), "{found:?}");
}

#[test_id(t4yhrj5)]
#[test]
fn landing_wakes_on_lifecycle_and_planning_only() {
    let row = spira_runtime::tasks::all()
        .find(|t| t.name == "landing")
        .unwrap();
    assert_eq!(row.reads.prefixes(), ["lifecycle/", "planning/"]);
    assert_eq!(
        row.reads.looks(),
        ["deliveries/", "readiness/", "locks/lifecycle/"]
    );
}

#[test_id(tund9no)]
#[test]
fn the_live_reads_of_suspension_reminders_and_hold_sweep_are_all_declared() {
    let (_dir, world, _) = world_told("{}");
    let strs = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    let read = [
        ("hold-sweep".to_string(), strs(&["history/"])),
        (
            "suspension-reminders".to_string(),
            strs(&[
                "deliveries/",
                "lifecycle/",
                "locks/lifecycle/",
                "readiness/",
            ]),
        ),
    ]
    .into_iter()
    .collect();
    let found: Vec<Undeclared> = serde_json::from_str(
        &world
            .undeclared_in(&read, spira_runtime::tasks::all())
            .unwrap(),
    )
    .unwrap();
    assert!(found.is_empty(), "{found:?}");
}

#[test_id(tn71ei9)]
#[test]
fn suspension_reminders_and_hold_sweep_wake_on_what_they_did_before_and_look_at_the_rest() {
    let row = |name: &str| {
        spira_runtime::tasks::all()
            .find(|t| t.name == name)
            .unwrap()
            .reads
    };
    let reminders = row("suspension-reminders");
    assert_eq!(reminders.prefixes(), ["lifecycle/"]);
    assert_eq!(
        reminders.looks(),
        ["deliveries/", "readiness/", "locks/lifecycle/"]
    );
    let sweep = row("hold-sweep");
    assert_eq!(sweep.prefixes(), ["lifecycle/", "readiness/", "planning/"]);
    assert_eq!(
        sweep.looks(),
        ["locks/lifecycle/", "history/", "deliveries/", "asks/"]
    );
}

#[test_id(tki6924)]
#[test]
fn the_live_reads_of_reconciler_are_all_declared() {
    let (_dir, world, _) = world_told("{}");
    let read = [(
        "reconciler".to_string(),
        [
            "lifecycle/",
            "readiness/",
            "batches/",
            "planning/",
            "gates/",
            "deliveries/",
            "locks/lifecycle/",
            "history/",
            "facts/sp-qsgnea/",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect(),
    )]
    .into_iter()
    .collect();
    let found: Vec<Undeclared> = serde_json::from_str(
        &world
            .undeclared_in(&read, spira_runtime::tasks::all())
            .unwrap(),
    )
    .unwrap();
    assert!(found.is_empty(), "{found:?}");
}

#[test_id(tgnj6n1)]
#[test]
fn the_live_reads_of_steward_change_are_all_declared() {
    let (_dir, world, _) = world_told("{}");
    let read = [(
        "steward-change".to_string(),
        [
            "facts/sp-9pww3k/",
            "lifecycle/",
            "locks/lifecycle/",
            "planning/",
            "readiness/",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect(),
    )]
    .into_iter()
    .collect();
    let found: Vec<Undeclared> = serde_json::from_str(
        &world
            .undeclared_in(&read, spira_runtime::tasks::all())
            .unwrap(),
    )
    .unwrap();
    assert!(found.is_empty(), "{found:?}");
}
