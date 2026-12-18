//! `content-drift-check` through the scheduler's own call path: the row composed from its
//! declaration, woken by the messages it declares, its source answered by a double.

use std::sync::{Arc, Mutex};

use deciders::content_drift_check as cd;
use deciders::sentinel_wire::EVERY_MS;
use runtime::event::{StoreChanged, TopicChanged, STORE_STREAM, TOPIC_STREAM};
use runtime::taskrig::TaskRig;

use super::{declared_wake, registration, times_asked, Pins};

const DECLARATION: &str = include_str!("../task.toml");
const CONFIG: &[(&str, &str)] = &[("SPIRA_CONDITIONS_MAX_FILE", "3")];
const SUSTAIN_SECS: i64 = 1800;

/// A rig past its first tick, whose source finds `drifted` beads open against a slack of none.
fn rig(drifted: &'static [&'static str]) -> (TaskRig, Arc<Mutex<Vec<cd::Since>>>) {
    let (declared, reg) = registration::<cd::Decide>(DECLARATION, CONFIG);
    let wake = declared_wake::<cd::Decide>(&declared, &Pins::of(CONFIG, std::path::Path::new("run")));
    let asked = Arc::new(Mutex::new(Vec::new()));
    let heard = asked.clone();
    let rig = TaskRig::new(1, reg.with_wake(wake))
        .expect("the row boots")
        .double(cd::READ, move |input| {
            heard
                .lock()
                .unwrap()
                .push(serde_json::from_str(input).expect("a read is asked in json"));
            Ok(serde_json::to_string(&cd::Seen {
                read: Ok(cd::DriftRead {
                    through: 7,
                    drifted: drifted.iter().map(|s| s.to_string()).collect(),
                    behind: false,
                    due_ms: None,
                }),
                slack: 0,
                sustain_secs: SUSTAIN_SECS,
            })
            .unwrap())
        })
        .double("sentinel-pass.condition", |_| Ok("noted".into()))
        .with_sweep();
    let (_, stream, tick) = task_kernel::decide::boot(cd::NAME);
    let mut rig = rig;
    rig.declare(cd::NAME, stream, tick);
    (rig, asked)
}

/// The passes one message on `topic` starts.
fn said(rig: &mut TaskRig, topic: &str, payload: &str) -> usize {
    let before = times_asked(rig, cd::READ);
    let message = TopicChanged {
        topic: topic.into(),
        payload: payload.into(),
    };
    rig.deliver(TOPIC_STREAM, message.kind()).unwrap();
    rig.advance(EVERY_MS).unwrap();
    times_asked(rig, cd::READ) - before
}

fn moved(from: &str, to: &str) -> String {
    serde_json::json!({ "from": from, "state": to }).to_string()
}

#[test_id(tg4k1wz)]
#[test]
fn only_a_change_to_what_the_check_compares_starts_a_pass() {
    let (mut rig, asked) = rig(&[]);
    rig.advance(24 * 3_600_000).unwrap();
    assert_eq!(times_asked(&rig, cd::READ), 0, "no message, no pass");
    for (rev, key) in ["lifecycle/sp-a", "planning/watermark"].iter().enumerate() {
        let change = StoreChanged {
            rev: rev as u64 + 1,
            keys: vec![key.to_string()],
            reload: false,
            after: None,
            unmoved: vec![],
        };
        rig.deliver(STORE_STREAM, change.kind()).unwrap();
        rig.advance(EVERY_MS).unwrap();
        assert_eq!(times_asked(&rig, cd::READ), 0, "{key}");
    }
    assert_eq!(said(&mut rig, "bead/sp-a/state", &moved("READY", "WORKING")), 0);
    assert_eq!(said(&mut rig, "bead/sp-a/sessions", "{}"), 0);
    assert_eq!(said(&mut rig, "bead/sp-a/state", &moved("SUBMITTED", "LANDED")), 1);
    assert_eq!(said(&mut rig, "bead/sp-a/state", &moved("DROPPED", "READY")), 1);
    assert_eq!(said(&mut rig, "ask/sp-q", r#"{"state":"ANSWERED"}"#), 1);
    assert_eq!(said(&mut rig, "ask/sp-q", ""), 1, "a cleared ask is a closed one");
    assert_eq!(said(&mut rig, "bead/sp-b/content", r#"{"status":"closed"}"#), 1);
    assert_eq!(asked.lock().unwrap().last().unwrap().ids, ["sp-b"]);
    rig.advance(24 * 3_600_000).unwrap();
    assert_eq!(times_asked(&rig, cd::READ), 5, "nothing drifted arms no deadline");
}

#[test_id(tq7n2hd)]
#[test]
fn an_armed_sustain_window_starts_one_pass_and_an_unrelated_message_does_not_disarm_it() {
    let (mut rig, _) = rig(&["sp-a"]);
    assert_eq!(said(&mut rig, "bead/sp-a/state", &moved("SUBMITTED", "LANDED")), 1);
    assert_eq!(said(&mut rig, "bead/sp-b/state", &moved("READY", "WORKING")), 0);
    rig.advance(SUSTAIN_SECS as u64 * 1000).unwrap();
    assert_eq!(times_asked(&rig, cd::READ), 2);
    assert_eq!(times_asked(&rig, "sentinel-pass.condition"), 1);
    rig.advance(24 * 3_600_000).unwrap();
    assert_eq!(times_asked(&rig, cd::READ), 2, "a raised condition arms nothing more");
}

#[test_id(tw5c8mf)]
#[test]
fn a_read_the_store_did_not_answer_is_asked_again_with_nothing_more_heard() {
    let (declared, reg) = registration::<cd::Decide>(DECLARATION, CONFIG);
    let wake = declared_wake::<cd::Decide>(&declared, &Pins::of(CONFIG, std::path::Path::new("run")));
    let reads = Arc::new(Mutex::new(0));
    let seen = reads.clone();
    let mut rig = TaskRig::new(1, reg.with_wake(wake))
        .expect("the row boots")
        .double(cd::READ, move |_| {
            let mut n = seen.lock().unwrap();
            *n += 1;
            let read = match *n {
                1 => Err("cannot tell: deadline".to_string()),
                _ => Ok(cd::DriftRead::default()),
            };
            Ok(serde_json::to_string(&cd::Seen {
                read,
                slack: 0,
                sustain_secs: SUSTAIN_SECS,
            })
            .unwrap())
        })
        .with_sweep();
    let (_, stream, tick) = task_kernel::decide::boot(cd::NAME);
    rig.declare(cd::NAME, stream, tick);
    assert_eq!(said(&mut rig, "ask/sp-q", ""), 2, "the pass and, a gap on, its retry");
    rig.advance(24 * 3_600_000).unwrap();
    assert_eq!(times_asked(&rig, cd::READ), 2, "an answered read arms nothing");
}
