//! `watch.off_box` through the scheduler's own call path: the row composed from its directory's
//! declaration alone, woken by a change in the ship directory, the engine fetching `ship-status`
//! from a served `spira-lc` store whose shipper has uploaded nothing, the ship directory's read
//! asked of `worker-host`, and the state the earlier release journaled resumed.

use std::sync::Arc;

use runtime::event::Registration;
use runtime::taskrig::TaskRig;
use runtime::EventKind;
use runtime_host::facts::StoreFacts;
use testkit::lc_store::LcStore;

use deciders::watch_off_box::{Carry, Decide, Shipped, MAX_AGE_KEY, OBSERVE, SHIP_KEY, SNAPSHOT_KEY, STATE};
use task_kernel::answers::WATCH_PUBLISH;

use super::{declared_wake, registration_with_row, Pins};

const DECLARATION: &str = include_str!("../task.toml");
const ROW: &str = include_str!("../row.toml");
const MAX_AGE_SECS: &str = "60";
const SHIP_SECS: &str = "1";

fn config(dir: &str) -> Vec<(String, String)> {
    let declared = task_declaration::parse(DECLARATION).unwrap();
    declared
        .keys
        .iter()
        .map(|k| {
            let v = match k.as_str() {
                MAX_AGE_KEY => MAX_AGE_SECS,
                SNAPSHOT_KEY => "3600",
                SHIP_KEY => SHIP_SECS,
                "SPIRA_LC_SHIP_DIR" => dir,
                _ => "",
            };
            (k.clone(), v.to_string())
        })
        .collect()
}

fn composed(dir: &str) -> (task_declaration::Declaration, Registration) {
    let pairs = config(dir);
    let pins: Vec<(&str, &str)> = pairs.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
    registration_with_row::<Decide>(DECLARATION, ROW, &pins)
}

fn boot(declared: &task_declaration::Declaration) -> (&'static str, EventKind) {
    let (_, stream, tick) = task_kernel::decide::boot_on(
        &declared.name,
        declared.stream.as_deref(),
        declared.tick.as_deref(),
    );
    (stream, tick)
}

fn seen(shipped: u64, shipped_at_ms: u64) -> String {
    serde_json::to_string(&Shipped::Seen {
        shipped,
        shipped_at_ms,
        last_error: None,
        oldest_snapshot_ms: None,
    })
    .unwrap()
}

/// `ship-status` as `lc-serve` answers it, with revision `waiting` waiting since `since_ms`.
struct Status {
    head: u64,
    waiting: u64,
    since_ms: u64,
}

impl runtime::facts::FactSource for Status {
    fn fetch(&self, _: &str, asks: &[decider::Ask]) -> Result<decider::Facts, String> {
        let said = serde_json::json!({
            "head": self.head,
            "oldest_unshipped": {"rev": self.waiting, "since_ms": self.since_ms},
        })
        .to_string();
        Ok(decider::Facts {
            reads: asks
                .iter()
                .filter_map(|a| match a {
                    decider::Ask::Read { fact, .. } => Some((fact.clone(), said.clone())),
                    _ => None,
                })
                .collect(),
            ..Default::default()
        })
    }
}

fn published(rig: &TaskRig) -> Vec<String> {
    rig.requested()
        .iter()
        .filter(|q| q.name == WATCH_PUBLISH)
        .map(|q| q.input.clone())
        .collect()
}

#[test_id(t8dw3pk)]
#[test]
fn the_directory_alone_declares_the_stream_the_store_pool_of_the_observe_and_the_store_prefixes_that_wake_it() {
    let (declared, _) = composed("");
    assert_eq!(declared.name, "watch.off_box");
    assert_eq!(declared.stream.as_deref(), Some("watch.off_box"));
    assert_eq!(declared.period, None, "a task runs on a cause, not on a period");
    assert_eq!(declared.pools.get(OBSERVE), Some(&task_declaration::Pool::Store));
    assert_eq!(declared.pools.len(), 1);
    assert!(declared.signal.is_empty());
    assert_eq!(declared.wakes, ["lifecycle/", "planning/", "batches/", "readiness/", "deliveries/"]);
    assert_eq!(boot(&declared).0, "watch.off_box");
}

#[test_id(tz4yb9h)]
#[test]
fn a_change_in_the_ship_directory_wakes_the_row_to_observe_and_a_change_elsewhere_does_not() {
    let run = testkit::TempDir::new("off-box-wake");
    let ship = run.path().join("elsewhere");
    testkit::mkdirs(&[ship.join("queue/snapshot"), run.path().join("lc-ship/queue/snapshot")]);
    let observed = |ship_dir: &str, changed: std::path::PathBuf| {
        let pairs = config(ship_dir);
        let pins: Vec<(&str, &str)> = pairs.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
        let (declared, reg) = registration_with_row::<Decide>(DECLARATION, ROW, &pins);
        let wake = declared_wake::<Decide>(&declared, &Pins::of(&pins, run.path()));
        let mut rig = TaskRig::new(1, reg.with_wake(wake))
            .unwrap()
            .with_sweep()
            .with_facts(Arc::new(Status { head: 1, waiting: 1, since_ms: 0 }))
            .double(OBSERVE, |_| Ok(seen(1, 0)))
            .double(WATCH_PUBLISH, |_| Ok("published".into()));
        let (stream, tick) = boot(&declared);
        rig.tick(stream, tick).unwrap();
        let before = rig.requested().iter().filter(|q| q.name == OBSERVE).count();
        rig.deliver_files(&[changed.to_str().unwrap()]).unwrap();
        rig.advance(120_000).unwrap();
        rig.requested().iter().filter(|q| q.name == OBSERVE).count() - before
    };
    let configured = ship.to_str().unwrap();
    assert_eq!(observed(configured, ship.join("shipped")), 1, "the configured directory");
    assert_eq!(observed(configured, run.path().join("lc-ship/shipped")), 0, "the default is not watched");
    assert_eq!(observed("", run.path().join("lc-ship/shipped")), 1, "the default directory");
    assert_eq!(observed(configured, ship.join("queue/snapshot/s1")), 1, "a staged snapshot");
}

#[test_id(t1gh5mc)]
#[test]
fn a_shipped_revision_older_than_the_stores_head_past_its_bound_holds_the_lag_measured_from_the_head_the_engine_fetched() {
    let dest = testkit::TempDir::new("off-box-dest");
    let url = format!("file://{}", dest.path().display());
    let store = LcStore::serving_with(
        "off-box-it",
        &[
            ("SPIRA_LC_BACKUP_URL", url.as_str()),
            ("SPIRA_LC_SHIP_SECS", SHIP_SECS),
            ("SPIRA_LC_SHIP_MAX_AGE_SECS", MAX_AGE_SECS),
        ],
    );
    store.ok(&["create-bead", "sp-a", "--repo", "spira", "--ready"]);
    let (head, since_ms) = waiting(&store);
    let (declared, reg) = composed("");
    let config = <Decide as decider::Decider>::configure(&decider::Values::of(
        config("").iter().map(|(k, v)| (k.as_str(), v.as_str())),
    ))
    .expect("the bounds read");
    let mut rig = TaskRig::new(1, reg)
        .expect("the row boots")
        .with_facts(Arc::new(StoreFacts {
            lc_socket: store.socket().to_path_buf(),
            bound: runtime_host::facts::FETCH_BOUND,
        }))
        .double(OBSERVE, |_| Ok(seen(0, 1_000)))
        .double(WATCH_PUBLISH, |_| Ok("published".into()));
    rig.advance(since_ms + config.cycle_s * 1_000 + 1).expect("the clock moves");
    let (stream, tick) = boot(&declared);
    rig.tick(stream, tick).expect("the tick runs");
    let [change] = &published(&rig)[..] else {
        panic!("one publish of the lag: {:?}", rig.requested());
    };
    let change: decider::Change = serde_json::from_str(change).expect("a change");
    assert_eq!(change.prefix, "watch/off-box");
    let line = &change.set["all"].text;
    assert!(
        line.starts_with(&format!("RED: control-store revisions up to {head} "))
            && line.contains("the newest uploaded revision is 0"),
        "the head is the one the engine fetched from the store: {line}"
    );
}

/// The served store's head, and when its shipper first saw a revision waiting. The shipper is up
/// before serve is ready and names a committed revision when asked, so one read answers.
fn waiting(store: &LcStore) -> (u64, u64) {
    let said: serde_json::Value =
        serde_json::from_str(&store.ok(&["ship-status"])).expect("ship-status is json");
    let named = said["head"].as_u64().zip(said["oldest_unshipped"]["since_ms"].as_u64());
    named.unwrap_or_else(|| panic!("the served shipper names no revision waiting: {said}"))
}

#[test_id(t5ep7wn)]
#[test]
fn a_red_the_earlier_release_journaled_is_held_not_paged_again_and_is_cleared_once_the_upload_catches_up() {
    let lagging = Status { head: 9, waiting: 5, since_ms: 0 };
    let past = (<Decide as decider::Decider>::configure(&decider::Values::of(
        config("").iter().map(|(k, v)| (k.as_str(), v.as_str())),
    ))
    .unwrap()
    .cycle_s
        + 1)
        * 1_000;
    let turn = |journaled: Option<String>, status: Status, shipped: u64| {
        let (declared, reg) = composed("");
        let mut rig = TaskRig::new(1, reg)
            .unwrap()
            .with_facts(Arc::new(status))
            .double(OBSERVE, move |_| Ok(seen(shipped, 1_000)))
            .double(WATCH_PUBLISH, |_| Ok("published".into()));
        let (stream, tick) = boot(&declared);
        rig.advance(past).unwrap();
        if let Some(body) = journaled {
            rig.deliver(stream, EventKind::new(STATE, &body)).unwrap();
        }
        rig.tick(stream, tick).unwrap();
        let state = rig
            .journaled()
            .iter()
            .rev()
            .find(|e| e.kind.tag == STATE)
            .map(|e| e.kind.body.clone());
        (published(&rig), state)
    };
    let (first, state) = turn(None, Status { ..lagging }, 0);
    assert_eq!(first.len(), 1, "{first:?}");
    let state = state.expect("the turn journals its carry");
    assert!(serde_json::from_str::<Carry>(&state).unwrap().red);

    let (again, _) = turn(Some(state.clone()), Status { head: 9, waiting: 5, since_ms: 0 }, 0);
    assert!(again.is_empty(), "the RED is held, not paged twice: {again:?}");

    let legacy = r#"{"blind_since_ms":null,"red":true,"snapshot_red":false,"blind_red":false,"watch":{"held":[{"id":"red","subject":"all","line":"RED: control-store revisions up to 9 have waited 318s without upload, past 317s; the newest uploaded revision is 0, which left the box at 1970-01-01T00:00:01Z; the last upload's error: none"}],"published":{"all":{"level":"P2","text":"RED: control-store revisions up to 9 have waited 318s without upload, past 317s; the newest uploaded revision is 0, which left the box at 1970-01-01T00:00:01Z; the last upload's error: none","since":318,"at":318}}}}"#;
    let (held, _) = turn(Some(legacy.into()), Status { head: 9, waiting: 5, since_ms: 0 }, 0);
    assert!(held.is_empty(), "a RED journaled as local/main wrote it is held too: {held:?}");

    let (cleared, _) = turn(Some(state), Status { head: 9, waiting: 9, since_ms: 0 }, 9);
    assert_eq!(cleared.len(), 1, "{cleared:?}");
    assert!(cleared[0].contains("\"clear\":[\"all\"]"), "{}", cleared[0]);
}
