//! T1–T6 for `inbox.notify` (contract `wiki/projects/spira/designs/tasks/inbox-notify.md`). The
//! behaviour tests are red until the task is ported: the stub's `decide` panics, the rig
//! quarantines the stream, and `assert_healthy` turns that into the failure.

use std::sync::{Arc, Mutex};

use runtime::engine::LastOutcome;
use runtime::event::{
    Command, CorrelationId, Ctx, EffectSpec, Event, EventId, EventKind, Projection, StreamKey,
    EFFECT_REQUESTED, EFFECT_SUCCEEDED,
};
use runtime::taskrig::{assert_silent_tick, effects_runnable, TaskRig};
use runtime::units::UNIT_START;
use spira_runtime::tasks::d::acceptance as acc;
use spira_runtime::tasks::e::inbox_notify::*;

const MIN: u64 = 60_000;

fn config() -> Config {
    Config {
        actionable: "FAIL|DEGRADED".into(),
        health_timeout_s: 10,
        notify_age_s: 1800,
        instance: "prod".into(),
        run: "r".into(),
        watchers: "h/spira/watchers".into(),
        watchers_overlay: String::new(),
        mail_readers: "concierge".into(),
        mail_unread_age_s: 1800,
        mail: "m".into(),
    }
}

fn row(name: &str, lines: u64, cursor: u64, unread: &[&str]) -> RowView {
    RowView {
        name: name.into(),
        kind: "log".into(),
        lines,
        cursor,
        unread: unread.iter().map(|s| s.to_string()).collect(),
        pending: None,
        unhealthy: None,
    }
}

/// Every cursor at its line count, the extern unit active and healthy.
fn caught_up() -> Snapshot {
    Snapshot {
        now: 0,
        halted: false,
        rows: vec![row("gate", 40, 40, &[]), row("mail-deliver", 3, 3, &[])],
        units: [(
            "spira-mail-deliver-prod.service".to_string(),
            ("active".to_string(), 0),
        )]
        .into(),
        health: [("mail-deliver".to_string(), Health::Ok)].into(),
        mail: Some(MailInputs {
            fingerprint: "quiet".into(),
            ..MailInputs::default()
        }),
    }
}

fn stale() -> Snapshot {
    let mut s = caught_up();
    s.rows[0] = row(
        "gate",
        41,
        40,
        &["[2026-11-03T00:00:00Z] gate FAIL test-x.sh"],
    );
    s
}

fn degraded() -> Snapshot {
    let mut s = caught_up();
    s.health.insert(
        "mail-deliver".into(),
        Health::Degraded("no delivery in 900s".into()),
    );
    s
}

fn rig(seed: u64, world: Arc<Mutex<Snapshot>>) -> TaskRig {
    let (_, stream, kind) = InboxNotify::boot();
    let mut r = TaskRig::new(seed, InboxNotify::new(config()).registration())
        .unwrap()
        .double(OBSERVE, move |_| {
            Ok(serde_json::to_string(&*world.lock().unwrap()).unwrap())
        })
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
    r.requested()
        .iter()
        .filter(|q| q.name == ASK)
        .map(|q| q.input.clone())
        .collect()
}

fn carry(r: &TaskRig) -> Carry {
    r.journaled()
        .iter()
        .rev()
        .find(|e| e.kind.tag == STATE)
        .map(|e| serde_json::from_str(&e.kind.body).unwrap())
        .unwrap_or_default()
}

#[test_id(t9jbbol)]
#[test]
fn t1_the_row_is_registered_and_its_boot_arms_the_five_minute_tick() {
    let t = acc::row(NAME);
    assert_eq!(
        (t.stream(), t.effects, t.keys.concat()),
        (STREAM, EFFECTS, KEYS.to_vec())
    );
    let s = acc::pinned_settings(&[]).expect("settings from the complete fixture");
    assert_eq!((t.cadence_ms)(&s), CADENCE_MS);
    assert_eq!(
        Config::pinned().map(|_| ()),
        Ok(()),
        "every key resolves through the config door"
    );
    let mut r = TaskRig::new(1, (t.build)(&s)).unwrap();
    let (_, stream, kind) = (t.boot)();
    r.tick(stream, kind).unwrap();
    assert_eq!(r.engine().next_timer_at(), Some(CADENCE_MS));
    assert_eq!(
        r.requested()
            .iter()
            .map(|q| q.name.as_str())
            .collect::<Vec<_>>(),
        [OBSERVE]
    );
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
    assert!(
        asks(&r).is_empty(),
        "younger than SPIRA_NOTIFY_AGE asks nothing"
    );
    r.advance(35 * MIN).unwrap();
    assert_eq!(asks(&r).len(), 1, "stale past the age → one ask");
    assert!(carry(&r).stamp_backlog.is_some(), "stamp none → fp");
    r.advance(10 * MIN).unwrap();
    assert_eq!(asks(&r).len(), 1, "the same fingerprint is not asked again");
    *w.lock().unwrap() = caught_up();
    r.advance(CADENCE_MS).unwrap();
    assert!(
        carry(&r).pending.is_empty() && carry(&r).stamp_backlog.is_none(),
        "pending and stamp cleared when nothing is stale"
    );
    *w.lock().unwrap() = degraded();
    r.advance(CADENCE_MS).unwrap();
    assert!(
        carry(&r).unhealthy.contains_key("mail-deliver"),
        "unhealthy none → set"
    );
    *w.lock().unwrap() = Snapshot {
        halted: true,
        ..degraded()
    };
    r.advance(40 * MIN).unwrap();
    acc::assert_healthy(&r, STREAM);
    assert_eq!(asks(&r).len(), 1, "a health ask while halted is refused");
    assert!(
        carry(&r).unhealthy.is_empty(),
        "a halted world clears the unhealthy clock"
    );
}

#[test_id(tl5voox)]
#[test]
fn t4_every_effect_has_a_runner_and_a_double_and_the_module_spawns_nothing() {
    assert_eq!(
        acc::launcher(&acc::module_source("e/inbox_notify.rs")),
        None
    );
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
    assert!(
        a.len() == 1
            && a[0].contains(BACKLOG_SUBJECT)
            && a[0].contains("gate — 1 actionable event(s) with no reader, the oldest for")
            && a[0].contains("Watchd <watchd@spira>"),
        "{a:?}"
    );
    let mut r = rig(1, Arc::new(Mutex::new(degraded())));
    r.advance(35 * MIN).unwrap();
    let a = asks(&r);
    assert!(
        a.len() == 1
            && a[0].contains(HEALTH_SUBJECT)
            && a[0].contains("mail-deliver — DEGRADED for")
            && a[0].contains("no delivery in 900s"),
        "{a:?}"
    );
}

fn registration() -> runtime::event::Registration {
    InboxNotify::new(config()).registration()
}

/// A stale row asked about once and stamped.
fn asked_once() -> TaskRig {
    asked_once_in(Arc::new(Mutex::new(stale())), rig)
}

fn asked_once_in(
    world: Arc<Mutex<Snapshot>>,
    build: fn(u64, Arc<Mutex<Snapshot>>) -> TaskRig,
) -> TaskRig {
    let mut r = build(1, world);
    r.advance(35 * MIN).unwrap();
    assert_eq!(asks(&r).len(), 1);
    r
}

#[test_id(t0vsqgv)]
#[test]
fn the_carry_is_kept_as_rows_and_not_as_one_whole_row() {
    let rows = spira_runtime::tasks::a::kit::assert_kept_as_rows(&asked_once(), NAME);
    assert!(
        rows.iter().any(|k| k == "pending/gate") && rows.iter().any(|k| k == "stamp_backlog"),
        "{rows:?}"
    );
}

#[test_id(to6ce8f)]
#[test]
fn a_boot_repeats_no_side_effect_and_misses_none() {
    spira_runtime::tasks::a::kit::assert_boot_matches_an_unstopped_run(
        asked_once,
        registration,
        STREAM,
        EventKind::new(TICK, ""),
    );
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
    w.lock().unwrap().rows[0] = row(
        "gate",
        41,
        40,
        &["[2026-11-03T00:00:00Z] gate FAIL test-y.sh"],
    );
    r.advance(CADENCE_MS).unwrap();
    assert_eq!((matches(&r), asks(&r).len()), (m + 1, 2));
}

fn refusing_rig(seed: u64, world: Arc<Mutex<Snapshot>>) -> TaskRig {
    let (_, stream, kind) = InboxNotify::boot();
    let mut r = TaskRig::new(seed, InboxNotify::new(config()).registration())
        .unwrap()
        .double(OBSERVE, move |_| {
            Ok(serde_json::to_string(&*world.lock().unwrap()).unwrap())
        })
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
        .double(OBSERVE, move |_| {
            Ok(serde_json::to_string(&*world.lock().unwrap()).unwrap())
        })
        .double(ASK, |_| Ok("msg-1".into()))
        .double(
            SOP_MATCH,
            |_| Ok(r#"[{"handled":true,"note":null}]"#.into()),
        )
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

/// A reader mailbox and a reply path on disk, observed by the function the real observe calls.
struct MailWorld {
    dir: testkit::TempDir,
}

impl MailWorld {
    fn new(tag: &str) -> Arc<MailWorld> {
        let w = MailWorld {
            dir: testkit::TempDir::new(tag),
        };
        for sub in [
            "mail/concierge/new",
            "mail/concierge/cur",
            "mail/ops/new",
            "mail/ops/cur",
        ] {
            std::fs::create_dir_all(w.dir.path().join(sub)).unwrap();
        }
        Arc::new(w)
    }

    fn config(&self) -> watchd::mail_health::Config {
        let d = self.dir.path();
        watchd::mail_health::Config {
            mail_root: d.join("mail"),
            run_dir: d.join("run"),
            readers: vec!["concierge".into(), "ops".into()],
            unread_age_s: 1800,
        }
    }

    /// An unread message whose mtime is `at_s` on the rig's clock.
    fn deliver(&self, mailbox: &str, name: &str, at_s: u64) {
        let f = std::fs::File::create(
            self.dir
                .path()
                .join("mail")
                .join(mailbox)
                .join("new")
                .join(name),
        )
        .unwrap();
        f.set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(at_s))
            .unwrap();
    }
}

/// A booted rig over `world` whose mail check answers what `answer` holds.
fn mail_rig(world: &Arc<MailWorld>, answer: Arc<Mutex<Result<String, String>>>) -> TaskRig {
    let w = world.clone();
    let (_, stream, kind) = InboxNotify::boot();
    let mut r = TaskRig::new(1, registration())
        .unwrap()
        .double(OBSERVE, move |_| {
            Ok(serde_json::to_string(&Snapshot {
                mail: Some(mail_inputs(&w.config())),
                ..caught_up()
            })
            .unwrap())
        })
        .double(MAIL_HEALTH, move |_| answer.lock().unwrap().clone());
    r.tick(stream, kind).unwrap();
    r
}

fn passing() -> Arc<Mutex<Result<String, String>>> {
    Arc::new(Mutex::new(Ok("0".into())))
}

/// The virtual times the mail check was asked at.
fn checks(r: &TaskRig) -> Vec<u64> {
    r.requested()
        .iter()
        .filter(|q| q.name == MAIL_HEALTH)
        .map(|q| q.at)
        .collect()
}

#[test_id(tnx3x92)]
#[test]
fn an_unchanged_mailbox_and_reply_path_are_checked_once_and_not_again() {
    let w = MailWorld::new("inbox-idle");
    let mut r = mail_rig(&w, passing());
    r.advance(2 * CADENCE_MS).unwrap();
    assert_eq!(checks(&r), [0]);
    r.advance(10 * CADENCE_MS).unwrap();
    acc::assert_healthy(&r, STREAM);
    assert_eq!(checks(&r), [0]);
    assert!(
        r.requested()
            .iter()
            .all(|q| q.name != MAIL_HEALTH || !q.journaled),
        "the check stays a probe"
    );
    assert_silent_tick(&mut r, STREAM);
}

#[test_id(tas6mc8)]
#[test]
fn a_new_unread_message_is_checked_on_the_next_tick() {
    let w = MailWorld::new("inbox-new");
    let mut r = mail_rig(&w, passing());
    r.advance(CADENCE_MS).unwrap();
    w.deliver("concierge", "a", 400);
    r.advance(CADENCE_MS).unwrap();
    r.advance(CADENCE_MS).unwrap();
    assert_eq!(checks(&r), [0, 2 * CADENCE_MS]);
}

#[test_id(tfelp97)]
#[test]
fn each_unread_mailbox_is_checked_once_when_its_oldest_message_comes_due() {
    let w = MailWorld::new("inbox-due");
    w.deliver("concierge", "a", 0);
    w.deliver("ops", "b", 600);
    let mut r = mail_rig(&w, passing());
    r.advance(30 * MIN - 1).unwrap();
    assert_eq!(checks(&r), [0]);
    r.advance(1).unwrap();
    assert_eq!(checks(&r), [0, 30 * MIN]);
    r.advance(CADENCE_MS).unwrap();
    assert_eq!(checks(&r), [0, 30 * MIN]);
    r.advance(30 * MIN).unwrap();
    assert_eq!(checks(&r), [0, 30 * MIN, 40 * MIN]);
}

#[test_id(t6jthuh)]
#[test]
fn a_check_that_could_not_run_is_asked_every_tick_until_it_succeeds() {
    let w = MailWorld::new("inbox-failed");
    let answer = Arc::new(Mutex::new(Err(
        "watchd: mail-health could not check".to_string()
    )));
    let mut r = mail_rig(&w, answer.clone());
    r.advance(CADENCE_MS).unwrap();
    *answer.lock().unwrap() = Ok("0".into());
    r.advance(3 * CADENCE_MS).unwrap();
    assert_eq!(checks(&r), [0, CADENCE_MS, 2 * CADENCE_MS]);
}

#[test_id(t06phte)]
#[test]
fn a_restart_does_not_repeat_a_check_whose_inputs_did_not_move() {
    let w = MailWorld::new("inbox-restart");
    let mut r = mail_rig(&w, passing());
    r.reopen(registration()).unwrap();
    let (_, stream, kind) = InboxNotify::boot();
    r.tick(stream, kind).unwrap();
    acc::assert_healthy(&r, STREAM);
    assert_eq!(checks(&r), [0]);
}

#[test_id(tpd00aq)]
#[test]
fn the_next_due_time_still_ahead_is_reported_to_the_engine() {
    let stream = StreamKey(STREAM.into());
    let event = |id: &str, tag: &str, body: String, cause: Option<&str>| Event {
        id: EventId(id.into()),
        stream: stream.clone(),
        kind: EventKind::new(tag, &body),
        at: 200_000,
        cause: cause.map(|c| EventId(c.into())),
        correlation: CorrelationId("c".into()),
    };
    let asked = event(
        "q",
        EFFECT_REQUESTED,
        serde_json::json!({ "spec": EffectSpec::probe(OBSERVE, "", 1000), "deadline_at": 0 })
            .to_string(),
        None,
    );
    let mail = MailInputs {
        fingerprint: "f".into(),
        due: vec![100, 1900, 2400],
    };
    let answer = event(
        "a",
        EFFECT_SUCCEEDED,
        serde_json::to_string(&Snapshot {
            mail: Some(mail),
            ..caught_up()
        })
        .unwrap(),
        Some("q"),
    );
    let mut view = Projection::default();
    view.push(&asked);
    view.push(&answer);
    let dues: Vec<u64> = registration()
        .handler
        .handle(&Ctx::new(200_000, 0), &view, &answer)
        .iter()
        .filter_map(|c| match c {
            Command::Due { at } => Some(*at),
            _ => None,
        })
        .collect();
    assert_eq!(dues, [1_900_000]);
}

#[test_id(tlzey4z)]
#[test]
fn the_real_observe_carries_the_inputs_of_the_configured_check() {
    const CHILD: &str = "INBOX_NOTIFY_OBSERVE_CHILD";
    if let Ok(dir) = std::env::var(CHILD) {
        let snap: Snapshot = serde_json::from_str(&observe(None).expect("observe")).unwrap();
        let config = watchd::mail_health::Config::load().expect("the check's config");
        assert_eq!(config.mail_root, std::path::Path::new(&dir).join("mail"));
        let want = mail_inputs(&config);
        assert_eq!((want.due.len(), snap.mail), (1, Some(want)));
        return;
    }
    // watchd's context reads the process environment, so the observe runs in a child with its own.
    let dir = testkit::TempDir::new("inbox-observe");
    for sub in ["run", "mail/concierge/new", "mail/concierge/cur"] {
        std::fs::create_dir_all(dir.path().join(sub)).unwrap();
    }
    std::fs::write(dir.path().join("mail/concierge/new/a"), "x").unwrap();
    std::fs::write(dir.path().join("watchers"), "").unwrap();
    let release = spira_config::process::fixture_release(dir.path(), true);
    std::fs::write(release.join("spira/conf.sh"), "").unwrap();
    let at = |p: &str| dir.path().join(p).display().to_string();
    let toml = spira_config::process::fixture_toml(
        dir.path(),
        &[
            ("SPIRA_RUN", &at("run")),
            ("SPIRA_MAIL", &at("mail")),
            ("SPIRA_MAIL_READERS", "concierge=wake"),
            ("SPIRA_WATCHERS", &at("watchers")),
        ],
    );
    let name = module_path!().split_once("::").unwrap().1;
    let out = std::process::Command::new(std::env::current_exe().unwrap())
        .args([&format!("{name}::"), "--nocapture"])
        .env_clear()
        .env("CARGO_MANIFEST_DIR", testkit::manifest_dir())
        .env("HOME", dir.path())
        .env("SPIRA_HOME", testkit::manifest_dir().join("../spira"))
        .env("SPIRA_RELEASE", &release)
        .env("SPIRA_TOML", toml)
        .env(CHILD, dir.path())
        .output()
        .unwrap();
    let said = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(out.status.success() && said.contains("1 passed"), "{said}");
}

#[test_id(tcvfha6)]
#[test]
fn a_mail_health_probe_that_could_not_check_shows_as_the_tasks_failed_outcome() {
    let (_, stream, kind) = InboxNotify::boot();
    let mut r = TaskRig::new(1, registration())
        .unwrap()
        .double(
            OBSERVE,
            |_| Ok(serde_json::to_string(&caught_up()).unwrap()),
        )
        .double(MAIL_HEALTH, |_| {
            Err("watchd: mail-health could not check".into())
        });
    r.tick(stream, kind).unwrap();
    acc::assert_healthy(&r, STREAM);
    let journaled: Vec<bool> = r
        .requested()
        .iter()
        .filter(|q| q.name == MAIL_HEALTH)
        .map(|q| q.journaled)
        .collect();
    let outcome = r
        .engine()
        .status()
        .tasks
        .iter()
        .find(|t| t.name == NAME)
        .and_then(|t| t.last_outcome);
    assert_eq!(
        (journaled, outcome),
        (vec![false], Some(LastOutcome::Failed))
    );
}
