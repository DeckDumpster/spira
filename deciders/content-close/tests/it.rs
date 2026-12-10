//! `content.close` through the scheduler's own call path: the row composed from its directory's
//! declaration alone, woken by the causes it declares, reading the event head as a declared fact,
//! asking a program for the dry run and each close, and the store for the skew check; and resuming
//! the cursor the earlier release journaled.

use std::sync::{Arc, Mutex};

use decider::{Ask, Decider, Facts};
use deciders::content_close::{
    Close, Decide, Pass, Snapshot, CADENCE_KEY, CLOSE, NAME, OBSERVE, SKEW_CHECK, SKEW_CHECK_ARGV,
};
use runtime::event::{EventKind, Registration};
use runtime::journal::{Journal, StateRow, Turn};
use runtime::taskrig::TaskRig;
use runtime_host::facts::{store_call, FETCH_BOUND};
use testkit::lc_store::LcStore;

use super::registration_with_row;

const DECLARATION: &str = include_str!("../task.toml");
const ROW: &str = include_str!("../row.toml");

fn config() -> Vec<(&'static str, &'static str)> {
    vec![(CADENCE_KEY, "45")]
}

fn row() -> Registration {
    registration_with_row::<Decide>(DECLARATION, ROW, &config()).1
}

fn boot() -> (&'static str, EventKind) {
    let declared = registration_with_row::<Decide>(DECLARATION, ROW, &config()).0;
    let (_, stream, tick) = task_kernel::decide::boot_on(
        &declared.name,
        declared.stream.as_deref(),
        declared.tick.as_deref(),
    );
    (stream, tick)
}

/// The store's event head, as the declared read prints it.
struct Head(u64);

impl runtime::facts::FactSource for Head {
    fn fetch(&self, task: &str, asks: &[Ask]) -> Result<Facts, String> {
        assert_eq!((task, asks), (NAME, Decide::default().declares()));
        Ok(Facts {
            reads: [("head".to_string(), format!(r#"{{"seq":{},"keys":[]}}"#, self.0))].into(),
            ..Facts::default()
        })
    }
}

/// What the program's observe answers for an input: the head for `head:`, one owed close for a scan.
fn dry_run(input: &str) -> Result<String, String> {
    let snap = match input.strip_prefix("head:") {
        Some(head) => Snapshot {
            through_seq: head.parse().ok(),
            ..Snapshot::default()
        },
        None => Snapshot {
            pass: Pass::Since,
            through_seq: Some(9),
            work: vec![Close {
                id: "sp-w".into(),
                why: "landed".into(),
                reason: "landed".into(),
            }],
            ..Snapshot::default()
        },
    };
    serde_json::to_string(&snap).map_err(|e| e.to_string())
}

type Asked = Arc<Mutex<Vec<(String, String)>>>;

fn rig_at(head: u64, skew: impl Fn(&str) -> Result<String, String> + Send + Sync + 'static) -> (TaskRig, Asked) {
    let asked: Asked = Arc::default();
    let (observed, closed) = (asked.clone(), asked.clone());
    let rig = TaskRig::new(1, row())
        .expect("the row boots")
        .with_facts(Arc::new(Head(head)))
        .double(OBSERVE, move |input| {
            observed.lock().unwrap().push((OBSERVE.into(), input.into()));
            dry_run(input)
        })
        .double(SKEW_CHECK, skew)
        .double(CLOSE, move |input| {
            closed.lock().unwrap().push((CLOSE.into(), input.into()));
            let c: Close = serde_json::from_str(input).map_err(|e| e.to_string())?;
            Ok(c.id)
        });
    (rig, asked)
}

/// A store call's argv and what the store answered.
type Called = (Vec<String>, Result<String, String>);

fn names(asked: &Asked) -> Vec<String> {
    asked.lock().unwrap().iter().map(|(n, _)| n.clone()).collect()
}

fn carry_cursor(rig: &mut TaskRig, seq: u64) {
    rig.journal
        .commit(&Turn {
            state: vec![StateRow {
                task: NAME.into(),
                skey: "through_seq".into(),
                value: seq.to_string(),
                at: 0,
            }],
            tasks: [NAME.to_string()].into(),
            ..Turn::default()
        })
        .expect("the carry is stored");
    rig.reopen(row()).expect("the runtime restarts");
}

#[test_id(tm2s9qx)]
#[test]
fn the_directory_alone_declares_what_wakes_the_row_the_world_it_hears_and_the_requests_it_asks() {
    let (declared, _) = registration_with_row::<Decide>(DECLARATION, ROW, &config());
    assert_eq!(declared.name, NAME);
    assert_eq!(declared.stream.as_deref(), Some("task.content.close"));
    assert_eq!(declared.wakes, ["lifecycle/", "planning/", "asks/"]);
    assert_eq!(declared.effects, [OBSERVE, CLOSE, "store.call"]);
    assert_eq!(declared.period, None, "a task runs on a cause, not on a period");
    assert_eq!(declared.pools.get(OBSERVE), Some(&task_declaration::Pool::Store));
    assert_eq!(declared.pools.get(CLOSE), Some(&task_declaration::Pool::Store));
    assert_eq!(declared.pools.get("store.call"), None, "the store call is the scheduler's own");
    assert_eq!(Decide::TOPICS, ["world/state"]);
}

#[test_id(tzs4h8d)]
#[test]
fn a_first_wake_starts_the_cursor_at_the_head_and_a_standing_head_asks_nothing() {
    let (mut rig, asked) = rig_at(7, |_| Ok(String::new()));
    let (stream, tick) = boot();
    rig.tick(stream, tick.clone()).expect("the tick runs");
    assert_eq!(*asked.lock().unwrap(), [(OBSERVE.to_string(), "head:7".to_string())]);
    rig.tick(stream, tick).expect("the tick runs");
    assert_eq!(names(&asked), [OBSERVE], "the cursor stands at the head: nothing to ask");
}

#[test_id(tg7c1vn)]
#[test]
fn a_cursor_the_earlier_release_journaled_is_resumed_and_the_scan_asks_the_closes_it_names() {
    let (mut rig, asked) = rig_at(9, |_| Ok(String::new()));
    carry_cursor(&mut rig, 5);
    let (stream, tick) = boot();
    rig.tick(stream, tick).expect("the tick runs");
    assert_eq!(
        names(&asked),
        [OBSERVE, CLOSE],
        "the scan runs from the carried cursor, not from the head: {:?}",
        asked.lock().unwrap()
    );
    assert_eq!(asked.lock().unwrap()[0].1, "since:5");
    let close: Close = serde_json::from_str(&asked.lock().unwrap()[1].1).unwrap();
    assert_eq!(close.id, "sp-w");
}

#[test_id(tb5e0yu)]
#[test]
fn a_red_skew_check_closes_nothing_and_the_batch_stays_owed_to_the_next_scan() {
    let (mut rig, asked) = rig_at(9, |_| Err("skew".into()));
    carry_cursor(&mut rig, 5);
    let (stream, tick) = boot();
    rig.tick(stream, tick).expect("the tick runs");
    assert_eq!(names(&asked), [OBSERVE], "no close is asked behind a red skew check");
}

#[test_id(tp8w3ka)]
#[test]
fn the_skew_check_runs_on_a_served_store_as_the_scheduler_runs_it_and_a_store_that_cannot_tell_closes_nothing() {
    let store = LcStore::serving("content-close-it");
    let socket = store.socket().to_path_buf();
    let calls: Arc<Mutex<Vec<Called>>> = Arc::default();
    let kept = calls.clone();
    let (mut rig, asked) = rig_at(9, move |input| {
        let answer = runtime::ports::task_scope::as_task(NAME, || store_call(&socket, FETCH_BOUND, input));
        kept.lock().unwrap().push((decider::store_argv(input).ok_or("no argv")?, answer.clone()));
        answer
    });
    carry_cursor(&mut rig, 5);
    let (stream, tick) = boot();
    rig.tick(stream, tick).expect("the tick runs");
    let calls = calls.lock().unwrap();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].0, SKEW_CHECK_ARGV.iter().map(|a| a.to_string()).collect::<Vec<_>>());
    let why = calls[0].1.clone().expect_err("the served store has no content database to tell from");
    assert!(why.contains("cannot tell"), "{why}");
    assert_eq!(names(&asked), [OBSERVE], "a check the store cannot answer lets no close through");
}
