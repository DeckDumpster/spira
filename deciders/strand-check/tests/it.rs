//! `strand-check` through the scheduler's own call path: the row composed from its declaration and
//! the `source-strand` program answered by its double. A row classified past the grace raises one
//! escalation however many reads follow.

use deciders::strand_check::{
    Classified, Disposition, Escalation, Raised, Strand, CLASSIFIED, ESCALATE, PROGRAM,
    RECORD,
};
use runtime::taskrig::TaskRig;

use super::registration;

const DECLARATION: &str = include_str!("../task.toml");
const GRACE_S: u64 = 300;

fn stuck() -> String {
    serde_json::to_string(&Classified {
        strands: vec![Strand {
            part: "spira,plan".into(),
            kind: "stuck".into(),
            id: "sp-x".into(),
            disp: Disposition::Escalate,
            detail: "nothing moves it".into(),
            action: "look at it".into(),
        }],
        unrostered_judged: true,
        snooze_end_s: None,
        diagnosis_lapse_s: None,
        pause_end_s: None,
    })
    .unwrap()
}

fn escalations(rig: &TaskRig) -> Vec<Escalation> {
    rig.requested()
        .iter()
        .filter(|q| q.name == ESCALATE)
        .map(|q| serde_json::from_str(&q.input).expect("an escalation input is json"))
        .collect()
}

#[test_id(tcd7rai)]
#[test]
fn a_row_classified_past_the_grace_raises_one_escalation() {
    let (declared, reg) = registration::<deciders::strand_check::Decide>(
        DECLARATION,
        &[("SPIRA_STRAND_GRACE", &GRACE_S.to_string())],
    );
    let (_, stream, tick) = task_kernel::decide::boot(&declared.name);
    let escalated = serde_json::to_string(&Raised::Escalated {
        said: "mailed".into(),
    })
    .unwrap();
    let mut rig = TaskRig::new(1, reg)
        .expect("the row boots")
        .double(&format!("{PROGRAM}.{CLASSIFIED}"), |_| Ok(stuck()))
        .double(ESCALATE, move |_| Ok(escalated.clone()))
        .double(RECORD, |_| Ok("recorded".into()));
    rig.tick(stream, tick).expect("the tick runs");
    assert!(
        escalations(&rig).is_empty(),
        "a row first seen waits out the grace"
    );
    rig.advance(GRACE_S * 1000)
        .expect("the re-read at the grace end runs");
    let raised = escalations(&rig);
    assert_eq!(raised.len(), 1, "{:?}", rig.requested());
    assert_eq!(
        (raised[0].id.as_str(), raised[0].title.as_str()),
        ("sp-x", "Spira: sp-x is stranded (stuck)")
    );
    rig.advance(GRACE_S * 1000).expect("the next re-read runs");
    rig.advance(GRACE_S * 1000).expect("the one after runs");
    assert_eq!(
        escalations(&rig).len(),
        1,
        "the escalated episode is not raised again"
    );
}
