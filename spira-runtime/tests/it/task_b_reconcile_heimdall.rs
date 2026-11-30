//! T1–T6 for `reconcile.heimdall`, from the Acceptance section of
//! `wiki/projects/spira/designs/tasks/reconcile-heimdall.md`, scoped to the in-scheduler checks
//! (the outside watch is the watchdog, S15). Red until the task is ported.

use std::collections::BTreeMap;

use spira_runtime::tasks::b::kit::{names, testing as t, Input};
use spira_runtime::tasks::b::reconcile_heimdall::{self as task, Carry, KeyState, Phase, ReconcileHeimdall as H, Snapshot, TaskStatus};

const SET: &[(&str, &str)] = &[(task::CADENCE_KEY, "120"), ("SPIRA_HEIMDALL_CONFIRM", "2"), ("SPIRA_HEIMDALL_CLEAR", "2"), ("SPIRA_HEIMDALL_REFRESH", "3600"), ("SPIRA_HEIMDALL_PASS_STALE", "900")];
const TICK: u64 = 120_000;
const KEY: &str = "sentinel-stale";

/// Nothing firing, a reachable store, the sentinel armed and fired a minute ago.
fn quiet(now: u64) -> Snapshot {
    Snapshot { sentinel: TaskStatus { armed: true, last_fired_ms: Some(now.saturating_sub(60_000)), effect_failures: 0 }, db_reachable: true, ..Snapshot::default() }
}

/// The sentinel has not fired for an hour.
fn stalled(now: u64) -> Snapshot {
    Snapshot { sentinel: TaskStatus { armed: true, last_fired_ms: Some(now.saturating_sub(3_600_000)), effect_failures: 0 }, ..quiet(now) }
}

/// A key sighted before, whose alarm has therefore been standing since.
fn keyed(phase: Phase, seen: u32) -> Carry {
    let alarm = heimdall::alarm::Raised { since: 7_080, text: "sighted".into(), clearing: false };
    Carry { keys: BTreeMap::from([(KEY.to_string(), KeyState { phase, seen, ..KeyState::default() })]), alarms: BTreeMap::from([(KEY.to_string(), alarm)]), ..Carry::default() }
}

fn json(s: &Snapshot) -> String {
    serde_json::to_string(s).unwrap()
}

#[test_id(txtktl5)]
#[test]
fn t1_registered_boots_and_arms_a_2min_tick() {
    t::t1_registered_and_boots::<H>(SET, TICK);
}

#[test_id(t62cg2h)]
#[test]
fn t2_nothing_firing_with_a_reachable_store_writes_nothing() {
    t::t2_silent::<H>(SET, &json(&quiet(0)));
}

#[test_id(t12339t)]
#[test]
fn t3_a_key_confirms_fires_clears_and_a_raise_while_unreachable_is_refused() {
    let h = t::handler::<H>(SET);
    let now = 7_200_000;
    let (c, acts) = task::decide(&h.cfg, &Carry::default(), &Input::Observed(stalled(now)), now).unwrap();
    assert_eq!((c.keys[KEY].phase, names(&acts)), (Phase::Seen, vec![task::ALARMS]), "one sighting is not yet firing: only its alarm goes out");
    let (c, acts) = task::decide(&h.cfg, &c, &Input::Observed(stalled(now + TICK)), now + TICK).unwrap();
    assert_eq!((c.keys[KEY].phase, names(&acts)), (Phase::Firing, vec![task::ALARMS, task::RAISE]));
    let (c, _) = task::decide(&h.cfg, &c, &Input::Observed(quiet(now + 2 * TICK)), now + 2 * TICK).unwrap();
    assert_eq!(c.keys[KEY].phase, Phase::Unseen);
    let (c, acts) = task::decide(&h.cfg, &c, &Input::Observed(quiet(now + 3 * TICK)), now + 3 * TICK).unwrap();
    assert_eq!((c.keys[KEY].phase, names(&acts)), (Phase::Cleared, vec![task::ALARMS, task::CLEAR]));
    let refused = task::decide(&h.cfg, &keyed(Phase::Seen, 1), &Input::Observed(Snapshot { db_reachable: false, ..stalled(now) }), now).unwrap_err();
    assert!(refused.contains("unreachable"), "{refused}");
}

#[test_id(tvghezk)]
#[test]
fn t4_its_effects_are_runnable_and_the_module_forks_neither_date_nor_systemctl() {
    let sim = sim::doubles::service().names();
    let src = include_str!("../../src/tasks/b/reconcile_heimdall.rs");
    t::t4_runnable::<H>(src, &sim.iter().map(String::as_str).collect::<Vec<_>>());
}

#[test_id(tt85ocp)]
#[test]
fn t5_a_confirmed_stall_raises_once_and_a_store_outage_writes_nothing() {
    let h = t::handler::<H>(SET);
    let now = 7_200_000;
    let (_, acts) = task::decide(&h.cfg, &keyed(Phase::Seen, 1), &Input::Observed(stalled(now)), now).unwrap();
    assert_eq!(names(&acts), [task::ALARMS, task::RAISE]);
    let outage = task::decide(&h.cfg, &keyed(Phase::Seen, 1), &Input::Observed(Snapshot { db_reachable: false, ..stalled(now) }), now);
    assert!(matches!(&outage, Err(e) if e.contains("unreachable")), "no store write while unreachable: {outage:?}");
}

/// The acts of a pass on which `KEY`, firing and last written over an hour ago, is due a refresh.
fn refresh_due(alert_rows: &[&str], closed_rows: &[&str]) -> Vec<String> {
    let h = t::handler::<H>(SET);
    let now = 7_200_000;
    let mut carry = keyed(Phase::Firing, 2);
    let key = carry.keys.get_mut(KEY).unwrap();
    (key.refreshed, key.row_flaps) = (Some(now - 3_601_000), Some(0));
    let alert_rows = alert_rows.iter().map(|k| k.to_string()).collect();
    let closed_rows = closed_rows.iter().map(|k| (k.to_string(), 1)).collect();
    let snap = Snapshot { alert_rows, closed_rows, ..stalled(now) };
    let (_, acts) = task::decide(&h.cfg, &carry, &Input::Observed(snap), now).unwrap();
    refreshes(&acts)
}

fn refreshes(acts: &[spira_runtime::tasks::b::kit::Act]) -> Vec<String> {
    acts.iter().filter(|a| a.name == task::REFRESH).map(|a| a.key.clone()).collect()
}

#[test_id(tk5o2ja)]
#[test]
fn a_carry_with_no_row_flaps_still_reads_and_still_skips_a_closed_row() {
    let h = t::handler::<H>(SET);
    let now = 7_200_000;
    let carry: Carry = serde_json::from_value(serde_json::json!({ "keys": { KEY: { "phase": "firing", "seen": 2, "unseen": 0, "first": null, "flaps": 1, "refreshed": now - 3_601_000, "bead": null } } })).unwrap();
    let snap = Snapshot { closed_rows: BTreeMap::from([(KEY.to_string(), 1)]), ..stalled(now) };
    let (next, acts) = task::decide(&h.cfg, &carry, &Input::Observed(snap), now).unwrap();
    assert_eq!((refreshes(&acts), next.keys[KEY].refreshed), (Vec::<String>::new(), Some(now)));
}

#[test_id(twnq78p)]
#[test]
fn a_hand_cleared_alert_alone_is_not_reopened_by_a_refresh() {
    assert_eq!(refresh_due(&[], &[KEY]), Vec::<String>::new());
}

#[test_id(tb6dboa)]
#[test]
fn a_firing_key_with_no_row_is_rewritten_by_its_refresh() {
    assert_eq!(refresh_due(&["other-key"], &[]), [format!("heimdall/{KEY}/refresh/7200")]);
}

const MIRROR_SET: &[(&str, &str)] = &[(task::CADENCE_KEY, "120"), ("SPIRA_HEIMDALL_CONFIRM", "2"), ("SPIRA_HEIMDALL_CLEAR", "2"), ("SPIRA_HEIMDALL_REFRESH", "3600"), ("SPIRA_HEIMDALL_PASS_STALE", "900"), ("SPIRA_HEIMDALL_MIRROR_STALE", "90000")];

fn mirror_stale() -> String {
    json(&Snapshot { db_reachable: true, mirror_age_secs: Some(200_000), ..Snapshot::default() })
}

#[test_id(tlgtxe5)]
#[test]
fn the_carry_is_kept_as_rows_and_not_as_one_whole_row() {
    let rig = t::rig::<H>(1, MIRROR_SET, &mirror_stale());
    let rows = spira_runtime::tasks::a::kit::assert_kept_as_rows(&rig, task::NAME);
    assert!(rows.iter().any(|k| k == "keys/mirror-stale"), "{rows:?}");
}

#[test_id(t7gqe82)]
#[test]
fn a_boot_neither_forgets_a_sighting_nor_raises_without_its_second() {
    t::assert_boot_matches_an_unstopped_run::<H>(MIRROR_SET, vec![mirror_stale()], |_| {});
}

#[test_id(tq6rbfp)]
#[test]
fn the_sentinel_is_found_by_its_real_task_name_in_the_scheduler_status() {
    let doc = serde_json::json!({"tasks": [{"name": "sentinel-pass", "next_due_at": null, "last_fired_at": 1_000_000u64, "last_outcome": "succeeded"}]});
    assert_eq!(task::sentinel_status(Some(&doc)), TaskStatus { armed: false, last_fired_ms: Some(1_000_000), effect_failures: 0 });
    assert_eq!(task::sentinel_status(None), TaskStatus { armed: true, last_fired_ms: None, effect_failures: 0 });
}

struct Conditions;

impl spira_store::lc_call::Transport for Conditions {
    fn exchange(&self, argv: &[String], _stdin: Option<&str>, _d: std::time::Duration) -> Result<spira_store::lc_call::Reply, String> {
        let out = if argv.first().map(String::as_str) == Some("condition") && argv.get(1).map(String::as_str) == Some("list") { "{\"conditions\":[{\"key\":\"hand-cleared\",\"status\":\"False\",\"flaps\":3}]}" } else { "" };
        Ok(spira_store::lc_call::Reply { code: 0, out: out.into(), err: String::new(), read_ended: false })
    }
}

const STILL_SET: &[(&str, &str)] = &[(task::CADENCE_KEY, "120"), ("SPIRA_HEIMDALL_CONFIRM", "2"), ("SPIRA_HEIMDALL_CLEAR", "1"), ("SPIRA_HEIMDALL_REFRESH", "3600"), ("SPIRA_HEIMDALL_PASS_STALE", "900"), ("SPIRA_HEIMDALL_STILL_SECS", "180")];
const NOW_MS: u64 = 10_000_000_000;

/// A builder `sp-a` whose lease runs `lease_ahead` seconds past now, with a still file whose
/// tree stopped moving `quiet` seconds ago.
fn still_builder(run: &std::path::Path, lease_ahead: i64, quiet: i64) {
    let now = (NOW_MS / 1000) as i64;
    std::fs::create_dir_all(run.join("dwarf")).unwrap();
    let pidfile = run.join("dwarf-builder-sp-a.pid");
    std::fs::write(&pidfile, "1\n").unwrap();
    std::fs::write(hel::reap::lease_file(&pidfile), (std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() as i64 + lease_ahead).to_string()).unwrap();
    std::fs::write(run.join("dwarf/sp-a.still"), serde_json::json!({ "since": now - quiet, "at": now, "command": "cargo test", "command_secs": quiet + 30 }).to_string()).unwrap();
}

fn observed(run: &std::path::Path) -> Snapshot {
    observed_through(std::sync::Arc::new(Conditions), run)
}

fn observed_through(store: std::sync::Arc<dyn spira_store::lc_call::Transport>, run: &std::path::Path) -> Snapshot {
    let lc = spira_store::lc_call::LcClient::over(store, true);
    observe_with(&lc, run, "")
}

fn observe_with(lc: &spira_store::lc_call::LcClient, run: &std::path::Path, wiki: &str) -> Snapshot {
    let sock = run.join("no-scheduler.sock");
    serde_json::from_str(&task::observe(lc, run, wiki, sock.to_str().unwrap(), &heimdall::broker::Bus::Off, NOW_MS).unwrap()).unwrap()
}

/// What the observe reads with `wiki` configured.
fn observed_wiki(wiki: &str) -> Snapshot {
    let run = testkit::TempDir::new("heimdall-mirror-run");
    observe_with(&spira_store::lc_call::LcClient::over(std::sync::Arc::new(Conditions), true), run.path(), wiki)
}

/// A wiki whose mirror was last written or touched `age` seconds before now.
fn wiki_with_mirror(age: u64) -> testkit::TempDir {
    let wiki = testkit::TempDir::new("heimdall-mirror-wiki");
    let mirror = wiki.join(spira_runtime::tasks::c::sweep_export_beads::REL);
    std::fs::create_dir_all(mirror.parent().unwrap()).unwrap();
    std::fs::write(&mirror, "{}\n").unwrap();
    let at = std::time::UNIX_EPOCH + std::time::Duration::from_secs(NOW_MS / 1000 - age);
    std::fs::OpenOptions::new().append(true).open(&mirror).unwrap().set_modified(at).unwrap();
    wiki
}

/// The raises, as `(idempotency key, title)`, of the second pass that sees `snap`.
fn mirror_raises(snap: Snapshot) -> Vec<(String, String)> {
    let h = t::handler::<H>(MIRROR_SET);
    // Halted, so the unarmed sentinel is not a second raise.
    let snap = Snapshot { world_halted: true, ..snap };
    let (carry, _) = task::decide(&h.cfg, &Carry::default(), &Input::Observed(snap.clone()), NOW_MS).unwrap();
    let (_, acts) = task::decide(&h.cfg, &carry, &Input::Observed(snap), NOW_MS + TICK).unwrap();
    acts.into_iter().filter(|a| a.name == task::RAISE).map(|a| (a.key, serde_json::from_str::<task::Write>(&a.input).unwrap().title)).collect()
}

#[test_id(tnlbpx6)]
#[test]
fn a_mirror_file_older_than_the_threshold_raises_mirror_stale() {
    let wiki = wiki_with_mirror(200_000);
    let snap = observed_wiki(wiki.path().to_str().unwrap());
    assert_eq!(snap.mirror_age_secs, Some(200_000));
    assert_eq!(mirror_raises(snap), [("heimdall/mirror-stale/raise/1".to_string(), "The beads mirror has not been rewritten in 55.6h".to_string())]);
}

#[test_id(te4b3tk)]
#[test]
fn a_mirror_touched_a_minute_ago_raises_nothing() {
    let wiki = wiki_with_mirror(60);
    let snap = observed_wiki(wiki.path().to_str().unwrap());
    assert_eq!(snap.mirror_age_secs, Some(60));
    assert_eq!(mirror_raises(snap), []);
}

#[test_id(tgngwr0)]
#[test]
fn a_configured_wiki_with_no_mirror_file_raises_that_none_has_been_written() {
    let wiki = testkit::TempDir::new("heimdall-mirror-none");
    let snap = observed_wiki(wiki.path().to_str().unwrap());
    assert_eq!(mirror_raises(snap), [("heimdall/mirror-stale/raise/1".to_string(), "The beads exporter is configured but has written no mirror".to_string())]);
}

#[test_id(tofwa5y)]
#[test]
fn an_empty_wiki_judges_no_mirror() {
    let snap = observed_wiki("");
    assert_eq!(snap.mirror_age_secs, None);
    assert_eq!(mirror_raises(snap), []);
}

#[test_id(ttwavwa)]
#[test]
fn the_observe_lists_a_row_at_false_as_closed_and_not_as_raised() {
    let run = testkit::TempDir::new("heimdall-closed-rows");
    let snap = observed(run.path());
    assert_eq!((snap.closed_rows, snap.alert_rows), (BTreeMap::from([("hand-cleared".to_string(), 3)]), vec![]));
}

#[test_id(t5bfcbj)]
#[test]
fn the_observe_reports_a_timed_out_list_as_unread_and_the_store_as_reachable() {
    let run = testkit::TempDir::new("heimdall-saturated");
    let store = Held::default();
    store.saturate_list(true);
    let snap = observed_through(std::sync::Arc::new(store), run.path());
    assert_eq!((snap.db_reachable, snap.conditions_unread), (true, true));
}

/// Records the verb of every store call, answering each as `Conditions` does.
#[derive(Default)]
struct Verbs(std::sync::Mutex<Vec<String>>);

impl spira_store::lc_call::Transport for Verbs {
    fn exchange(&self, argv: &[String], stdin: Option<&str>, d: std::time::Duration) -> Result<spira_store::lc_call::Reply, String> {
        self.0.lock().unwrap().push(argv.iter().take(2).cloned().collect::<Vec<_>>().join(" "));
        Conditions.exchange(argv, stdin, d)
    }
}

#[test_id(totoyyt)]
#[test]
fn an_observe_of_a_reachable_store_reads_the_conditions_and_writes_none() {
    let run = testkit::TempDir::new("heimdall-idle-observe");
    let asked = std::sync::Arc::new(Verbs::default());
    observed_through(asked.clone(), run.path());
    let asked = asked.0.lock().unwrap();
    assert!(asked.iter().any(|c| c == "condition list"), "the recorder saw no list: {asked:?}");
    let writes: Vec<&String> = asked.iter().filter(|c| *c == "condition set" || *c == "condition clear").collect();
    assert!(writes.is_empty(), "an observe wrote to the store: {writes:?}");
}

/// The raises of the second pass that sees `snap`, which `SPIRA_HEIMDALL_CONFIRM` makes the first to confirm.
fn raises(snap: Snapshot) -> Vec<String> {
    let h = t::handler::<H>(STILL_SET);
    let (carry, _) = task::decide(&h.cfg, &Carry::default(), &Input::Observed(snap.clone()), NOW_MS).unwrap();
    let (_, acts) = task::decide(&h.cfg, &carry, &Input::Observed(snap), NOW_MS + TICK).unwrap();
    acts.iter().filter(|a| a.name == task::RAISE).map(|a| a.key.clone()).collect()
}

#[test_id(tm4kq7z)]
#[test]
fn a_still_file_older_than_the_threshold_with_a_live_lease_raises_builder_still() {
    let run = testkit::TempDir::new("heimdall-still-old");
    still_builder(run.path(), 600, 200);
    let keys = raises(observed(run.path()));
    assert_eq!(keys, ["heimdall/builder-still:sp-a/raise/1"]);
}

#[test_id(tr9c2vj)]
#[test]
fn a_fresh_still_file_or_an_expired_lease_does_not_raise() {
    let run = testkit::TempDir::new("heimdall-still-fresh");
    still_builder(run.path(), 600, 100);
    assert!(raises(observed(run.path())).is_empty(), "under the threshold");
    still_builder(run.path(), -5, 200);
    assert!(observed(run.path()).stills.is_empty(), "an expired lease's file is not read");
    assert!(raises(observed(run.path())).is_empty());
}

#[test_id(tw1p6bg)]
#[test]
fn removing_the_still_file_clears_the_alert() {
    let run = testkit::TempDir::new("heimdall-still-clear");
    still_builder(run.path(), 600, 200);
    let h = t::handler::<H>(STILL_SET);
    let still = observed(run.path());
    let (carry, _) = task::decide(&h.cfg, &Carry::default(), &Input::Observed(still.clone()), NOW_MS).unwrap();
    let (carry, _) = task::decide(&h.cfg, &carry, &Input::Observed(still), NOW_MS + TICK).unwrap();
    assert_eq!(carry.keys["builder-still:sp-a"].phase, Phase::Firing);
    std::fs::remove_file(run.path().join("dwarf/sp-a.still")).unwrap();
    let (carry, acts) = task::decide(&h.cfg, &carry, &Input::Observed(observed(run.path())), NOW_MS + 2 * TICK).unwrap();
    assert_eq!(names(&acts), [task::ALARMS, task::CLEAR]);
    assert_eq!(carry.keys["builder-still:sp-a"].phase, Phase::Cleared);
}

#[test_id(toe3yy7)]
#[test]
fn the_observe_reads_every_field_of_a_still_file_and_skips_one_without_since() {
    let run = testkit::TempDir::new("heimdall-still-fields");
    still_builder(run.path(), 600, 200);
    // A second live builder whose file is in a format that does not say when the silence began.
    let pidfile = run.path().join("dwarf-builder-sp-b.pid");
    std::fs::write(&pidfile, "1\n").unwrap();
    std::fs::copy(hel::reap::lease_file(&run.path().join("dwarf-builder-sp-a.pid")), hel::reap::lease_file(&pidfile)).unwrap();
    std::fs::write(run.path().join("dwarf/sp-b.still"), r#"{"since_epoch":1,"transcript":1,"last":"cargo test"}"#).unwrap();
    let now = (NOW_MS / 1000) as i64;
    assert_eq!(observed(run.path()).stills, [task::Still { bead: "sp-a".into(), command: "cargo test".into(), since: now - 200, command_secs: 230 }]);
}

const ALARM: &str = "alarm/mirror-stale";

type World = std::sync::Arc<std::sync::Mutex<Snapshot>>;

/// The task as the service runs it, its alarm effect going through the real runner to `broker`.
fn alarming(broker: &testkit::broker::Broker) -> (runtime::taskrig::TaskRig, World) {
    // Halted, so the unarmed sentinel is not a second alarm.
    alarming_with(broker, MIRROR_SET, Snapshot { world_halted: true, ..serde_json::from_str(&mirror_stale()).unwrap() })
}

fn alarming_with(broker: &testkit::broker::Broker, set: &[(&str, &str)], snap: Snapshot) -> (runtime::taskrig::TaskRig, World) {
    use runtime::host::EffectRunner;
    let fx = spira_runtime::Effects::default();
    let options = spira_pub::Options::new(broker.socket(), std::sync::Arc::new(runtime::ports::VirtualClock::new(0)), Box::new(runtime::ports::SeededRng::new(1)));
    assert!(fx.heimdall_alarms.set(Some(heimdall::alarm::Announcer::new(spira_pub::Publisher::with("heimdall", options).unwrap()))).is_ok());
    let world: World = std::sync::Arc::new(std::sync::Mutex::new(snap));
    let seen = world.clone();
    let mut r = runtime::taskrig::TaskRig::new(1, t::handler::<H>(set).registration())
        .unwrap()
        .double(task::OBSERVE, move |_| Ok(json(&seen.lock().unwrap())))
        .double(task::RAISE, |i| Ok(i.into()))
        .double(task::CLEAR, |i| Ok(i.into()))
        .double(task::REFRESH, |i| Ok(i.into()))
        .double(task::ALARMS, move |input| fx.run("alarms", &runtime::event::EffectSpec::probe(task::ALARMS, input, 10_000)));
    r.tick(task::STREAM, runtime::event::EventKind::new(task::TICK, "")).unwrap();
    (r, world)
}

fn pass(r: &mut runtime::taskrig::TaskRig) {
    r.clock.advance(TICK);
    r.tick(task::STREAM, runtime::event::EventKind::new(task::TICK, "")).unwrap();
}

fn alarms(broker: &testkit::broker::Broker) -> Vec<(String, serde_json::Value)> {
    broker.retained("alarm/#").into_iter().map(|(t, v)| (t, serde_json::from_str(&v).unwrap())).collect()
}

#[test_id(t4u4btj)]
#[test]
fn a_firing_key_is_one_unchanged_alarm_across_passes_and_a_restart_until_it_passes() {
    let broker = testkit::broker::Broker::up();
    let (mut r, world) = alarming(&broker);
    let raised = alarms(&broker);
    assert_eq!(raised.len(), 1, "published at the first sighting: {raised:?}");
    let (topic, value) = &raised[0];
    assert_eq!(topic, ALARM);
    assert_eq!(value["text"], "The beads mirror has not been rewritten in 55.6h");
    assert!(value["since"].is_i64() && value["since"] == value["at"], "{value}");

    world.lock().unwrap().mirror_age_secs = Some(300_000);
    pass(&mut r);
    pass(&mut r);
    r.reopen(t::handler::<H>(MIRROR_SET).registration()).unwrap();
    pass(&mut r);
    assert_eq!(alarms(&broker), raised, "neither an aging title nor a restart moves the value");

    world.lock().unwrap().mirror_age_secs = Some(10);
    pass(&mut r);
    assert_eq!(alarms(&broker), vec![]);
}

#[test_id(ttp8can)]
#[test]
fn a_clear_the_broker_missed_is_sent_by_a_later_pass_and_then_dropped() {
    let mut broker = testkit::broker::Broker::up();
    let (mut r, world) = alarming(&broker);
    broker.stop();
    world.lock().unwrap().mirror_age_secs = Some(10);
    pass(&mut r);
    let carry = t::recorded::<H>(&r).expect("the carry");
    assert!(carry.alarms.contains_key("mirror-stale"), "the undelivered clear is carried: {carry:?}");

    broker.restart();
    let mut raw = testkit::broker::Subscriber::to(broker.socket(), &["alarm/#"]);
    pass(&mut r);

    let got = raw.recv();
    assert_eq!((got.topic.as_str(), got.payload.len()), (ALARM, 0));
    let carry = t::recorded::<H>(&r).expect("the carry");
    assert!(carry.alarms.is_empty(), "a delivered clear is forgotten: {carry:?}");
}

fn standing(carry: &Carry) -> Vec<(&str, bool)> {
    carry.alarms.iter().map(|(k, r)| (k.as_str(), r.clearing)).collect()
}

#[test_id(tydaqrg)]
#[test]
fn a_store_outage_with_a_raise_pending_still_sets_new_alarms_and_clears_passed_ones() {
    let h = t::handler::<H>(MIRROR_SET);
    let now = 7_200_000;
    let decide = |carry: &Carry, snap: Snapshot, at: u64| task::decide(&h.cfg, carry, &Input::Observed(snap), at);
    let (carry, _) = decide(&Carry::default(), stalled(now), now).unwrap();
    let down = Snapshot { db_reachable: false, mirror_age_secs: Some(200_000), ..stalled(now + TICK) };

    let (next, acts) = decide(&carry, down.clone(), now + TICK).unwrap();

    assert_eq!(names(&acts), [task::ALARMS], "the alarms go out; nothing is written to the store");
    assert_eq!(standing(&next), [("mirror-stale", false), (KEY, false)]);
    assert_eq!(next.keys, carry.keys, "the raise still waits for the store");
    let refused = decide(&next, down, now + 2 * TICK).unwrap_err();
    assert!(refused.contains("unreachable"), "{refused}");

    let passed = Snapshot { db_reachable: false, mirror_age_secs: Some(10), ..stalled(now + 3 * TICK) };
    let (next, acts) = decide(&next, passed, now + 3 * TICK).unwrap();
    assert_eq!(names(&acts), [task::ALARMS]);
    assert_eq!(standing(&next), [("mirror-stale", true), (KEY, false)]);
}

#[test_id(trlkqru)]
#[test]
fn unread_gate_rows_keep_a_streak_alarm_the_store_does_not_hold_yet() {
    let h = t::handler::<H>(SET);
    let rows = ["a", "b", "c", "d"].iter().map(|b| serde_json::json!({ "bead": b, "status": "FAIL", "reason": "branch-red", "red_unit": "u", "red_line": "l" })).collect();
    let red = Snapshot { gate_runs: vec![("spira".into(), rows)], ..quiet(0) };
    let (carry, _) = task::decide(&h.cfg, &Carry::default(), &Input::Observed(red), 0).unwrap();
    assert_eq!(standing(&carry), [("gate-red-streak/spira", false)]);

    let unread = Snapshot { gate_runs_unread: true, ..quiet(TICK) };
    let (next, _) = task::decide(&h.cfg, &carry, &Input::Observed(unread), TICK).unwrap();

    assert_eq!(next.alarms, carry.alarms);
}

#[test_id(t3zrs99)]
#[test]
fn an_alarm_neither_the_broker_nor_the_store_could_take_arrives_when_the_broker_returns() {
    let mut broker = testkit::broker::Broker::up();
    let (mut r, world) = alarming(&broker);
    broker.stop();
    {
        let mut snap = world.lock().unwrap();
        snap.db_reachable = false;
        snap.world_halted = false;
    }
    pass(&mut r);

    broker.restart();

    // No further pass: the wait is on the publisher's own reconnect.
    let mut raw = testkit::broker::Subscriber::to(broker.socket(), &["alarm/sentinel-stale"]);
    assert!(!raw.recv().payload.is_empty());
}

#[test_id(t4ef5vc)]
#[test]
fn a_source_that_could_not_be_read_neither_clears_nor_moves_its_alarm() {
    let run = testkit::TempDir::new("heimdall-unread");
    std::fs::write(run.join("strands.json"), "{").unwrap();
    let h = t::handler::<H>(SET);
    let held = |key: &str| (key.to_string(), heimdall::alarm::Raised { since: 7, text: "held".into(), clearing: false });
    let carry = Carry { alarms: ["sentinel-stale", "mirror-stale", "lease-unreclaimed"].into_iter().map(held).collect(), ..Carry::default() };

    // No scheduler answers on the control socket and no wiki is configured, so neither check can run.
    let (next, _) = task::decide(&h.cfg, &carry, &Input::Observed(observed(run.path())), NOW_MS).unwrap();

    assert_eq!(next.alarms, carry.alarms);
    std::fs::remove_file(run.join("strands.json")).unwrap();
    let (next, _) = task::decide(&h.cfg, &carry, &Input::Observed(observed(run.path())), NOW_MS).unwrap();
    assert_eq!(standing(&next), [("lease-unreclaimed", true), ("mirror-stale", false), ("sentinel-stale", false)], "no strands file is no strands");
}

#[test_id(ti86rce)]
#[test]
fn a_mirror_that_cannot_be_stat_ed_is_not_missing_and_holds_its_alarm() {
    let dir = testkit::TempDir::new("heimdall-mirror-unstatable");
    let wiki = dir.join("a-file-not-a-directory");
    std::fs::write(&wiki, "").unwrap();
    let snap = observed_wiki(wiki.to_str().unwrap());
    assert_eq!((snap.mirror_age_secs, snap.mirror_missing), (None, false));

    let held = heimdall::alarm::Raised { since: 7, text: "held".into(), clearing: false };
    let carry = Carry { alarms: BTreeMap::from([("mirror-stale".to_string(), held)]), ..Carry::default() };
    let h = t::handler::<H>(MIRROR_SET);
    let (next, _) = task::decide(&h.cfg, &carry, &Input::Observed(Snapshot { world_halted: true, ..snap }), NOW_MS).unwrap();
    assert_eq!(next.alarms, carry.alarms);
}

/// A store that takes every write and keeps each `condition` argv.
#[derive(Default)]
struct Asked(std::sync::Mutex<Vec<String>>);

impl spira_store::lc_call::Transport for Asked {
    fn exchange(&self, argv: &[String], _stdin: Option<&str>, _d: std::time::Duration) -> Result<spira_store::lc_call::Reply, String> {
        self.0.lock().unwrap().push(argv.join(" "));
        Ok(spira_store::lc_call::Reply { code: 0, out: String::new(), err: String::new(), read_ended: false })
    }
}

fn page_env(dir: &std::path::Path) -> mail::env::Env {
    mail::env::Env {
        mail_root: dir.join("mail"),
        kinds_dir: testkit::manifest_dir().join("../spira/mail/kinds"),
        index_file: dir.join("index"),
        mute: false,
        loom_budget_ms: 1000,
        repeat_window_s: 86_400,
        tidy_fresh_s: 0,
        id_prefix: "sp".into(),
        ask_label: String::new(),
        db: String::new(),
        bd_conn_retries: 1,
        operator_actor: "operator".into(),
        run_dir: dir.to_path_buf(),
        home: dir.to_path_buf(),
        mail_from: None,
        lint_considered: None,
        repeat_considered: None,
        operator_considered: None,
        statute_guards: String::new(),
        statute_considered: None,
        allow_blocking: false,
        bead_id: None,
        lock_timeout_ms: 1000,
        condition: None,
    }
}

#[test_id(t31j52q)]
#[test]
fn the_hosted_pass_connects_to_the_broker_and_pages_once_per_outage_through_its_real_runners() {
    let mut broker = testkit::broker::Broker::up();
    let dir = testkit::TempDir::new("heimdall-hosted-broker");
    let store = std::sync::Arc::new(Asked::default());
    let lc = spira_store::lc_call::LcClient::over(store.clone() as std::sync::Arc<dyn spira_store::lc_call::Transport>, true);
    let (bus, env, run) = (heimdall::broker::Bus::At(broker.socket().to_path_buf()), page_env(dir.path()), dir.path().to_path_buf());
    let observe_lc = spira_store::lc_call::LcClient::over(std::sync::Arc::new(Conditions), true);
    let mut r = runtime::taskrig::TaskRig::new(1, t::handler::<H>(SET).registration())
        .unwrap()
        .double(task::OBSERVE, move |_| {
            let sock = run.join("no-scheduler.sock");
            let seen: Snapshot = serde_json::from_str(&task::observe(&observe_lc, &run, "", sock.to_str().unwrap(), &bus, NOW_MS)?).map_err(|e| e.to_string())?;
            Ok(json(&Snapshot { world_halted: true, ..seen }))
        })
        .double(task::ALARMS, |_| Ok("[]".into()))
        .double(task::BROKER, move |input| task::broker(&lc, Ok(env.clone()), input));
    r.tick(task::STREAM, runtime::event::EventKind::new(task::TICK, "")).unwrap();
    let mails = || std::fs::read_dir(dir.join("mail/operator/new")).map_or(0, |d| d.count());
    let asked = |verb: &str| store.0.lock().unwrap().iter().filter(|a| a.starts_with(&format!("condition {verb} broker-down"))).count();
    assert_eq!((mails(), asked("set")), (0, 0), "broker up");

    // One timer firing is one pass.
    let one = |r: &mut runtime::taskrig::TaskRig| r.advance(TICK).unwrap();
    broker.stop();
    one(&mut r);
    assert_eq!((mails(), asked("set")), (0, 0), "one failed pass");
    one(&mut r);
    assert_eq!((mails(), asked("set")), (1, 1));
    r.reopen(t::handler::<H>(SET).registration()).unwrap();
    r.tick(task::STREAM, runtime::event::EventKind::new(task::TICK, "")).unwrap();
    assert_eq!((mails(), asked("set")), (1, 1), "a restart does not page again");

    broker.restart();
    one(&mut r);
    one(&mut r);
    assert_eq!(asked("clear"), 1);

    broker.stop();
    one(&mut r);
    one(&mut r);
    assert_eq!((mails(), asked("set")), (2, 2));
}

#[test_id(tqzmoqu)]
#[test]
fn a_down_broker_is_paged_while_the_store_is_unreachable_and_a_raise_is_pending() {
    let h = t::handler::<H>(SET);
    let now = 7_200_000;
    let down = |at: u64| Input::Observed(Snapshot { db_reachable: false, broker: heimdall::broker::Reading::Down("refused".into()), ..stalled(at) });

    let (carry, _) = task::decide(&h.cfg, &keyed(Phase::Seen, 1), &down(now), now).unwrap();
    let (_, acts) = task::decide(&h.cfg, &carry, &down(now + TICK), now + TICK).unwrap();

    assert!(names(&acts).contains(&task::BROKER), "{acts:?}");
    assert!(!names(&acts).contains(&task::RAISE));
}

#[test_id(t7ejqqh)]
#[test]
fn a_broker_outage_alone_with_the_store_unreachable_is_listed_in_the_fallback_from_its_second_pass() {
    let h = t::handler::<H>(SET);
    let now = 7_200_000;
    let down = |at: u64| Input::Observed(Snapshot { db_reachable: false, broker: heimdall::broker::Reading::Down("refused".into()), ..quiet(at) });
    let listed = |acts: &[spira_runtime::tasks::b::kit::Act]| acts.iter().find(|a| a.name == task::FALLBACK).expect("a fallback write").input.contains("broker-down");

    let (carry, acts) = task::decide(&h.cfg, &Carry::default(), &down(now), now).unwrap();
    assert!(!listed(&acts), "one failed pass is not an outage");
    let (_, acts) = task::decide(&h.cfg, &carry, &down(now + TICK), now + TICK).unwrap();
    assert!(listed(&acts), "{acts:?}");
}

#[test_id(t505raf)]
#[test]
fn the_service_routes_hand_the_observe_its_broker_and_the_page_the_operators_mail() {
    use runtime::host::EffectRunner;
    // The observe's route reads `SPIRA_WIKI`.
    spira_runtime::fixture::fixture_config_door();
    let mut broker = testkit::broker::Broker::up();
    let dir = testkit::TempDir::new("heimdall-routes");
    let mut fx = spira_runtime::Effects { broker: heimdall::broker::Bus::At(broker.socket().to_path_buf()), mail: Some(std::sync::Arc::new(page_env(dir.path()))), ..spira_runtime::Effects::default() };
    fx.world.run_dir = dir.path().to_path_buf();
    let run = |name: &str, input: &str| fx.run("key", &runtime::event::EffectSpec::probe(name, input, 30_000)).unwrap();
    let sock = dir.join("no-scheduler.sock");
    let observed = || serde_json::from_str::<Snapshot>(&run(task::OBSERVE, sock.to_str().unwrap())).unwrap();
    let seen = || observed().broker;
    assert!(observed().mirror_missing, "the route hands over the configured wiki, which holds no mirror");
    assert_eq!(seen(), heimdall::broker::Reading::Up);
    broker.stop();
    assert!(matches!(seen(), heimdall::broker::Reading::Down(_)));

    let page = json_of(&vec![heimdall::broker::Todo::Page { since: 120, why: "refused".into() }]);
    let done: heimdall::broker::Done = serde_json::from_str(&run(task::BROKER, &page)).unwrap();

    assert!(done.paged, "{done:?}");
    assert_eq!(std::fs::read_dir(dir.join("mail/operator/new")).unwrap().count(), 1);
}

fn json_of<T: serde::Serialize>(v: &T) -> String {
    serde_json::to_string(v).unwrap()
}

#[test_id(tvnuzt6)]
#[test]
fn decide_leaves_the_carry_alone_for_a_lost_write_as_for_a_failed_one() {
    let h = t::handler::<H>(SET);
    for effect in [task::RAISE, task::CLEAR, task::REFRESH, task::FALLBACK, task::ALARMS] {
        let lost = Input::Lost(spira_runtime::tasks::b::kit::Act { name: effect.into(), key: "k".into(), input: "{}".into(), deadline_ms: 1_000, probe: false });
        assert_eq!(task::decide(&h.cfg, &Carry::default(), &lost, 1).unwrap(), (Carry::default(), vec![]), "{effect}");
        let failed = Input::Outcome { effect: effect.into(), ok: false, body: "k: why".into() };
        assert_eq!(task::decide(&h.cfg, &Carry::default(), &failed, 1).unwrap(), (Carry::default(), vec![]), "{effect}");
    }
}

const PASS_SET: &[(&str, &str)] = &[(task::CADENCE_KEY, "120"), ("SPIRA_HEIMDALL_CONFIRM", "2"), ("SPIRA_HEIMDALL_CLEAR", "2"), ("SPIRA_HEIMDALL_REFRESH", "3600"), ("SPIRA_HEIMDALL_PASS_STALE", "900"), ("SPIRA_HEIMDALL_RESTARTS", "3")];

#[derive(Clone, Debug, Default)]
struct Row {
    kind: String,
    firing: bool,
    flaps: u64,
    message: String,
}

/// A reply `heimdall::conditions` reads as saturated.
fn timed_out() -> spira_store::lc_call::Reply {
    spira_store::lc_call::Reply { code: 124, out: String::new(), err: "timed out".into(), read_ended: false }
}

/// The store's heimdall conditions, as `condition set|clear` leave them.
#[derive(Default)]
struct Held {
    rows: std::sync::Mutex<BTreeMap<String, Row>>,
    down: std::sync::atomic::AtomicBool,
    refuse_sets: std::sync::atomic::AtomicBool,
    saturate_list: std::sync::atomic::AtomicBool,
}

impl Held {
    fn row(&self, key: &str) -> Option<Row> {
        self.rows.lock().unwrap().get(key).cloned()
    }
    fn state(&self, key: &str) -> Option<(bool, u64)> {
        self.row(key).map(|r| (r.firing, r.flaps))
    }
    fn firing(&self) -> Vec<String> {
        self.rows.lock().unwrap().iter().filter(|(_, r)| r.firing).map(|(k, _)| k.clone()).collect()
    }
    fn closed(&self) -> BTreeMap<String, u64> {
        self.rows.lock().unwrap().iter().filter(|(_, r)| !r.firing).map(|(k, r)| (k.clone(), r.flaps)).collect()
    }
    fn alerts(&self) -> usize {
        self.rows.lock().unwrap().values().filter(|r| r.kind == heimdall::conditions::ALERT).count()
    }
    fn set_down(&self, down: bool) {
        self.down.store(down, std::sync::atomic::Ordering::SeqCst);
    }
    fn down(&self) -> bool {
        self.down.load(std::sync::atomic::Ordering::SeqCst)
    }
    fn refuse_sets(&self, refuse: bool) {
        self.refuse_sets.store(refuse, std::sync::atomic::Ordering::SeqCst);
    }
    fn saturate_list(&self, saturate: bool) {
        self.saturate_list.store(saturate, std::sync::atomic::Ordering::SeqCst);
    }
    fn saturated(&self) -> bool {
        self.saturate_list.load(std::sync::atomic::Ordering::SeqCst)
    }
    fn clear_by_hand(&self, key: &str) {
        self.rows.lock().unwrap().get_mut(key).expect("a row to clear").firing = false;
    }
}

impl spira_store::lc_call::Transport for Held {
    fn exchange(&self, argv: &[String], _stdin: Option<&str>, _d: std::time::Duration) -> Result<spira_store::lc_call::Reply, String> {
        if self.down() {
            return Err("the lifecycle service is not answering".into());
        }
        let flag = |name: &str| argv.iter().position(|a| a == name).and_then(|i| argv.get(i + 1)).cloned().unwrap_or_default();
        let mut rows = self.rows.lock().unwrap();
        match (argv.get(1).map(String::as_str), argv.get(2)) {
            (Some("list"), _) if self.saturated() => return Ok(timed_out()),
            (Some("set"), Some(_)) if self.refuse_sets.load(std::sync::atomic::Ordering::SeqCst) => {
                return Ok(spira_store::lc_call::Reply { code: 1, out: String::new(), err: "set refused".into(), read_ended: false });
            }
            (Some("set"), Some(key)) => {
                let row = rows.entry(key.clone()).or_default();
                let firing = flag("--status") == "True";
                row.flaps += u64::from(firing && !row.firing);
                (row.kind, row.firing, row.message) = (flag("--type"), firing, flag("--message"));
            }
            (Some("clear"), Some(key)) => {
                if let Some(row) = rows.get_mut(key) {
                    row.firing = false;
                }
            }
            other => return Err(format!("unexpected condition verb {other:?}")),
        }
        Ok(spira_store::lc_call::Reply { code: 0, out: String::new(), err: String::new(), read_ended: false })
    }
}

/// One tick after another: `decide`, then each of its writes through the task's real runner,
/// the next snapshot's `alert_rows` and `closed_rows` read back from what they left.
struct Passes {
    set: &'static [(&'static str, &'static str)],
    carry: Carry,
    store: std::sync::Arc<Held>,
    now: u64,
    page: Option<mail::env::Env>,
    dir: testkit::TempDir,
    /// The write keys, and the fallback document's runner outcome, of every tick so far.
    wrote: Vec<String>,
    errors: Vec<String>,
}

impl Passes {
    fn new() -> Passes {
        Passes::with(PASS_SET)
    }
    fn with(set: &'static [(&'static str, &'static str)]) -> Passes {
        Passes { set, carry: Carry::default(), store: Default::default(), now: 7_200_000, page: None, dir: testkit::TempDir::new("heimdall-passes"), wrote: Vec::new(), errors: Vec::new() }
    }

    fn tick(&mut self, snap: impl FnOnce(u64) -> Snapshot) -> Vec<String> {
        self.now += TICK;
        let up = !self.store.down();
        let unread = up && self.store.saturated();
        let listed = up && !unread;
        let snap = Snapshot { db_reachable: up, conditions_unread: unread, alert_rows: if listed { self.store.firing() } else { Vec::new() }, closed_rows: if listed { self.store.closed() } else { BTreeMap::new() }, ..snap(self.now) };
        let h = t::handler::<H>(self.set);
        let (next, acts) = task::decide(&h.cfg, &self.carry, &Input::Observed(snap), self.now).unwrap();
        self.carry = next;
        let lc = spira_store::lc_call::LcClient::over(self.store.clone() as std::sync::Arc<dyn spira_store::lc_call::Transport>, true);
        for a in &acts {
            match a.name.as_str() {
                task::RAISE | task::REFRESH => self.errors.extend(task::raise(&lc, &a.input).err()),
                task::CLEAR => drop(task::clear(&lc, &a.input).unwrap()),
                task::FALLBACK => drop(task::fallback(self.dir.path(), &a.input).unwrap()),
                task::BROKER => {
                    let body = task::broker(&lc, self.page.clone().ok_or_else(|| "no mail in this rig".to_string()), &a.input).unwrap();
                    let done: heimdall::broker::Done = serde_json::from_str(&body).unwrap();
                    self.errors.extend(done.errors);
                    let outcome = Input::Outcome { effect: task::BROKER.into(), ok: true, body };
                    self.carry = task::decide(&h.cfg, &self.carry, &outcome, self.now).unwrap().0;
                }
                _ => {}
            }
        }
        let keys: Vec<String> = acts.iter().map(|a| a.key.clone()).collect();
        self.wrote.extend(keys.clone());
        keys
    }

    fn ticks(&mut self, n: usize, snap: impl Fn(u64) -> Snapshot) {
        for _ in 0..n {
            self.tick(&snap);
        }
    }

    fn raise_keys(&self) -> Vec<&str> {
        self.wrote.iter().map(String::as_str).filter(|k| k.contains("/raise/")).collect()
    }
}

/// `KEY` raised and cleared, leaving its row at False, then sighted twice again.
fn returned_after_a_clear(refuse_the_re_raise: bool) -> Passes {
    returned_after_a_clear_confirming(refuse_the_re_raise, false)
}

/// With `unread`, the confirming pass's list times out, and one listed pass follows it.
fn returned_after_a_clear_confirming(refuse_the_re_raise: bool, unread: bool) -> Passes {
    let mut r = Passes::new();
    r.ticks(2, stalled);
    r.ticks(2, quiet);
    assert_eq!(r.store.state(KEY), Some((false, 1)));
    r.store.refuse_sets(refuse_the_re_raise);
    r.tick(stalled);
    r.store.saturate_list(unread);
    r.tick(stalled);
    r.store.saturate_list(false);
    if unread {
        r.tick(stalled);
    }
    r.store.refuse_sets(false);
    assert_eq!(r.raise_keys().len(), 2, "positive control: the return was raised: {:?}", r.wrote);
    r
}

/// More ticks than `SPIRA_HEIMDALL_REFRESH` lasts.
const PAST_REFRESH: usize = (3_600_000 / TICK) as usize + 1;

#[test_id(ta8lnyx)]
#[test]
fn a_failed_re_raise_over_an_old_false_row_is_retried_by_its_refresh() {
    let mut r = returned_after_a_clear(true);
    assert_eq!(r.store.state(KEY), Some((false, 1)), "positive control: the re-raise did not land");
    r.ticks(PAST_REFRESH, stalled);
    assert_eq!(r.store.state(KEY), Some((true, 2)));
}

#[test_id(tute51u)]
#[test]
fn a_retry_that_fails_too_is_retried_by_the_next_refresh() {
    let mut r = returned_after_a_clear(true);
    r.store.refuse_sets(true);
    r.ticks(PAST_REFRESH, stalled);
    assert!(r.wrote.iter().any(|k| k.contains("/refresh/")), "positive control: the first retry was tried: {:?}", r.wrote);
    assert_eq!(r.store.state(KEY), Some((false, 1)));
    r.store.refuse_sets(false);
    r.ticks(PAST_REFRESH, stalled);
    assert_eq!(r.store.state(KEY), Some((true, 2)));
}

#[test_id(ttrxde3)]
#[test]
fn a_hand_clear_of_a_landed_re_raise_is_not_reopened_by_a_refresh() {
    let mut r = returned_after_a_clear(false);
    assert_eq!(r.store.state(KEY), Some((true, 2)));
    r.store.clear_by_hand(KEY);
    r.ticks(PAST_REFRESH, stalled);
    assert_eq!(r.store.state(KEY), Some((false, 2)));
    assert!(!r.wrote.iter().any(|k| k.contains("/refresh/")), "{:?}", r.wrote);
}

#[test_id(tauw3we)]
#[test]
fn a_re_raise_due_on_a_timed_out_list_that_then_fails_is_retried_over_the_old_false_row() {
    let mut r = returned_after_a_clear_confirming(true, true);
    assert_eq!(r.store.state(KEY), Some((false, 1)), "positive control: the re-raise did not land");
    r.ticks(PAST_REFRESH, stalled);
    assert_eq!(r.store.state(KEY), Some((true, 2)));
}

#[test_id(tsuwsxx)]
#[test]
fn a_refresh_due_on_a_timed_out_list_does_not_rewrite_a_hand_cleared_alert() {
    let mut r = returned_after_a_clear(false);
    r.store.clear_by_hand(KEY);
    r.store.saturate_list(true);
    r.ticks(PAST_REFRESH, stalled);
    r.store.saturate_list(false);
    r.tick(stalled);
    assert_eq!(r.store.state(KEY), Some((false, 2)));
    assert!(!r.wrote.iter().any(|k| k.contains("/refresh/")), "{:?}", r.wrote);
}

#[test_id(t1fexx8)]
#[test]
fn a_raise_held_on_a_timed_out_list_lands_on_the_next_listed_pass() {
    let mut r = Passes::new();
    r.tick(stalled);
    r.store.saturate_list(true);
    r.ticks(2, stalled);
    assert_eq!(r.raise_keys(), Vec::<&str>::new(), "held while the list is unread");
    r.store.saturate_list(false);
    r.tick(stalled);
    assert_eq!(r.raise_keys(), [format!("heimdall/{KEY}/raise/1")]);
    assert_eq!(r.store.state(KEY), Some((true, 1)));
}

#[test_id(txlsyi7)]
#[test]
fn a_sighting_on_a_held_refresh_still_breaks_the_run_of_misses_that_would_clear() {
    let mut r = Passes::new();
    r.ticks(2, stalled);
    r.store.saturate_list(true);
    r.ticks(PAST_REFRESH, stalled);
    r.tick(quiet);
    r.tick(stalled);
    r.tick(quiet);
    assert_eq!(r.store.state(KEY), Some((true, 1)), "{:?}", r.wrote);
    r.tick(quiet);
    assert_eq!(r.store.state(KEY), Some((false, 1)), "two misses running still clear on a timed-out list");
}

fn gate_row(bead: &str, status: &str, reason: &str, unit: &str, line: &str) -> serde_json::Value {
    serde_json::json!({ "bead": bead, "status": status, "reason": reason, "red_unit": unit, "red_line": line })
}

fn reds(beads: &[&str], line: &str) -> Vec<serde_json::Value> {
    beads.iter().map(|b| gate_row(b, "FAIL", "branch-red", "unit-tests", line)).collect()
}

fn no_verdicts(beads: &[&str], reason: &str) -> Vec<serde_json::Value> {
    beads.iter().map(|b| gate_row(b, "NO_VERDICT", reason, "", "")).collect()
}

fn gated(rows: &[serde_json::Value]) -> impl Fn(u64) -> Snapshot + '_ {
    move |now| Snapshot { gate_runs: vec![("spira".into(), rows.to_vec())], ..quiet(now) }
}

fn gate_unread(now: u64) -> Snapshot {
    Snapshot { gate_runs_unread: true, ..quiet(now) }
}

const STREAK: &str = "gate-red-streak/spira";
const NOVERDICT: &str = "gate-noverdict-streak/spira";
const CARGO: &str = "bwrap: execvp cargo: No such file or directory";

#[test_id(t52y8wm)]
#[test]
fn a_shared_red_on_four_beads_raises_one_streak_condition_and_a_pass_clears_it() {
    let mut r = Passes::new();
    let mut rows = reds(&["a", "b", "c", "d"], CARGO);
    r.ticks(2, gated(&rows));
    assert_eq!(r.store.state(STREAK), Some((true, 1)));
    let message = r.store.row(STREAK).unwrap().message;
    for needle in ["stopped by a red shared across branches", "a, b, c, d", "unit-tests", CARGO] {
        assert!(message.contains(needle), "{needle} missing from {message}");
    }
    rows.insert(0, gate_row("e", "FAIL", "branch-red", "unit-tests", CARGO));
    r.ticks(2, gated(&rows));
    assert_eq!(r.store.state(STREAK), Some((true, 1)), "a fifth identical red raises nothing new");
    assert_eq!((r.store.alerts(), r.raise_keys().len()), (1, 1));
    rows.insert(0, gate_row("f", "PASS", "", "", ""));
    r.ticks(2, gated(&rows));
    assert_eq!(r.store.state(STREAK), Some((false, 1)));
}

#[test_id(twtmgy5)]
#[test]
fn four_no_verdicts_with_one_reason_on_four_beads_raise_once_and_a_pass_clears_it() {
    let mut r = Passes::new();
    let mut rows = no_verdicts(&["a", "b", "c", "d"], "fence-silent");
    r.ticks(2, gated(&rows));
    assert_eq!(r.store.state(NOVERDICT), Some((true, 1)));
    let message = r.store.row(NOVERDICT).unwrap().message;
    for needle in ["reason=fence-silent", "a, b, c, d"] {
        assert!(message.contains(needle), "{needle} missing from {message}");
    }
    rows.insert(0, gate_row("e", "NO_VERDICT", "fence-silent", "", ""));
    r.ticks(2, gated(&rows));
    assert_eq!(r.raise_keys().len(), 1, "a fifth does not raise again");
    rows.insert(0, gate_row("p", "PASS", "", "", ""));
    r.ticks(2, gated(&rows));
    assert_eq!(r.store.state(NOVERDICT), Some((false, 1)));
    r.ticks(2, gated(&no_verdicts(&["f", "g", "h", "i"], "fence-silent")));
    assert_eq!(r.store.state(NOVERDICT), Some((true, 2)));
}

#[test_id(t7j846y)]
#[test]
fn a_no_verdict_streak_holds_through_an_unreadable_gate_section() {
    let mut r = Passes::new();
    r.ticks(2, gated(&no_verdicts(&["a", "b", "c", "d"], "x")));
    assert_eq!(r.store.state(NOVERDICT), Some((true, 1)));
    r.ticks(3, gate_unread);
    assert_eq!(r.store.state(NOVERDICT), Some((true, 1)));
}

#[test_id(tqcmz0g)]
#[test]
fn no_verdicts_that_do_not_share_a_reason_or_four_beads_raise_nothing() {
    let mut r = Passes::new();
    r.ticks(3, gated(&no_verdicts(&["a", "b", "c"], "x")));
    let mut rows = no_verdicts(&["a", "b", "c", "d"], "x");
    rows[1] = gate_row("c", "NO_VERDICT", "y", "", "");
    r.ticks(3, gated(&rows));
    r.ticks(3, gated(&no_verdicts(&["a", "a", "a", "a"], "x")));
    assert_eq!(r.store.state(NOVERDICT), None);
    let mut rows = no_verdicts(&["a", "b", "c", "d"], "x");
    rows.insert(2, gate_row("z", "FAIL", "branch-red", "u", "l"));
    r.ticks(2, gated(&rows));
    assert_eq!(r.store.state(NOVERDICT), Some((true, 1)), "a FAIL between does not break it");
}

#[test_id(tj50xij)]
#[test]
fn a_red_that_is_not_one_shared_red_on_four_beads_raises_nothing() {
    let mut r = Passes::new();
    r.ticks(3, gated(&reds(&["a", "b", "c", "a"], CARGO)));
    assert_eq!(r.store.state(STREAK), None, "three beads is not four");
    let mut rows = reds(&["a", "b", "c", "d"], CARGO);
    rows[2] = gate_row("c", "FAIL", "branch-red", "unit-tests", "another line");
    r.ticks(3, gated(&rows));
    assert_eq!(r.store.state(STREAK), None, "two lines are two reds");
    let mut rows = reds(&["a", "b", "c", "d"], CARGO);
    rows[1] = gate_row("b", "NO_VERDICT", "died", "", "");
    r.ticks(3, gated(&rows));
    assert_eq!(r.store.state(STREAK), None, "a no-verdict is not a red");
}

#[test_id(tnkchae)]
#[test]
fn a_streak_holds_through_a_no_verdict_and_an_unreadable_section_and_clears_only_on_a_pass() {
    let mut r = Passes::new();
    let mut rows = reds(&["a", "b", "c", "d"], CARGO);
    r.ticks(2, gated(&rows));
    rows.insert(0, gate_row("e", "NO_VERDICT", "died", "", ""));
    r.ticks(3, gated(&rows));
    assert_eq!(r.store.state(STREAK), Some((true, 1)), "a no-verdict is not a PASS");
    r.ticks(3, gate_unread);
    assert_eq!(r.store.state(STREAK), Some((true, 1)), "an unreadable section is not a PASS");
}

/// A red streak raised, then more unread-gate passes on a timed-out list than a clear takes.
fn raised_streak_through_unread_gates_and_list() -> Passes {
    let mut r = Passes::new();
    r.ticks(2, gated(&reds(&["a", "b", "c", "d"], CARGO)));
    assert_eq!(r.store.state(STREAK), Some((true, 1)), "positive control: the streak was raised");
    r.store.saturate_list(true);
    r.ticks(CLEAR_PASSES + 2, gate_unread);
    r
}

/// `SPIRA_HEIMDALL_CLEAR` in `PASS_SET`.
const CLEAR_PASSES: usize = 2;

fn streak_clears(r: &Passes) -> Vec<&String> {
    r.wrote.iter().filter(|k| k.starts_with(&format!("heimdall/{STREAK}/clear/"))).collect()
}

#[test_id(thinzr2)]
#[test]
fn a_raised_streak_is_not_cleared_while_the_gate_section_and_the_list_are_unread() {
    let r = raised_streak_through_unread_gates_and_list();
    assert_eq!(r.store.state(STREAK), Some((true, 1)), "{:?}", r.wrote);
    assert_eq!(streak_clears(&r), Vec::<&String>::new());
}

#[test_id(tb6luen)]
#[test]
fn a_streak_held_unread_still_clears_once_the_gate_rows_are_read_without_it() {
    let mut r = raised_streak_through_unread_gates_and_list();
    r.store.saturate_list(false);
    r.ticks(CLEAR_PASSES - 1, quiet);
    assert_eq!(r.store.state(STREAK), Some((true, 1)), "{:?}", r.wrote);
    r.tick(quiet);
    assert_eq!(r.store.state(STREAK), Some((false, 1)), "{:?}", r.wrote);
}

#[test_id(tmebbup)]
#[test]
fn a_streak_one_miss_from_clearing_is_held_while_the_gate_section_and_the_list_are_unread() {
    let mut r = Passes::new();
    r.ticks(2, gated(&reds(&["a", "b", "c", "d"], CARGO)));
    r.tick(quiet);
    assert_eq!(r.store.state(STREAK), Some((true, 1)), "positive control: raised, with one miss");
    r.store.saturate_list(true);
    r.ticks(CLEAR_PASSES + 2, gate_unread);
    assert_eq!(r.store.state(STREAK), Some((true, 1)), "{:?}", r.wrote);
    assert_eq!(streak_clears(&r), Vec::<&String>::new());
}

#[test_id(tttq0vi)]
#[test]
fn a_streak_clears_on_read_gate_rows_while_the_list_is_still_unread() {
    let mut r = raised_streak_through_unread_gates_and_list();
    r.ticks(CLEAR_PASSES, quiet);
    assert_eq!(r.store.state(STREAK), Some((false, 1)), "{:?}", r.wrote);
}

// covers: UC-ops-detection-remediation-19
#[test_id(tlqn5pw)]
#[test]
fn a_confirmed_condition_raises_one_alert_whose_message_leads_with_the_title() {
    let mut r = Passes::new();
    r.ticks(2, stalled);
    assert_eq!(r.store.state(KEY), Some((true, 1)));
    let row = r.store.row(KEY).unwrap();
    assert_eq!(row.kind, heimdall::conditions::ALERT);
    assert!(row.message.starts_with("The Spira sentinel has not fired in "), "{}", row.message);
    r.tick(stalled);
    assert_eq!(r.store.state(KEY), Some((true, 1)), "a condition that keeps holding is still one firing");
    assert_eq!((r.store.alerts(), r.raise_keys().len()), (1, 1));
}

// covers: UC-ops-detection-remediation-19
#[test_id(tzyjnhy)]
#[test]
fn a_returning_condition_reopens_the_same_alert_as_one_more_flap() {
    let mut r = Passes::new();
    r.ticks(2, stalled);
    r.ticks(2, quiet);
    r.ticks(2, stalled);
    assert_eq!(r.store.state(KEY), Some((true, 2)));
    assert_eq!(r.store.alerts(), 1, "a flap does not accumulate alerts");
    assert_eq!(r.raise_keys(), [format!("heimdall/{KEY}/raise/1"), format!("heimdall/{KEY}/raise/2")]);
}

// covers: UC-ops-detection-remediation-19
#[test_id(t5y8ha6)]
#[test]
fn an_alert_closed_by_hand_is_not_reopened_while_it_still_fires() {
    const REFRESHING: &[(&str, &str)] = &[(task::CADENCE_KEY, "120"), ("SPIRA_HEIMDALL_CONFIRM", "2"), ("SPIRA_HEIMDALL_CLEAR", "2"), ("SPIRA_HEIMDALL_REFRESH", "60"), ("SPIRA_HEIMDALL_PASS_STALE", "900"), ("SPIRA_HEIMDALL_MIRROR_STALE", "90000")];
    let both = |now| Snapshot { mirror_age_secs: Some(200_000), ..stalled(now) };
    let mut r = Passes::with(REFRESHING);
    r.ticks(2, both);
    r.store.clear_by_hand(KEY);
    let before = r.wrote.len();
    r.ticks(2, both);
    assert_eq!(r.store.state(KEY), Some((false, 1)));
    assert!(r.wrote[before..].iter().any(|k| k.starts_with("heimdall/mirror-stale/refresh/")), "positive control: the standing alert is refreshed: {:?}", r.wrote);
    assert!(!r.wrote[before..].iter().any(|k| k.starts_with(&format!("heimdall/{KEY}/"))), "{:?}", r.wrote);
}

// covers: UC-ops-detection-remediation-19
#[test_id(tufyoib)]
#[test]
fn an_unreachable_store_falls_back_to_the_file_channel_and_the_file_goes_when_it_answers() {
    let mut r = Passes::new();
    r.store.set_down(true);
    r.tick(stalled);
    let file = r.dir.join("heimdall.alerts.json");
    let doc: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
    assert_eq!(doc["db_reachable"], false);
    assert_eq!(doc["alerts"][0]["key"], KEY);

    observed(r.dir.path());

    assert!(!file.exists(), "the fallback survived the store answering the observe");
}

#[test_id(tomj8ir)]
#[test]
fn a_restart_loop_is_confirmed_stays_one_firing_clears_and_reopens_the_same_alert() {
    const LOOPING: &str = "restart-loop:a.service";
    let looping = |delta: u64| move |now| Snapshot { restart_alerts: vec![("a.service".into(), delta)], ..quiet(now) };
    let mut r = Passes::new();
    r.ticks(2, looping(3));
    assert_eq!(r.store.state(LOOPING), None, "a delta at the threshold fires nothing");
    r.tick(looping(10));
    assert_eq!(r.store.state(LOOPING), None, "one sighting does not fire");
    r.tick(looping(10));
    assert_eq!(r.store.state(LOOPING), Some((true, 1)));
    r.tick(looping(10));
    assert_eq!(r.store.state(LOOPING), Some((true, 1)), "a second pass on a standing loop is no new firing");
    r.ticks(2, quiet);
    assert_eq!(r.store.state(LOOPING), Some((false, 1)));
    r.ticks(2, looping(8));
    assert_eq!(r.store.state(LOOPING), Some((true, 2)));
}

/// A pass that connects to `broker` first, as the observe does.
fn connecting(bus: &heimdall::broker::Bus) -> impl Fn(u64) -> Snapshot + '_ {
    move |now| Snapshot { broker: heimdall::broker::check(bus), ..quiet(now) }
}

/// Passes that can mail the operator, under a statute registry that would refuse the page
/// unless the pager says it has considered it, and with a database the page must not need.
fn paging() -> Passes {
    let mut r = Passes::new();
    let guards = r.dir.join("guards");
    std::fs::write(&guards, "law-planted | refuse | broker\n").unwrap();
    r.page = Some(mail::env::Env { statute_guards: guards.display().to_string(), db: "a-database-the-page-must-not-need".into(), ..page_env(r.dir.path()) });
    r
}

fn mails(r: &Passes) -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(r.dir.join("mail/operator/new")) else { return Vec::new() };
    entries.map(|e| std::fs::read_to_string(e.unwrap().path()).unwrap()).collect()
}

const BROKER_KEY: &str = heimdall::broker::KEY;

#[test_id(t0770en)]
#[test]
fn the_broker_page_is_an_urgent_alert_naming_when_the_outage_began_and_why() {
    let mut broker = testkit::broker::Broker::up();
    let bus = heimdall::broker::Bus::At(broker.socket().to_path_buf());
    let mut r = paging();
    broker.stop();
    let first_down = (r.now + TICK) / 1000;

    r.ticks(2, connecting(&bus));

    let mails = mails(&r);
    assert_eq!(mails.len(), 1, "{:?}", r.errors);
    for needle in [
        "\nSubject: The broker is down: the Concierge cannot see watchers, asks or mail\n",
        "\nX-Spira-Kind: alert\n",
        "\nX-Spira-Urgent: yes\n",
        &format!("Down since: {}", spira_runtime::watchers::iso8601(first_down)),
        "The last connect error was: ",
    ] {
        assert!(mails[0].contains(needle), "{needle:?} missing from {}", mails[0]);
    }
    let message = r.store.row(BROKER_KEY).unwrap().message;
    assert!(message.starts_with("The broker is down"), "{message}");
}

#[test_id(tal7zjy)]
#[test]
fn with_the_store_also_down_the_operator_is_still_mailed_and_the_condition_follows_the_store() {
    let mut broker = testkit::broker::Broker::up();
    let bus = heimdall::broker::Bus::At(broker.socket().to_path_buf());
    let mut r = paging();
    broker.stop();
    r.store.set_down(true);
    r.ticks(2, connecting(&bus));
    assert_eq!(mails(&r).len(), 1, "{:?}", r.errors);
    let fallback = std::fs::read_to_string(r.dir.join("heimdall.alerts.json")).unwrap();
    assert!(fallback.contains(BROKER_KEY), "{fallback}");

    r.store.set_down(false);
    r.tick(connecting(&bus));
    assert_eq!(r.store.state(BROKER_KEY), Some((true, 1)));
    assert_eq!(mails(&r).len(), 1);

    r.store.set_down(true);
    broker.restart();
    r.tick(connecting(&bus));
    r.store.set_down(false);
    assert_eq!(r.store.state(BROKER_KEY), Some((true, 1)), "positive control: the clear did not reach the store");
    r.tick(connecting(&bus));
    assert_eq!(r.store.state(BROKER_KEY), Some((false, 1)), "a clear the store missed is sent again");
}

#[test_id(t9t76g0)]
#[test]
fn a_mail_that_fails_is_reported_leaves_the_condition_standing_and_is_sent_by_a_later_pass() {
    let mut broker = testkit::broker::Broker::up();
    let bus = heimdall::broker::Bus::At(broker.socket().to_path_buf());
    let mut r = paging();
    broker.stop();
    std::fs::write(r.dir.join("mail"), "a file where the mail root goes").unwrap();
    r.ticks(2, connecting(&bus));
    assert_eq!(r.store.state(BROKER_KEY), Some((true, 1)));
    assert!(r.errors.iter().any(|l| l.contains("could not mail the operator")), "{:?}", r.errors);

    std::fs::remove_file(r.dir.join("mail")).unwrap();
    r.tick(connecting(&bus));
    assert_eq!(mails(&r).len(), 1);
}

const RESTARTS_ALARM: &str = "alarm/restart-loop:a.service";
const STREAK_ALARM: &str = "alarm/gate-red-streak-spira";

fn halted() -> Snapshot {
    Snapshot { world_halted: true, db_reachable: true, mirror_age_secs: Some(10), ..Snapshot::default() }
}

fn restarting(world: &World, delta: Option<u64>) {
    world.lock().unwrap().restart_alerts = delta.map(|d| ("a.service".to_string(), d)).into_iter().collect();
}

#[test_id(tabwjbu)]
#[test]
fn an_alert_that_keeps_firing_is_one_retained_value_a_subscriber_hears_once_until_it_passes() {
    let broker = testkit::broker::Broker::up();
    let mut raw = testkit::broker::Subscriber::to(broker.socket(), &["alarm/#"]);
    let mut subscriber = spira_sub::core::Core::new(std::sync::Arc::new(runtime::ports::VirtualClock::new(0)), spira_sub::core::Saved::default(), std::time::Duration::ZERO);
    let (mut r, world) = alarming_with(&broker, PASS_SET, Snapshot { restart_alerts: vec![("a.service".into(), 5)], ..halted() });

    for delta in [6, 7] {
        restarting(&world, Some(delta));
        pass(&mut r);
    }

    let held = alarms(&broker);
    assert_eq!(held.len(), 1, "{held:?}");
    let (topic, value) = &held[0];
    assert_eq!((topic.as_str(), &value["text"]), (RESTARTS_ALARM, &serde_json::json!("a.service restarted 5 time(s) in the last 60m")));
    assert!(value["since"].is_i64() && value["since"] == value["at"], "{value}");
    subscriber.add("alarm/+", "", false, spira_sub::core::Mode::Spending).unwrap();

    restarting(&world, None);
    pass(&mut r);

    assert_eq!(alarms(&broker), vec![]);
    let (mut values, mut heard) = (0, Vec::new());
    loop {
        let got = raw.recv();
        assert_eq!(got.topic, RESTARTS_ALARM);
        if got.payload.is_empty() {
            break;
        }
        values += 1;
        heard.extend(subscriber.message(&got.topic, &got.payload, true, spira_sub::core::Mode::Spending).lines);
    }
    assert!(values >= 3, "each firing tick sends the value: {values}");
    assert_eq!(heard.len(), 1, "{heard:?}");
}

fn sorted_alarms(broker: &testkit::broker::Broker) -> Vec<(String, serde_json::Value)> {
    let mut held = alarms(broker);
    held.sort_by(|a, b| a.0.cmp(&b.0));
    held
}

#[test_id(tg1fciw)]
#[test]
fn two_alerts_are_two_topics_and_each_clears_on_its_own() {
    let broker = testkit::broker::Broker::up();
    let (mut r, world) = alarming_with(&broker, PASS_SET, Snapshot { restart_alerts: vec![("a.service".into(), 5)], ..halted() });
    world.lock().unwrap().gate_runs = vec![("spira".into(), reds(&["a", "b", "c", "d"], CARGO))];
    pass(&mut r);

    let held = sorted_alarms(&broker);
    let topics: Vec<&str> = held.iter().map(|(t, _)| t.as_str()).collect();
    assert_eq!(topics, [STREAK_ALARM, RESTARTS_ALARM], "a key's / does not split its topic");
    let since = |held: &[(String, serde_json::Value)], i: usize| held[i].1["since"].as_u64().unwrap();
    let (streak_since, restarts_since) = (since(&held, 0), since(&held, 1));
    assert_eq!(streak_since - restarts_since, TICK / 1000);

    restarting(&world, None);
    pass(&mut r);
    assert_eq!(sorted_alarms(&broker).iter().map(|(t, _)| t.as_str()).collect::<Vec<_>>(), [STREAK_ALARM]);

    restarting(&world, Some(5));
    pass(&mut r);
    assert_eq!(since(&sorted_alarms(&broker), 1), restarts_since + 3 * TICK / 1000, "an alert that returns first fired when it returned");
}

#[test_id(tejkjox)]
#[test]
fn with_the_broker_stopped_the_tick_completes_and_carries_the_alarm() {
    let mut broker = testkit::broker::Broker::up();
    let (mut r, world) = alarming_with(&broker, PASS_SET, halted());
    broker.stop();
    world.lock().unwrap().gate_runs = vec![("spira".into(), no_verdicts(&["a", "b", "c", "d"], "fence-silent"))];

    pass(&mut r);
    pass(&mut r);

    let carry = t::recorded::<H>(&r).expect("the carry");
    assert_eq!(carry.keys[NOVERDICT].phase, Phase::Firing, "the condition is raised: {carry:?}");
    assert_eq!(standing(&carry), [(NOVERDICT, false)]);
}
