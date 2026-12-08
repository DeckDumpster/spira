use std::sync::{Arc, Mutex};

use reconciler::{Mail, Observation, Reminder, ReminderPlan};
use runtime::event::EventKind;
use runtime::taskrig::TaskRig;
use spira_runtime::tasks::a::kit;
use spira_runtime::watchers::standing::suspension_reminders::*;
use spira_runtime::watchers::standing::LookIn;

fn registration() -> runtime::Registration {
    SuspensionReminders {
        values: Default::default(),
    }
    .registration()
}

fn reminder() -> Reminder {
    Reminder {
        marker: "susp-1".into(),
        subject: "suspension due".into(),
        why: "expires today".into(),
        mail: Mail {
            mailbox: "concierge".into(),
            subject: "suspension due".into(),
            kind: "note".into(),
            default: None,
            class: None,
            bead: None,
            body: "b".into(),
        },
    }
}

/// Passes at each of `passes` over a world with one due reminder (which the world stops offering once told), then a world whose clock reads `next`.
fn passes_then(passes: &[u64], next: u64) -> TaskRig {
    let now = Arc::new(Mutex::new(0u64));
    let clock = now.clone();
    let mut r = TaskRig::new(1, registration())
        .unwrap()
        .double(OBSERVE, move |input| {
            let asked: LookIn = serde_json::from_str(input).unwrap();
            let due = if asked.reminded.contains("susp-1") {
                vec![]
            } else {
                vec![reminder()]
            };
            let reminders = ReminderPlan {
                live: ["susp-1".to_string()].into(),
                due,
            };
            Ok(serde_json::to_string(&Observation {
                now_secs: *clock.lock().unwrap(),
                reminders,
                ..Observation::default()
            })
            .unwrap())
        })
        .double(MAIL, |i| Ok(i.into()));
    for at in passes {
        *now.lock().unwrap() = *at;
        r.tick(STREAM, EventKind::new(TICK, "")).unwrap();
        r.clock.advance(1);
    }
    *now.lock().unwrap() = next;
    r
}

#[test_id(trgm48k)]
#[test]
fn the_carry_is_kept_as_rows_and_not_as_one_whole_row() {
    let rows = kit::assert_kept_as_rows(&passes_then(&[1000, 2900], 4700), NAME);
    assert!(rows.iter().any(|r| r == "reminded"), "{rows:?}");
}

#[test_id(t2p2nkm)]
#[test]
fn a_boot_after_a_reminder_went_out_does_not_send_it_again() {
    kit::assert_boot_matches_an_unstopped_run(
        || passes_then(&[1000], 2900),
        registration,
        STREAM,
        EventKind::new(TICK, ""),
    );
}

#[test_id(t504lau)]
#[test]
fn a_repinned_cap_reaches_the_observation_the_next_tick_asks_for() {
    let build = |pool: &str| {
        let boot: std::collections::BTreeMap<String, String> =
            [("SPIRA_MAX_DWARVES".to_string(), pool.to_string())].into();
        let base = spira_runtime::fixture::lookup("7");
        let settings = spira_runtime::Settings::from_lookup(&move |k| {
            boot.get(k).cloned().map_or_else(|| base(k), Ok)
        })
        .unwrap();
        let task = spira_runtime::tasks::all()
            .find(|t| t.name == NAME)
            .unwrap();
        (task.build)(&settings)
    };
    let before = build("4");
    let mut rig = TaskRig::new(1, before).unwrap();
    rig.reopen(build("3")).unwrap();
    rig.tick(STREAM, EventKind::new(TICK, "")).unwrap();
    let asked = rig
        .requested()
        .iter()
        .find(|r| r.name == OBSERVE)
        .expect("the tick asked for an observation");
    let input: LookIn = serde_json::from_str(&asked.input).unwrap();
    assert_eq!(input.values["SPIRA_MAX_DWARVES"], "3");
}

#[test_id(t0ck9re)]
#[test]
fn a_mail_lost_at_a_restart_is_forgotten_and_the_next_pass_sends_it_again() {
    let observed = |at: u64| {
        serde_json::to_string(&Observation {
            now_secs: at,
            reminders: ReminderPlan {
                live: ["susp-1".to_string()].into(),
                due: vec![reminder()],
            },
            ..Observation::default()
        })
        .unwrap()
    };
    let (first, later) = (observed(1000), observed(2900));
    let asked = std::sync::atomic::AtomicUsize::new(0);
    let mut rig = TaskRig::new(1, registration())
        .unwrap()
        .hanging(MAIL)
        .double(OBSERVE, move |_| {
            Ok(
                if asked.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0 {
                    first.clone()
                } else {
                    later.clone()
                },
            )
        });
    rig.tick(STREAM, EventKind::new(TICK, "")).unwrap();
    rig.clock.advance(1);
    let reminded = |rig: &TaskRig| {
        rig.journaled()
            .iter()
            .rev()
            .find(|e| e.stream.0 == STREAM && e.kind.tag == STATE)
            .map(|e| {
                serde_json::from_str::<Book>(&e.kind.body)
                    .unwrap()
                    .reminded
                    .contains("susp-1")
            })
    };
    let mails = |rig: &TaskRig| rig.requested().iter().filter(|q| q.name == MAIL).count();
    assert_eq!((mails(&rig), reminded(&rig)), (1, Some(true)));
    rig.reopen(registration()).unwrap();
    rig.run_until_idle().unwrap();
    assert_eq!(
        reminded(&rig),
        Some(false),
        "the lost mail's reminder is forgotten"
    );
    rig.tick(STREAM, EventKind::new(TICK, "")).unwrap();
    assert_eq!(mails(&rig), 2, "{:?}", rig.requested());
}

#[test_id(t9i08yf)]
#[test]
fn a_mail_that_fails_is_sent_again_after_the_resend_deadline_with_nothing_else_waking_the_task() {
    let look = serde_json::to_string(&Observation {
        now_secs: 1000,
        reminders: ReminderPlan {
            live: ["susp-1".to_string()].into(),
            due: vec![reminder()],
        },
        ..Observation::default()
    })
    .unwrap();
    let settings = spira_runtime::settings::fixture();
    let row = spira_runtime::tasks::all()
        .find(|t| t.name == NAME)
        .unwrap();
    let mut rig = TaskRig::new(1, spira_runtime::waking(row, &settings, registration()))
        .unwrap()
        .with_sweep()
        .double(OBSERVE, move |_| Ok(look.clone()))
        .double(MAIL, |_| Err("mailbox down".into()));
    rig.tick(STREAM, EventKind::new(TICK, "")).unwrap();
    let mails = |rig: &TaskRig| rig.requested().iter().filter(|q| q.name == MAIL).count();
    assert_eq!(mails(&rig), 1);
    rig.advance(RESEND_MS).unwrap();
    assert_eq!(mails(&rig), 2, "{:?}", rig.requested());
}
