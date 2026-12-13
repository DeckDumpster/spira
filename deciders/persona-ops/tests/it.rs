//! `persona.ops` through the scheduler's own call path: the task composed from its decider's
//! directory alone, the engine journaling and restoring its carry, a topic message heard one at a
//! time, the session's end heard from the units' stream, and every request answered by a double.

use decider::Decider;
use deciders::persona_ops as po;
use runtime::event::{EventKind, Registration, TopicChanged, TOPIC_STREAM};
use runtime::journal::{Journal, StateRow, Turn};
use runtime::sources::UNITS_STREAM;
use runtime::taskrig::TaskRig;
use unit_model::{Exit, UnitFacts, UnitHandle, UnitRan, UnitState, UNIT_FACTS};

const DECLARATION: &str = include_str!("../task.toml");
const ROW: &str = include_str!("../row.toml");
const RUN: &str = "r7";

fn declared() -> task_declaration::Declaration {
    let mut declared = task_declaration::parse(DECLARATION).expect("the declaration parses");
    task_declaration::parse_row(&mut declared, ROW).expect("the row declaration parses");
    declared
}

fn registration() -> Registration {
    let d = declared();
    let keys: Vec<&str> = d.keys.iter().map(String::as_str).collect();
    let effects: Vec<&str> = d.effects.iter().map(String::as_str).collect();
    let config = d
        .keys
        .iter()
        .map(|k| {
            let v = if k == po::CADENCE_KEY {
                "300"
            } else {
                "pinned"
            };
            (k.clone(), v.to_string())
        })
        .collect();
    task_kernel::decide::registration_on::<po::Decide>(
        &d.name,
        d.stream.as_deref(),
        d.tick.as_deref(),
        d.period.is_some(),
        &keys,
        &effects,
        &config,
    )
}

fn pass(state: serde_json::Value) -> EventKind {
    TopicChanged {
        topic: po::OPS_TOPIC.into(),
        payload: state.to_string(),
    }
    .kind()
}

fn wanted(prompt: &str) -> EventKind {
    pass(serde_json::json!({"state": "wanted", "at": 1, "prompt": prompt}))
}

fn finished() -> EventKind {
    pass(serde_json::json!({"state": "finished", "at": 2, "session": "s"}))
}

fn session_ended(exit: Exit) -> EventKind {
    let ran = UnitRan {
        handle: UnitHandle::of(po::NAME, RUN).unwrap(),
        exit,
        duration_ms: 5,
    }
    .event_kind();
    EventKind::new(&ran.tag, &ran.body)
}

struct World {
    rig: TaskRig,
    stream: String,
    tick: EventKind,
}

fn doubles(rig: TaskRig) -> TaskRig {
    let answer = |_: &str| Ok(String::new());
    rig.double(po::OBSERVE, |input| {
        let asked: serde_json::Value = serde_json::from_str(input).expect("the observe is json");
        let prompt = asked["sweep"].as_str().unwrap_or_default();
        Ok(serde_json::json!({
            "halted": false, "rune_present": true,
            "prompt_head": prompt.lines().next().unwrap_or_default(), "prompt": prompt,
            "live": 0, "max": 1, "draining": false, "pause": "Open",
        })
        .to_string())
    })
    .double(po::INTAKE_INSTALL, answer)
    .double(po::BRIEF, |_| {
        Ok(serde_json::json!({
            "name": "ops-unit", "sys_file": "sys/dir/sys.md", "task_file": "sys/dir/task.md",
            "argv": ["claude", "-p"], "env": [["K", "V"]],
        })
        .to_string())
    })
    .double(po::UNIT_START, answer)
    .double(unit_model::UNIT_STOP, answer)
    .double(po::LEDGER, answer)
    .double(po::CLEANUP, answer)
    .double(decider::PUBLISH, answer)
}

fn world() -> World {
    let d = declared();
    let (_, stream, tick) =
        task_kernel::decide::boot_on(&d.name, d.stream.as_deref(), d.tick.as_deref());
    World {
        rig: doubles(TaskRig::new(1, registration()).expect("the row boots")),
        stream: stream.to_string(),
        tick,
    }
}

impl World {
    /// The carry the handler this decider replaces journaled: one row for each field it kept.
    fn resumed_from(&mut self, carry: serde_json::Value) {
        let state = carry
            .as_object()
            .expect("a carry is an object")
            .iter()
            .map(|(field, value)| StateRow {
                task: po::NAME.into(),
                skey: field.clone(),
                value: value.to_string(),
                at: 0,
            })
            .collect();
        self.rig
            .journal
            .commit(&Turn {
                state,
                tasks: [po::NAME.to_string()].into(),
                ..Turn::default()
            })
            .expect("the carry is stored");
        self.rig
            .reopen(registration())
            .expect("the runtime restarts");
    }

    fn woken(&mut self) {
        self.rig
            .tick(&self.stream, self.tick.clone())
            .expect("the wake runs");
    }

    fn asked(&self) -> Vec<String> {
        self.rig
            .requested()
            .iter()
            .map(|r| r.name.clone())
            .collect()
    }

    fn count(&self, name: &str) -> usize {
        self.asked().iter().filter(|n| *n == name).count()
    }

    fn carry(&self) -> po::Carry {
        serde_json::from_str(
            &self
                .rig
                .journaled()
                .into_iter()
                .rfind(|e| e.kind.tag == "persona.ops.state")
                .expect("the carry is journaled")
                .kind
                .body,
        )
        .expect("the carry parses")
    }
}

#[test_id(tzi1n9w)]
#[test]
fn the_task_registers_from_its_directory_alone_and_a_wanted_sweep_woken_by_its_tick_is_run_to_a_session(
) {
    let d = declared();
    assert_eq!(
        (d.name.as_str(), d.stream.as_deref(), d.tick.as_deref()),
        (po::NAME, Some("task.persona.ops"), Some("ops.tick"))
    );
    let mut w = world();
    w.rig.deliver(TOPIC_STREAM, wanted("do the sweep")).unwrap();
    w.woken();
    assert_eq!(
        w.asked(),
        [
            po::OBSERVE,
            po::INTAKE_INSTALL,
            po::BRIEF,
            po::UNIT_START,
            po::LEDGER
        ]
    );
    let start = w
        .rig
        .requested()
        .iter()
        .find(|r| r.name == po::UNIT_START)
        .unwrap();
    assert_eq!(start.key, format!("ops/{}", w.carry().run_id.unwrap()));
    let unit: po::UnitSpec = serde_json::from_str(&start.input).unwrap();
    assert_eq!(
        (unit.argv.as_slice(), unit.task.as_str()),
        (
            ["claude".to_string(), "-p".to_string()].as_slice(),
            po::NAME
        )
    );
    assert_eq!(w.carry().state, po::Phase::Running);
}

#[test_id(t67pua2)]
#[test]
fn a_wanted_then_a_finished_before_the_next_turn_still_leads_to_one_session() {
    let mut w = world();
    w.rig.deliver(TOPIC_STREAM, wanted("do the sweep")).unwrap();
    w.rig.deliver(TOPIC_STREAM, finished()).unwrap();
    w.woken();
    assert_eq!(w.count(po::UNIT_START), 1, "{:?}", w.asked());
    let brief = w
        .rig
        .requested()
        .iter()
        .find(|r| r.name == po::BRIEF)
        .unwrap();
    let ask: serde_json::Value = serde_json::from_str(&brief.input).unwrap();
    assert_eq!(ask["act"]["prompt"], "do the sweep");
    assert_eq!(ask["cfg"]["SPIRA_AGENT"], "pinned");
}

#[test_id(tgxf112)]
#[test]
fn a_session_the_task_started_is_stopped_at_its_deadline_after_messages_heard_while_it_ran() {
    let mut w = world();
    w.rig.deliver(TOPIC_STREAM, wanted("do the sweep")).unwrap();
    w.woken();
    assert_eq!(w.carry().state, po::Phase::Running);
    w.rig.advance(po::RUN_DEADLINE_MS / 2).unwrap();
    w.rig.deliver(TOPIC_STREAM, finished()).unwrap();
    w.rig.deliver(TOPIC_STREAM, wanted("again")).unwrap();
    assert_eq!(w.count(unit_model::UNIT_STOP), 0);
    w.rig.advance(po::RUN_DEADLINE_MS / 2).unwrap();
    assert_eq!(w.count(unit_model::UNIT_STOP), 1, "{:?}", w.asked());
    assert_eq!(w.count(po::UNIT_START), 1);
}

#[test_id(tpcz2n9)]
#[test]
fn an_event_another_task_sends_to_its_stream_with_its_tick_wakes_it() {
    let mut w = world();
    w.rig.deliver(TOPIC_STREAM, wanted("p")).unwrap();
    w.rig.deliver(&w.stream.clone(), w.tick.clone()).unwrap();
    assert_eq!(w.asked().first().map(String::as_str), Some(po::OBSERVE));
}

#[test_id(tb84m14)]
#[test]
fn a_carry_the_handler_journaled_is_resumed_and_the_first_turn_acts_on_it() {
    let mut w = world();
    w.resumed_from(serde_json::json!({
        "state": "Idle", "run_id": null, "name": null, "started_at": null, "red": 0,
        "red_why": null, "red_since": null, "head": null, "swept_head": null,
        "watch": {"held": [], "published": {}}, "wanted": "carried prompt", "sweeping": null,
    }));
    w.woken();
    let observe = w
        .rig
        .requested()
        .iter()
        .find(|r| r.name == po::OBSERVE)
        .expect("the first turn observes");
    let asked: serde_json::Value = serde_json::from_str(&observe.input).unwrap();
    assert_eq!(asked["sweep"], "carried prompt");
    assert_eq!(w.count(po::UNIT_START), 1, "{:?}", w.asked());
}

#[test_id(tov1on9)]
#[test]
fn a_session_the_handler_journaled_as_running_is_not_started_again_is_stopped_at_its_deadline_and_its_end_recorded_once(
) {
    let mut w = world();
    w.resumed_from(serde_json::json!({
        "state": "Running", "run_id": RUN, "name": "ops-unit", "started_at": 0, "red": 0,
        "red_why": null, "red_since": null, "head": "do the sweep", "swept_head": "do the sweep",
        "watch": {"held": [], "published": {}}, "wanted": "do the sweep", "sweeping": "do the sweep",
        "rev": 9,
    }));
    w.woken();
    assert!(
        w.asked().is_empty(),
        "a restart asks nothing: {:?}",
        w.asked()
    );
    w.rig.advance(po::RUN_DEADLINE_MS).unwrap();
    assert_eq!(w.count(unit_model::UNIT_STOP), 1, "{:?}", w.asked());
    assert_eq!(w.count(po::UNIT_START), 0);
    w.rig
        .deliver(UNITS_STREAM, session_ended(Exit::Code(0)))
        .unwrap();
    w.rig
        .deliver(UNITS_STREAM, session_ended(Exit::Code(0)))
        .unwrap();
    assert_eq!(
        (w.count(po::LEDGER), w.count(po::CLEANUP)),
        (1, 1),
        "{:?}",
        w.asked()
    );
    let done = w
        .rig
        .requested()
        .iter()
        .find(|r| r.name == po::LEDGER)
        .unwrap();
    assert_eq!(done.key, format!("ops/{RUN}/done"));
    assert_eq!(w.carry().state, po::Phase::Idle);
}

fn hanging(effect: &str) -> World {
    World {
        rig: doubles(TaskRig::new(1, registration()).expect("the row boots")).hanging(effect),
        ..world()
    }
}

/// A world whose `unit.start` was lost at a restart, and whose unit manager then reports `state`.
fn start_lost(state: UnitState) -> World {
    let mut w = hanging(po::UNIT_START);
    w.rig = w.rig.double(UNIT_FACTS, move |_| {
        let facts = UnitFacts {
            state,
            ..UnitFacts::absent()
        };
        Ok(serde_json::to_string(&facts).unwrap())
    });
    w.rig.deliver(TOPIC_STREAM, wanted("p")).unwrap();
    w.woken();
    assert_eq!(w.count(po::UNIT_START), 1);
    w.rig.reopen(registration()).expect("the runtime restarts");
    w.woken();
    assert_eq!(w.count(po::UNIT_START), 1, "{:?}", w.asked());
    assert_eq!(w.count(UNIT_FACTS), 1, "{:?}", w.asked());
    w
}

#[test_id(tj9wx5z)]
#[test]
fn a_session_start_lost_at_a_restart_whose_unit_runs_is_resumed_with_its_deadline_armed() {
    let mut w = start_lost(UnitState::Active);
    assert_eq!(w.carry().state, po::Phase::Running);
    w.rig.advance(po::RUN_DEADLINE_MS).unwrap();
    assert_eq!(w.count(unit_model::UNIT_STOP), 1, "{:?}", w.asked());
    assert_eq!(w.count(po::UNIT_START), 1);
}

#[test_id(tnhqyi4)]
#[test]
fn a_session_start_lost_at_a_restart_with_no_unit_is_recorded_red_and_swept_again_as_a_new_run() {
    let mut w = start_lost(UnitState::Absent);
    assert_eq!(w.carry().state, po::Phase::Idle);
    assert_eq!(
        w.carry().red_why.as_deref(),
        Some("unit.start was lost at a restart and no unit runs")
    );
    w.rig.advance(300_000).unwrap();
    let keys: Vec<&str> = w
        .rig
        .requested()
        .iter()
        .filter(|r| r.name == po::UNIT_START)
        .map(|r| r.key.as_str())
        .collect();
    assert_eq!(keys.len(), 2, "{:?}", w.asked());
    assert_ne!(keys[0], keys[1]);
}

#[test_id(tgvmmo9)]
#[test]
fn a_brief_that_hangs_past_its_deadline_is_followed_by_a_second_attempt() {
    let mut w = hanging(po::BRIEF);
    w.rig.deliver(TOPIC_STREAM, wanted("p")).unwrap();
    w.woken();
    assert_eq!(w.carry().state, po::Phase::Briefing);
    w.rig.advance(po::BRIEF_DEADLINE_MS).unwrap();
    w.rig.advance(300_000).unwrap();
    assert_eq!(
        (w.count(po::OBSERVE), w.count(po::INTAKE_INSTALL)),
        (2, 2),
        "{:?}",
        w.asked()
    );
}

#[test_id(tv94k6i)]
#[test]
fn the_decider_declares_nothing_the_scheduler_would_fetch_from_the_store() {
    assert!(po::Decide.declares().is_empty());
}
