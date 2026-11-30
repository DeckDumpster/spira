//! T1–T6 for `inbox.notify` (contract `wiki/projects/spira/designs/tasks/inbox-notify.md`). The
//! behaviour tests are red until the task is ported: the stub's `decide` panics, the rig
//! quarantines the stream, and `assert_healthy` turns that into the failure.

use std::sync::{Arc, Mutex};

use runtime::engine::LastOutcome;
use runtime::event::EFFECT_REQUESTED;
use runtime::taskrig::{assert_silent_tick, effects_runnable, TaskRig};
use runtime::units::UNIT_START;
use spira_runtime::tasks::d::acceptance as acc;
use spira_runtime::tasks::e::inbox_notify::*;

const MIN: u64 = 60_000;

fn config() -> Config {
    Config { actionable: "FAIL|DEGRADED".into(), health_timeout_s: 10, notify_age_s: 1800, instance: "prod".into(), run: "r".into(), watchers: "h/spira/watchers".into(), watchers_overlay: String::new(), mail_readers: "concierge".into(), mail_unread_age_s: 1800, mail: "m".into() }
}

fn row(name: &str, lines: u64, cursor: u64, unread: &[&str]) -> RowView {
    RowView { name: name.into(), kind: "log".into(), lines, cursor, unread: unread.iter().map(|s| s.to_string()).collect(), pending: None, unhealthy: None }
}

/// Every cursor at its line count, the extern unit active and healthy.
fn caught_up() -> Snapshot {
    Snapshot {
        now: 0,
        halted: false,
        rows: vec![row("gate", 40, 40, &[]), row("mail-deliver", 3, 3, &[])],
        units: [("spira-mail-deliver-prod.service".to_string(), ("active".to_string(), 0))].into(),
        health: [("mail-deliver".to_string(), Health::Ok)].into(),
        mail_health: Some(0),
    }
}

fn stale() -> Snapshot {
    let mut s = caught_up();
    s.rows[0] = row("gate", 41, 40, &["[2026-11-03T00:00:00Z] gate FAIL test-x.sh"]);
    s
}

fn degraded() -> Snapshot {
    let mut s = caught_up();
    s.health.insert("mail-deliver".into(), Health::Degraded("no delivery in 900s".into()));
    s
}

fn rig(seed: u64, world: Arc<Mutex<Snapshot>>) -> TaskRig {
    let (_, stream, kind) = InboxNotify::boot();
    let mut r = TaskRig::new(seed, InboxNotify::new(config()).registration())
        .unwrap()
        .double(OBSERVE, move |_| Ok(serde_json::to_string(&*world.lock().unwrap()).unwrap()))
        .double(ASK, |_| Ok("msg-1".into()))
        .double(SOP_MATCH, |_| Ok("none".into()))
        .double(UNIT_START, |_| Ok("{}".into()))
        .double(SOP_APPLIED, |_| Ok("{}".into()))
        .double(CONCIERGE_NOTE, |_| Ok("{}".into()))
        .double(MAIL_HEALTH, |_| Ok("0".into()));
    r.tick(stream, kind).unwrap();
    acc::assert_healthy(&r, STREAM);
    r
}

fn asks(r: &TaskRig) -> Vec<String> {
    r.requested().iter().filter(|q| q.name == ASK).map(|q| q.input.clone()).collect()
}

fn carry(r: &TaskRig) -> Carry {
    r.journaled().iter().rev().find(|e| e.kind.tag == STATE).map(|e| serde_json::from_str(&e.kind.body).unwrap()).unwrap_or_default()
}

#[test_id(t9jbbol)]
#[test]
fn t1_the_row_is_registered_and_its_boot_arms_the_five_minute_tick() {
    let t = acc::row(NAME);
    assert_eq!((t.stream(), t.effects, t.keys.concat()), (STREAM, EFFECTS, KEYS.to_vec()));
    let s = acc::pinned_settings(&[]).expect("settings from the complete fixture");
    assert_eq!((t.cadence_ms)(&s), CADENCE_MS);
    assert_eq!(Config::pinned().map(|_| ()), Ok(()), "every key resolves through the config door");
    let mut r = TaskRig::new(1, (t.build)(&s)).unwrap();
    let (_, stream, kind) = (t.boot)();
    r.tick(stream, kind).unwrap();
    assert_eq!(r.engine().next_timer_at(), Some(CADENCE_MS));
    assert_eq!(r.requested().iter().map(|q| q.name.as_str()).collect::<Vec<_>>(), [OBSERVE]);
}

#[test_id(tc2flz8)]
#[test]
fn t2_every_row_caught_up_and_healthy_journals_nothing() {
    let mut r = rig(1, Arc::new(Mutex::new(caught_up())));
    assert_silent_tick(&mut r, STREAM);
    acc::assert_healthy(&r, STREAM);
}

#[test_id(tq4rf9s)]
#[test]
fn t3_the_pending_and_unhealthy_clocks_set_ask_once_and_clear_and_a_halted_world_asks_no_health() {
    let w = Arc::new(Mutex::new(stale()));
    let mut r = rig(1, w.clone());
    assert!(carry(&r).pending.contains_key("gate"), "pending none → set");
    assert!(asks(&r).is_empty(), "younger than SPIRA_NOTIFY_AGE asks nothing");
    r.advance(35 * MIN).unwrap();
    assert_eq!(asks(&r).len(), 1, "stale past the age → one ask");
    assert!(carry(&r).stamp_backlog.is_some(), "stamp none → fp");
    r.advance(10 * MIN).unwrap();
    assert_eq!(asks(&r).len(), 1, "the same fingerprint is not asked again");
    *w.lock().unwrap() = caught_up();
    r.advance(CADENCE_MS).unwrap();
    assert!(carry(&r).pending.is_empty() && carry(&r).stamp_backlog.is_none(), "pending and stamp cleared when nothing is stale");
    *w.lock().unwrap() = degraded();
    r.advance(CADENCE_MS).unwrap();
    assert!(carry(&r).unhealthy.contains_key("mail-deliver"), "unhealthy none → set");
    *w.lock().unwrap() = Snapshot { halted: true, ..degraded() };
    r.advance(40 * MIN).unwrap();
    acc::assert_healthy(&r, STREAM);
    assert_eq!(asks(&r).len(), 1, "a health ask while halted is refused");
    assert!(carry(&r).unhealthy.is_empty(), "a halted world clears the unhealthy clock");
}

#[test_id(tl5voox)]
#[test]
fn t4_every_effect_has_a_runner_and_a_double_and_the_module_spawns_nothing() {
    assert_eq!(acc::launcher(&acc::module_source("e/inbox_notify.rs")), None);
    let real: Vec<&str> = spira_runtime::tasks::routes().keys().copied().collect();
    let names = sim::doubles::service().names();
    let sim: Vec<&str> = names.iter().map(String::as_str).collect();
    assert!(!real.contains(&"inbox.notify.bogus") && !sim.contains(&"inbox.notify.bogus"));
    assert_eq!(effects_runnable(EFFECTS, &real, &sim), Ok(()));
}

/// The two asks `watchd notify` mailed (`notify.rs:146,286`, `ops.rs:252-259`).
#[test_id(te7n585)]
#[test]
fn t5_the_asks_are_the_ones_watchd_notify_mailed() {
    let mut r = rig(1, Arc::new(Mutex::new(stale())));
    r.advance(35 * MIN).unwrap();
    acc::assert_healthy(&r, STREAM);
    let a = asks(&r);
    assert!(a.len() == 1 && a[0].contains(BACKLOG_SUBJECT) && a[0].contains("gate — 1 actionable event(s) with no reader, the oldest for") && a[0].contains("Watchd <watchd@spira>"), "{a:?}");
    let mut r = rig(1, Arc::new(Mutex::new(degraded())));
    r.advance(35 * MIN).unwrap();
    let a = asks(&r);
    assert!(a.len() == 1 && a[0].contains(HEALTH_SUBJECT) && a[0].contains("mail-deliver — DEGRADED for") && a[0].contains("no delivery in 900s"), "{a:?}");
}

fn registration() -> runtime::event::Registration {
    InboxNotify::new(config()).registration()
}

/// A stale row asked about once and stamped.
fn asked_once() -> TaskRig {
    asked_once_in(Arc::new(Mutex::new(stale())), rig)
}

fn asked_once_in(world: Arc<Mutex<Snapshot>>, build: fn(u64, Arc<Mutex<Snapshot>>) -> TaskRig) -> TaskRig {
    let mut r = build(1, world);
    r.advance(35 * MIN).unwrap();
    assert_eq!(asks(&r).len(), 1);
    r
}

#[test_id(t0vsqgv)]
#[test]
fn the_carry_is_kept_as_rows_and_not_as_one_whole_row() {
    let rows = spira_runtime::tasks::a::kit::assert_kept_as_rows(&asked_once(), NAME);
    assert!(rows.iter().any(|k| k == "pending/gate") && rows.iter().any(|k| k == "stamp_backlog"), "{rows:?}");
}

#[test_id(to6ce8f)]
#[test]
fn a_boot_repeats_no_side_effect_and_misses_none() {
    spira_runtime::tasks::a::kit::assert_boot_matches_an_unstopped_run(asked_once, registration, STREAM, runtime::event::EventKind::new(TICK, ""));
}

fn matches(r: &TaskRig) -> usize {
    r.requested().iter().filter(|q| q.name == SOP_MATCH).count()
}


#[test_id(tkdsevn)]
#[test]
fn an_incident_already_asked_about_is_not_offered_again_while_nothing_moves() {
    let mut r = asked_once();
    let (m, a) = (matches(&r), asks(&r).len());
    r.advance(60 * MIN).unwrap();
    assert_eq!((matches(&r), asks(&r).len()), (m, a));
}


#[test_id(t173t2n)]
#[test]
fn a_changed_first_line_is_offered_and_asked_again() {
    let w = Arc::new(Mutex::new(stale()));
    let mut r = asked_once_in(w.clone(), rig);
    let m = matches(&r);
    w.lock().unwrap().rows[0] = row("gate", 41, 40, &["[2026-11-03T00:00:00Z] gate FAIL test-y.sh"]);
    r.advance(CADENCE_MS).unwrap();
    assert_eq!((matches(&r), asks(&r).len()), (m + 1, 2));
}

fn refusing_rig(seed: u64, world: Arc<Mutex<Snapshot>>) -> TaskRig {
    let (_, stream, kind) = InboxNotify::boot();
    let mut r = TaskRig::new(seed, InboxNotify::new(config()).registration())
        .unwrap()
        .double(OBSERVE, move |_| Ok(serde_json::to_string(&*world.lock().unwrap()).unwrap()))
        .double(ASK, |_| Err("refused".into()))
        .double(SOP_MATCH, |_| Ok("none".into()))
        .double(UNIT_START, |_| Ok("{}".into()))
        .double(SOP_APPLIED, |_| Ok("{}".into()))
        .double(CONCIERGE_NOTE, |_| Ok("{}".into()))
        .double(MAIL_HEALTH, |_| Ok("0".into()));
    r.tick(stream, kind).unwrap();
    r
}


#[test_id(tz2j62k)]
#[test]
fn a_refused_ask_is_offered_and_asked_again_every_pass() {
    let mut r = refusing_rig(1, Arc::new(Mutex::new(stale())));
    r.advance(35 * MIN).unwrap();
    let (m, a) = (matches(&r), asks(&r).len());
    r.advance(CADENCE_MS).unwrap();
    assert_eq!((matches(&r), asks(&r).len()), (m + 1, a + 1));
}

fn handling_rig(seed: u64, world: Arc<Mutex<Snapshot>>) -> TaskRig {
    let (_, stream, kind) = InboxNotify::boot();
    let mut r = TaskRig::new(seed, InboxNotify::new(config()).registration())
        .unwrap()
        .double(OBSERVE, move |_| Ok(serde_json::to_string(&*world.lock().unwrap()).unwrap()))
        .double(ASK, |_| Ok("msg-1".into()))
        .double(SOP_MATCH, |_| Ok(r#"[{"handled":true,"note":null}]"#.into()))
        .double(UNIT_START, |_| Ok("{}".into()))
        .double(SOP_APPLIED, |_| Ok("{}".into()))
        .double(CONCIERGE_NOTE, |_| Ok("{}".into()))
        .double(MAIL_HEALTH, |_| Ok("0".into()));
    r.tick(stream, kind).unwrap();
    r
}


#[test_id(tsiaye8)]
#[test]
fn a_candidate_a_sop_handled_is_offered_again_next_pass() {
    let mut r = handling_rig(1, Arc::new(Mutex::new(stale())));
    r.advance(35 * MIN).unwrap();
    let m = matches(&r);
    r.advance(CADENCE_MS).unwrap();
    assert_eq!(matches(&r), m + 1);
}

#[test_id(tqeugtr)]
#[test]
fn a_quiet_system_checks_mail_health_every_tick_and_journals_no_request_for_it() {
    let calls = Arc::new(Mutex::new(0));
    let counted = calls.clone();
    let unchecked = Snapshot { mail_health: None, ..caught_up() };
    let (_, stream, kind) = InboxNotify::boot();
    let mut r = TaskRig::new(1, registration())
        .unwrap()
        .double(OBSERVE, move |_| Ok(serde_json::to_string(&unchecked).unwrap()))
        .double(MAIL_HEALTH, move |_| {
            *counted.lock().unwrap() += 1;
            Ok("0".into())
        });
    r.tick(stream, kind).unwrap();
    r.advance(12 * CADENCE_MS - 1).unwrap();
    acc::assert_healthy(&r, STREAM);
    let journaled = r.journaled().iter().filter(|e| e.kind.tag == EFFECT_REQUESTED && serde_json::from_str::<serde_json::Value>(&e.kind.body).unwrap()["spec"]["name"] == MAIL_HEALTH).count();
    assert_eq!((*calls.lock().unwrap(), journaled), (12, 0), "(checks run, requests journaled)");
}

#[test_id(tcvfha6)]
#[test]
fn a_mail_health_probe_that_could_not_check_shows_as_the_tasks_failed_outcome() {
    let unchecked = Snapshot { mail_health: None, ..caught_up() };
    let (_, stream, kind) = InboxNotify::boot();
    let mut r = TaskRig::new(1, registration())
        .unwrap()
        .double(OBSERVE, move |_| Ok(serde_json::to_string(&unchecked).unwrap()))
        .double(MAIL_HEALTH, |_| Err("watchd: mail-health could not check".into()));
    r.tick(stream, kind).unwrap();
    acc::assert_healthy(&r, STREAM);
    let journaled: Vec<bool> = r.requested().iter().filter(|q| q.name == MAIL_HEALTH).map(|q| q.journaled).collect();
    let outcome = r.engine().status().tasks.iter().find(|t| t.name == NAME).and_then(|t| t.last_outcome);
    assert_eq!((journaled, outcome), (vec![false], Some(LastOutcome::Failed)));
}
