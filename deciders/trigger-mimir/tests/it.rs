//! `trigger.mimir` through the scheduler's own call path: the task composed from its decider's
//! directory alone, woken by the cause it declares, deciding from the store rows the engine hands
//! it and from what its observe answers.

use std::sync::Arc;

use deciders::trigger_groom::{Filing, LIVE, OPEN};
use deciders::trigger_mimir as mimir;
use runtime::journal::{Journal, StateRow, Turn};

use super::{names, registered, rig_of, Given};

const DECLARATION: &str = include_str!("../task.toml");
const ROW: &str = include_str!("../row.toml");

const CONFIG: &[(&str, &str)] = &[
    ("SPIRA_SCOPE_LABEL", "scope-m"),
    ("SPIRA_MIMIR_LABEL", "mimir-m"),
    (mimir::GAP_KEY, "100000"),
    ("SPIRA_MIMIR_LANDING_INTERVAL", "5"),
];

fn reading(landings: u64) -> String {
    serde_json::to_string(&mimir::Reading {
        halted: false,
        lane_admitted: true,
        watermark: 0,
        landings_since_watermark: landings,
        invalid_closed_raw: String::new(),
    })
    .unwrap()
}

fn woken(given: Arc<Given>, landings: u64) -> Vec<String> {
    let (declared, reg) = registered::<mimir::Decide>(DECLARATION, ROW, CONFIG);
    let (rig, stream, tick) = rig_of(&declared, reg, given);
    let mut rig = rig
        .double(mimir::OBSERVE, move |_| Ok(reading(landings)))
        .double(mimir::FILE, |_| Ok("sp-new".into()));
    rig.tick(&stream, tick).expect("the wake runs");
    rig.advance(0).expect("the turn runs");
    assert_eq!(declared.stream.as_deref(), Some("task.trigger.mimir"));
    names(&rig)
}

#[test_id(tl6bq8f)]
#[test]
fn the_task_registers_from_its_directory_alone_and_enough_landings_file_one_bead_deduplicated_on_the_pinned_labels() {
    let given = Arc::new(Given::of(&[(OPEN, "[]"), (LIVE, "[]")]));
    assert_eq!(woken(given.clone(), 9), [mimir::OBSERVE, mimir::FILE]);
    let asked = given.asked.lock().unwrap().clone();
    assert!(asked.iter().any(|a| format!("{a:?}").contains("scope-m,mimir-m")), "{asked:?}");
}

#[test_id(tg4cd9n)]
#[test]
fn landings_under_the_interval_and_a_gap_not_yet_over_file_nothing() {
    let given = Arc::new(Given::of(&[(OPEN, "[]"), (LIVE, "[]")]));
    assert_eq!(woken(given, 1), [mimir::OBSERVE]);
}

#[test_id(tfn3x1z)]
#[test]
fn a_trigger_bead_still_open_in_the_rows_files_nothing_whatever_the_landings() {
    let given = Arc::new(Given::of(&[
        (OPEN, r#"[{"id":"sp-open"}]"#),
        (LIVE, r#"[{"bead_id":"sp-open","state":"WORKING"}]"#),
    ]));
    assert_eq!(woken(given, 9), [mimir::OBSERVE]);
}

#[test_id(thj8q2v)]
#[test]
fn the_filing_the_task_asks_names_the_labels_its_guard_counts_again() {
    let given = Arc::new(Given::of(&[(OPEN, "[]"), (LIVE, "[]")]));
    let (declared, reg) = registered::<mimir::Decide>(DECLARATION, ROW, CONFIG);
    let (rig, stream, tick) = rig_of(&declared, reg, given);
    let mut rig = rig
        .double(mimir::OBSERVE, |_| Ok(reading(9)))
        .double(mimir::FILE, |_| Ok("sp-new".into()));
    rig.tick(&stream, tick).expect("the wake runs");
    rig.advance(0).expect("the turn runs");
    let filing: Filing = serde_json::from_str(&rig.requested()[1].input).unwrap();
    assert_eq!(filing.dedup, "scope-m,mimir-m");
}

#[test_id(tgpagen)]
#[test]
fn a_filing_the_journal_holds_as_just_made_keeps_the_task_from_filing_again_on_its_first_turn() {
    let given = Arc::new(Given::of(&[(OPEN, "[]"), (LIVE, "[]")]));
    let (declared, reg) = registered::<mimir::Decide>(DECLARATION, ROW, CONFIG);
    let (rig, stream, tick) = rig_of(&declared, reg, given);
    let (_, reg) = registered::<mimir::Decide>(DECLARATION, ROW, CONFIG);
    let mut rig = rig
        .double(mimir::OBSERVE, |_| Ok(reading(9)))
        .double(mimir::FILE, |_| Ok("sp-new".into()));
    rig.journal
        .commit(&Turn {
            state: vec![StateRow {
                task: declared.name.clone(),
                skey: "filed_at".into(),
                value: "1".into(),
                at: 0,
            }],
            tasks: [declared.name.clone()].into(),
            ..Turn::default()
        })
        .expect("the carry is stored");
    rig.reopen(reg).expect("the runtime restarts");
    rig.tick(&stream, tick).expect("the wake runs");
    rig.advance(0).expect("the turn runs");
    assert_eq!(names(&rig), [mimir::OBSERVE]);
}
