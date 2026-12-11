//! `intake.gh_closeout` through the scheduler's own call path: the task composed from its
//! decider's directory alone, the pending close-outs handed over as a declared fact, and the
//! halt look and the drain answered by doubles.

use std::sync::Arc;

use deciders::intake_gh_closeout as closeout;

use super::{names, registered, rig_of, Given};

const DECLARATION: &str = include_str!("../task.toml");
const ROW: &str = include_str!("../row.toml");

fn woken(pending: &str, halted: bool) -> (Vec<String>, String) {
    let given = Arc::new(Given::of(&[(closeout::PENDING, pending)]));
    let (declared, reg) = registered::<closeout::Decide>(
        DECLARATION,
        ROW,
        &[("SPIRA_SKULD_LABEL", "skuld-x"), (closeout::CADENCE_KEY, "30")],
    );
    assert_eq!(declared.stream.as_deref(), Some("task.intake.gh_closeout"));
    let (rig, stream, tick) = rig_of(&declared, reg, given);
    let mut rig = rig
        .double(closeout::OBSERVE, move |_| {
            Ok(serde_json::to_string(&closeout::Halt { halted }).unwrap())
        })
        .double(closeout::DRAIN, |_| Ok("drained".into()));
    rig.tick(&stream, tick).expect("the wake runs");
    rig.advance(0).expect("the turn runs");
    let drain = rig.requested().iter().find(|r| r.name == closeout::DRAIN).map(|r| r.input.clone());
    (names(&rig), drain.unwrap_or_default())
}

#[test_id(tj8n4zr)]
#[test]
fn the_task_registers_from_its_directory_alone_and_a_wake_with_close_outs_pending_drains_with_the_pinned_labels() {
    let (asked, drain) = woken(r#"[{"bead_id":"sp-a","attempts":1}]"#, false);
    assert_eq!(asked, [closeout::OBSERVE, closeout::DRAIN]);
    assert!(drain.contains("skuld-x"), "{drain}");
}

#[test_id(tm1c7wd)]
#[test]
fn nothing_pending_and_a_halted_world_each_drain_nothing() {
    assert_eq!(woken("[]", false).0, [closeout::OBSERVE]);
    assert_eq!(woken(r#"[{"bead_id":"sp-a","attempts":1}]"#, true).0, [closeout::OBSERVE]);
}
