use std::collections::BTreeSet;

use crate::alert_drill::*;

pub(crate) const CASE: RuleCase = RuleCase {
    rules: &[Declared {
        uid: "spira-owed-duty-overdue",
        group_by: &["id", "owner", "opened_at"],
        repeat: "8760h",
        runbook: true,
    }],
    emitters: || vec![testkit::manifest_dir().join("../spira-lc/src")],
    drill: Some(owed_duties),
};

const OPENED_AT: &str = "1797000000";

/// What the store pushes for one overdue owed duty: its deadline under the labels that never
/// change, and its detail under those and what does.
fn owed_duty(set: &Set, back: u64, id: &str, text: &str, waited_on: &str) {
    const DEADLINE: &str = "1797600000";
    let identity = [("id", id), ("owner", "concierge"), ("opened_at", OPENED_AT)];
    set.sample(
        back,
        "spira_owed_duty_overdue_deadline_seconds",
        DEADLINE.parse().unwrap(),
        &identity,
    );
    let detail = [
        identity.to_vec(),
        vec![
            ("text", text),
            ("condition", "items-landed=sp-a,sp-b"),
            ("waited_on", waited_on),
        ],
    ]
    .concat();
    set.sample(back, "spira_owed_duty_overdue_detail", 1.0, &detail);
}

fn owed_duties(d: &Drill) {
    const UID: &str = "spira-owed-duty-overdue";
    const RUNBOOK: &str = "sop-owed-duty-overdue-do-it-or-ask-him";
    let key = |id| [("id", id), ("owner", "concierge"), ("opened_at", OPENED_AT)];
    let before = "sp-a=WORKING,sp-b=LANDED";
    let after = "sp-a=SUBMITTED,sp-b=LANDED";

    let one = d.set();
    owed_duty(&one, 60, "du-1", "re-cut stage 2", before);
    one.fires(UID, &key("du-1"), RUNBOOK);
    let said = one.detailed_summaries(UID);
    assert_eq!(said.len(), 1);
    for part in [
        "du-1",
        "re-cut stage 2",
        "items-landed=sp-a,sp-b",
        before,
        "owed since 2026-12-11 14:40:00 +0000 UTC",
        "its deadline 2026-12-18 13:20:00 +0000 UTC",
    ] {
        assert!(said[0].contains(part), "{part} not in {}", said[0]);
    }

    let two = d.set();
    owed_duty(&two, 60, "du-1", "a", before);
    owed_duty(&two, 60, "du-2", "b", before);
    let fired: BTreeSet<_> = two.fired(UID).into_iter().map(|(l, _)| l).collect();
    assert_eq!(fired.len(), 2, "{fired:?}");

    d.set().quiet(UID, "no overdue owed duty is pushed");

    let moved = d.set();
    owed_duty(&moved, 360, "du-1", "re-cut stage 2", before);
    owed_duty(&moved, 60, "du-1", "re-cut stage 2", after);
    moved.fires(UID, &key("du-1"), RUNBOOK);
    let said = moved.detailed_summaries(UID);
    assert_eq!(said.len(), 1);
    assert!(
        said[0].contains(after) && !said[0].contains(before),
        "{}",
        said[0]
    );

    let reworded = d.set();
    owed_duty(&reworded, 360, "du-1", "re-cut stage 2", before);
    owed_duty(&reworded, 60, "du-1", "re-cut stage 3", before);
    reworded.fires(UID, &key("du-1"), RUNBOOK);
    let said = reworded.detailed_summaries(UID);
    assert_eq!(said.len(), 1);
    assert!(
        said[0].contains("re-cut stage 3") && !said[0].contains("stage 2"),
        "{}",
        said[0]
    );

    let still = d.set();
    owed_duty(&still, 120, "du-1", "re-cut stage 2", before);
    owed_duty(&still, 60, "du-1", "re-cut stage 2", before);
    still.fires(UID, &key("du-1"), RUNBOOK);

    let closed = d.set();
    owed_duty(&closed, 360, "du-1", "re-cut stage 2", before);
    closed.quiet(UID, "a closed or withdrawn duty is no longer pushed");

    let one_closed = d.set();
    owed_duty(&one_closed, 360, "du-1", "a", before);
    owed_duty(&one_closed, 360, "du-2", "b", before);
    owed_duty(&one_closed, 60, "du-2", "b", before);
    one_closed.fires(UID, &key("du-2"), RUNBOOK);
    let said = one_closed.detailed_summaries(UID);
    assert!(said.len() == 1 && !said[0].contains("du-1"), "{said:?}");
}
