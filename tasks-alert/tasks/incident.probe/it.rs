//! `incident.probe` through the scheduler's own call path: its registration with the pinned run
//! directory, the look at the last attempt answered by a double, one turn through the engine.

#[macro_use]
extern crate spira_test_id;

use std::collections::BTreeMap;

use runtime::taskrig::TaskRig;
use tasks_alert::incident_probe as p;

fn pinned() -> BTreeMap<String, String> {
    p::KEYS
        .iter()
        .map(|k| (k.to_string(), "nowhere/run".to_string()))
        .collect()
}

#[test_id(tr2h9wa)]
#[test]
fn a_tick_through_the_engine_asks_the_look_and_then_one_send_keyed_by_the_tick() {
    let mut rig = TaskRig::new(3, p::registration(&pinned()))
        .expect("the row boots")
        .double(p::OBSERVE, |_| {
            Ok(serde_json::to_string(&p::Snapshot::default()).unwrap())
        })
        .double(p::SEND, |_| Ok("probe delivered as m1".into()));
    let (_, stream, tick) = p::boot();
    rig.tick(stream, tick).expect("the tick runs");
    let sends: Vec<_> = rig.requested().iter().filter(|q| q.name == p::SEND).collect();
    let [send] = &sends[..] else {
        panic!("expected one send: {:?}", rig.requested())
    };
    assert!(send.key.starts_with("incident_probe/") && send.key.len() > "incident_probe/".len());
    assert!(send.journaled);
    let look = rig.requested().iter().find(|q| q.name == p::OBSERVE).expect("a look");
    assert!(!look.journaled);
}
