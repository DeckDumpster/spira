//! The mail check through the scheduler's own call path: the row composed from its declaration
//! asks the program for the inputs and then for the check.

use std::sync::Arc;

use runtime::host::VirtualDriver;
use runtime::ports::VirtualClock;
use runtime::{Engine, EventKind, MemJournal};
use sim::doubles::Doubles;
use source_watchers::site::{Program, Site};
use testkit::TempDir;
use watcher_pure::facts::{MailInputs, MAIL, MAIL_CHECK};

use super::registration;

const MAIL_TOML: &str = include_str!("../task.toml");
const NOW_MS: u64 = 100_000_000;

fn boot() -> (&'static str, EventKind) {
    let name = task_declaration::parse(MAIL_TOML).unwrap().name;
    let (_, stream, tick) = task_kernel::decide::boot(&name);
    (stream, tick)
}

struct World {
    _dir: TempDir,
    program: Arc<Program>,
    driver: VirtualDriver,
}

fn world(fingerprint: &str) -> World {
    let dir = TempDir::new("inbox-mail-it");
    let site = Site::at(dir.path());
    site.manifest("");
    let program = Program::over(&site);
    program.mail_inputs(Some(MailInputs {
        fingerprint: fingerprint.into(),
        due: vec![],
    }));
    let mail = dir.path().join("no-mail");
    let mail = mail.to_str().unwrap();
    let row = registration::<deciders::inbox_mail::Decide>(MAIL_TOML, &[("SPIRA_MAIL", mail)]).1;
    let clock = VirtualClock::new(NOW_MS);
    let engine = Engine::open(MemJournal::new(), Arc::new(clock.clone()), vec![row], 1).unwrap();
    let mut driver = VirtualDriver::new(engine, clock, Arc::new(Doubles::default()))
        .with_programs(program.clone());
    let (stream, tick) = boot();
    driver.engine_mut().start(stream, tick);
    World {
        _dir: dir,
        program,
        driver,
    }
}

fn wake(w: &mut World) {
    let (stream, tick) = boot();
    w.driver.engine_mut().start(stream, tick);
}

fn run_to(w: &mut World, seconds_after_boot: u64) {
    w.driver
        .run_until(NOW_MS + seconds_after_boot * 1000)
        .unwrap();
}

#[test_id(tuk2lap)]
#[test]
fn inputs_that_stand_are_checked_once_and_a_change_in_them_is_checked_again() {
    let mut w = world("f1");
    run_to(&mut w, 1_000);
    assert_eq!(w.program.sent(MAIL_CHECK).len(), 1);
    assert_eq!(w.program.sent(MAIL).len(), 1, "no timer looks again");
    w.program.mail_inputs(Some(MailInputs {
        fingerprint: "f2".into(),
        due: vec![],
    }));
    wake(&mut w);
    run_to(&mut w, 2_000);
    assert_eq!(w.program.sent(MAIL_CHECK).len(), 2);
}

#[test_id(tqe9g6j)]
#[test]
fn a_check_that_could_not_run_is_asked_again_at_every_look() {
    let mut w = world("f1");
    w.program
        .check_answers(Err("watchd: mail-health could not check".into()));
    for at in [1_000, 2_000, 3_000] {
        run_to(&mut w, at);
        wake(&mut w);
    }
    run_to(&mut w, 4_000);
    assert!(w.program.sent(MAIL_CHECK).len() >= 3);
}

#[test_id(t4wqjzr)]
#[test]
fn the_messages_the_row_sends_are_the_ones_its_declaration_names() {
    let named = task_declaration::parse(MAIL_TOML).unwrap().effects;
    assert!(named.iter().any(|e| e == MAIL));
    assert!(named.iter().any(|e| e == MAIL_CHECK));
}
