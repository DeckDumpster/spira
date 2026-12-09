//! The watcher rows through the scheduler's own call path: the rows composed from the
//! declarations of `inbox-backlog` and `inbox-sop`, the engine sending the watcher program the
//! messages the declarations name, and the program answered by what a real manifest and its
//! overlays hold.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use runtime::event::Registration;
use runtime::host::VirtualDriver;
use runtime::ports::VirtualClock;
use runtime::programs::{Message, Programs, Reply};
use runtime::{Engine, EventKind, MemJournal};
use sim::doubles::Doubles;
use testkit::TempDir;
use watcher_pure::facts::{Ask, ASK, MAIL_CHECK, ROWS, SOP_MATCH};

use super::registration;

const BACKLOG: &str = include_str!("../task.toml");
const SOP: &str = include_str!("../../inbox-sop/task.toml");
const NOW_MS: u64 = 100_000_000;
const AGE_S: u64 = 1_800;
const OLD: &str = "[1970-01-01T00:00:00Z] ERROR long ago";

fn backlog() -> Registration {
    registration::<deciders::inbox_backlog::Decide>(
        BACKLOG,
        &[("SPIRA_NOTIFY_AGE", &AGE_S.to_string())],
    )
    .1
}

fn sop() -> Registration {
    registration::<deciders::inbox_sop::Decide>(SOP, &[]).1
}

fn boot(declaration: &str) -> (&'static str, EventKind) {
    let name = task_declaration::parse(declaration).unwrap().name;
    let (_, stream, tick) = task_kernel::decide::boot(&name);
    (stream, tick)
}

/// The watcher program as the scheduler sees it, reading the rows of a real manifest directory
/// and keeping every message it was sent.
struct Watchers {
    ctx: watchd::context::Context,
    asked: Mutex<Vec<Message>>,
    mail: Result<String, String>,
}

impl Programs for Watchers {
    fn names(&self) -> Vec<String> {
        vec![watcher_pure::facts::PROGRAM.into()]
    }

    fn ask(&self, message: &Message) -> Reply {
        self.asked.lock().unwrap().push(message.clone());
        let answer = match message.fact.as_str() {
            "rows" => source_watchers::rows(&self.ctx),
            "sop_match" => Ok("[]".into()),
            "ask" => self.mail.clone(),
            other => Err(format!("no fact {other}")),
        };
        match answer {
            Ok(body) => Reply::Answered(body),
            Err(why) => Reply::Failed(why),
        }
    }
}

impl Watchers {
    fn sent(&self, name: &str) -> Vec<Message> {
        self.asked
            .lock()
            .unwrap()
            .iter()
            .filter(|m| format!("{}.{}", m.program, m.fact) == name)
            .cloned()
            .collect()
    }
}

struct Site {
    dir: TempDir,
    watchers: Arc<Watchers>,
    driver: VirtualDriver,
}

fn context(dir: &TempDir) -> watchd::context::Context {
    watchd::context::Context {
        run: dir.join("run").display().to_string(),
        watchers: dir.join("watchers").display().to_string(),
        watchers_overlay: dir.join("overlay").display().to_string(),
        conf_file: String::new(),
        actionable: "ERROR".into(),
        health_timeout: "1".into(),
        notify_age: AGE_S.to_string(),
        id_prefix: String::new(),
        placeholders: HashMap::new(),
        systemctl: "systemctl".into(),
        systemctl_override: None,
        instance: String::new(),
        now: 0,
    }
}

fn site(manifest: &str, mail: Result<String, String>) -> Site {
    let dir = TempDir::new("inbox-backlog-it");
    std::fs::write(dir.join("watchers"), manifest.replace("@DIR@", &dir.path().display().to_string())).unwrap();
    let watchers = Arc::new(Watchers {
        ctx: context(&dir),
        asked: Mutex::default(),
        mail,
    });
    let clock = VirtualClock::new(NOW_MS);
    let engine = Engine::open(
        MemJournal::new(),
        Arc::new(clock.clone()),
        vec![backlog(), sop()],
        1,
    )
    .unwrap();
    let mut driver = VirtualDriver::new(engine, clock, Arc::new(Doubles::default()))
        .with_programs(watchers.clone());
    let (stream, tick) = boot(BACKLOG);
    driver.engine_mut().start(stream, tick);
    Site {
        dir,
        watchers,
        driver,
    }
}

fn asks(site: &Site) -> Vec<Ask> {
    site.watchers
        .sent(ASK)
        .iter()
        .map(|m| serde_json::from_str(&m.input).expect("an ask is json"))
        .collect()
}

fn run_to(site: &mut Site, seconds_after_boot: u64) {
    site.driver
        .run_until(NOW_MS + seconds_after_boot * 1000)
        .unwrap();
}

#[test_id(tlkspz5)]
#[test]
fn the_messages_the_rows_send_are_the_ones_their_declarations_name_for_the_program_that_runs_them() {
    let named = |declaration: &str| task_declaration::parse(declaration).unwrap().effects;
    assert_eq!(
        runtime::programs::effect_name("source-watchers", "rows"),
        ROWS
    );
    assert!(named(BACKLOG).iter().any(|e| e == ROWS));
    assert!(named(BACKLOG).iter().any(|e| e == ASK));
    assert!(named(SOP).iter().any(|e| e == SOP_MATCH));
    assert_eq!(
        runtime::programs::effect_name("source-watchers", "mail_check"),
        MAIL_CHECK
    );
    assert_eq!(
        watcher_pure::facts::AskKind::Backlog.stream(),
        boot(BACKLOG).0,
        "the verdicts go back to the stream the decider lives on"
    );
}

#[test_id(tndiwrb)]
#[test]
fn a_log_row_whose_unread_lines_pass_the_notify_age_gets_one_backlog_ask() {
    let mut s = site("pool|log|@DIR@/pool.log\n", Ok("asked".into()));
    std::fs::write(s.dir.join("pool.log"), "fine\nERROR the pool is full\n").unwrap();
    run_to(&mut s, 60);
    assert!(asks(&s).is_empty(), "a backlog first seen asks nothing yet");
    run_to(&mut s, AGE_S + 60);
    let asked = asks(&s);
    assert_eq!(asked.len(), 1, "{asked:?}");
    assert_eq!(asked[0].subject, watcher_pure::text::BACKLOG_SUBJECT);
    assert!(asked[0].body.contains("pool — 1 actionable event(s) with no reader"));
    assert!(asked[0].body.contains("    ERROR the pool is full"));
    run_to(&mut s, 3 * AGE_S);
    assert_eq!(asks(&s).len(), 1, "an accepted ask is not asked again");
    assert!(s.watchers.sent(ROWS).len() >= 3, "every look read the rows");
}

#[test_id(txu9yta)]
#[test]
fn an_ask_the_mail_refused_is_asked_again_at_the_next_look() {
    let mut s = site("pool|log|@DIR@/pool.log\n", Err("mail: refused".into()));
    std::fs::write(s.dir.join("pool.log"), format!("{OLD}\n")).unwrap();
    run_to(&mut s, 400);
    assert!(asks(&s).len() >= 2, "{:?}", asks(&s).len());
}

#[test_id(tgz5dx1)]
#[test]
fn a_row_added_to_an_overlay_between_turns_is_in_the_next_turns_facts_with_no_other_change() {
    let mut s = site("pool|log|@DIR@/pool.log\n", Ok("asked".into()));
    std::fs::write(s.dir.join("pool.log"), "quiet\n").unwrap();
    run_to(&mut s, 10);
    assert!(asks(&s).is_empty());
    let facts = |s: &Site| -> Vec<String> {
        let last = s.watchers.sent(ROWS).len();
        let rows = source_watchers::rows(&s.watchers.ctx).unwrap();
        let rows: watcher_pure::facts::Rows = serde_json::from_str(&rows).unwrap();
        assert!(last >= 1);
        rows.rows.into_iter().map(|r| r.name).collect()
    };
    assert_eq!(facts(&s), ["pool"]);

    std::fs::write(s.dir.join("fresh.log"), format!("{OLD}\n")).unwrap();
    std::fs::create_dir_all(s.dir.join("overlay")).unwrap();
    std::fs::write(
        s.dir.join("overlay/mine.watchers"),
        format!("fresh|log|{}/fresh.log\n", s.dir.path().display()),
    )
    .unwrap();
    assert_eq!(facts(&s), ["pool", "fresh"]);
    run_to(&mut s, 400);
    let asked = asks(&s);
    assert_eq!(asked.len(), 1, "{asked:?}");
    assert!(asked[0].body.contains("fresh — 1 actionable event(s) with no reader"));
}

#[test_id(t1tiqgu)]
#[test]
fn a_program_that_exited_fails_the_message_by_name_and_nothing_is_asked() {
    let mut s = site("pool|log|@DIR@/pool.log\n", Ok("asked".into()));
    std::fs::write(s.dir.join("pool.log"), format!("{OLD}\n")).unwrap();
    std::fs::remove_file(s.dir.join("watchers")).unwrap();
    run_to(&mut s, 400);
    assert!(asks(&s).is_empty());
    assert!(!s.watchers.sent(ROWS).is_empty(), "the decider still looked");
}
