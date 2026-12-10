//! `intake.gh_closeout` through the scheduler's own call path: its row as the host composes it,
//! the engine fetching the pending read from a served `spira-lc` store, and the halt probe and
//! the drain answered by doubles.

#[macro_use]
extern crate spira_test_id;

use std::collections::BTreeMap;
use std::sync::Arc;

use decider::{Ask, Facts};
use runtime::facts::FactSource;
use runtime::taskrig::TaskRig;
use runtime_host::facts::StoreFacts;
use tasks_intake::intake_gh_closeout as g;
use testkit::lc_store::LcStore;

fn pinned() -> BTreeMap<String, String> {
    g::KEYS
        .iter()
        .map(|k| {
            (
                k.to_string(),
                if *k == g::CADENCE_KEY {
                    "30".into()
                } else {
                    format!("{k}-value")
                },
            )
        })
        .collect()
}

/// The store's facts, its pending read answered as one close-out when the served fixture, which
/// has no content store to enqueue one from, holds none: the read is still made under the task's name.
struct OnePending(StoreFacts);

impl FactSource for OnePending {
    fn fetch(&self, task: &str, asks: &[Ask]) -> Result<Facts, String> {
        let mut facts = self.0.fetch(task, asks)?;
        facts.reads.insert(
            g::PENDING.into(),
            r#"[{"bead_id":"sp-landed","external_ref":"github:org/app#5","outcome_state":"LANDED","sha":"0123456","ask_id":null,"attempts":0}]"#.into(),
        );
        Ok(facts)
    }
}

#[test_id(t94e241)]
#[test]
fn a_pending_closeout_is_drained_and_the_store_records_the_pending_read_under_the_task() {
    let store = LcStore::serving("intake-gh-closeout-it");
    let mut rig = TaskRig::new(1, g::registration(&pinned()))
        .expect("the row boots")
        .with_facts(Arc::new(OnePending(StoreFacts {
            lc_socket: store.socket().to_path_buf(),
            bound: runtime_host::facts::FETCH_BOUND,
        })))
        .double(g::OBSERVE, |_| Ok(r#"{"halted":false}"#.into()))
        .double(g::DRAIN, |_| Ok("drained".into()));
    let (_, stream, tick) = g::boot();
    rig.tick(stream, tick).expect("the tick runs");
    let asked: Vec<String> = rig.requested().iter().map(|q| q.name.clone()).collect();
    assert!(
        asked.contains(&g::DRAIN.to_string()),
        "no drain asked: {asked:?}"
    );
    let drain = rig
        .requested()
        .iter()
        .find(|q| q.name == g::DRAIN)
        .expect("drain")
        .clone();
    assert_eq!(drain.key, "gh-closeout/sp-landed:0");
    let read: serde_json::Value =
        serde_json::from_str(&store.ok(&["task-reads"])).expect("task-reads is json");
    assert!(
        read[g::NAME].to_string().contains("gh-closeout"),
        "no read recorded under {}: {read}",
        g::NAME
    );
}
