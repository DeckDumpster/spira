//! `trigger.warden` through the scheduler's own call path: the task composed from its decider's
//! directory alone, woken by the cause it declares, deciding from the store rows the engine hands
//! it and from what its observe answers.

use std::sync::Arc;

use deciders::trigger_groom::{Filing, LIVE, OPEN};
use deciders::trigger_warden as warden;

use super::{names, registered, rig_of, Given};

const DECLARATION: &str = include_str!("../task.toml");
const ROW: &str = include_str!("../row.toml");

const CONFIG: &[(&str, &str)] = &[
    ("SPIRA_SCOPE_LABEL", "scope-w"),
    ("SPIRA_WARDEN_LABEL", "warden-w"),
];

fn woken(given: Arc<Given>, halted: bool) -> (Vec<String>, Vec<String>) {
    let (declared, reg) = registered::<warden::Decide>(DECLARATION, ROW, CONFIG);
    assert_eq!(declared.stream.as_deref(), Some("task.trigger.warden"));
    let (rig, stream, tick) = rig_of(&declared, reg, given);
    let mut rig = rig
        .double(warden::OBSERVE, move |_| {
            Ok(serde_json::to_string(&warden::Reading { halted }).unwrap())
        })
        .double(warden::FILE, |_| Ok("sp-new".into()));
    rig.tick(&stream, tick).expect("the wake runs");
    rig.advance(1_000).expect("the window turn, then the turn that decides");
    let inputs = rig.requested().iter().map(|r| r.input.clone()).collect();
    (names(&rig), inputs)
}

#[test_id(tr7wm3k)]
#[test]
fn the_task_registers_from_its_directory_alone_and_a_wake_with_no_sweep_open_files_one_deduplicated_on_the_pinned_labels() {
    let given = Arc::new(Given::of(&[(OPEN, "[]"), (LIVE, "[]")]));
    let (asked, inputs) = woken(given.clone(), false);
    assert_eq!(asked, [warden::OBSERVE, warden::FILE]);
    let filing: Filing = serde_json::from_str(&inputs[1]).unwrap();
    assert_eq!(filing.dedup, "scope-w,warden-w");
    let rows = given.asked.lock().unwrap().clone();
    assert!(rows.iter().any(|a| format!("{a:?}").contains("scope-w,warden-w")), "{rows:?}");
}

#[test_id(ts5nx0c)]
#[test]
fn a_sweep_still_open_in_the_rows_and_a_halted_world_each_file_nothing() {
    let open = Arc::new(Given::of(&[
        (OPEN, r#"[{"id":"sp-open"}]"#),
        (LIVE, r#"[{"bead_id":"sp-open","state":"READY"}]"#),
    ]));
    assert_eq!(woken(open, false).0, [warden::OBSERVE]);
    let quiet = Arc::new(Given::of(&[(OPEN, "[]"), (LIVE, "[]")]));
    assert_eq!(woken(quiet, true).0, [warden::OBSERVE]);
}
