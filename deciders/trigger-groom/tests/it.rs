//! `trigger.groom` through the scheduler's own call path: the task composed from its decider's
//! directory alone, woken by the cause it declares, deciding from the store rows the engine hands
//! it and from what its observe answers.

use std::sync::Arc;

use deciders::trigger_groom as groom;
use runtime::journal::{Journal, StateRow, Turn};

use super::{names, registered, rig_of, Given};

const DECLARATION: &str = include_str!("../task.toml");
const ROW: &str = include_str!("../row.toml");

const CONFIG: &[(&str, &str)] = &[
    ("SPIRA_SCOPE_LABEL", "scope-x"),
    ("SPIRA_GROOMER_LABEL", "groom-x"),
    (groom::THRESHOLD_KEY, "5"),
    (groom::CADENCE_KEY, "1000"),
];

fn reading(landings: u64) -> String {
    serde_json::to_string(&groom::Reading {
        halted: false,
        lane_admitted: true,
        landings_since_lastpass: landings,
        home_repo: "home".into(),
    })
    .unwrap()
}

fn rig(given: &Arc<Given>, landings: u64) -> (runtime::taskrig::TaskRig, String, runtime::event::EventKind) {
    let (declared, reg) = registered::<groom::Decide>(DECLARATION, ROW, CONFIG);
    let (rig, stream, tick) = rig_of(&declared, reg, given.clone());
    let rig = rig
        .double(groom::OBSERVE, move |_| Ok(reading(landings)))
        .double(groom::FILE, |_| Ok("sp-new".into()));
    (rig, stream, tick)
}

fn rows() -> Arc<Given> {
    Arc::new(Given::of(&[(groom::OPEN, "[]"), (groom::LIVE, "[]")]))
}

#[test_id(tlwo2ds)]
#[test]
fn the_task_registers_from_its_directory_alone_and_a_wake_looks_then_files_one_bead_from_the_rows_it_was_handed() {
    let given = rows();
    let (mut rig, stream, tick) = rig(&given, 9);
    rig.tick(&stream, tick).expect("the wake runs");
    rig.advance(0).expect("the turn runs");
    assert_eq!(names(&rig), [groom::OBSERVE, groom::FILE]);
    let filing: groom::Filing = serde_json::from_str(&rig.requested()[1].input).unwrap();
    assert_eq!(filing.dedup, "scope-x,groom-x");
    let asked = given.asked.lock().unwrap().clone();
    assert!(
        asked.iter().any(|a| format!("{a:?}").contains("scope-x,groom-x")),
        "the open read is asked under the pinned labels: {asked:?}"
    );
}

#[test_id(tz7ic2f)]
#[test]
fn an_open_trigger_bead_in_the_rows_files_nothing() {
    let given = Arc::new(Given::of(&[
        (groom::OPEN, r#"[{"id":"sp-open"}]"#),
        (groom::LIVE, r#"[{"bead_id":"sp-open","state":"READY"}]"#),
    ]));
    let (mut rig, stream, tick) = rig(&given, 9);
    rig.tick(&stream, tick).expect("the wake runs");
    rig.advance(0).expect("the turn runs");
    assert_eq!(names(&rig), [groom::OBSERVE]);
}

#[test_id(t05k8i1)]
#[test]
fn the_pass_the_journal_holds_keeps_a_cooling_task_from_filing_on_its_first_turn() {
    let given = rows();
    let (mut rig, stream, tick) = rig(&given, 9);
    let (declared, reg) = registered::<groom::Decide>(DECLARATION, ROW, CONFIG);
    rig.journal
        .commit(&Turn {
            state: vec![StateRow {
                task: declared.name.clone(),
                skey: "lastpass".into(),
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
    assert_eq!(names(&rig), [groom::OBSERVE], "{:?}", names(&rig));
}
