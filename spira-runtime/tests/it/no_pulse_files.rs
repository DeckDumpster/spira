//! A task that observes leaves no file behind: when it last observed is held by the engine.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use runtime::host::{EffectRunner, VirtualDriver};
use runtime::engine::StatusBoard;
use runtime::ports::VirtualClock;
use runtime::{Engine, EffectSpec, MemJournal, NullMarker, NullSink};
use spira_runtime::settings::fixture;
use spira_runtime::tasks::{self, c::lc_ship};
use spira_config::ticked::quiet_secs;
use spira_runtime::{open_engine, status, world::World, Effects};

const HOUR_MS: u64 = 3_600_000;

struct Counted {
    effects: Effects,
    observed: AtomicUsize,
}

impl EffectRunner for Counted {
    fn run(&self, key: &str, spec: &EffectSpec) -> Result<String, String> {
        let answered = self.effects.run(key, spec);
        if spec.name == lc_ship::OBSERVE && answered.is_ok() {
            self.observed.fetch_add(1, Ordering::SeqCst);
        }
        answered
    }
}

#[test_id(tf0rkys)]
#[test]
fn two_answered_observes_leave_no_file_and_show_in_scheduler_status() {
    let run = testkit::TempDir::new("no-pulse-files");
    let task = tasks::all().find(|t| t.name == lc_ship::NAME).unwrap();
    let clock = VirtualClock::new(1_000);
    let engine = Engine::open(MemJournal::new(), Arc::new(clock.clone()), vec![(task.build)(&fixture()).with_effects(task.effects)], 1).unwrap();
    let (_, stream, kind) = (task.boot)();
    let board = Arc::new(StatusBoard::default());
    let mut engine = engine.with_status_board(board.clone());
    engine.start(stream, kind);
    let runner = Arc::new(Counted { effects: Effects { world: World { run_dir: run.path().to_path_buf(), ..Default::default() }, ..Default::default() }, observed: Default::default() });

    VirtualDriver::new(engine, clock, runner.clone()).run_until(1_000 + HOUR_MS).unwrap();

    assert!(runner.observed.load(Ordering::SeqCst) >= 2, "the task observed twice: {:?}", runner.observed);
    assert!(!run.path().join("task-ticked").exists(), "an answered observe left a file");
    let reply = status::document(&board.get().expect("a turn has run")).to_string();
    assert!(quiet_secs(&reply, lc_ship::NAME, 0).is_some(), "the reply a reader is sent says when the task observed: {reply}");
}

#[test_id(t6al741)]
#[test]
fn a_start_removes_the_pulse_files_an_older_release_left() {
    let run = testkit::TempDir::new("pulse-files-left");
    std::fs::create_dir_all(run.path().join("task-ticked")).unwrap();
    std::fs::write(run.path().join("task-ticked/landing"), "").unwrap();
    let mut settings = fixture();
    settings.run_dir = run.path().to_path_buf();

    open_engine(&settings, MemJournal::new(), Arc::new(VirtualClock::new(1_000)), Arc::new(NullMarker), Arc::new(NullSink), vec![], std::time::Duration::from_secs(10)).map(drop).unwrap();

    assert!(!run.path().join("task-ticked").exists());
}
