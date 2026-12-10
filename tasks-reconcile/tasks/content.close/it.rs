//! `content.close` through the scheduler's own call path: its row's registration, the engine
//! fetching the event head it declares from a served `spira-lc` store under the task's name, and
//! the observe answered from that store. The served store has no content store, so the scan's
//! double plays the store's dry run over one that holds `sp-one` open. The store's task-reads cannot show the head read: it records only the verbs
//! `spira_store::lc_call::is_read` names, and `event-seq` is not one; the fetch is seen at the
//! engine's fact source instead.

#[macro_use]
extern crate spira_test_id;

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use decider::{Ask, Decider, Facts};
use runtime::facts::FactSource;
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

/// Each fetch's task and asks.
type Fetches = Arc<Mutex<Vec<(String, Vec<Ask>)>>>;

/// The store's facts, with each fetch's task and asks kept.
struct Seen {
    store: StoreFacts,
    fetched: Fetches,
}

impl FactSource for Seen {
    fn fetch(&self, task: &str, asks: &[Ask]) -> Result<Facts, String> {
        self.fetched
            .lock()
            .unwrap()
            .push((task.to_string(), asks.to_vec()));
        self.store.fetch(task, asks)
    }
}

/// The store's dry run from the carried sequence, as it reads with `sp-one`'s content record
/// open and its lifecycle record finished: a close of it, through the row's own parser.
fn scan_over_open_content(lc: &LcClient) -> Result<String, String> {
    let head: serde_json::Value =
        serde_json::from_str(&lc.answer(&["event-seq", "--head"]).map_err(String::from)?)
            .map_err(|e| e.to_string())?;
    let out = format!("through-seq: {}\nwould close sp-one (DONE)\n", head["seq"]);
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
fn a_turn_after_an_item_finishes_asks_the_close_of_its_content_from_the_head_the_engine_fetched_under_the_task(
) {
    let store = LcStore::serving("content-close-it");
    let run = TempDir::new("content-close-it-run");
    store.ok(&["create-bead", "sp-one", "--repo", "spira", "--ready"]);
    let socket = store.socket().to_path_buf();
    let run_dir = run.path().to_path_buf();
    let fetched = Arc::new(Mutex::new(vec![]));
    let mut rig = TaskRig::new(1, content_close::registration(&pinned()))
        .expect("the row boots")
        .with_facts(Arc::new(Seen {
            store: StoreFacts {
                lc_socket: socket.clone(),
                bound: FETCH_BOUND,
            },
            fetched: fetched.clone(),
        }))
        .double(content_close::OBSERVE, move |input| {
            let lc = LcClient::socket(socket.clone());
            match input.starts_with("since:") {
                true => scan_over_open_content(&lc),
                false => content_close::observe(&lc, &run_dir, input),
            }
        })
        .double(content_close::SKEW_CHECK, |_| Ok("planes agree".into()))
        .double(content_close::CLOSE, |input| {
            let c: content_close::Close = serde_json::from_str(input).map_err(|e| e.to_string())?;
            Ok(c.id)
        });
    let head: serde_json::Value =
        serde_json::from_str(&store.ok(&["event-seq", "--head"])).expect("the head is json");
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
    let observes: Vec<&str> = rig
        .requested()
        .iter()
        .filter(|q| q.name == content_close::OBSERVE)
        .map(|q| q.input.as_str())
        .collect();
    let seq = &head["seq"];
    assert_eq!(
        observes,
        [format!("head:{seq}"), format!("since:{seq}")],
        "the first wake starts the cursor at the head; the moved head scans from it"
    );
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
    let declared = content_close::Decide::default().declares().to_vec();
    let fetched = fetched.lock().unwrap();
    assert!(
        !fetched.is_empty()
            && fetched
                .iter()
                .all(|(task, asks)| task == content_close::NAME && *asks == declared),
        "{fetched:?}"
    );
}
