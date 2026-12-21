use crate::alert_drill::*;

pub(crate) const CASE: RuleCase = RuleCase {
    rules: &[Declared {
        uid: UID,
        group_by: &[],
        repeat: "8760h",
        runbook: true,
    }],
    emitters: || vec![testkit::manifest_dir().join("../round-vm/src")],
    drill: Some(round_slot_held),
};

const UID: &str = "spira-round-slot-held";

fn round_slot_held(d: &Drill) {
    const RUNBOOK: &str = "sop-alarm-round-slot-held";
    // What the pass at the head of the line pushes, `back` seconds before the evaluation.
    let pushed = |back: u64, held: Option<u64>| {
        let set = d.set();
        let since = held.map_or(0.0, |secs| (set.at - secs) as f64);
        set.sample(back, "spira_round_slot_held_since", since, &[]);
        set.sample(back, "spira_round_slot_held_bound_seconds", 2700.0, &[]);
        set
    };
    pushed(30, Some(2701)).fires(UID, &[], RUNBOOK);
    pushed(30, Some(2699)).quiet(UID, "inside three walls");
    pushed(30, None).quiet(UID, "the waiting pass has the slot: the holder let go");
    pushed(400, Some(9000)).quiet(UID, "the waiting pass is gone");
    d.set()
        .quiet(UID, "a long hold with no pass waiting is told by nobody");
}
