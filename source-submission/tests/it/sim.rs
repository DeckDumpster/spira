//! The program's double at the boundary the scheduler's host speaks to the real one across: on
//! virtual time it publishes an event at a set time and answers the reload, and once it has
//! exited the reload fails naming it while another task goes on.

use std::sync::{Arc, Mutex};

use runtime::event::{EventKind, EventKindTag};
use runtime::host::VirtualDriver;
use runtime::ports::VirtualClock;
use runtime::programs::Published;
use runtime::{
    Command, Ctx, EffectSpec, Engine, Event, Handler, MemJournal, Projection, Registration,
};
use sim::doubles::Doubles;
use sim::programs::{ShippedPrograms, Step};

const ASK: EventKindTag = "fixture.reload";
const OTHER: EventKindTag = "fixture.other";
const RELOAD: &str = "submission-provision.unit_restart";
const PROGRAM: &str = "source-submission";
const OTHER_EFFECT: &str = "fixture.other.run";

/// Asks for the reload on one event, and for another task's effect on another.
struct Asks;

impl Handler for Asks {
    fn interests(&self) -> &[EventKindTag] {
        &[ASK, OTHER]
    }

    fn handle(&self, _: &Ctx, _: &Projection, ev: &Event) -> Vec<Command> {
        let spec = match ev.kind.tag.as_str() {
            ASK => EffectSpec::keyed(RELOAD, format!("reload/{}", ev.at), "submission", 30_000),
            _ => EffectSpec::keyed(OTHER_EFFECT, format!("other/{}", ev.at), "", 1_000),
        };
        vec![Command::Effect(spec)]
    }
}

struct World {
    driver: VirtualDriver,
    journal: Arc<MemJournal>,
    programs: Arc<ShippedPrograms>,
    other_ran: Arc<Mutex<u32>>,
}

fn world(publishing: Vec<(u64, Published)>) -> World {
    let tree = testkit::manifest_dir().join("..");
    let programs = ShippedPrograms::of(&tree).expect("the tree's programs are declared");
    for (at, event) in publishing {
        programs
            .program(PROGRAM)
            .expect("declared")
            .publish(at, event);
    }
    let programs = Arc::new(programs);
    let clock = VirtualClock::new(0);
    let journal = MemJournal::new();
    let engine = Engine::open(
        journal.clone(),
        Arc::new(clock.clone()),
        vec![Registration::new("asks", Asks)],
        1,
    )
    .unwrap();
    let other_ran = Arc::new(Mutex::new(0));
    let ran = other_ran.clone();
    let runner = Doubles::default().double(OTHER_EFFECT, move |_| {
        *ran.lock().unwrap() += 1;
        Ok(String::new())
    });
    let driver =
        VirtualDriver::new(engine, clock, Arc::new(runner)).with_programs(programs.clone());
    World {
        driver,
        journal,
        programs,
        other_ran,
    }
}

fn published(id: &str) -> Published {
    Published {
        event: 0,
        id: id.into(),
        stream: "submission".into(),
        tag: "submission.accepted".into(),
        body: "{}".into(),
        wait: true,
    }
}

#[test_id(tbtpgls)]
#[test]
fn the_double_publishes_an_event_at_its_set_virtual_time_and_the_scheduler_journals_it_then() {
    let mut w = world(vec![(7_000, published("submission/<a@spira>"))]);
    w.driver.run_until(20_000).unwrap();
    let journaled: Vec<_> = w
        .journal
        .log()
        .into_iter()
        .filter(|e| e.kind.tag == "submission.accepted")
        .collect();
    assert_eq!(journaled.len(), 1);
    assert_eq!(journaled[0].at, 7_000);
}

#[test_id(tkdighq)]
#[test]
fn the_reload_is_answered_by_the_double_and_fails_naming_it_once_it_has_exited_while_another_task_runs(
) {
    let mut w = world(vec![]);
    w.programs
        .program(PROGRAM)
        .unwrap()
        .push(Step::Answer(r#"{"listening":"127.0.0.1:2587"}"#.into()));
    w.driver.engine_mut().start("asks", EventKind::new(ASK, ""));
    w.driver.settle().unwrap();
    let outcomes = |w: &World, tag: &str| {
        w.journal
            .log()
            .into_iter()
            .filter(|e| e.kind.tag == tag)
            .map(|e| e.kind.body)
            .collect::<Vec<_>>()
    };
    assert!(outcomes(&w, "effect.succeeded")
        .iter()
        .any(|b| b.contains("127.0.0.1:2587")));

    w.programs
        .program(PROGRAM)
        .unwrap()
        .push(Step::Exit("exit status: 2".into()));
    w.driver.step(1_000).unwrap();
    w.driver
        .engine_mut()
        .start("asks2", EventKind::new(ASK, ""));
    w.driver.settle().unwrap();
    w.driver
        .engine_mut()
        .start("asks3", EventKind::new(ASK, ""));
    w.driver
        .engine_mut()
        .start("asks4", EventKind::new(OTHER, ""));
    w.driver.settle().unwrap();
    let failed = outcomes(&w, "effect.failed");
    assert!(
        failed
            .iter()
            .any(|b| b.contains(&format!("{PROGRAM} exited: exit status: 2"))),
        "the reload that finds it exiting fails naming it: {failed:?}"
    );
    assert!(
        failed
            .iter()
            .any(|b| b.contains(&format!("{PROGRAM} is not running"))),
        "a reload after it has exited fails naming it: {failed:?}"
    );
    assert_eq!(*w.other_ran.lock().unwrap(), 1, "another task still runs");

    let double = w.programs.program(PROGRAM).unwrap();
    double.restart();
    double.push(Step::Answer(r#"{"listening":"127.0.0.1:2588"}"#.into()));
    w.driver
        .engine_mut()
        .start("asks5", EventKind::new(ASK, ""));
    w.driver.settle().unwrap();
    assert!(outcomes(&w, "effect.succeeded")
        .iter()
        .any(|b| b.contains("127.0.0.1:2588")));
}
