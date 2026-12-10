//! `content.close` through the scheduler's own call path: its row's registration, the engine
//! fetching the event head it declares from a served `spira-lc` store, and the observe answered
//! from that store. The served store has no content store, so the scan's double plays the one
//! that holds `sp-one` open: it names it once the store's lifecycle record of it is finished. The
//! observe runs under the task's name, as the host runs every runner.

#[macro_use]
extern crate spira_test_id;

use std::collections::BTreeMap;
use std::sync::Arc;

use runtime::taskrig::TaskRig;
use runtime_host::facts::{StoreFacts, FETCH_BOUND};
use spira_store::lc_call::LcClient;
use tasks_reconcile::reconcile_content as content_close;
use testkit::lc_store::LcStore;
use testkit::TempDir;

fn pinned() -> BTreeMap<String, String> {
    [
        (content_close::CADENCE_KEY, "600"),
        ("SPIRA_DB", "db-pin"),
        ("SPIRA_RUN", "run-pin"),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_string(), v.to_string()))
    .collect()
}

/// The store's dry run as it reads with `sp-one`'s content record open: a close of it once its
/// lifecycle record is finished.
fn scan_over_open_content(lc: &LcClient) -> Result<String, String> {
    let rows: serde_json::Value = serde_json::from_str(
        &lc.answer(&["list", "--ids", "sp-one"])
            .map_err(String::from)?,
    )
    .map_err(|e| e.to_string())?;
    let state = rows[0]["state"].as_str().unwrap_or_default().to_string();
    let head: serde_json::Value =
        serde_json::from_str(&lc.answer(&["event-seq", "--head"]).map_err(String::from)?)
            .map_err(|e| e.to_string())?;
    let mut out = format!("through-seq: {}\n", head["seq"]);
    if ["LANDED", "DONE", "DROPPED", "SUPERSEDED"].contains(&state.as_str()) {
        out.push_str(&format!("would close sp-one ({state})\n"));
    }
    serde_json::to_string(&content_close::Snapshot {
        pass: content_close::Pass::Since,
        through_seq: head["seq"].as_u64(),
        work: content_close::parse_dry_run(&out),
        ..content_close::Snapshot::default()
    })
    .map_err(|e| e.to_string())
}

#[test_id(tmpfe3d)]
#[test]
fn a_turn_after_an_item_finishes_asks_the_close_of_its_content_and_the_store_records_the_read_under_the_task(
) {
    let store = LcStore::serving("content-close-it");
    let run = TempDir::new("content-close-it-run");
    store.ok(&["create-bead", "sp-one", "--repo", "spira", "--ready"]);
    let socket = store.socket().to_path_buf();
    let run_dir = run.path().to_path_buf();
    let mut rig = TaskRig::new(1, content_close::registration(&pinned()))
        .expect("the row boots")
        .with_facts(Arc::new(StoreFacts {
            lc_socket: socket.clone(),
            bound: FETCH_BOUND,
        }))
        .double(content_close::OBSERVE, move |input| {
            let lc = LcClient::socket(socket.clone());
            spira_store::lc_call::as_task(content_close::NAME, || {
                match input.starts_with("since:") {
                    true => scan_over_open_content(&lc),
                    false => content_close::observe(&lc, &run_dir, input),
                }
            })
        })
        .double(content_close::SKEW_CHECK, |_| Ok("planes agree".into()))
        .double(content_close::CLOSE, |input| {
            let c: content_close::Close = serde_json::from_str(input).map_err(|e| e.to_string())?;
            Ok(c.id)
        });
    let (_, stream, tick) = content_close::boot();
    rig.tick(stream, tick.clone()).expect("the first tick runs");
    store.ok(&[
        "event",
        "bead",
        "sp-one",
        "--expect",
        "READY",
        "--version",
        "0",
        "--actor",
        "t",
        "--kind",
        r#"{"Done":{"delivers":"by hand"}}"#,
    ]);
    rig.tick(stream, tick).expect("the second tick runs");
    let closes: Vec<content_close::Close> = rig
        .requested()
        .iter()
        .filter(|q| q.name == content_close::CLOSE)
        .map(|q| serde_json::from_str(&q.input).expect("a close input is json"))
        .collect();
    assert_eq!(
        closes.iter().map(|c| c.id.as_str()).collect::<Vec<_>>(),
        ["sp-one"],
        "{:?}",
        rig.requested()
    );
    let read: serde_json::Value =
        serde_json::from_str(&store.ok(&["task-reads"])).expect("task-reads is json");
    assert!(
        read.get(content_close::NAME).is_some(),
        "no read recorded under {}: {read}",
        content_close::NAME
    );
}
