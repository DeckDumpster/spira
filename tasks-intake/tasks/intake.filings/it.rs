//! `intake.filings` through the scheduler's own call path: its row as the host composes it, the
//! engine fetching the live list it declares from a served `spira-lc` store, and the outbox
//! read, the filing and the acknowledgement answered by doubles.

#[macro_use]
extern crate spira_test_id;

use std::collections::BTreeMap;
use std::sync::Arc;

use runtime::taskrig::TaskRig;
use runtime_host::facts::StoreFacts;
use tasks_intake::intake_filings as f;
use testkit::lc_store::LcStore;

fn pinned() -> BTreeMap<String, String> {
    f::KEYS
        .iter()
        .map(|k| {
            let v = if *k == f::CADENCE_KEY {
                "60"
            } else {
                "h=ssh-h:home-h"
            };
            (k.to_string(), v.to_string())
        })
        .collect()
}

fn one_filing_in_the_outbox(_: &str) -> Result<String, String> {
    let host = f::Host {
        name: "h".into(),
        ssh: "ssh-h".into(),
        home: "home-h".into(),
    };
    let snap = f::Snapshot {
        hosts: vec![host],
        outbox: [(
            "h".to_string(),
            Ok(vec![f::Outboxed {
                name: "a.json".into(),
                filing: Ok(f::Filing {
                    class: "lint".into(),
                    action: "open".into(),
                    repo: "r".into(),
                    title: "t".into(),
                    body: "b".into(),
                }),
            }]),
        )]
        .into(),
    };
    serde_json::to_string(&snap).map_err(|e| e.to_string())
}

#[test_id(t8l3cr1)]
#[test]
fn a_filing_in_the_outbox_is_filed_and_the_store_records_the_live_read_under_the_task() {
    let store = LcStore::serving("intake-filings-it");
    let mut rig = TaskRig::new(1, f::registration(&pinned(), false))
        .expect("the row boots")
        .with_facts(Arc::new(StoreFacts {
            lc_socket: store.socket().to_path_buf(),
            bound: runtime_host::facts::FETCH_BOUND,
        }))
        .double(f::OBSERVE, one_filing_in_the_outbox)
        .double(f::FILE, |_| {
            serde_json::to_string(&f::Filed {
                key: "h/lint".into(),
                id: "bd-1".into(),
            })
            .map_err(|e| e.to_string())
        })
        .double(f::ACK, |_| Ok("h/a.json".into()))
        .double(f::APPEND, |_| Ok("bd-1".into()));
    let (_, stream, tick) = f::boot();
    rig.tick(stream, tick).expect("the tick runs");
    let asked: Vec<(String, String)> = rig
        .requested()
        .iter()
        .map(|q| (q.name.clone(), q.key.clone()))
        .collect();
    assert!(
        asked.contains(&(f::FILE.to_string(), "h/a.json".to_string())),
        "no bead filed for the outbox file: {asked:?}"
    );
    let read: serde_json::Value =
        serde_json::from_str(&store.ok(&["task-reads"])).expect("task-reads is json");
    assert!(
        read[f::NAME].to_string().contains("lifecycle/"),
        "no read recorded under {}: {read}",
        f::NAME
    );
}
