//! The control socket's `scheduler` verbs, over a real Unix socket.

use spira_runtime::status;

use std::sync::{Arc, Mutex};

use runtime::engine::StatusBoard;
use runtime::journal::MemJournal;
use runtime::ports::VirtualClock;
use runtime::socket::{answer, lc_call};
use runtime::*;

struct Ticker;
impl Handler for Ticker {
    fn interests(&self) -> &[EventKindTag] {
        &["tick"]
    }
    fn handle(&self, _: &Ctx, _: &Projection, ev: &Event) -> Vec<Command> {
        vec![
            Command::Schedule { at: ev.at + 1000, kind: EventKind::new("tick", "") },
            Command::Emit(EventKind::new("ticked", "ok")),
            Command::Effect(EffectSpec::keyed("write", "write", String::new(), 5000)),
        ]
    }
}

type Queue = Arc<Mutex<Vec<(String, String, EventKind)>>>;

fn serve(control: status::Control, dir: &testkit::TempDir) -> std::path::PathBuf {
    let path = dir.path().join("control.sock");
    let listener = std::os::unix::net::UnixListener::bind(&path).unwrap();
    std::thread::spawn(move || answer(&listener, &|argv| control.respond(argv)));
    path
}

/// Hears nothing: a task on the signal plane whose row is all `status` reads.
struct Silent;
impl runtime::Handler for Silent {
    fn interests(&self) -> &[runtime::EventKindTag] {
        &[]
    }
    fn handle(&self, _: &runtime::Ctx, _: &runtime::Projection, _: &runtime::Event) -> Vec<runtime::Command> {
        vec![]
    }
}

#[test_id(trts8jw)]
#[test]
fn status_halt_and_resume_round_trip_over_the_socket() {
    let (j, clock) = (MemJournal::new(), VirtualClock::new(0));
    let board = Arc::new(StatusBoard::default());
    let mut e = Engine::open(j, Arc::new(clock.clone()), vec![Registration::new("ticker", Ticker).with_effects(&["work", "page"]).with_signal_effects(&["page"]), Registration::new("pager", Silent).with_plane(runtime::Plane::Signal)], 1).unwrap().with_status_board(board.clone());
    let queue: Queue = Arc::default();
    let q = queue.clone();
    let submit: status::SubmitFn = Arc::new(move |id: &str, stream: &str, kind: EventKind| {
        q.lock().unwrap().push((id.into(), stream.into(), kind));
        Ok(())
    });
    let dir = testkit::TempDir::new("status-sock");
    let path = serve(status::Control::new(board.clone(), submit, Arc::new(clock.clone())), &dir);

    let early = lc_call(&path, &["scheduler", "status"]).unwrap_err();
    assert!(early.0.contains("no turn"), "before the first turn there is no picture: {early}");

    e.submit("t1", "t", EventKind::new("tick", "")).unwrap();
    clock.advance_to(40);
    e.run_until_idle().unwrap();
    let doc: serde_json::Value = serde_json::from_str(&lc_call(&path, &["scheduler", "status"]).unwrap()).unwrap();
    assert_eq!(doc["schema"], status::SCHEMA);
    assert_eq!(doc["at"], 40);
    e.run_slice(100).unwrap();
    let passed: serde_json::Value = serde_json::from_str(&lc_call(&path, &["scheduler", "status"]).unwrap()).unwrap();
    assert_eq!(passed["passed_at"], 40, "the watchdog judges the scheduler by this field");
    assert_eq!(doc["halted"], false);
    let t = &doc["tasks"][0];
    assert_eq!(t["name"], "ticker");
    assert_eq!(t["mode"], "act");
    assert_eq!(t["plane"], "work");
    assert_eq!(t["effects"], serde_json::json!([{"name": "work", "plane": "work"}, {"name": "page", "plane": "signal"}]), "status names each effect's plane under its task");
    assert_eq!((doc["tasks"][1]["name"].as_str(), doc["tasks"][1]["plane"].as_str()), (Some("pager"), Some("signal")), "status names each task's plane");
    assert_eq!((t["last_due_at"].as_u64(), t["last_fired_at"].as_u64(), t["lag_ms"].as_u64()), (Some(0), Some(40), Some(40)));
    assert_eq!(t["next_due_at"], 1000);
    assert_eq!(t["state"]["tag"], "ticked");
    assert_eq!(t["state"]["body_len"], 2);
    assert_eq!(t["in_flight"].as_array().unwrap().len(), 1);
    assert!(t["last_outcome"].is_null());
    assert!(t["last_commands"]["returned"].is_u64() && t["last_commands"]["admitted"].is_u64(), "status carries what the last fire returned and the engine admitted: {t}");
    assert_eq!(doc["classes"][0], serde_json::json!({"class": "host", "depth": 1, "refusals": 0}));

    assert!(lc_call(&path, &["scheduler", "halt", "maintenance"]).is_ok());
    for (id, stream, kind) in queue.lock().unwrap().drain(..) {
        e.submit(&id, &stream, kind).unwrap();
    }
    e.run_until_idle().unwrap();
    let doc: serde_json::Value = serde_json::from_str(&lc_call(&path, &["scheduler", "status"]).unwrap()).unwrap();
    assert_eq!(doc["halted"], true, "the halt verb journals a halt: {doc}");

    assert!(lc_call(&path, &["scheduler", "resume"]).is_ok());
    let ids: Vec<String> = queue.lock().unwrap().iter().map(|q| q.0.clone()).collect();
    for (id, stream, kind) in queue.lock().unwrap().drain(..) {
        assert_eq!((stream.as_str(), kind.tag.as_str()), (HALT_STREAM, SCHEDULER_RESUMED));
        e.submit(&id, &stream, kind).unwrap();
    }
    e.run_until_idle().unwrap();
    let doc: serde_json::Value = serde_json::from_str(&lc_call(&path, &["scheduler", "status"]).unwrap()).unwrap();
    assert_eq!(doc["halted"], false);
    assert_eq!(ids.len(), 1);

    let unknown = lc_call(&path, &["scheduler", "explode"]).unwrap_err();
    assert!(unknown.is_refused(), "an unknown verb is refused: {unknown}");
}

#[test_id(txvz9ia)]
#[test]
fn scheduler_tasks_answers_only_the_named_rows_in_the_shape_status_gives() {
    let (j, clock) = (MemJournal::new(), VirtualClock::new(0));
    let board = Arc::new(StatusBoard::default());
    let mut e = Engine::open(j, Arc::new(clock.clone()), vec![Registration::new("a", Ticker).with_effects(&["work"]), Registration::new("b", Silent).with_plane(runtime::Plane::Signal)], 1).unwrap().with_status_board(board.clone());
    let submit: status::SubmitFn = Arc::new(|_: &str, _: &str, _: EventKind| Ok(()));
    let dir = testkit::TempDir::new("status-tasks");
    let path = serve(status::Control::new(board, submit, Arc::new(clock.clone())), &dir);

    let early = lc_call(&path, &["scheduler", "tasks", "a"]).unwrap_err();
    assert!(early.0.contains("no turn"), "{early}");
    assert!(lc_call(&path, &["scheduler", "state", "a"]).unwrap_err().0.contains("carries no state yet"));

    e.submit("t1", "t", EventKind::new("tick", "")).unwrap();
    clock.advance_to(40);
    e.run_until_idle().unwrap();
    let ask = |argv: &[&str]| -> serde_json::Value { serde_json::from_str(&lc_call(&path, argv).unwrap()).unwrap() };
    let full = ask(&["scheduler", "status"]);
    let named = ask(&["scheduler", "tasks", "a"]);
    assert_eq!(named["tasks"].as_array().unwrap().len(), 1, "{named}");
    assert_eq!(named["tasks"][0], full["tasks"][0]);
    assert_eq!(named["tasks"][0]["name"], "a");
    for field in ["schema", "at", "passed_at", "halted", "held"] {
        assert_eq!(named[field], full[field], "{field}");
    }
    let none = ask(&["scheduler", "tasks"]);
    assert_eq!(none["tasks"], serde_json::json!([]));
    assert_eq!(ask(&["scheduler", "tasks", "b", "a"])["tasks"].as_array().unwrap().len(), 2);
    assert_eq!(ask(&["scheduler", "tasks", "nobody"])["tasks"], serde_json::json!([]));
    assert_eq!(lc_call(&path, &["scheduler", "state", "a"]).unwrap(), "ok");
    let state_refusal = |task: &str| lc_call(&path, &["scheduler", "state", task]).unwrap_err();
    assert!(state_refusal("b").is_refused() && state_refusal("b").0.contains("carries no state yet"));
    assert!(state_refusal("nobody").is_refused() && state_refusal("nobody").0.contains("no task nobody"));
}

struct Passed(&'static str);
impl Handler for Passed {
    fn interests(&self) -> &[EventKindTag] {
        &["tick"]
    }
    fn handle(&self, _: &Ctx, _: &Projection, _: &Event) -> Vec<Command> {
        vec![Command::Emit(EventKind::new("sentinel-call.state", self.0))]
    }
}

fn bound_rig(body: &'static str) -> (Engine, std::path::PathBuf, testkit::TempDir, VirtualClock) {
    let clock = VirtualClock::new(0);
    let board = Arc::new(StatusBoard::default());
    let e = Engine::open(MemJournal::new(), Arc::new(clock.clone()), vec![Registration::new("sentinel-call", Passed(body))], 1).unwrap().with_status_board(board.clone());
    let submit: status::SubmitFn = Arc::new(|_: &str, _: &str, _: EventKind| Ok(()));
    let dir = testkit::TempDir::new("bound-sock");
    let path = serve(status::Control::new(board, submit, Arc::new(clock.clone())), &dir);
    (e, path, dir, clock)
}

#[test_id(tb2sln6)]
#[test]
fn scheduler_bound_answers_the_carried_array_and_refuses_before_the_first_pass() {
    let (mut e, path, _dir, clock) = bound_rig(r#"{"bound":[{"class":"build-disk","limit":7,"held":9,"waiting":3,"over":true}]}"#);
    let early = lc_call(&path, &["scheduler", "bound"]).unwrap_err();
    assert!(early.0.contains("no call pass has run yet"), "{early}");
    e.submit("t1", "t", EventKind::new("tick", "")).unwrap();
    clock.advance_to(10);
    e.run_until_idle().unwrap();
    let got: serde_json::Value = serde_json::from_str(&lc_call(&path, &["scheduler", "bound"]).unwrap()).unwrap();
    assert_eq!(got, serde_json::json!([{"class": "build-disk", "limit": 7, "held": 9, "waiting": 3, "over": true}]));
}

#[test_id(tas175p)]
#[test]
fn scheduler_holds_answers_the_carried_holds_after_a_pass_and_refuses_before_one() {
    let hold = serde_json::json!({"id": "h1", "placed_by": "ryan", "placed_at_ms": 5, "bead": "sp-slain", "release": "pressure_clear"});
    let body: &'static str = Box::leak(serde_json::json!({"bound": [], "holds": [hold.clone()]}).to_string().into_boxed_str());
    let (mut e, path, _dir, clock) = bound_rig(body);
    assert!(lc_call(&path, &["scheduler", "holds"]).unwrap_err().0.contains("no call pass has run yet"));
    e.submit("t1", "t", EventKind::new("tick", "")).unwrap();
    clock.advance_to(10);
    e.run_until_idle().unwrap();
    let got: serde_json::Value = serde_json::from_str(&lc_call(&path, &["scheduler", "holds"]).unwrap()).unwrap();
    assert_eq!(got, serde_json::json!([hold]));
}

#[test_id(t2bykgh)]
#[test]
fn scheduler_bound_refuses_when_the_carry_holds_no_pass() {
    let (mut e, path, _dir, clock) = bound_rig("{}");
    e.submit("t1", "t", EventKind::new("tick", "")).unwrap();
    clock.advance_to(10);
    e.run_until_idle().unwrap();
    let err = lc_call(&path, &["scheduler", "bound"]).unwrap_err();
    assert!(err.0.contains("no call pass has run yet"), "{err}");
}

#[test_id(t4vt9dn)]
#[test]
fn scheduler_uncalled_refuses_before_the_first_pass_and_answers_the_carried_map() {
    let (mut e, path, _dir, clock) = bound_rig(r#"{"uncalled":{"skuld":"yielding — urgent bead(s) unclaimed: sp-x"}}"#);
    let early = lc_call(&path, &["scheduler", "uncalled"]).unwrap_err();
    assert!(early.0.contains("no call pass has run yet"), "{early}");
    e.submit("t1", "t", EventKind::new("tick", "")).unwrap();
    clock.advance_to(10);
    e.run_until_idle().unwrap();
    let got: serde_json::Value = serde_json::from_str(&lc_call(&path, &["scheduler", "uncalled"]).unwrap()).unwrap();
    assert_eq!(got, serde_json::json!({"skuld": "yielding — urgent bead(s) unclaimed: sp-x"}));
}

#[test_id(th9u5r6)]
#[test]
fn scheduler_state_answers_the_carried_body_and_refuses_what_has_none() {
    let body = r#"{"uncalled":{"builder":"the fleet ceiling (2) is full — not calling"}}"#;
    let (mut e, path, _dir, clock) = bound_rig(body);
    let early = lc_call(&path, &["scheduler", "state", "sentinel-call"]).unwrap_err();
    assert!(early.is_refused() && early.0.contains("carries no state yet"), "{early}");
    e.submit("t1", "t", EventKind::new("tick", "")).unwrap();
    clock.advance_to(10);
    e.run_until_idle().unwrap();
    assert_eq!(lc_call(&path, &["scheduler", "state", "sentinel-call"]).unwrap(), body);
    let none = lc_call(&path, &["scheduler", "state", "nosuch"]).unwrap_err();
    assert!(none.is_refused() && none.0.contains("no task nosuch"), "{none}");
}

struct Failing;
impl Handler for Failing {
    fn interests(&self) -> &[EventKindTag] {
        &["tick"]
    }
    fn handle(&self, _: &Ctx, _: &Projection, _: &Event) -> Vec<Command> {
        vec![Command::Effect(EffectSpec::keyed("probe", "probe", String::new(), 5000))]
    }
}

#[test_id(tlv85nb)]
#[test]
fn the_status_document_carries_the_last_failure_or_null() {
    let clock = VirtualClock::new(0);
    let board = Arc::new(StatusBoard::default());
    let regs = vec![Registration::new("failing", Failing).with_mode(Mode::Act), Registration::new("calm", Silent)];
    let mut e = Engine::open(MemJournal::new(), Arc::new(clock.clone()), regs, 1).unwrap().with_status_board(board.clone());
    e.submit("t1", "t", EventKind::new("tick", "")).unwrap();
    e.run_until_idle().unwrap();
    let key = e.pending_effects()[0].key.clone();
    e.complete(&key, Outcome::Failed("no unit manager".into())).unwrap();
    e.run_until_idle().unwrap();
    let doc = status::document(&board.get().unwrap());
    let task = |n: &str| doc["tasks"].as_array().unwrap().iter().find(|t| t["name"] == n).unwrap().clone();
    assert_eq!(task("failing")["last_failure"]["detail"], "no unit manager");
    assert_eq!(task("failing")["last_failure"]["effect"], "probe");
    assert!(task("calm")["last_failure"].is_null());
}

struct Carrying(&'static str);
impl Handler for Carrying {
    fn interests(&self) -> &[EventKindTag] {
        &["tick"]
    }
    fn handle(&self, _: &Ctx, _: &Projection, _: &Event) -> Vec<Command> {
        vec![Command::Emit(EventKind::new(spira_runtime::tasks::a::queue_step::STATE, self.0))]
    }
}

#[test_id(t24rtx6)]
#[test]
fn the_status_document_carries_the_waits_of_a_task_that_reads_them_or_null() {
    let clock = VirtualClock::new(0);
    let board = Arc::new(StatusBoard::default());
    let body = r#"{"repos":{"pokedumpster":{"state":"Idle","lock_skips":0,"fault_retries":0,"red_streak":0,"alarmed_head":null,"last_check":"none","waiting":{"on":"batch","id":"b1:2","pr":360,"owner":"concierge","since_ms":5,"ends_by":"owner concierge"}}}}"#;
    let regs = vec![Registration::new("queue.step", Carrying(body)), Registration::new("calm", Silent)];
    let mut e = Engine::open(MemJournal::new(), Arc::new(clock.clone()), regs, 1).unwrap().with_status_board(board.clone());
    e.submit("t1", "t", EventKind::new("tick", "")).unwrap();
    e.run_until_idle().unwrap();
    let doc = status::document(&board.get().unwrap());
    let task = |n: &str| doc["tasks"].as_array().unwrap().iter().find(|t| t["name"] == n).unwrap().clone();
    let w = &task("queue.step")["waits"];
    assert_eq!((w[0]["on"].as_str(), w[0]["id"].as_str(), w[0]["pr"].as_u64()), (Some("batch"), Some("b1:2"), Some(360)));
    assert_eq!((w[0]["repo"].as_str(), w[0]["since_ms"].as_u64(), w[0]["ends_by"].as_str()), (Some("pokedumpster"), Some(5), Some("owner concierge")));
    assert!(task("calm")["waits"].is_null());
}

#[test_id(t47mitc)]
#[test]
fn the_reconciler_host_reads_uncalled_from_the_carry_scheduler_uncalled_serves() {
    use reconciler::Host;
    let clock = VirtualClock::new(0);
    let board = Arc::new(StatusBoard::default());
    let body = r#"{"uncalled":{"mender":"yielding — urgent bead(s) unclaimed: sp-x"}}"#;
    let mut e = Engine::open(MemJournal::new(), Arc::new(clock.clone()), vec![Registration::new("sentinel-call", Passed(body))], 1).unwrap().with_status_board(board.clone());
    let mut host = spira_runtime::reconcile_host::RuntimeHost::new(Default::default(), Default::default(), None, std::path::PathBuf::new(), String::new(), 0, 0, String::new(), Default::default());
    assert!(host.uncalled().is_none(), "a host with no board cannot tell");
    host.board = Some(board);
    assert_eq!(host.uncalled(), Some(Err("cannot tell: no call pass has run yet".into())));
    e.submit("t1", "t", EventKind::new("tick", "")).unwrap();
    clock.advance_to(10);
    e.run_until_idle().unwrap();
    let want = std::collections::BTreeMap::from([("mender".to_string(), "yielding — urgent bead(s) unclaimed: sp-x".to_string())]);
    assert_eq!(host.uncalled(), Some(Ok(want)));
}

#[test_id(tdwgh2d)]
#[test]
fn the_reconciler_host_names_a_carry_it_cannot_decode() {
    use reconciler::Host;
    let clock = VirtualClock::new(0);
    let board = Arc::new(StatusBoard::default());
    let mut e = Engine::open(MemJournal::new(), Arc::new(clock.clone()), vec![Registration::new("sentinel-call", Passed(r#"{"uncalled":7}"#))], 1).unwrap().with_status_board(board.clone());
    let mut host = spira_runtime::reconcile_host::RuntimeHost::new(Default::default(), Default::default(), None, std::path::PathBuf::new(), String::new(), 0, 0, String::new(), Default::default());
    host.board = Some(board);
    e.submit("t1", "t", EventKind::new("tick", "")).unwrap();
    clock.advance_to(10);
    e.run_until_idle().unwrap();
    let err = host.uncalled().unwrap().unwrap_err();
    assert!(err.contains("does not decode"), "{err}");
}
