//! `slow-query-check` through the scheduler's own call path: the row composed from its declaration,
//! the engine serving its facts from a served `spira-lc` store, and the source program answered by
//! its double. A slow line over the budget files one incident; a turn over the same offset files none.

use std::sync::{Arc, Mutex};

use deciders::sentinel_wire::{SlowAsk, SlowSeen, Tail, ALARM, EVERY_MS, SLOW_QUERY_READ};
use runtime::taskrig::TaskRig;
use runtime_host::facts::StoreFacts;
use testkit::lc_store::LcStore;

use super::registration;

const DECLARATION: &str = include_str!("../task.toml");
const SLOW_LINE: &str = "1000000\tshow\tcaller\t900\tSELECT 1\n";

fn rig(
    store: &LcStore,
    asks: &Arc<Mutex<Vec<SlowAsk>>>,
    log: &'static str,
) -> (TaskRig, &'static str, runtime::event::EventKind) {
    let (declared, reg) = registration::<deciders::slow_query_check::Decide>(
        DECLARATION,
        &[
            ("SPIRA_SLOW_QUERY_MS", "400"),
            ("SPIRA_METRICS_ENDPOINT", "http://metrics.invalid"),
        ],
    );
    let (_, stream, tick) = task_kernel::decide::boot(&declared.name);
    let asks = asks.clone();
    let rig = TaskRig::new(1, reg)
        .expect("the row boots")
        .with_facts(Arc::new(StoreFacts {
            lc_socket: store.socket().to_path_buf(),
            bound: runtime_host::facts::FETCH_BOUND,
        }))
        .double(SLOW_QUERY_READ, move |input| {
            let ask: SlowAsk = serde_json::from_str(input).expect("the ask is json");
            let from = ask.offset.unwrap_or(0);
            let text = if from == 0 { log } else { "" };
            asks.lock().unwrap().push(ask);
            Ok(serde_json::to_string(&SlowSeen {
                log: Some(Tail {
                    from,
                    end: from.max(log.len() as u64),
                    text: text.into(),
                }),
                spent: Ok(vec![]),
                noted: vec![],
            })
            .unwrap())
        })
        .double(ALARM, |_| Ok(String::new()));
    (rig, stream, tick)
}

fn alarms(rig: &TaskRig) -> Vec<serde_json::Value> {
    rig.requested()
        .iter()
        .filter(|q| q.name == ALARM)
        .map(|q| serde_json::from_str(&q.input).expect("an alarm input is json"))
        .collect()
}

#[test_id(tcqoob6)]
#[test]
fn a_slow_line_over_the_budget_files_one_incident_and_a_second_turn_over_the_same_offset_files_none(
) {
    let store = LcStore::serving("slow-query-check-it");
    let asks = Arc::new(Mutex::new(vec![]));
    let (mut rig, stream, tick) = rig(&store, &asks, SLOW_LINE);
    rig.tick(stream, tick).expect("the tick runs");
    let filed = alarms(&rig);
    assert_eq!(filed.len(), 1, "{filed:?}");
    assert_eq!(filed[0]["raise"]["reference"], "incident:slow-query");
    assert!(
        filed[0]["raise"]["title"]
            .as_str()
            .unwrap()
            .contains("over 400ms"),
        "{filed:?}"
    );

    rig.advance(EVERY_MS).expect("the next wake runs");
    assert_eq!(alarms(&rig).len(), 1, "the second turn files nothing");
    let asked = asks.lock().unwrap().clone();
    assert_eq!(asked.len(), 2, "{asked:?}");
    assert_eq!(asked[0].offset, None);
    assert_eq!(asked[1].offset, Some(SLOW_LINE.len() as u64));
    assert_eq!(asked[1].endpoint, "http://metrics.invalid");
}

#[test_id(tovcy1u)]
#[test]
fn a_source_that_is_down_reaches_the_decider_and_files_nothing() {
    let store = LcStore::serving("slow-query-check-it-down");
    let asks = Arc::new(Mutex::new(vec![]));
    let (rig, stream, tick) = rig(&store, &asks, SLOW_LINE);
    let mut rig = rig.double(SLOW_QUERY_READ, |_| {
        Err("source-disk exited: exit status: 3".into())
    });
    rig.tick(stream, tick).expect("the tick runs");
    assert!(alarms(&rig).is_empty());
    rig.advance(EVERY_MS).expect("the next wake runs");
    assert!(alarms(&rig).is_empty());
}
