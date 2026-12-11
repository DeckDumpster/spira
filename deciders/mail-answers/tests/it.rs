//! `mail.answers` through the scheduler's own call path: the row composed from its directory's
//! declaration alone, a delivery heard from another stream waking it, the observe answered by a
//! double over the maildir, each step asked and its answer recorded in the ledger; and a reply
//! half applied when the scheduler restarted, finished with each step made once.

use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};

use deciders::mail_answers::{
    Decide, Job, Orig, ObserveIn, Reply, Snapshot, ANSWER, ARRIVED, CADENCE_KEY, CLOSE, INBOX, LIFT, MARK,
    NAME, NOTE, OBSERVE, READERS_KEY, RETRIES_KEY,
};
use runtime::event::{EventKind, Registration};
use runtime::taskrig::TaskRig;

use super::registration_with_row;

const DECLARATION: &str = include_str!("../task.toml");
const ROW: &str = include_str!("../row.toml");

fn config() -> Vec<(&'static str, &'static str)> {
    vec![
        (CADENCE_KEY, "60"),
        ("SPIRA_MAIL", "mail-pin"),
        ("SPIRA_DB", "db-pin"),
        (RETRIES_KEY, "5"),
        (READERS_KEY, "ann"),
    ]
}

fn row() -> Registration {
    registration_with_row::<Decide>(DECLARATION, ROW, &config()).1
}

fn boot() -> (&'static str, EventKind) {
    let declared = registration_with_row::<Decide>(DECLARATION, ROW, &config()).0;
    let (_, stream, tick) = task_kernel::decide::boot_on(
        &declared.name,
        declared.stream.as_deref(),
        declared.tick.as_deref(),
    );
    (stream, tick)
}

fn reply() -> Reply {
    Reply {
        key: "m1".into(),
        actor: "ann".into(),
        body: "yes".into(),
        orig: Some(Orig {
            bead: "sp-ask1".into(),
            kind: "question".into(),
            work_bead: "sp-work1".into(),
            subject: "Ship?".into(),
        }),
        ..Reply::default()
    }
}

/// A step's runner answers `key/step`.
fn step(input: &str) -> Result<String, String> {
    let job: Job = serde_json::from_str(input).map_err(|e| e.to_string())?;
    Ok(format!("{}/{}", job.key, job.step))
}

/// The ledger the program keeps: a mark records its step, and the observe reads it back.
type Ledger = Arc<Mutex<BTreeSet<String>>>;

/// Every step request made, by name and step: what each life of the row asked.
type Made = Arc<Mutex<Vec<(String, String)>>>;

/// The row over a maildir holding one reply and a ledger; `failing` is a step name that is refused
/// while `refused` is set.
fn rig(ledger: &Ledger, made: &Made, refused: Arc<Mutex<bool>>, failing: &'static str) -> TaskRig {
    let read = ledger.clone();
    let written = ledger.clone();
    let mut rig = TaskRig::new(1, row())
        .expect("the row boots")
        .double(OBSERVE, move |input| {
            let asked: ObserveIn = serde_json::from_str(input).map_err(|e| e.to_string())?;
            let done = read.lock().unwrap().clone();
            let replies = if asked.mail_only || done.contains("complete") {
                vec![]
            } else {
                vec![Reply { done, ..reply() }]
            };
            serde_json::to_string(&Snapshot { replies, ..Snapshot::default() }).map_err(|e| e.to_string())
        })
        .double(MARK, move |input| {
            let job: Job = serde_json::from_str(input).map_err(|e| e.to_string())?;
            written.lock().unwrap().insert(job.step);
            Ok(String::new())
        })
        .double(INBOX, step);
    for name in [NOTE, CLOSE, LIFT, ANSWER] {
        let made = made.clone();
        let refused = refused.clone();
        rig = rig.double(name, move |input| {
            let job: Job = serde_json::from_str(input).map_err(|e| e.to_string())?;
            if name == failing && *refused.lock().unwrap() {
                return Err(format!("{}: refused", job.key));
            }
            made.lock().unwrap().push((name.to_string(), job.step.clone()));
            step(input)
        });
    }
    rig
}

fn count(made: &Made, name: &str) -> usize {
    made.lock().unwrap().iter().filter(|(n, _)| n == name).count()
}

#[test_id(tj3r8ne)]
#[test]
fn the_directory_alone_declares_the_stream_the_pools_and_every_request_the_row_asks() {
    let (declared, _) = registration_with_row::<Decide>(DECLARATION, ROW, &config());
    assert_eq!(declared.name, NAME);
    assert_eq!(declared.stream.as_deref(), Some("task.mail.answers"));
    assert_eq!(declared.period, None, "a task runs on a cause, not on a period");
    assert_eq!(
        declared.effects,
        [OBSERVE, NOTE, CLOSE, LIFT, ANSWER, INBOX, MARK, "watch.publish"]
    );
    for store in [OBSERVE, NOTE, CLOSE, LIFT, ANSWER] {
        assert_eq!(declared.pools.get(store), Some(&task_declaration::Pool::Store), "{store}");
    }
    for host in [INBOX, MARK] {
        assert_eq!(declared.pools.get(host), None, "{host} runs in the host pool");
    }
}

#[test_id(txd2b6f)]
#[test]
fn the_row_wakes_on_the_mailbox_directories_under_the_mail_root_and_hears_a_delivery() {
    use decider::{Decider, Watch};
    assert_eq!(Decide::WATCHES, [Watch::PathTreeTo("SPIRA_MAIL", 2)]);
    assert_eq!(Decide::HEARS, [ARRIVED]);
}

#[test_id(ts5y1mk)]
#[test]
fn a_delivery_observes_the_unread_mail_and_a_wake_applies_a_reply_step_by_step_through_the_ledger() {
    let (ledger, made) = (Ledger::default(), Made::default());
    let mut rig = rig(&ledger, &made, Arc::default(), "");
    let (stream, tick) = boot();
    rig.deliver("task.mail.sender", EventKind::new(ARRIVED, "")).expect("the delivery is heard");
    let observed = |rig: &TaskRig| -> Vec<bool> {
        rig.requested()
            .iter()
            .filter(|q| q.name == OBSERVE)
            .map(|q| serde_json::from_str::<ObserveIn>(&q.input).expect("an observe input is json").mail_only)
            .collect()
    };
    assert_eq!(observed(&rig), [true], "{:?}", rig.requested());
    rig.tick(stream, tick).expect("the tick runs");
    assert_eq!(observed(&rig), [true, false]);
    assert_eq!([CLOSE, LIFT, ANSWER].map(|n| count(&made, n)), [1, 1, 1]);
    let marked: BTreeSet<String> = ledger.lock().unwrap().clone();
    let steps: BTreeSet<String> = made.lock().unwrap().iter().map(|(_, s)| s.clone()).collect();
    assert!(marked.is_superset(&steps), "each step is recorded once it answers: {marked:?} vs {steps:?}");
}

#[test_id(tq4e9ct)]
#[test]
fn a_step_the_ledger_records_is_not_asked_again_on_the_next_wake_and_a_complete_reply_is_not_read() {
    let (ledger, made) = (Ledger::default(), Made::default());
    let mut rig = rig(&ledger, &made, Arc::default(), "");
    let (stream, tick) = boot();
    rig.tick(stream, tick.clone()).expect("the first wake runs");
    let asked = |rig: &TaskRig| {
        [CLOSE, LIFT, ANSWER, MARK].map(|n| rig.requested().iter().filter(|q| q.name == n).count())
    };
    assert_eq!(asked(&rig), [1, 1, 1, 3]);
    rig.tick(stream, tick.clone()).expect("the second wake runs");
    assert_eq!(asked(&rig), [1, 1, 1, 4], "only the reply's complete mark is new");
    rig.tick(stream, tick).expect("the third wake runs");
    assert_eq!(asked(&rig), [1, 1, 1, 4], "a complete reply is no longer read");
}

#[test_id(t0v7p2h)]
#[test]
fn a_reply_half_applied_when_the_scheduler_restarted_is_finished_with_each_step_made_once() {
    let (ledger, made) = (Ledger::default(), Made::default());
    let refused = Arc::new(Mutex::new(true));
    let mut first = rig(&ledger, &made, refused.clone(), LIFT);
    let (stream, tick) = boot();
    first.tick(stream, tick.clone()).expect("the first life runs");
    let before: Vec<String> = made.lock().unwrap().iter().map(|(n, _)| n.clone()).collect();
    assert!(before.contains(&CLOSE.to_string()), "{before:?}");
    assert!(!before.contains(&LIFT.to_string()), "the refused step is not made: {before:?}");
    assert!(ledger.lock().unwrap().contains("close"), "the step made is in the ledger");

    *refused.lock().unwrap() = false;
    let mut second = rig(&ledger, &made, refused, LIFT);
    second.tick(stream, tick).expect("the second life runs");
    let steps = |name: &str| -> Vec<String> {
        made.lock().unwrap().iter().filter(|(n, _)| n == name).map(|(_, s)| s.clone()).collect()
    };
    assert_eq!([CLOSE, LIFT, ANSWER].map(|n| steps(n).len()), [1, 1, 1], "{:?}", made.lock().unwrap());
}

#[test_id(t4p7o39)]
#[test]
fn the_published_mail_and_sequence_the_earlier_release_journaled_are_what_the_first_pass_observes_over() {
    use runtime::journal::{Journal, StateRow, Turn};
    let (stream, tick) = boot();
    let mut rig = TaskRig::new(1, row())
        .expect("the row boots")
        .double(OBSERVE, |_| Ok(serde_json::to_string(&Snapshot::default()).unwrap_or_default()));
    let state = |skey: &str, value: &str| StateRow {
        task: NAME.into(),
        skey: skey.into(),
        value: value.into(),
        at: 0,
    };
    rig.journal
        .commit(&Turn {
            state: vec![
                state("published/ann/m1", r#"{"key":"ann/m1","value":{"subject":"hello"}}"#),
                state("seq", "7"),
            ],
            tasks: [NAME.to_string()].into(),
            ..Turn::default()
        })
        .expect("the carry is stored");
    rig.reopen(row()).expect("the runtime restarts");
    rig.tick(stream, tick).expect("the first pass runs");
    let observe = rig
        .requested()
        .iter()
        .find(|q| q.name == OBSERVE)
        .map(|q| serde_json::from_str::<ObserveIn>(&q.input).expect("an observe input is json"))
        .expect("the pass observes");
    assert_eq!(
        observe.published.get("ann").and_then(|m| m.get("m1")),
        Some(&serde_json::json!({"subject": "hello"})),
        "the observe is handed what the earlier release published"
    );
}
