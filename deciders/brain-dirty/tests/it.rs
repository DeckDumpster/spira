//! `brain-dirty` through the scheduler's own call path: the row composed from its declaration asks
//! the source program the declaration names, and holds what the program answers.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use runtime::event::{Registration, EFFECT_TIMED_OUT};
use runtime::host::VirtualDriver;
use runtime::ports::{Clock, VirtualClock};
use runtime::taskrig::TaskRig;
use runtime::{
    Command, Ctx, Engine, Event, EventKind, EventKindTag, Handler, MemJournal, Projection,
};
use sim::doubles::Doubles;
use sim::programs::{ProgramDouble, Step};

use super::registration;

const DECLARATION: &str = include_str!("../task.toml");
const INTERVAL_MS: u64 = 60_000;
const NOW_MS: u64 = 1_000_000;
const READ: &str = "source-disk.wiki.dirty";
const PUBLISH: &str = "watch.publish";
const TICKER: EventKindTag = "ticker.tick";

fn row() -> Registration {
    registration::<deciders::brain_dirty::Decide>(
        DECLARATION,
        &[
            ("SPIRA_RUNTIME_BRAIN_DIRTY_SECS", "60"),
            ("SPIRA_BRAIN_DIRTY_AGE", "600"),
        ],
    )
    .1
}

fn boot() -> (&'static str, EventKind) {
    let name = task_declaration::parse(DECLARATION).unwrap().name;
    let (_, stream, tick) = task_kernel::decide::boot(&name);
    (stream, tick)
}

fn wiki(dirty: &[(&str, u64)]) -> String {
    serde_json::to_string(&decider::Wiki {
        wiki: "wiki".into(),
        not_repo: false,
        dirty: dirty.iter().map(|(p, m)| (p.to_string(), *m)).collect(),
    })
    .unwrap()
}

fn asked(rig: &TaskRig, name: &str) -> usize {
    rig.requested().iter().filter(|q| q.name == name).count()
}

fn publishes(rig: &TaskRig) -> Vec<String> {
    rig.requested()
        .iter()
        .filter(|q| q.name == PUBLISH)
        .map(|q| q.input.clone())
        .collect()
}

#[test_id(tsxrxbc)]
#[test]
fn the_message_the_row_sends_is_the_one_its_declaration_names_for_the_program_that_publishes_the_fact(
) {
    let declared = task_declaration::parse(DECLARATION).unwrap();
    assert_eq!(
        runtime::programs::effect_name("source-disk", decider::WIKI_DIRTY),
        READ
    );
    assert!(declared.effects.iter().any(|e| e == READ), "{declared:?}");
}

#[test_id(t34zj14)]
#[test]
fn a_wake_sends_one_message_and_the_snapshot_it_is_answered_with_is_held() {
    let snap = wiki(&[("old.md", 0), ("new.md", 1190)]);
    let mut rig = TaskRig::new(1, row())
        .expect("rig boots")
        .double(READ, move |_| Ok(snap.clone()))
        .double(PUBLISH, |_| Ok(String::new()));
    rig.advance(1_200_000).unwrap();
    let (stream, tick) = boot();
    rig.tick(stream, tick).unwrap();
    assert_eq!(asked(&rig, READ), 1);
    let said = publishes(&rig);
    assert_eq!(said.len(), 1, "{said:?}");
    assert!(
        said[0].contains("\"all\"") && said[0].contains("old.md") && !said[0].contains("new.md")
    );
}

#[test_id(twy9t14)]
#[test]
fn a_message_that_failed_holds_nothing_and_the_row_asks_again_at_its_next_wake() {
    let mut rig = TaskRig::new(1, row())
        .expect("rig boots")
        .double(READ, |_| Err("source-disk exited: exit status: 3".into()))
        .double(PUBLISH, |_| Ok(String::new()));
    let (stream, tick) = boot();
    rig.tick(stream, tick).unwrap();
    assert!(publishes(&rig).is_empty());
    rig.advance(INTERVAL_MS).unwrap();
    assert_eq!(asked(&rig, READ), 1, "no timer asks again");
    rig.tick(stream, boot().1).unwrap();
    assert_eq!(asked(&rig, READ), 2);
}

#[test_id(t0b5638)]
#[test]
fn a_message_open_at_a_restart_reaches_the_row_as_lost_at_restart_and_the_row_asks_again() {
    let mut rig = TaskRig::new(1, row())
        .expect("rig boots")
        .hanging(READ)
        .double(PUBLISH, |_| Ok(String::new()));
    let (stream, tick) = boot();
    rig.tick(stream, tick).unwrap();
    assert_eq!(asked(&rig, READ), 1);
    rig.reopen(row()).unwrap();
    rig.run_until_idle().unwrap();
    let lost = rig
        .journaled()
        .into_iter()
        .filter(|e| {
            e.kind.tag == EFFECT_TIMED_OUT && e.kind.body == runtime::engine::LOST_AT_RESTART
        })
        .count();
    assert_eq!(lost, 1);
    rig.advance(INTERVAL_MS).unwrap();
    rig.tick(stream, boot().1).unwrap();
    assert!(asked(&rig, READ) >= 2, "the row's next wake asks again");
}

/// Another task on the same clock: it ticks every ten virtual seconds.
struct Ticker(Arc<AtomicU64>);

impl Handler for Ticker {
    fn interests(&self) -> &[EventKindTag] {
        &[TICKER]
    }

    fn handle(&self, _: &Ctx, _: &Projection, ev: &Event) -> Vec<Command> {
        self.0.fetch_add(1, Ordering::SeqCst);
        vec![Command::Timer {
            at: ev.at + 10_000,
            kind: EventKind::new(TICKER, ""),
        }]
    }
}

struct World {
    driver: VirtualDriver,
    clock: VirtualClock,
    journal: Arc<MemJournal>,
    program: Arc<ProgramDouble>,
    published: Arc<Mutex<Vec<String>>>,
    ticks: Arc<AtomicU64>,
}

fn world(program: ProgramDouble) -> World {
    let clock = VirtualClock::new(NOW_MS);
    let journal = MemJournal::new();
    let ticks = Arc::new(AtomicU64::new(0));
    let rows = vec![row(), Registration::new("ticker", Ticker(ticks.clone()))];
    let engine = Engine::open(journal.clone(), Arc::new(clock.clone()), rows, 1).unwrap();
    let published = Arc::new(Mutex::new(vec![]));
    let said = published.clone();
    let runner = Doubles::default().double(PUBLISH, move |input| {
        said.lock().unwrap().push(input.to_string());
        Ok(String::new())
    });
    let program = Arc::new(program);
    let mut driver =
        VirtualDriver::new(engine, clock.clone(), Arc::new(runner)).with_programs(program.clone());
    let (stream, tick) = boot();
    driver.engine_mut().start(stream, tick);
    driver
        .engine_mut()
        .start("ticker", EventKind::new(TICKER, ""));
    World {
        driver,
        clock,
        journal,
        program,
        published,
        ticks,
    }
}

#[test_id(td0bm02)]
#[test]
fn a_path_past_the_limit_is_held_once_the_double_answers_and_the_clock_waits_for_it() {
    let old = wiki(&[("old.md", 0)]);
    let mut w = world(
        ProgramDouble::new("source-disk", &old)
            .then(Step::Withhold)
            .then(Step::Answer(old.clone())),
    );
    w.driver.settle().unwrap();
    assert_eq!(w.driver.withheld().len(), 1, "the message is outstanding");
    assert!(w.published.lock().unwrap().is_empty());
    assert!(!w.driver.step(NOW_MS + 600_000).unwrap());
    assert_eq!(
        w.clock.now_ms(),
        NOW_MS,
        "virtual time does not advance while a reply is outstanding"
    );

    w.program.release();
    w.driver.settle().unwrap();
    assert!(w.driver.withheld().is_empty());
    let said = w.published.lock().unwrap().clone();
    assert_eq!(said.len(), 1, "{said:?}");
    assert!(
        said[0].contains("watch/brain-dirty")
            && said[0].contains("\"all\"")
            && said[0].contains("old.md")
    );
    assert!(w.driver.step(NOW_MS + 600_000).unwrap());
    assert!(
        w.clock.now_ms() > NOW_MS,
        "with the answer in, the clock moves"
    );
    assert_eq!(w.program.asked()[0].fact, decider::WIKI_DIRTY);
    assert!(w.program.asked()[0].deadline_ms <= runtime::programs::DEADLINE_MAX_MS);
}

#[test_id(tnwdlnb)]
#[test]
fn a_program_that_exited_fails_the_message_by_name_while_another_task_ticks_and_the_next_message_starts_it_again(
) {
    let old = wiki(&[("old.md", 0)]);
    let mut w = world(
        ProgramDouble::new("source-disk", &old)
            .then(Step::Exit("exit status: 3".into()))
            .then(Step::Answer(old.clone())),
    );
    w.driver.run_until(NOW_MS + INTERVAL_MS).unwrap();
    let (stream, tick) = boot();
    w.driver.engine_mut().start(stream, tick);
    w.driver.run_until(NOW_MS + INTERVAL_MS + 5_000).unwrap();

    let failed: Vec<String> = w
        .journal
        .log()
        .into_iter()
        .filter(|e| e.stream.0 == stream && e.kind.tag == runtime::EFFECT_FAILED)
        .map(|e| e.kind.body)
        .collect();
    assert_eq!(failed.len(), 1, "{failed:?}");
    assert!(failed[0].contains("source-disk exited") && failed[0].contains("exit status: 3"));
    assert!(
        w.ticks.load(Ordering::SeqCst) >= 6,
        "the other task's ticks ran on the same clock"
    );
    assert_eq!(
        w.program.started(),
        2,
        "the next message started the program again"
    );
    let said = w.published.lock().unwrap().clone();
    assert_eq!(
        said.len(),
        1,
        "the second message was answered and held: {said:?}"
    );
}

struct Checkout(std::path::PathBuf);

impl task_kernel::Settings for Checkout {
    fn task_config(&self) -> &std::collections::BTreeMap<String, String> {
        static NONE: std::collections::BTreeMap<String, String> = std::collections::BTreeMap::new();
        &NONE
    }
    fn run_dir(&self) -> &std::path::Path {
        std::path::Path::new("")
    }
    fn queue_dir(&self) -> &std::path::Path {
        std::path::Path::new("")
    }
    fn repo_map(&self) -> &std::path::Path {
        std::path::Path::new("")
    }
    fn wiki(&self) -> &std::path::Path {
        &self.0
    }
    fn observing(&self, _: &str) -> bool {
        false
    }
}

#[test_id(tn1zxt2)]
#[test]
fn the_row_wakes_on_the_wikis_directories_its_head_and_its_index_and_on_nothing_when_no_wiki_is_set(
) {
    let wiki = testkit::manifest_dir();
    let files =
        task_kernel::decide::watched::<deciders::brain_dirty::Decide, _>(&Checkout(wiki.clone()));
    for expected in [
        wiki.clone(),
        wiki.join("src"),
        wiki.join(".git").join("HEAD"),
        wiki.join(".git").join("index"),
    ] {
        assert!(files.contains(&expected), "{expected:?} in {files:?}");
    }
    assert!(!files.contains(&wiki.join(".git")), "{files:?}");
    assert!(
        task_kernel::decide::watched::<deciders::brain_dirty::Decide, _>(&Checkout(
            std::path::PathBuf::new()
        ))
        .is_empty()
    );
}
