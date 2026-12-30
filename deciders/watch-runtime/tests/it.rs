//! `watch.runtime` through the scheduler's own call path: the row composed from its directory's
//! declaration alone, woken by a lifecycle change, a ref change or the repository map, asking
//! `worker-github` for the pin files and upstream tables and to file, count and log what it
//! found, and resuming the ledger the earlier release journaled.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use deciders::watch_runtime::{
    Bump, Carry, Decide, Metrics, Repo, Snapshot, FILE_BUMP, LOG, METRICS, NAME, NIX_CHECK, OBSERVE, STATE,
};
use runtime::taskrig::TaskRig;
use runtime::EventKind;

use super::{declared_wake, registration_with_row, Given, Pins};

const DECLARATION: &str = include_str!("../task.toml");
const ROW: &str = include_str!("../row.toml");
/// 2026-10-21T00:00:00Z in epoch milliseconds, the day the upstream fixture is judged on.
const TODAY_MS: u64 = 1_792_540_800_000;
const SIX_HOURS_MS: u64 = 6 * 3_600_000;

fn registered() -> (task_declaration::Declaration, runtime::event::Registration) {
    registration_with_row::<Decide>(DECLARATION, ROW, &[("SPIRA_UPGRADES", "")])
}

fn boot(declared: &task_declaration::Declaration) -> (&'static str, EventKind) {
    let (_, stream, tick) = task_kernel::decide::boot_on(
        &declared.name,
        declared.stream.as_deref(),
        declared.tick.as_deref(),
    );
    (stream, tick)
}

/// One repository pinning a Rust release upstream's table no longer supports.
fn stale_rust() -> String {
    let pinned = "[toolchain]\nchannel = \"1.92.0\"\n";
    serde_json::to_string(&Snapshot {
        repos: vec![Repo {
            name: "old".into(),
            path: "r/old".into(),
            ref_: "main".into(),
            files: [("rust-toolchain.toml".to_string(), Some(pinned.to_string()))].into(),
            naming: BTreeMap::new(),
            packages: None,
        }],
        rust: Ok("[pkg.rust]\nversion = \"1.94.0 (abc 2026-01-01)\"\n".into()),
        node: Err("node unreachable".into()),
        python: Err("python unreachable".into()),
    })
    .unwrap()
}

fn rig(carried: Option<&str>, live: &str) -> (TaskRig, &'static str, EventKind) {
    let (declared, reg) = registered();
    let (stream, tick) = boot(&declared);
    let mut rig = TaskRig::new(1, reg)
        .expect("the row boots")
        .with_facts(Arc::new(Given::of(&[("live", live), ("jobs", "[]")])))
        .double(OBSERVE, |_| Ok(stale_rust()))
        .double(FILE_BUMP, |_| Ok("sp-bump1".into()))
        .double(METRICS, |_| Ok("pushed".into()))
        .double(LOG, |_| Ok("logged".into()));
    rig.advance(TODAY_MS).unwrap();
    if let Some(body) = carried {
        rig.deliver(stream, EventKind::new(STATE, body)).unwrap();
    }
    (rig, stream, tick)
}

fn requests(rig: &TaskRig, name: &str) -> Vec<String> {
    rig.requested().iter().filter(|q| q.name == name).map(|q| q.input.clone()).collect()
}

#[test_id(t8sp86n)]
#[test]
fn the_directory_alone_declares_the_four_requests_the_store_pool_of_the_filing_the_poll_and_no_key() {
    let (declared, _) = registered();
    assert_eq!(declared.name, NAME);
    assert_eq!(declared.stream.as_deref(), Some("watch.runtime"));
    assert_eq!(declared.effects, [OBSERVE, FILE_BUMP, METRICS, LOG, NIX_CHECK]);
    assert_eq!(declared.wakes, ["lifecycle/"]);
    assert_eq!(declared.reads, ["planning/", "readiness/"]);
    assert_eq!(declared.keys, ["SPIRA_UPGRADES"]);
    assert!(declared.signal.is_empty());
    assert_eq!(declared.pools.get(FILE_BUMP), Some(&task_declaration::Pool::Store));
    assert_eq!(declared.pools.len(), 1, "the rest run in the host pool, the default");
    let period = declared.period.expect("the upstream tables cannot push, so it polls");
    assert_eq!(period.duty, task_declaration::Duty::Poll);
}

#[test_id(tw9k08s)]
#[test]
fn the_row_wakes_on_any_ref_and_the_repository_map_at_most_every_six_hours() {
    let (declared, _) = registered();
    let pins = Pins::of(&[("SPIRA_UPGRADES", "")], Path::new("run"));
    let wake = declared_wake::<Decide>(&declared, &pins);
    assert_eq!(wake.topics, ["ref/#"]);
    assert_eq!(wake.files, [PathBuf::from(&pins.repo_map)]);
    assert_eq!(wake.min_gap_ms, SIX_HOURS_MS);
    assert_eq!(
        task_kernel::decide::period_ms::<Decide>(&["SPIRA_UPGRADES"], &[("SPIRA_UPGRADES".to_string(), String::new())].into()),
        SIX_HOURS_MS
    );
}

#[test_id(tbs3qi0)]
#[test]
fn a_wake_over_a_pin_upstream_no_longer_supports_asks_the_filing_the_metrics_and_the_log_once() {
    let (mut rig, stream, tick) = rig(None, "[]");
    rig.tick(stream, tick.clone()).unwrap();
    assert_eq!(requests(&rig, OBSERVE).len(), 1);
    let bumps = requests(&rig, FILE_BUMP);
    assert_eq!(bumps.len(), 1, "{:?}", rig.requested());
    let bump: Bump = serde_json::from_str(&bumps[0]).unwrap();
    assert_eq!(bump.repo, "old");
    let pushed: Metrics = serde_json::from_str(&requests(&rig, METRICS)[0]).unwrap();
    assert_eq!(pushed.filed, 1);
    rig.advance(SIX_HOURS_MS).unwrap();
    assert_eq!(requests(&rig, FILE_BUMP).len(), 1, "the ledger holds the bump filed");
}

#[test_id(tvesyni)]
#[test]
fn the_ledger_the_earlier_release_journaled_is_resumed_so_a_bump_already_filed_is_not_filed_again() {
    let (mut first, stream, tick) = rig(None, "[]");
    first.tick(stream, tick.clone()).unwrap();
    let journaled: Vec<Carry> = first
        .journaled()
        .iter()
        .filter(|e| e.stream.0 == stream && e.kind.tag == STATE)
        .map(|e| serde_json::from_str(&e.kind.body).unwrap())
        .collect();
    let ledger = journaled.last().map(|c| c.ledger.clone()).unwrap_or_default();
    assert_eq!(ledger.values().collect::<Vec<_>>(), ["sp-bump1"], "{journaled:?}");

    let body = serde_json::to_string(&Carry { ledger, ..Carry::default() }).unwrap();
    let live = r#"[{"bead_id":"sp-bump1","state":"READY","title":"bump rust 1.92.0 to 1.94.0","repo":"old"}]"#;
    let (mut resumed, stream, tick) = rig(Some(&body), live);
    resumed.tick(stream, tick).unwrap();
    assert_eq!(requests(&resumed, OBSERVE).len(), 1);
    assert!(requests(&resumed, FILE_BUMP).is_empty(), "{:?}", resumed.requested());
}

#[test_id(tvpvl2k)]
#[test]
fn an_observe_that_failed_or_was_lost_at_a_restart_files_nothing() {
    let (declared, _) = registered();
    let (stream, tick) = boot(&declared);
    let mut down = TaskRig::new(1, registered().1)
        .unwrap()
        .with_facts(Arc::new(Given::of(&[("live", "[]"), ("jobs", "[]")])))
        .double(OBSERVE, |_| Err("worker-github exited".into()));
    down.tick(stream, tick.clone()).unwrap();
    assert!(requests(&down, FILE_BUMP).is_empty());

    let mut lost = TaskRig::new(1, registered().1)
        .unwrap()
        .with_facts(Arc::new(Given::of(&[("live", "[]"), ("jobs", "[]")])))
        .hanging(OBSERVE);
    lost.tick(stream, tick).unwrap();
    lost.reopen(registered().1).unwrap();
    lost.boot_again().unwrap();
    assert!(requests(&lost, FILE_BUMP).is_empty());
}
