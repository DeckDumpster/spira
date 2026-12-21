//! `strand-check` through the scheduler's own call path: the row composed from its declaration and
//! the `source-strand` program answered by its double. A stale-blocked row classified is fixed
//! once however many reads follow.

use deciders::strand_check::{Classified, Disposition, Strand, CLASSIFIED, PROGRAM, RECORD, STALE_BLOCKED};
use runtime::taskrig::TaskRig;

use super::registration;

const DECLARATION: &str = include_str!("../task.toml");

fn stale() -> String {
    serde_json::to_string(&Classified {
        strands: vec![Strand {
            part: "spira,plan".into(),
            kind: STALE_BLOCKED.into(),
            id: "sp-x".into(),
            disp: Disposition::Act,
            detail: "the blocked flag is stale".into(),
            action: "recompute it".into(),
        }],
        unrostered_judged: true,
        snooze_end_s: None,
    })
    .unwrap()
}

fn fixes(rig: &TaskRig) -> usize {
    rig.requested()
        .iter()
        .filter(|q| q.name == decider::STORE_CALL)
        .filter(|q| decider::store_argv(&q.input).is_some_and(|a| a == ["content", "recompute-blocked"]))
        .count()
}

#[test_id(tcd7rai)]
#[test]
fn a_stale_blocked_row_is_fixed_once_and_nothing_is_escalated() {
    let (declared, reg) = registration::<deciders::strand_check::Decide>(DECLARATION, &[]);
    let (_, stream, tick) = task_kernel::decide::boot(&declared.name);
    let mut rig = TaskRig::new(1, reg)
        .expect("the row boots")
        .double(&format!("{PROGRAM}.{CLASSIFIED}"), |_| Ok(stale()))
        .double(RECORD, |_| Ok("recorded".into()))
        .double(decider::STORE_CALL, |_| Ok(String::new()));
    rig.tick(stream, tick).expect("the tick runs");
    assert_eq!(fixes(&rig), 1, "{:?}", rig.requested());
    rig.advance(deciders::strand_check::EVERY_MS).expect("the next read runs");
    rig.advance(deciders::strand_check::EVERY_MS).expect("the one after runs");
    assert_eq!(fixes(&rig), 1, "the fix runs once an episode");
}
