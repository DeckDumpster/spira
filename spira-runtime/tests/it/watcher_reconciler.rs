use std::sync::{Arc, Mutex};

use reconciler::{Check, Group, Mail, Observation, Reminder, ReminderPlan, Remedy, Rules};
use reconciler_engine::core::RawStatus;
use runtime::event::EventKind;
use runtime::taskrig::TaskRig;
use spira_runtime::tasks::a::kit;
use spira_runtime::watchers::reconciler::*;

fn registration() -> runtime::Registration {
    registration_judging_after(3)
}

fn registration_judging_after(effect_passes: u32) -> runtime::Registration {
    Reconciler { interval_ms: 300_000, rules: Rules { now_secs: 0, grace_secs: 1800, effect_passes, shadow_kinds: vec![] }, values: Default::default(), home: "h".into(), stranded_min_age_ms: 300_000 }.registration()
}

fn gap(key: &str, remedy: Remedy) -> Group {
    Group { name: "cockpit".into(), checks: vec![Check { key: key.into(), raw: RawStatus::Gap { desired: "free".into(), observed: "full".into(), since_hint: None }, remedy }] }
}

fn reminder() -> Reminder {
    Reminder { marker: "susp-1".into(), subject: "suspension due".into(), why: "expires today".into(), mail: Mail { mailbox: "concierge".into(), subject: "suspension due".into(), kind: "note".into(), default: None, class: None, bead: None, body: "b".into() } }
}

/// Passes at each of `passes` over a world with one gap under `remedy` and one due reminder (which the world stops offering once told), then a world whose clock reads `next`.
fn passes_then(remedy: Remedy, passes: &[u64], next: u64) -> TaskRig {
    passes_judged_after(3, remedy, passes, next)
}

fn passes_judged_after(effect_passes: u32, remedy: Remedy, passes: &[u64], next: u64) -> TaskRig {
    let now = Arc::new(Mutex::new(0u64));
    let clock = now.clone();
    let mut r = TaskRig::new(1, registration_judging_after(effect_passes)).unwrap()
        .double(OBSERVE, move |input| {
            let asked: ObserveIn = serde_json::from_str(input).unwrap();
            let due = if asked.reminded.contains("susp-1") { vec![] } else { vec![reminder()] };
            let reminders = ReminderPlan { live: ["susp-1".to_string()].into(), due };
            Ok(serde_json::to_string(&Observation { now_secs: *clock.lock().unwrap(), groups: vec![gap("cockpit:/", remedy.clone())], reminders, ..Observation::default() }).unwrap())
        })
        .double(RECORD, |i| Ok(i.into()))
        .double(REMEDY, |i| Ok(i.into()))
        .double(MAIL, |i| Ok(i.into()));
    for at in passes {
        *now.lock().unwrap() = *at;
        r.tick(STREAM, EventKind::new(TICK, "")).unwrap();
        r.clock.advance(1);
    }
    *now.lock().unwrap() = next;
    r
}

fn escalating() -> Remedy {
    Remedy::Escalate
}

fn repairing() -> Remedy {
    Remedy::Command { program: "fix".into(), args: vec![] }
}

fn gap_inside_its_grace() -> TaskRig {
    passes_then(escalating(), &[1000], 2900)
}

fn gap_already_escalated() -> TaskRig {
    passes_then(escalating(), &[1000, 2900], 4700)
}

#[test_id(trgm48k)]
#[test]
fn the_carry_is_kept_as_rows_and_not_as_one_whole_row() {
    let rows = kit::assert_kept_as_rows(&passes_then(escalating(), &[1000, 2900], 4700), NAME);
    for k in ["state/cockpit:/", "alerted/cockpit:/", "reminded"] {
        assert!(rows.iter().any(|r| r == k), "{k} missing from {rows:?}");
    }
    let rows = kit::assert_kept_as_rows(&passes_then(repairing(), &[1000, 2900], 4700), NAME);
    assert!(rows.iter().any(|r| r == "pending/cockpit:/"), "{rows:?}");
}

#[test_id(tbqpv3p)]
#[test]
fn the_state_a_no_effect_note_named_is_kept_so_a_standing_gap_is_not_noted_again() {
    let rig = passes_judged_after(1, repairing(), &[1000, 2900, 3000, 3100, 3200, 3300, 3400, 3500, 3600, 3700, 3800], 4000);
    let rows = kit::assert_kept_as_rows(&rig, NAME);
    assert!(rows.iter().any(|r| r == "noted/cockpit:/"), "{rows:?}");
    let notes = rig.requested().iter().filter(|q| q.name == MAIL && q.input.contains("had no effect")).count();
    assert_eq!(notes, 1, "{:?}", rig.requested());
}

#[test_id(t2p2nkm)]
#[test]
fn a_boot_escalates_a_gap_whose_grace_began_before_it() {
    kit::assert_boot_matches_an_unstopped_run(gap_inside_its_grace, registration, STREAM, EventKind::new(TICK, ""));
}

#[test_id(twb86fk)]
#[test]
fn a_boot_does_not_escalate_a_gap_that_was_already_escalated() {
    kit::assert_boot_matches_an_unstopped_run(gap_already_escalated, registration, STREAM, EventKind::new(TICK, ""));
}

#[test_id(t504lau)]
#[test]
fn a_repinned_cap_reaches_the_observation_the_next_tick_asks_for() {
    let build = |pool: &str| {
        let boot: std::collections::BTreeMap<String, String> = [("SPIRA_MAX_DWARVES".to_string(), pool.to_string())].into();
        let base = spira_runtime::fixture::lookup("7");
        let settings = spira_runtime::Settings::from_lookup(&move |k| boot.get(k).cloned().map_or_else(|| base(k), Ok)).unwrap();
        let task = spira_runtime::tasks::all().find(|t| t.name == NAME).unwrap();
        (task.build)(&settings)
    };
    let before = build("4");
    let mut rig = TaskRig::new(1, before).unwrap();
    rig.reopen(build("3")).unwrap();
    rig.tick(STREAM, EventKind::new(TICK, "")).unwrap();
    let asked = rig.requested().iter().find(|r| r.name == OBSERVE).expect("the tick asked for an observation");
    let input: ObserveIn = serde_json::from_str(&asked.input).unwrap();
    assert_eq!(input.values["SPIRA_MAX_DWARVES"], "3");
}

#[test_id(t0ck9re)]
#[test]
fn a_mail_lost_at_a_restart_is_forgotten_and_the_next_pass_sends_it_again() {
    let observed = serde_json::to_string(&Observation { now_secs: 2900, groups: vec![gap("cockpit:/", escalating())], ..Observation::default() }).unwrap();
    let first = serde_json::to_string(&Observation { now_secs: 1000, groups: vec![gap("cockpit:/", escalating())], ..Observation::default() }).unwrap();
    let asked = std::sync::atomic::AtomicUsize::new(0);
    let mut rig = TaskRig::new(1, registration())
        .unwrap()
        .hanging(MAIL)
        .double(OBSERVE, move |_| Ok(if asked.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0 { first.clone() } else { observed.clone() }))
        .double(RECORD, |i| Ok(i.into()));
    for _ in 0..2 {
        rig.tick(STREAM, EventKind::new(TICK, "")).unwrap();
        rig.clock.advance(1);
    }
    let alerted = |rig: &TaskRig| rig.journaled().iter().rev().find(|e| e.stream.0 == STREAM && e.kind.tag == STATE).map(|e| serde_json::from_str::<reconciler::Book>(&e.kind.body).unwrap().alerted.contains_key("cockpit:/"));
    let mails = |rig: &TaskRig| rig.requested().iter().filter(|q| q.name == MAIL).count();
    assert_eq!((mails(&rig), alerted(&rig)), (1, Some(true)));
    rig.reopen(registration()).unwrap();
    rig.run_until_idle().unwrap();
    assert_eq!(alerted(&rig), Some(false), "the lost mail's alert is forgotten");
    rig.tick(STREAM, EventKind::new(TICK, "")).unwrap();
    assert_eq!(mails(&rig), 2, "{:?}", rig.requested());
}
