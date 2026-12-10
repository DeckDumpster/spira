//! The backlog ask through the scheduler's own call path: the rows composed from the
//! declarations of `inbox-backlog` and `inbox-sop`, the engine sending the watcher program the
//! messages the declarations name, and the program answered by what a real manifest, its
//! overlays and its logs hold.

use std::sync::Arc;

use runtime::event::{Registration, HALT_STREAM, SCHEDULER_HALTED};
use runtime::host::{Submit, VirtualDriver};
use runtime::ports::VirtualClock;
use runtime::{Engine, EventKind, MemJournal};
use sim::doubles::Doubles;
use source_watchers::site::{Program, Site};
use testkit::TempDir;
use watcher_pure::facts::{Ask, Attempt, Tried, ASK, ROWS, SOP_MATCH, SOP_RESULT};

use super::registration;

const BACKLOG: &str = include_str!("../task.toml");
const SOP: &str = include_str!("../../inbox-sop/task.toml");
const NOW_MS: u64 = 100_000_000;
const AGE_S: u64 = 1_800;
const OLD: &str = "[1970-01-01T00:00:00Z] ERROR long ago";

fn rows() -> Vec<Registration> {
    vec![
        registration::<deciders::inbox_backlog::Decide>(
            BACKLOG,
            &[("SPIRA_NOTIFY_AGE", &AGE_S.to_string())],
        )
        .1,
        registration::<deciders::inbox_sop::Decide>(SOP, &[]).1,
    ]
}

fn boot(declaration: &str) -> (&'static str, EventKind) {
    let name = task_declaration::parse(declaration).unwrap().name;
    let (_, stream, tick) = task_kernel::decide::boot(&name);
    (stream, tick)
}

struct World {
    _dir: TempDir,
    site: Site,
    program: Arc<Program>,
    driver: VirtualDriver,
}

fn world(manifest: &str) -> World {
    let dir = TempDir::new("inbox-backlog-it");
    let site = Site::at(dir.path());
    site.manifest(manifest);
    let program = Program::over(&site);
    let clock = VirtualClock::new(NOW_MS);
    let engine = Engine::open(MemJournal::new(), Arc::new(clock.clone()), rows(), 1).unwrap();
    let mut driver = VirtualDriver::new(engine, clock, Arc::new(Doubles::default()))
        .with_programs(program.clone());
    let (stream, tick) = boot(BACKLOG);
    driver.engine_mut().start(stream, tick);
    World {
        _dir: dir,
        site,
        program,
        driver,
    }
}

fn run_to(w: &mut World, seconds_after_boot: u64) {
    w.driver
        .run_until(NOW_MS + seconds_after_boot * 1000)
        .unwrap();
}

fn asks(w: &World) -> Vec<Ask> {
    asks_from(&w.program)
}

fn asks_from(program: &Program) -> Vec<Ask> {
    program
        .sent(ASK)
        .iter()
        .map(|m| serde_json::from_str(&m.input).expect("an ask is json"))
        .collect()
}

#[test_id(t6p0irw)]
#[test]
fn the_messages_the_rows_send_are_the_ones_their_declarations_name_for_the_program_that_runs_them()
{
    let named = |declaration: &str| task_declaration::parse(declaration).unwrap().effects;
    assert_eq!(
        runtime::programs::effect_name("source-watchers", "rows"),
        ROWS
    );
    assert!(named(BACKLOG).iter().any(|e| e == ROWS));
    assert!(named(BACKLOG).iter().any(|e| e == ASK));
    assert!(named(SOP).iter().any(|e| e == SOP_MATCH));
    assert!(named(SOP).iter().any(|e| e == SOP_RESULT));
    assert_eq!(
        watcher_pure::facts::AskKind::Backlog.stream(),
        boot(BACKLOG).0,
        "the verdicts go back to the stream the decider lives on"
    );
}

#[test_id(te3b3l9)]
#[test]
fn the_ask_a_declaration_names_as_signal_is_let_through_a_halt_and_one_it_does_not_name_is_held() {
    use runtime::event::Plane;
    let config = [("SPIRA_NOTIFY_AGE", "60")];
    let (shipped, signalled) = registration::<deciders::inbox_backlog::Decide>(BACKLOG, &config);
    assert_eq!(shipped.signal, [ASK]);
    assert_eq!(signalled.plane_of(ASK), Plane::Signal);
    assert_eq!(signalled.plane_of(ROWS), Plane::Work);
    let unsignalled = BACKLOG.replace(&format!("signal = [{ASK:?}]\n"), "");
    assert_ne!(unsignalled, BACKLOG, "the shipped declaration names the ask as signal");
    let (bare, held) = registration::<deciders::inbox_backlog::Decide>(&unsignalled, &config);
    assert!(bare.signal.is_empty());
    assert_eq!(held.plane_of(ASK), Plane::Work);
}

#[test_id(tbqh7ls)]
#[test]
fn a_backlog_ask_decided_before_a_halt_is_sent_during_it() {
    let mut w = world("pool|log|@DIR@/pool.log\n");
    w.site.log("pool", "fine\nERROR the pool is full\n");
    run_to(&mut w, 60);
    let clock = w.driver.clock().clone();
    let engine = w.driver.into_engine();
    let mut hold_rows = VirtualDriver::new(engine, clock.clone(), Arc::new(Doubles::default()))
        .with_programs(w.program.clone())
        .with_held([SOP_RESULT.to_string()]);
    hold_rows.run_until(NOW_MS + AGE_S * 1000 + 60_000).unwrap();
    assert!(asks_from(&w.program).is_empty());
    let engine = hold_rows.into_engine();
    let mut halted = VirtualDriver::new(engine, clock, Arc::new(Doubles::default()))
        .with_programs(w.program.clone());
    halted
        .submit(Submit::new(
            "halt",
            HALT_STREAM,
            EventKind::new(SCHEDULER_HALTED, "test"),
        ))
        .unwrap();
    halted.run_until(NOW_MS + AGE_S * 1000 + 120_000).unwrap();
    assert!(halted.engine().is_halted());
    assert_eq!(asks_from(&w.program).len(), 1);
}

#[test_id(tipvz38)]
#[test]
fn a_log_row_whose_unread_lines_pass_the_notify_age_gets_one_backlog_ask() {
    let mut w = world("pool|log|@DIR@/pool.log\n");
    w.site.log("pool", "fine\nERROR the pool is full\n");
    run_to(&mut w, 60);
    assert!(asks(&w).is_empty(), "a backlog first seen asks nothing yet");
    run_to(&mut w, AGE_S + 60);
    let asked = asks(&w);
    assert_eq!(asked.len(), 1, "{asked:?}");
    assert_eq!(asked[0].subject, watcher_pure::text::BACKLOG_SUBJECT);
    assert!(asked[0]
        .body
        .contains("pool — 1 actionable event(s) with no reader"));
    assert!(asked[0].body.contains("    ERROR the pool is full"));
    run_to(&mut w, 3 * AGE_S);
    assert_eq!(asks(&w).len(), 1, "an accepted ask is not asked again");
}

#[test_id(tdvjey6)]
#[test]
fn an_ask_the_mail_refused_is_asked_again_at_the_next_look() {
    let mut w = world("pool|log|@DIR@/pool.log\n");
    w.program.mail_answers(Err("mail: refused".into()));
    w.site.log("pool", &format!("{OLD}\n"));
    run_to(&mut w, 400);
    assert!(asks(&w).len() >= 2, "{}", asks(&w).len());
}

#[test_id(tc1zax7)]
#[test]
fn a_row_added_to_an_overlay_between_turns_is_in_the_next_turns_facts_with_no_other_change() {
    let mut w = world("pool|log|@DIR@/pool.log\n");
    w.site.log("pool", "quiet\n");
    run_to(&mut w, 10);
    let seen = |w: &World| -> Vec<Vec<String>> {
        w.program
            .answered(ROWS)
            .iter()
            .map(|body| {
                let rows: watcher_pure::facts::Rows = serde_json::from_str(body).unwrap();
                rows.rows.into_iter().map(|r| r.name).collect()
            })
            .collect()
    };
    assert_eq!(seen(&w), [["pool"]]);
    w.site.log("fresh", &format!("{OLD}\n"));
    w.site.overlay("mine", "fresh|log|@DIR@/fresh.log\n");
    run_to(&mut w, 400);
    assert_eq!(seen(&w)[1], ["pool", "fresh"]);
    let asked = asks(&w);
    assert_eq!(asked.len(), 1, "{asked:?}");
    assert!(asked[0]
        .body
        .contains("fresh — 1 actionable event(s) with no reader"));
}

#[test_id(tgy1i5x)]
#[test]
fn a_candidate_a_sop_handled_is_not_asked_about_and_an_attempt_still_running_is_waited_for() {
    let mut w = world("pool|log|@DIR@/pool.log\n");
    w.site.log("pool", &format!("{OLD}\n"));
    w.program.attempt_stands(vec![
        Attempt::Pending,
        Attempt::Pending,
        Attempt::Done(vec![Tried {
            handled: true,
            note: None,
        }]),
    ]);
    run_to(&mut w, 100);
    assert!(
        w.program.sent(SOP_RESULT).len() >= 3,
        "it read the attempt until it ended"
    );
    assert!(asks(&w).is_empty(), "{:?}", asks(&w));
}

#[test_id(ta0cqcj)]
#[test]
fn a_candidate_no_sop_handled_is_asked_with_what_was_tried_once_the_attempt_ends() {
    let mut w = world("pool|log|@DIR@/pool.log\n");
    w.site.log("pool", &format!("{OLD}\n"));
    w.program.attempt_stands(vec![
        Attempt::Pending,
        Attempt::Done(vec![Tried {
            handled: false,
            note: Some("tried before escalating: restart-pool".into()),
        }]),
    ]);
    run_to(&mut w, 25);
    assert_eq!(w.program.sent(SOP_MATCH).len(), 1);
    let asked = asks(&w);
    assert_eq!(asked.len(), 1, "{asked:?}");
    assert!(asked[0]
        .body
        .contains("tried before escalating: restart-pool"));
}

#[test_id(t9g6vxa)]
#[test]
fn a_program_that_exited_fails_the_message_by_name_and_nothing_is_asked() {
    let mut w = world("pool|log|@DIR@/pool.log\n");
    w.site.log("pool", &format!("{OLD}\n"));
    w.site.without_manifest();
    run_to(&mut w, 400);
    assert!(asks(&w).is_empty());
    assert!(
        w.program.sent(ROWS).len() >= 2,
        "the decider looked again at its next wake"
    );
}
