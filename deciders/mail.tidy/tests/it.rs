//! `mail.tidy` through the scheduler's own call path: the row composed from its directory's
//! declaration alone, woken by the mailbox it declares, reading the open asks as a declared fact,
//! asking the program for the mailbox, for the status of the beads it names and then to archive what the keep rule drops,
//! and resuming the phase the earlier release journaled.

use std::sync::Arc;

use decider::Ask;
use deciders::mail_tidy::{
    Lookup, Msg, Snapshot, ARCHIVE, CADENCE_KEY, DB_KEY, FRESH_KEY, LABEL_KEY, MAILBOX_KEY, MAIL_KEY, NAME, OBSERVE,
    OPEN_ASKS, STATUS, STORE_PROBE,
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
        ("SPIRA_MAIL_ARCHIVE_KEEP", "86400"),
        ("SPIRA_MAIL_INDEX", "mail-index"),
        (LABEL_KEY, "ask-pin"),
        (DB_KEY, "db"),
    ]
}

fn given() -> Arc<Given> {
    Arc::new(Given::of(&[(OPEN_ASKS, "[]"), (STORE_PROBE, "[]")]))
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
        .double(STATUS, |input| {
            let Lookup { snapshot, .. } = serde_json::from_str(input).map_err(|e| e.to_string())?;
            Ok(serde_json::to_string(&snapshot).unwrap())
        })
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
    assert_eq!(declared.effects, [OBSERVE, STATUS, ARCHIVE]);
    assert_eq!(declared.pools.get(STATUS), Some(&task_declaration::Pool::Store));
    assert_eq!(declared.wakes, ["planning/"]);
    assert_eq!(declared.keys.len(), 8);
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
fn a_wake_asks_the_mailbox_reads_the_open_asks_as_a_fact_and_archives_what_the_keep_rule_drops() {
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
    assert!(facts.iter().any(|f| f == OPEN_ASKS), "{facts:?}");
    assert_eq!(phases(&rig).last().map(String::as_str), Some(r#"{"phase":"archived"}"#));
}

fn fresh(path: &str, subject: &str, bead: Option<&str>) -> Msg {
    Msg {
        path: path.into(),
        subject: subject.into(),
        mtime: 4_000_000_000,
        unread: true,
        bead: bead.map(Into::into),
        ..Msg::default()
    }
}

#[test_id(tx5cn8a)]
#[test]
fn a_pass_reads_the_status_of_the_beads_the_mailbox_names_and_lists_no_closed_asks() {
    let given = given();
    let (declared, reg) = registered::<Decide>(DECLARATION, ROW, &set());
    let (rig, stream, tick) = rig_of(&declared, reg, given.clone());
    let mailbox = serde_json::to_string(&Snapshot {
        messages: vec![
            fresh("mail-root/operator/new/closed", "c", Some("sp-closed")),
            fresh("mail-root/operator/new/live", "o", Some("sp-open")),
            fresh("mail-root/operator/new/none", "n", None),
        ],
        error: None,
    })
    .unwrap();
    let mut rig = rig
        .double(OBSERVE, move |_| Ok(mailbox.clone()))
        .double(STATUS, |input| {
            let Lookup { mut snapshot, beads } = serde_json::from_str(input).map_err(|e| e.to_string())?;
            for m in &mut snapshot.messages {
                m.bead_closed = m.bead.as_deref().map(|b| b == "sp-closed" && beads.iter().any(|x| x == b));
            }
            Ok(serde_json::to_string(&snapshot).unwrap())
        })
        .double(ARCHIVE, |_| Ok("archived 1".into()));
    rig.tick(&stream, tick).expect("the tick runs");
    let status: Vec<Lookup> = rig
        .requested()
        .iter()
        .filter(|r| r.name == STATUS)
        .map(|r| serde_json::from_str(&r.input).unwrap())
        .collect();
    assert_eq!(status.len(), 1);
    assert_eq!(status[0].beads, ["sp-closed", "sp-open"]);
    let named: Vec<_> = status[0].snapshot.messages.iter().filter_map(|m| m.bead.clone()).collect();
    assert!(status[0].beads.iter().all(|b| named.contains(b)));
    let reads: Vec<String> = given
        .asked
        .lock()
        .unwrap()
        .iter()
        .filter_map(|a| match a {
            Ask::Read { argv, .. } => Some(format!("{argv:?}")),
            _ => None,
        })
        .collect();
    assert!(!reads.is_empty() && reads.iter().all(|r| !r.contains("closed")), "{reads:?}");
    assert_eq!(
        asked(&rig).last().map(|(n, i, _)| (n.as_str(), i.as_str())),
        Some((ARCHIVE, r#"{"mail":"mail-root","paths":["mail-root/operator/new/closed"]}"#))
    );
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
