//! `asks.verify` through the scheduler's own call path: its row's registration, the engine
//! fetching the open asks it declares from a served `spira-lc` store under the task's name, the
//! check answered by a `TaskRig` double standing in for the worker program, and the close asked.

#[macro_use]
extern crate spira_test_id;

use std::collections::BTreeMap;
use std::sync::Arc;

use decider::{Ask, Facts};
use runtime::facts::FactSource;
use runtime::taskrig::TaskRig;
use runtime_host::facts::{StoreFacts, FETCH_BOUND};
use serde_json::json;
use tasks_reconcile::asks_verify;
use testkit::lc_store::LcStore;

fn pinned() -> BTreeMap<String, String> {
    [
        (asks_verify::CADENCE_KEY, "900"),
        ("SPIRA_DB", "db-pin"),
        (asks_verify::LABEL_KEY, "ask-pin"),
        (asks_verify::TIMEOUT_KEY, "9"),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_string(), v.to_string()))
    .collect()
}

/// The store's facts, with the content list the served store cannot print (it has no content
/// database) played as the store prints it over one open ask carrying a check. The read still
/// goes to the store first, under the task's name.
struct OpenAsk(StoreFacts);

impl FactSource for OpenAsk {
    fn fetch(&self, task: &str, asks: &[Ask]) -> Result<Facts, String> {
        let listed = json!([{
            "id": "sp-ask1",
            "issue_type": "task",
            "labels": ["ask-pin", "work-bead:sp-work1"],
            "description": "Is it done?\nVERIFY: true",
        }]);
        let _ = self.0.fetch(task, asks);
        Ok(Facts {
            reads: [(asks_verify::ASKS.to_string(), listed.to_string())].into(),
            ..Facts::default()
        })
    }
}

#[test_id(t22reyj)]
#[test]
fn an_open_ask_whose_check_passes_is_asked_closed_and_the_store_records_the_read_under_the_task() {
    let store = LcStore::serving("asks-verify-it");
    store.ok(&["create-bead", "sp-work1", "--repo", "spira", "--ready"]);
    let socket = store.socket().to_path_buf();
    let mut rig = TaskRig::new(1, asks_verify::registration(&pinned()))
        .expect("the row boots")
        .with_facts(Arc::new(OpenAsk(StoreFacts {
            lc_socket: store.socket().to_path_buf(),
            bound: FETCH_BOUND,
        })))
        .double(asks_verify::CHECK, |input| {
            let job: asks_verify::Job = serde_json::from_str(input).map_err(|e| e.to_string())?;
            serde_json::to_string(&asks_verify::CheckOutcome {
                id: job.id,
                rc: 0,
                output: "ok".into(),
            })
            .map_err(|e| e.to_string())
        })
        .double(asks_verify::STORE_CALL, move |input| {
            spira_store::lc_call::as_task(asks_verify::NAME, || {
                runtime_host::facts::store_call(&socket, FETCH_BOUND, input)
            })
        })
        .double(asks_verify::WITHDRAW, |input| {
            let job: asks_verify::Job = serde_json::from_str(input).map_err(|e| e.to_string())?;
            Ok(format!("{}/{}", job.id, job.work))
        })
        .double(asks_verify::CLOSE, |input| {
            let job: asks_verify::Job = serde_json::from_str(input).map_err(|e| e.to_string())?;
            Ok(job.id)
        });
    let (_, stream, tick) = asks_verify::boot();
    rig.tick(stream, tick).expect("the tick runs");
    let closes: Vec<asks_verify::Job> = rig
        .requested()
        .iter()
        .filter(|q| q.name == asks_verify::CLOSE)
        .map(|q| serde_json::from_str(&q.input).expect("a close input is json"))
        .collect();
    assert_eq!(closes.len(), 1, "{:?}", rig.requested());
    assert_eq!(closes[0].id, "sp-ask1");
    assert!(closes[0].reason.contains("VERIFY check now passes: true"));
    let checks: Vec<asks_verify::Job> = rig
        .requested()
        .iter()
        .filter(|q| q.name == asks_verify::CHECK)
        .map(|q| serde_json::from_str(&q.input).expect("a check input is json"))
        .collect();
    assert_eq!((checks.len(), checks[0].timeout_secs), (1, 9));
    let withdraws: Vec<asks_verify::Job> = rig
        .requested()
        .iter()
        .filter(|q| q.name == asks_verify::WITHDRAW)
        .map(|q| serde_json::from_str(&q.input).expect("a withdraw input is json"))
        .collect();
    assert_eq!(
        withdraws
            .iter()
            .map(|w| (w.id.as_str(), w.work.as_str()))
            .collect::<Vec<_>>(),
        [("sp-ask1", "sp-work1")],
        "{:?}",
        rig.requested()
    );
    let read: serde_json::Value =
        serde_json::from_str(&store.ok(&["task-reads"])).expect("task-reads is json");
    let prefixes: Vec<&str> = read["asks.verify"]
        .as_array()
        .unwrap_or_else(|| panic!("no read recorded under asks.verify: {read}"))
        .iter()
        .filter_map(|p| p.as_str())
        .collect();
    assert!(prefixes.contains(&"lifecycle/"), "{read}");
}
