//! `mail.answers` through the scheduler's own call path: its row's registration, a delivery
//! heard from another stream waking it, the observe answered by a double over the maildir, each
//! step asked and its answer recorded in the ledger.

#[macro_use]
extern crate spira_test_id;

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};

use runtime::event::EventKind;
use runtime::taskrig::TaskRig;
use tasks_reconcile::mail_reconcile as mail_answers;

fn pinned() -> BTreeMap<String, String> {
    [
        (mail_answers::CADENCE_KEY, "60"),
        ("SPIRA_MAIL", "mail-pin"),
        ("SPIRA_DB", "db-pin"),
        ("SPIRA_RUN", "run-pin"),
        ("SPIRA_BDQ_CONN_RETRIES", "5"),
        (mail_answers::READERS_KEY, "ann"),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_string(), v.to_string()))
    .collect()
}

#[test_id(t8x94ed)]
#[test]
fn a_delivery_observes_the_unread_mail_and_a_wake_applies_a_reply_step_by_step_through_the_ledger()
{
    let reply = mail_answers::Reply {
        key: "m1".into(),
        actor: "ann".into(),
        body: "yes".into(),
        orig: Some(mail_answers::Orig {
            bead: "sp-ask1".into(),
            kind: "question".into(),
            work_bead: "sp-work1".into(),
            subject: "Ship?".into(),
        }),
        ..mail_answers::Reply::default()
    };
    let mut rig = TaskRig::new(1, mail_answers::registration(&pinned()))
        .expect("the row boots")
        .double(mail_answers::OBSERVE, move |input| {
            let asked: mail_answers::ObserveIn =
                serde_json::from_str(input).map_err(|e| e.to_string())?;
            let replies = if asked.mail_only {
                vec![]
            } else {
                vec![reply.clone()]
            };
            serde_json::to_string(&mail_answers::Snapshot {
                replies,
                ..mail_answers::Snapshot::default()
            })
            .map_err(|e| e.to_string())
        })
        .double(mail_answers::CLOSE, step)
        .double(mail_answers::LIFT, step)
        .double(mail_answers::ANSWER, step)
        .double(mail_answers::MARK, |_| Ok(String::new()));
    let (_, stream, tick) = mail_answers::boot();
    rig.deliver("task.mail.sender", EventKind::new("mail.arrived", ""))
        .expect("the delivery is heard");
    let observed = |rig: &TaskRig| -> Vec<bool> {
        rig.requested()
            .iter()
            .filter(|q| q.name == mail_answers::OBSERVE)
            .map(|q| {
                serde_json::from_str::<mail_answers::ObserveIn>(&q.input)
                    .expect("an observe input is json")
                    .mail_only
            })
            .collect()
    };
    assert_eq!(observed(&rig), [true], "{:?}", rig.requested());
    rig.tick(stream, tick).expect("the tick runs");
    assert_eq!(observed(&rig), [true, false]);
    let asked = |name: &str| rig.requested().iter().filter(|q| q.name == name).count();
    assert_eq!(
        [
            mail_answers::CLOSE,
            mail_answers::LIFT,
            mail_answers::ANSWER
        ]
        .map(asked),
        [1, 1, 1]
    );
    let steps_of = |names: &[&str]| -> Vec<String> {
        rig.requested()
            .iter()
            .filter(|q| names.contains(&q.name.as_str()))
            .map(|q| {
                serde_json::from_str::<mail_answers::Job>(&q.input)
                    .expect("a step input is json")
                    .step
            })
            .collect()
    };
    let asked = steps_of(&[
        mail_answers::CLOSE,
        mail_answers::LIFT,
        mail_answers::ANSWER,
    ]);
    assert_eq!(asked.len(), 3);
    assert_eq!(
        steps_of(&[mail_answers::MARK]),
        asked,
        "each step is recorded in the ledger once it answers"
    );
}

/// A step's runner answers `key/step`.
fn step(input: &str) -> Result<String, String> {
    let job: mail_answers::Job = serde_json::from_str(input).map_err(|e| e.to_string())?;
    Ok(format!("{}/{}", job.key, job.step))
}

#[test_id(tk8ait9)]
#[test]
fn a_step_the_ledger_records_is_not_asked_again_on_the_next_wake_and_a_complete_reply_is_not_read()
{
    let ledger: Arc<Mutex<BTreeSet<String>>> = Arc::default();
    let reply = mail_answers::Reply {
        key: "m1".into(),
        actor: "ann".into(),
        body: "yes".into(),
        orig: Some(mail_answers::Orig {
            bead: "sp-ask1".into(),
            kind: "question".into(),
            work_bead: "sp-work1".into(),
            subject: "Ship?".into(),
        }),
        ..mail_answers::Reply::default()
    };
    let (read, written) = (ledger.clone(), ledger.clone());
    let mut rig = TaskRig::new(1, mail_answers::registration(&pinned()))
        .expect("the row boots")
        .double(mail_answers::OBSERVE, move |_| {
            let done = read.lock().unwrap().clone();
            let replies = if done.contains("complete") {
                vec![]
            } else {
                vec![mail_answers::Reply {
                    done,
                    ..reply.clone()
                }]
            };
            serde_json::to_string(&mail_answers::Snapshot {
                replies,
                ..mail_answers::Snapshot::default()
            })
            .map_err(|e| e.to_string())
        })
        .double(mail_answers::CLOSE, |input| step(input))
        .double(mail_answers::LIFT, |input| step(input))
        .double(mail_answers::ANSWER, |input| step(input))
        .double(mail_answers::MARK, move |input| {
            let job: mail_answers::Job = serde_json::from_str(input).map_err(|e| e.to_string())?;
            written.lock().unwrap().insert(job.step);
            Ok(String::new())
        });
    let (_, stream, tick) = mail_answers::boot();
    rig.tick(stream, tick.clone()).expect("the first wake runs");
    let asked = |rig: &TaskRig| {
        [
            mail_answers::CLOSE,
            mail_answers::LIFT,
            mail_answers::ANSWER,
            mail_answers::MARK,
        ]
        .map(|name| rig.requested().iter().filter(|q| q.name == name).count())
    };
    assert_eq!(asked(&rig), [1, 1, 1, 3]);
    rig.tick(stream, tick.clone())
        .expect("the second wake runs");
    assert_eq!(
        asked(&rig),
        [1, 1, 1, 4],
        "only the reply's complete mark is new"
    );
    rig.tick(stream, tick).expect("the third wake runs");
    assert_eq!(
        asked(&rig),
        [1, 1, 1, 4],
        "a complete reply is no longer read"
    );
}
