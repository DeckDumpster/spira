//! `World::flow_snapshot` brings the exporter up to the lifecycle log by asking spira-lc only for
//! the log's head revision, never for a walk of every event.

use std::os::unix::net::UnixListener;
use std::sync::{Arc, Mutex};

use runtime::RuntimeError;
use spira_runtime::watchers::reconciler_flow::{judge, Carry, FlowSnapshot, Mail, ReconcilerFlow};
use spira_runtime::world::World;

#[test_id(t5qrh17)]
#[test]
fn the_flow_export_asks_for_the_event_head_and_not_the_whole_log() {
    let dir = testkit::TempDir::new("world-flow-export");
    let sock = dir.path().join("lc.sock");
    let listener = UnixListener::bind(&sock).unwrap();
    let asked: Arc<Mutex<Vec<Vec<String>>>> = Arc::default();
    let seen = asked.clone();
    std::thread::spawn(move || {
        runtime::socket::answer(&listener, &|argv| {
            seen.lock().unwrap().push(argv.to_vec());
            match argv.iter().map(String::as_str).collect::<Vec<_>>()[..] {
                ["event-seq", "--head"] => Ok(r#"{"seq":7}"#.into()),
                _ => Err(RuntimeError::new("the double has no such verb")),
            }
        })
    });
    let run = dir.path().join("run");
    std::fs::create_dir_all(run.join("tsd")).unwrap();
    std::fs::write(
        run.join("tsd/.bead-stage-checkpoint-lifecycle.json"),
        r#"{"last_seq":7}"#,
    )
    .unwrap();
    let w = World {
        lc_socket: sock,
        run_dir: run,
        ..World::default()
    };
    let snap: serde_json::Value = serde_json::from_str(&w.flow_snapshot(r#"{"now":1700000000,"window_hours":24.0,"baseline_hours":168.0,"rework_window_hours":24.0,"sentinel_timer_secs":300}"#).unwrap_or_else(|e| panic!("{e}"))).unwrap();
    assert_eq!(snap["export"], serde_json::json!({"Ok": null}), "{snap}");
    let asked = asked.lock().unwrap();
    assert!(
        asked.iter().any(|a| a == &["event-seq", "--head"]),
        "{asked:?}"
    );
    assert!(
        asked
            .iter()
            .all(|a| a[0] != "event-seq" || a.contains(&"--head".to_string())),
        "{asked:?}"
    );
}

const PARAMS: &str = r#"{"now":1700000000,"window_hours":24.0,"baseline_hours":168.0,"rework_window_hours":24.0,"sentinel_timer_secs":300}"#;

/// A one-shot-per-request metrics store answering the lag query with one `bead-stage` sample at `stage_ts` seconds,
/// and every other request with one bare `bead-stage` row.
fn metrics_with_newest_stage(stage_ts: i64) -> String {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap().to_string();
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let mut stream = stream;
            let mut buf = [0u8; 4096];
            let _ = std::io::Read::read(&mut stream, &mut buf);
            let request = String::from_utf8_lossy(&buf).into_owned();
            let lag_query = request.starts_with("GET /api/v1/export?match[]=spira_tsd_value%7Btsd_family%3D%22bead-stage%22%7D&start=1699913600 "); // not a path: the HTTP request line
            let body = if lag_query {
                format!("{{\"metric\":{{\"__name__\":\"spira_tsd_value\"}},\"values\":[1],\"timestamps\":[{}]}}\n", stage_ts * 1000)
            } else {
                "{\"metric\":{\"__name__\":\"spira_tsd_row\",\"tsd_family\":\"bead-stage\"},\"values\":[1],\"timestamps\":[1700000000000]}\n".to_string()
            };
            let _ = std::io::Write::write_all(
                &mut stream,
                format!("HTTP/1.0 200 OK\r\n\r\n{body}").as_bytes(),
            );
        }
    });
    addr
}

/// A pass over a log whose head is 7 and whose checkpoint is `exported`, whose newest event is at 1700000000 and
/// whose newest `bead-stage` sample trails it by `trail_secs`, with an exporter that logs each mode it is run in;
/// the snapshot's `export` and the modes run.
fn pass_trailing_by(exported: u64, trail_secs: i64) -> (serde_json::Value, String) {
    pass_with_exporter_exiting(0, exported, trail_secs)
}

fn pass_with_exporter_exiting(
    code: u8,
    exported: u64,
    trail_secs: i64,
) -> (serde_json::Value, String) {
    pass_over_live_rows(Some("[]"), code, exported, trail_secs)
}

fn pass_over_live_rows(
    live: Option<&'static str>,
    code: u8,
    exported: u64,
    trail_secs: i64,
) -> (serde_json::Value, String) {
    pass_over(live, EMPTY_DWELL.to_string(), code, exported, trail_secs)
}

const EMPTY_DWELL: &str = r#"{"beads":[],"horizon":0,"complete":true,"last":{},"landed_after":{}}"#;

fn pass_over(
    live: Option<&'static str>,
    dwell: String,
    code: u8,
    exported: u64,
    trail_secs: i64,
) -> (serde_json::Value, String) {
    let dir = testkit::TempDir::new("world-flow-check");
    let sock = dir.path().join("lc.sock");
    let listener = UnixListener::bind(&sock).unwrap();
    std::thread::spawn(move || {
        runtime::socket::answer(&listener, &|argv| match argv
            .iter()
            .map(String::as_str)
            .collect::<Vec<_>>()[..]
        {
            ["event-seq", "--head"] => Ok(r#"{"seq":7}"#.into()),
            ["audits", "--newest"] => Ok(r#"{"newest_at":1700000000}"#.into()),
            ["dwell", ..] => Ok(dwell.clone()),
            ["list", "--live"] => live
                .map(String::from)
                .ok_or_else(|| RuntimeError::new("the lifecycle is unreadable")),
            _ => Err(RuntimeError::new("the double has no such verb")),
        })
    });
    let run = dir.path().join("run");
    std::fs::create_dir_all(run.join("tsd")).unwrap();
    std::fs::write(
        run.join("tsd/.bead-stage-checkpoint-lifecycle.json"),
        format!(r#"{{"last_seq":{exported}}}"#),
    )
    .unwrap();
    let ran = dir.path().join("ran");
    let bin = dir.path().join("fake-export");
    testkit::write_exe(
        &bin,
        &format!("#!/bin/sh\necho \"$1\" >> {}\nexit {code}\n", ran.display()),
    );
    let w = World {
        lc_socket: sock,
        run_dir: run,
        export_bin: bin.display().to_string(),
        metrics_endpoint: Some(metrics_with_newest_stage(1_700_000_000 - trail_secs)),
        ..World::default()
    };
    let snap: serde_json::Value =
        serde_json::from_str(&w.flow_snapshot(PARAMS).unwrap_or_else(|e| panic!("{e}"))).unwrap();
    (snap, std::fs::read_to_string(ran).unwrap_or_default())
}

#[test_id(tudl1oh)]
#[test]
fn a_current_checkpoint_starts_no_exporter_and_a_trailing_family_blinds_the_pass() {
    let (snap, ran) = pass_trailing_by(7, 601);
    assert_eq!(
        ran, "",
        "no program is started when the log is not ahead of the checkpoint"
    );
    assert!(
        snap["export"]["Err"]
            .as_str()
            .is_some_and(|e| e.contains("601s older")),
        "{snap}"
    );
}

#[test_id(t06oxug)]
#[test]
fn a_current_checkpoint_and_a_family_within_the_limit_is_ok_with_no_program() {
    let (snap, ran) = pass_trailing_by(7, 60);
    assert_eq!(ran, "");
    assert_eq!(snap["export"], serde_json::json!({"Ok": null}), "{snap}");
}

#[test_id(t8cvgpz)]
#[test]
fn a_run_that_exported_the_log_is_ok_even_while_the_store_still_shows_the_family_trailing() {
    let (snap, ran) = pass_trailing_by(3, 900);
    assert_eq!(ran, "lifecycle\n");
    assert_eq!(snap["export"], serde_json::json!({"Ok": null}), "{snap}");
}

#[test_id(tewhlw5)]
#[test]
fn a_pass_whose_exporter_completed_mails_no_export_failure() {
    let (snap, ran) = pass_trailing_by(3, 1500);
    assert_eq!(ran, "lifecycle\n");
    assert_eq!(snap["export"], serde_json::json!({"Ok": null}), "{snap}");
    let mut snap: FlowSnapshot = serde_json::from_value(snap).unwrap();
    assert!(snap.stage.is_ok(), "{:?}", snap.stage);
    let cfg = ReconcilerFlow {
        look_gap_ms: 300_000,
        window_hours: 24.0,
        baseline_hours: 168.0,
        grace_secs: 0,
        unobservable_grace_secs: 0,
        rework_window_hours: 24.0,
        sentinel_timer_secs: 300,
        shadow_kinds: vec![],
    };
    let blames_export = |mails: &[Mail]| {
        mails
            .iter()
            .any(|m| m.body.contains("bead-stage export failed"))
    };
    let pass = judge(&cfg, snap.now, &Carry::default(), &snap, None, None);
    assert_eq!(pass.carry.words["flow:velocity:queue"], "satisfied");
    assert!(!blames_export(&pass.mails), "{:?}", pass.mails);
    snap.export = Err("planted".into());
    let planted = judge(&cfg, snap.now, &Carry::default(), &snap, None, None);
    assert!(
        blames_export(&planted.mails),
        "the matcher must see a failed export: {:?}",
        planted.mails
    );
}

#[test_id(two2b2w)]
#[test]
fn an_exporter_that_exits_non_zero_is_reported_as_a_failed_export() {
    let (snap, ran) = pass_with_exporter_exiting(1, 3, 60);
    assert_eq!(ran, "lifecycle\n");
    assert!(
        snap["export"]["Err"]
            .as_str()
            .is_some_and(|e| e.contains("fake-export lifecycle: exit 1")),
        "{snap}"
    );
}

#[test_id(tzr6k4l)]
#[test]
fn a_world_with_no_metrics_endpoint_blinds_the_pass_when_an_exporter_is_configured() {
    let dir = testkit::TempDir::new("world-flow-noendpoint");
    let sock = dir.path().join("lc.sock");
    let listener = UnixListener::bind(&sock).unwrap();
    std::thread::spawn(move || {
        runtime::socket::answer(&listener, &|argv| match argv
            .iter()
            .map(String::as_str)
            .collect::<Vec<_>>()[..]
        {
            ["event-seq", "--head"] => Ok(r#"{"seq":7}"#.into()),
            _ => Err(RuntimeError::new("the double has no such verb")),
        })
    });
    let run = dir.path().join("run");
    std::fs::create_dir_all(run.join("tsd")).unwrap();
    std::fs::write(
        run.join("tsd/.bead-stage-checkpoint-lifecycle.json"),
        r#"{"last_seq":7}"#,
    )
    .unwrap();
    let w = World {
        lc_socket: sock,
        run_dir: run,
        export_bin: dir.path().join("never-run").display().to_string(),
        ..World::default()
    };
    let snap: serde_json::Value =
        serde_json::from_str(&w.flow_snapshot(PARAMS).unwrap_or_else(|e| panic!("{e}"))).unwrap();
    assert!(snap["export"]["Err"].is_string(), "{snap}");
}

const HELD_ROWS: &str = r#"[{"bead_id":"sp-h1","state":"CERTIFIED","holds":["manual"]},{"bead_id":"sp-h2","state":"SUBMITTED","holds":["ask"]}]"#;
const HELD_AND_ONE_UNHELD: &str = r#"[{"bead_id":"sp-h1","state":"CERTIFIED","holds":["manual"]},{"bead_id":"sp-h2","state":"SUBMITTED","holds":["ask"]},{"bead_id":"sp-u1","state":"CERTIFIED","holds":[]}]"#;

/// The velocity verdict and its mails over a stalled land rate, for a pass whose lifecycle lists `live`.
fn stalled_velocity_over(live: &'static str, waiting: u64) -> (String, Vec<Mail>) {
    let rows: Vec<serde_json::Value> = serde_json::from_str(live).unwrap();
    let beads: Vec<_> = rows.iter().map(|r| serde_json::json!({"id": r["bead_id"], "repo": "spira", "state": r["state"], "held": !r["holds"].as_array().unwrap().is_empty(), "ask_held": false})).collect();
    let dwell = serde_json::json!({"beads": beads, "horizon": 0, "complete": true, "last": {}, "landed_after": {"spira": [{"at": 1_700_000_000u64 - 86_400 - 100, "commit": "c"}]}});
    let (snap, _) = pass_over(Some(live), dwell.to_string(), 0, 7, 60);
    let repos = snap["velocity"]["Ok"]
        .as_array()
        .unwrap_or_else(|| panic!("{snap}"));
    assert_eq!(
        repos
            .iter()
            .map(|r| r["waiting"].as_u64().unwrap())
            .sum::<u64>(),
        waiting,
        "{snap}"
    );
    let snap: FlowSnapshot = serde_json::from_value(snap).unwrap();
    let cfg = ReconcilerFlow {
        look_gap_ms: 300_000,
        window_hours: 24.0,
        baseline_hours: 168.0,
        grace_secs: 0,
        unobservable_grace_secs: 0,
        rework_window_hours: 24.0,
        sentinel_timer_secs: 300,
        shadow_kinds: vec![],
    };
    let pass = judge(&cfg, snap.now, &Carry::default(), &snap, None, None);
    let mails = pass
        .mails
        .into_iter()
        .filter(|m| m.subject.ends_with("flow:velocity:queue"))
        .collect();
    (pass.carry.words["flow:velocity:queue"].clone(), mails)
}

#[test_id(tfb11gz)]
#[test]
fn work_held_on_purpose_is_not_waiting_and_unheld_work_that_is_not_landing_is_a_gap() {
    let (word, mails) = stalled_velocity_over(HELD_AND_ONE_UNHELD, 1);
    assert_eq!(word, "gap");
    assert!(
        mails.len() == 1 && mails[0].body.contains("1 waiting"),
        "{mails:?}"
    );
    let (word, mails) = stalled_velocity_over(HELD_ROWS, 0);
    assert_eq!((word.as_str(), mails), ("satisfied", vec![]));
}

#[test_id(ttxsgwc)]
#[test]
fn a_lifecycle_read_that_fails_blinds_velocity_alone() {
    let (snap, _) = pass_over_live_rows(None, 0, 7, 60);
    assert!(
        snap["velocity"]["Err"]
            .as_str()
            .is_some_and(|e| e.contains("the lifecycle is unreadable")),
        "{snap}"
    );
    let snap: FlowSnapshot = serde_json::from_value(snap).unwrap();
    let cfg = ReconcilerFlow {
        look_gap_ms: 300_000,
        window_hours: 24.0,
        baseline_hours: 168.0,
        grace_secs: 0,
        unobservable_grace_secs: 0,
        rework_window_hours: 24.0,
        sentinel_timer_secs: 300,
        shadow_kinds: vec![],
    };
    let words = judge(&cfg, snap.now, &Carry::default(), &snap, None, None)
        .carry
        .words;
    assert_eq!(words["flow:velocity:queue"], "unobservable");
    for key in [
        "flow:dwell:bead:submitted",
        "flow:round-health",
        "flow:rework",
    ] {
        assert_ne!(words[key], "unobservable", "{key}");
    }
}

const NOW: u64 = 1_700_000_000;
const INCIDENT_PARAMS: &str = r#"{"now":1700000000,"window_hours":0.5,"baseline_hours":24.0,"rework_window_hours":24.0,"sentinel_timer_secs":300}"#;

fn incident_cfg() -> ReconcilerFlow {
    ReconcilerFlow {
        look_gap_ms: 300_000,
        window_hours: 0.5,
        baseline_hours: 24.0,
        grace_secs: 1800,
        unobservable_grace_secs: 3600,
        rework_window_hours: 24.0,
        sentinel_timer_secs: 300,
        shadow_kinds: vec![],
    }
}

/// A freshly built world whose lifecycle holds one unheld CERTIFIED spira bead and answers `dwell` with `answer`.
fn world_answering_dwell(dir: &testkit::TempDir, name: &str, answer: serde_json::Value) -> World {
    let sock = dir.path().join(format!("{name}.sock"));
    let listener = UnixListener::bind(&sock).unwrap();
    let answer = answer.to_string();
    std::thread::spawn(move || {
        runtime::socket::answer(&listener, &|argv| match argv
            .iter()
            .map(String::as_str)
            .collect::<Vec<_>>()[..]
        {
            ["event-seq", "--head"] => Ok(r#"{"seq":7}"#.into()),
            ["dwell", ..] => Ok(answer.clone()),
            ["list", "--live"] => {
                Ok(r#"[{"bead_id":"sp-u1","state":"CERTIFIED","holds":[]}]"#.into())
            }
            _ => Err(RuntimeError::new("the double has no such verb")),
        })
    });
    let run = dir.path().join(format!("{name}-run"));
    std::fs::create_dir_all(run.join("tsd")).unwrap();
    std::fs::write(
        run.join("tsd/.bead-stage-checkpoint-lifecycle.json"),
        r#"{"last_seq":7}"#,
    )
    .unwrap();
    World {
        lc_socket: sock,
        run_dir: run,
        ..World::default()
    }
}

fn dwell_answer(landed: &[u64], complete: bool) -> serde_json::Value {
    let landings: Vec<_> = landed
        .iter()
        .map(|at| serde_json::json!({"at": at, "commit": "c"}))
        .collect();
    serde_json::json!({
        "beads": [{"id": "sp-u1", "repo": "spira", "state": "CERTIFIED", "since": NOW - 5000, "held": false, "ask_held": false}],
        "horizon": if complete { NOW - 86_400 } else { NOW - 600 },
        "complete": complete,
        "last": {},
        "landed_after": {"spira": landings}
    })
}

fn snapshot_at(w: &World, params: &str) -> FlowSnapshot {
    serde_json::from_str(&w.flow_snapshot(params).unwrap_or_else(|e| panic!("{e}"))).unwrap()
}

fn velocity_mails(mails: &[Mail]) -> Vec<&Mail> {
    mails
        .iter()
        .filter(|m| m.subject.ends_with("flow:velocity:queue"))
        .collect()
}

#[test_id(t938v9q)]
#[test]
fn a_window_holding_landings_across_a_runtime_restart_counts_them_and_raises_nothing() {
    let dir = testkit::TempDir::new("world-flow-restart");
    let landed = [
        NOW - 80_000,
        NOW - 70_000,
        NOW - 1500,
        NOW - 1500,
        NOW - 1500,
        NOW - 780,
    ];
    let carried: Carry = serde_json::from_value(serde_json::json!({"state": {"flow:velocity:queue": {"since": NOW - 2200, "remedy_attempted_at": null, "remedy_desc": null}}})).unwrap();
    let cfg = incident_cfg();

    let first = snapshot_at(
        &world_answering_dwell(&dir, "before", dwell_answer(&landed, true)),
        INCIDENT_PARAMS,
    );
    let spira = first
        .velocity
        .as_ref()
        .unwrap_or_else(|e| panic!("{e}"))
        .iter()
        .find(|r| r.repo == "spira")
        .expect("spira is counted");
    assert_eq!((spira.landed, spira.waiting), (4, 1), "{first:?}");
    let pass = judge(&cfg, NOW, &carried, &first, None, None);
    assert_eq!(pass.carry.words["flow:velocity:queue"], "satisfied");
    assert_eq!(velocity_mails(&pass.mails), Vec::<&Mail>::new());

    let wire = serde_json::to_string(&pass.carry).unwrap();
    let restored: Carry = serde_json::from_str(&wire).unwrap();
    assert!(
        !restored.state.contains_key("flow:velocity:queue"),
        "the streak from before the restart is cleared"
    );
    let params = INCIDENT_PARAMS.replace("1700000000", &(NOW + 16).to_string());
    let second = snapshot_at(
        &world_answering_dwell(&dir, "after", dwell_answer(&landed, true)),
        &params,
    );
    assert_eq!(
        second
            .velocity
            .as_ref()
            .unwrap()
            .iter()
            .find(|r| r.repo == "spira")
            .map(|r| r.landed),
        Some(4)
    );
    let pass = judge(&cfg, NOW + 16, &restored, &second, None, None);
    assert_eq!(pass.carry.words["flow:velocity:queue"], "satisfied");
    assert_eq!(velocity_mails(&pass.mails), Vec::<&Mail>::new());
}

#[test_id(tw3h5r4)]
#[test]
fn a_landing_index_that_does_not_reach_the_window_reads_unobservable_and_mails_no_gap() {
    let dir = testkit::TempDir::new("world-flow-incomplete");
    let snap = snapshot_at(
        &world_answering_dwell(&dir, "w", dwell_answer(&[], false)),
        INCIDENT_PARAMS,
    );
    assert!(
        snap.velocity
            .as_ref()
            .is_err_and(|e| e.contains("lifecycle landing index reaches only")),
        "{:?}",
        snap.velocity
    );
    let carried: Carry = serde_json::from_value(serde_json::json!({"state": {"flow:velocity:queue": {"since": NOW - 2200, "remedy_attempted_at": null, "remedy_desc": null}}})).unwrap();
    let cfg = ReconcilerFlow {
        unobservable_grace_secs: 0,
        ..incident_cfg()
    };
    let pass = judge(&cfg, NOW, &carried, &snap, None, None);
    assert_eq!(pass.carry.words["flow:velocity:queue"], "unobservable");
    assert_eq!(velocity_mails(&pass.mails).len(), 1, "{:?}", pass.mails);
    assert!(
        velocity_mails(&pass.mails)[0]
            .body
            .contains("lifecycle landing index reaches only"),
        "{:?}",
        pass.mails
    );
    assert!(
        !pass.mails.iter().any(|m| m.body.contains("landed since")),
        "{:?}",
        pass.mails
    );
}

#[test_id(tzlh8vs)]
#[test]
fn waiting_work_the_dwell_answer_does_not_list_counts_under_the_dash_repo() {
    let dir = testkit::TempDir::new("world-flow-unlisted");
    let mut answer = dwell_answer(&[NOW - 100], true);
    answer["beads"] = serde_json::json!([]);
    let snap = snapshot_at(&world_answering_dwell(&dir, "w", answer), INCIDENT_PARAMS);
    let repos = snap.velocity.unwrap();
    assert_eq!(
        repos
            .iter()
            .map(|r| (r.repo.as_str(), r.landed, r.waiting))
            .collect::<Vec<_>>(),
        [("-", 0, 1), ("spira", 1, 0)]
    );
}

#[test_id(tkvwg3a)]
#[test]
fn two_passes_at_one_backlog_count_leave_one_sample() {
    let dir = testkit::TempDir::new("world-flow-backlog-still");
    let sock = dir.path().join("lc.sock");
    let listener = UnixListener::bind(&sock).unwrap();
    let dwell = dwell_answer(&[], true).to_string();
    std::thread::spawn(move || {
        runtime::socket::answer(&listener, &|argv| match argv
            .iter()
            .map(String::as_str)
            .collect::<Vec<_>>()[..]
        {
            ["event-seq", "--head"] => Ok(r#"{"seq":7}"#.into()),
            ["dwell", ..] => Ok(dwell.clone()),
            ["list", "--live"] => {
                Ok(r#"[{"bead_id":"sp-u1","state":"CERTIFIED","holds":[]}]"#.into())
            }
            ["plan", "items", ..] => {
                Ok(r#"{"items":[{"id":"sp-u1","issue_type":"task","labels":[]}]}"#.into())
            }
            _ => Err(RuntimeError::new("the double has no such verb")),
        })
    });
    let run = dir.path().join("run");
    std::fs::create_dir_all(run.join("tsd")).unwrap();
    std::fs::write(
        run.join("tsd/.bead-stage-checkpoint-lifecycle.json"),
        r#"{"last_seq":7}"#,
    )
    .unwrap();
    let w = World {
        lc_socket: sock,
        run_dir: run.clone(),
        ..World::default()
    };
    let at = |now: u64| snapshot_at(&w, &INCIDENT_PARAMS.replace("1700000000", &now.to_string()));
    let (first, _) = (at(NOW), at(NOW + 5));
    assert_eq!(first.backlog, Ok(1), "the pass counted the backlog");
    let family = std::fs::read_to_string(run.join("tsd/backlog.jsonl")).unwrap();
    assert_eq!(
        family.lines().count(),
        1,
        "a second pass at the same count writes no sample:\n{family}"
    );
}

#[test_id(t3odays)]
#[test]
fn passes_a_backstop_apart_on_an_unmoved_world_start_no_exporter_and_leave_one_sample() {
    let dir = testkit::TempDir::new("world-flow-backstop");
    let sock = dir.path().join("lc.sock");
    let listener = UnixListener::bind(&sock).unwrap();
    let dwell = dwell_answer(&[], true).to_string();
    std::thread::spawn(move || {
        runtime::socket::answer(&listener, &|argv| match argv
            .iter()
            .map(String::as_str)
            .collect::<Vec<_>>()[..]
        {
            ["event-seq", "--head"] => Ok(r#"{"seq":7}"#.into()),
            ["dwell", ..] => Ok(dwell.clone()),
            ["list", "--live"] => {
                Ok(r#"[{"bead_id":"sp-u1","state":"CERTIFIED","holds":[]}]"#.into())
            }
            ["plan", "items", ..] => {
                Ok(r#"{"items":[{"id":"sp-u1","issue_type":"task","labels":[]}]}"#.into())
            }
            _ => Err(RuntimeError::new("the double has no such verb")),
        })
    });
    let run = dir.path().join("run");
    std::fs::create_dir_all(run.join("tsd")).unwrap();
    std::fs::write(
        run.join("tsd/.bead-stage-checkpoint-lifecycle.json"),
        r#"{"last_seq":7}"#,
    )
    .unwrap();
    let w = World {
        lc_socket: sock,
        run_dir: run.clone(),
        export_bin: dir.path().join("never-run").display().to_string(),
        ..World::default()
    };
    let backstop = spira_runtime::settings::fixture().reconciler_backstop_secs;
    for pass in 0..3 {
        let snap = snapshot_at(
            &w,
            &INCIDENT_PARAMS.replace("1700000000", &(NOW + pass * backstop).to_string()),
        );
        assert!(
            !format!("{:?}", snap.export).contains("never-run"),
            "pass {pass} started the exporter though the checkpoint was at the head: {:?}",
            snap.export
        );
    }
    let family = std::fs::read_to_string(run.join("tsd/backlog.jsonl")).unwrap();
    assert_eq!(family.lines().count(), 1, "{family}");
}

#[test_id(tagidyq)]
#[test]
fn the_snapshot_names_the_instant_the_next_landing_leaves_the_velocity_window() {
    let dir = testkit::TempDir::new("world-flow-aging");
    let snap = snapshot_at(
        &world_answering_dwell(
            &dir,
            "w",
            dwell_answer(&[NOW - 70_000, NOW - 1500, NOW - 780], true),
        ),
        INCIDENT_PARAMS,
    );
    assert_eq!(snap.next_change, Some(NOW - 1500 + 1800 + 1), "{snap:?}");
}

fn metric_rows(rows: &[(&str, u64)]) -> spira_otel::fixture::FakeStore {
    let store = spira_otel::fixture::FakeStore::start();
    for (family, at) in rows {
        let fields = [
            ("machine", serde_json::Value::from("bead")),
            ("key", "sp-x".into()),
            ("pass", "p1".into()),
            ("secs", 5.into()),
        ]
        .map(|(k, v)| (k.to_string(), v));
        tsd::store::Pusher::new(Some(store.addr().to_string()))
            .push(family, &tsd::iso_utc(*at), &fields)
            .unwrap();
    }
    store
}

fn next_change_with_metrics(name: &str, rows: &[(&str, u64)]) -> Option<u64> {
    let dir = testkit::TempDir::new(name);
    let store = metric_rows(rows);
    let w = World {
        metrics_endpoint: Some(store.addr().to_string()),
        ..world_answering_dwell(&dir, "w", dwell_answer(&[], true))
    };
    snapshot_at(&w, INCIDENT_PARAMS).next_change
}

#[test_id(tq3mwjr)]
#[test]
fn the_snapshot_names_the_instant_a_stage_row_leaves_the_flow_window() {
    assert_eq!(
        next_change_with_metrics("world-flow-aging-stage", &[("bead-stage", NOW - 100)]),
        Some(NOW - 100 + 1800 + 1)
    );
}

#[test_id(tf7fvf6)]
#[test]
fn the_snapshot_names_the_instant_the_last_sentinel_pass_leaves_its_window() {
    assert_eq!(
        next_change_with_metrics(
            "world-flow-aging-sentinel",
            &[("sentinel-phase", NOW - 3000)]
        ),
        Some(NOW - 3000 + 3600 + 1)
    );
}

#[test_id(td99m48)]
#[test]
fn the_snapshot_names_the_instant_the_newest_slots_sample_has_stood_for_two_cadences() {
    spira_runtime::fixture::fixture_config_door();
    let cadence: u64 =
        spira_config::process::cfg(spira_runtime::tasks::g::cockpit_tier_60s::CADENCE_KEY)
            .unwrap()
            .parse()
            .unwrap();
    let dir = testkit::TempDir::new("world-flow-aging-slots");
    let w = world_answering_dwell(&dir, "w", dwell_answer(&[], true));
    let fields = ["live=1", "ceiling=4", "ready=2", "capacity_paused=0"]
        .map(|f| tsd::parse_field(f).unwrap());
    tsd::append_line(
        &tsd::family_path(&w.run_dir, "slots"),
        &tsd::build_row(&tsd::iso_utc(NOW - 10), "host", "slots", &fields).unwrap(),
    )
    .unwrap();
    assert_eq!(
        snapshot_at(&w, INCIDENT_PARAMS).next_change,
        Some(NOW - 10 + 2 * cadence)
    );
}

#[test_id(t1mvz3w)]
#[test]
fn the_snapshot_names_the_instant_a_standing_backlog_becomes_a_gap_against_its_falling_mean() {
    let dir = testkit::TempDir::new("world-flow-aging-backlog");
    let sock = dir.path().join("lc.sock");
    let listener = UnixListener::bind(&sock).unwrap();
    std::thread::spawn(move || {
        runtime::socket::answer(&listener, &|argv| match argv
            .iter()
            .map(String::as_str)
            .collect::<Vec<_>>()[..]
        {
            ["list", "--live"] => Ok(r#"[{"bead_id":"sp-u1","state":"READY","holds":[]}]"#.into()),
            ["plan", "items", ..] => {
                Ok(r#"{"items":[{"id":"sp-u1","issue_type":"task","labels":[]}]}"#.into())
            }
            _ => Err(RuntimeError::new("the double has no such verb")),
        })
    });
    let w = World {
        lc_socket: sock,
        run_dir: dir.path().join("run"),
        ..World::default()
    };
    std::fs::create_dir_all(w.run_dir.join("tsd")).unwrap();
    for (at, count) in [(NOW - 90_000, 5), (NOW - 70_000, 0)] {
        reconciler_flow::io::append_backlog_sample_in_process(&w.run_dir, at, count).unwrap();
    }
    let snap = snapshot_at(&w, INCIDENT_PARAMS);
    let turns = snap.next_change.unwrap_or_else(|| panic!("{snap:?}"));
    let gap = |at: u64| {
        1.0 > 1.25 * reconciler_flow::io::backlog_baseline_in_process(&w.run_dir, at, 24.0).unwrap()
    };
    assert_eq!(snap.backlog, Ok(1));
    assert!(turns > NOW && !gap(turns - 1) && gap(turns), "{turns}");
}

/// The backlog a pass counts over 37 items under a manual hold with review-by `date` and 5 unheld ones.
fn backlog_with_37_held_until(date: &str) -> FlowSnapshot {
    let mut rows = vec![];
    for i in 0..37 {
        let reason = format!("review-by:{date} the concierge lifts it");
        // Half keep the date only on the raise: a later write replaced the row's own reason.
        rows.push(match i % 2 {
            0 => serde_json::json!({"bead_id": format!("sp-h{i}"), "state": "READY", "holds": ["manual"], "reason": reason}),
            _ => serde_json::json!({"bead_id": format!("sp-h{i}"), "state": "REWORK", "holds": ["manual"], "reason": "gate red", "manual_hold": {"at": 1, "detail": reason}}),
        });
    }
    rows.extend((0..5).map(
        |i| serde_json::json!({"bead_id": format!("sp-u{i}"), "state": "READY", "holds": []}),
    ));
    let live = serde_json::Value::Array(rows).to_string();
    let dir = testkit::TempDir::new("world-flow-parked");
    let sock = dir.path().join("lc.sock");
    let listener = UnixListener::bind(&sock).unwrap();
    std::thread::spawn(move || {
        runtime::socket::answer(&listener, &|argv| {
            match argv.iter().map(String::as_str).collect::<Vec<_>>()[..] {
            ["list", "--live"] => Ok(live.clone()),
            ["plan", "items", "--ids", ids] => Ok(serde_json::json!({"items": ids.split(',').map(|id| serde_json::json!({"id": id, "issue_type": "task", "labels": []})).collect::<Vec<_>>()}).to_string()),
            _ => Err(RuntimeError::new("the double has no such verb")),
        }
        })
    });
    let run = dir.path().join("run");
    std::fs::create_dir_all(run.join("tsd")).unwrap();
    snapshot_at(
        &World {
            lc_socket: sock,
            run_dir: run,
            ..World::default()
        },
        PARAMS,
    )
}

#[test_id(tz6zt3f)]
#[test]
fn work_held_inside_its_review_time_is_not_backlog_until_that_time_passes() {
    let parked = backlog_with_37_held_until("2023-12-01");
    assert_eq!(parked.backlog, Ok(5));
    // 2023-12-02T00:00:00Z, the end of the review day.
    assert_eq!(
        parked.next_change,
        Some(1_701_475_200),
        "the pass looks again when the holds fall due"
    );
    assert_eq!(backlog_with_37_held_until("2023-11-01").backlog, Ok(42));
}
