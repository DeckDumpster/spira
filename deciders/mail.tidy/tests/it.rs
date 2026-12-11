//! `mail.tidy` through the scheduler's own call path: the row composed from its directory's
//! declaration alone, woken by the mailbox it declares, reading the open and closed asks as
//! declared facts, asking the program for the mailbox and then to archive what the keep rule drops,
//! and resuming the phase the earlier release journaled.

use std::sync::Arc;

use decider::Ask;
use deciders::mail_tidy::{
    Msg, Snapshot, ARCHIVE, CADENCE_KEY, CLOSED_ASKS, DB_KEY, FRESH_KEY, LABEL_KEY, MAILBOX_KEY, MAIL_KEY, NAME,
    OBSERVE, OPEN_ASKS, STORE_PROBE,
};
use deciders::mail_tidy::Decide;
use runtime::journal::{Journal, StateRow, Turn};
use runtime::taskrig::TaskRig;

use super::{declared_wake, registered, rig_of, Given, Pins};

const DECLARATION: &str = include_str!("../task.toml");
const ROW: &str = include_str!("../row.toml");
const STATE: &str = "mail.tidy.state";

fn set() -> Vec<(&'static str, &'static str)> {
    vec![
        (CADENCE_KEY, "4"),
        (MAILBOX_KEY, "operator"),
        (MAIL_KEY, "mail-root"),
        (FRESH_KEY, "3600"),
        (LABEL_KEY, "ask-pin"),
        (DB_KEY, "db"),
    ]
}

fn given() -> Arc<Given> {
    Arc::new(Given::of(&[(OPEN_ASKS, "[]"), (CLOSED_ASKS, "[]"), (STORE_PROBE, "[]")]))
}

fn mailbox() -> String {
    serde_json::to_string(&Snapshot {
        messages: vec![Msg {
            path: "mail-root/operator/cur/old".into(),
            subject: "s".into(),
            ..Msg::default()
        }],
        error: None,
    })
    .unwrap()
}

fn rig(given: Arc<Given>) -> (TaskRig, String, runtime::event::EventKind) {
    let (declared, reg) = registered::<Decide>(DECLARATION, ROW, &set());
    let (rig, stream, tick) = rig_of(&declared, reg, given);
    let rig = rig
        .double(OBSERVE, |_| Ok(mailbox()))
        .double(ARCHIVE, |_| Ok("archived 1".into()));
    (rig, stream, tick)
}

fn asked(rig: &TaskRig) -> Vec<(String, String, bool)> {
    rig.requested().iter().map(|r| (r.name.clone(), r.input.clone(), r.journaled)).collect()
}

fn phases(rig: &TaskRig) -> Vec<String> {
    rig.journaled().iter().filter(|e| e.kind.tag == STATE).map(|e| e.kind.body.clone()).collect()
}

#[test_id(t3ct8iy)]
#[test]
fn the_directory_alone_declares_the_stream_the_requests_the_keys_the_pool_and_no_period() {
    let (declared, _) = registered::<Decide>(DECLARATION, ROW, &set());
    assert_eq!(declared.name, NAME);
    assert_eq!(declared.stream.as_deref(), Some("task.mail.tidy"));
    assert_eq!(declared.effects, [OBSERVE, ARCHIVE]);
    assert_eq!(declared.wakes, ["planning/"]);
    assert_eq!(declared.keys.len(), 6);
    assert_eq!(declared.period, None, "a task runs on a cause, not on a period");
    assert_eq!(declared.pools.get(OBSERVE), Some(&task_declaration::Pool::Store));
    assert_eq!(declared.pools.get(ARCHIVE), None, "the archive runs in the host pool");
}

#[test_id(tehh5pz)]
#[test]
fn the_row_wakes_on_planning_and_on_the_mailbox_directories_at_least_a_cadence_apart() {
    let run = testkit::TempDir::new("mail-tidy-wake");
    let (declared, _) = registered::<Decide>(DECLARATION, ROW, &set());
    let wake = declared_wake::<Decide>(&declared, &Pins::of(&set(), run.path()));
    assert_eq!(wake.reads, ["planning/"]);
    assert_eq!(
        wake.files,
        ["mail-root", "mail-root/operator/new", "mail-root/operator/cur"].map(std::path::PathBuf::from)
    );
    assert_eq!(wake.min_gap_ms, 4_000);
}

#[test_id(tw3sj3o)]
#[test]
fn a_wake_asks_the_mailbox_reads_the_asks_as_facts_and_archives_what_the_keep_rule_drops() {
    let given = given();
    let (mut rig, stream, tick) = rig(given.clone());
    rig.tick(&stream, tick).expect("the tick runs");
    assert_eq!(
        asked(&rig),
        [
            (OBSERVE.to_string(), "operator".to_string(), false),
            (ARCHIVE.to_string(), r#"{"mail":"mail-root","paths":["mail-root/operator/cur/old"]}"#.to_string(), true),
        ]
    );
    let facts: Vec<String> = given
        .asked
        .lock()
        .unwrap()
        .iter()
        .filter_map(|a| match a {
            Ask::Read { fact, argv } => {
                assert!(format!("{argv:?}").contains("ask-pin") || fact == STORE_PROBE, "{fact}: {argv:?}");
                Some(fact.clone())
            }
            _ => None,
        })
        .collect();
    assert!(facts.iter().any(|f| f == OPEN_ASKS) && facts.iter().any(|f| f == CLOSED_ASKS), "{facts:?}");
    assert_eq!(phases(&rig).last().map(String::as_str), Some(r#"{"phase":"archived"}"#));
}

#[test_id(trek7ro)]
#[test]
fn the_phase_the_earlier_release_journaled_is_resumed_so_a_decided_pass_is_not_journaled_again() {
    let (fresh, stream, tick) = rig(given());
    let mut fresh = fresh;
    fresh.tick(&stream, tick.clone()).expect("the tick runs");
    let (mut resumed, _, _) = rig(given());
    resumed
        .journal
        .commit(&Turn {
            state: vec![StateRow {
                task: NAME.into(),
                skey: "phase".into(),
                value: r#""decided""#.into(),
                at: 0,
            }],
            tasks: [NAME.to_string()].into(),
            ..Turn::default()
        })
        .expect("the carry is stored");
    let (_, reg) = registered::<Decide>(DECLARATION, ROW, &set());
    resumed.reopen(reg).expect("the runtime restarts");
    resumed.tick(&stream, tick).expect("the tick runs");
    assert_eq!(asked(&resumed).len(), 2, "the pass is decided again from the mailbox");
    assert_eq!(
        phases(&fresh).first().map(String::as_str),
        Some(r#"{"phase":"decided"}"#),
        "from a clean start the decision is journaled"
    );
    assert_eq!(
        phases(&resumed).first().map(String::as_str),
        Some(r#"{"phase":"archived"}"#),
        "from the resumed phase the decision changes nothing and only the archive moves it"
    );
}


#[test_id(tewfej0)]
#[test]
fn the_closed_asks_read_is_bounded_to_the_beads_the_mailbox_names_not_every_closed_ask() {
    let given = given();
    let (declared, reg) = registered::<Decide>(DECLARATION, ROW, &set());
    let (rig, stream, tick) = rig_of(&declared, reg, given.clone());
    let named = |bead: &str| Msg {
        path: format!("mail-root/operator/cur/{bead}"),
        subject: bead.into(),
        bead: Some(bead.into()),
        ..Msg::default()
    };
    let snapshot = serde_json::to_string(&Snapshot {
        messages: vec![named("sp-b"), named("sp-a"), named("sp-a")],
        error: None,
    })
    .unwrap();
    let mut rig = rig.double(OBSERVE, move |_| Ok(snapshot.clone())).double(ARCHIVE, |_| Ok("archived".into()));
    rig.tick(&stream, tick).expect("the tick runs");
    let closed = given
        .asked
        .lock()
        .unwrap()
        .iter()
        .rev()
        .find_map(|a| match a {
            Ask::Read { fact, argv } if fact == CLOSED_ASKS => Some(format!("{argv:?}")),
            _ => None,
        })
        .expect("the closed asks are read");
    assert!(closed.contains("sp-a,sp-b"), "the read names the mailbox's beads: {closed}");
    assert!(closed.contains("--id"), "the read is by id: {closed}");
    let names: Vec<String> = rig.requested().iter().map(|r| r.name.clone()).collect();
    assert_eq!(names.iter().filter(|n| *n == ARCHIVE).count(), 1, "{names:?}");
    assert_eq!(names.iter().filter(|n| *n == OBSERVE).count(), 2, "{names:?}");
}

#[test_id(t8ti4t7)]
#[test]
fn a_mailbox_that_names_no_bead_reads_the_closed_asks_for_no_id_not_for_the_whole_label() {
    let given = given();
    let (mut rig, stream, tick) = rig(given.clone());
    rig.tick(&stream, tick).expect("the tick runs");
    let closed = given
        .asked
        .lock()
        .unwrap()
        .iter()
        .find_map(|a| match a {
            Ask::Read { fact, argv } if fact == CLOSED_ASKS => Some(format!("{argv:?}")),
            _ => None,
        })
        .expect("the closed asks are read");
    assert!(closed.contains(r#"Text("--id"), Text("none")"#), "{closed}");
}
