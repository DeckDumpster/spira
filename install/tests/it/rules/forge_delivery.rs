use crate::alert_drill::*;

const UID: &str = "spira-forge-delivery-over-bound";

pub(crate) const CASE: RuleCase = RuleCase {
    rules: &[Declared {
        uid: UID,
        group_by: &["task", "kind"],
        repeat: "1h",
        runbook: true,
    }],
    emitters: || vec![testkit::manifest_dir().join("../runtime-host/src")],
    drill: Some(forge_delivery),
};

/// What the sink pushes for one delivery: its total, and the same total under its parts.
fn delivery(set: &Set, back: u64, seconds: f64, parts: &str) {
    delivery_of(set, back, "intake.gh", seconds, parts);
}

/// The sink pushes the total without in_flight; the parts still name it.
fn delivery_of(set: &Set, back: u64, task: &str, seconds: f64, parts: &str) {
    let identity = [("task", task), ("kind", "issue")];
    set.sample(
        back,
        "spira_runtime_forge_delivery_to_act_seconds",
        seconds,
        &identity,
    );
    let labelled = [identity.to_vec(), vec![("parts", parts)]].concat();
    set.sample(
        back,
        "spira_runtime_forge_delivery_parts_seconds",
        seconds,
        &labelled,
    );
}

fn forge_delivery(d: &Drill) {
    const RUNBOOK: &str = "alarm-forge-delivery-over-bound";
    let key = [("task", "intake.gh"), ("kind", "issue")];

    let two = d.set();
    delivery(&two, 600, 8.0, "in_flight 8s");
    delivery(&two, 300, 11.0, "restart 30s, window 4s, run 7s");
    delivery(&two, 120, 3.0, "run 3s");
    two.fires(UID, &key, RUNBOOK);
    let said = two.detailed_summaries(UID);
    assert_eq!(said.len(), 1, "{said:?}");
    for part in ["11.0s", "window 4s", "run 7s", "restart 30s"] {
        assert!(said[0].contains(part), "{part} not in {}", said[0]);
    }
    assert!(!said[0].contains("in_flight"), "{}", said[0]);

    let mixed = d.set();
    delivery(&mixed, 300, 3.0, "run 3s");
    mixed.sample(
        60,
        "spira_runtime_forge_delivery_to_act_seconds",
        12.0,
        &key,
    );
    mixed.fires(UID, &key, RUNBOOK);
    let said = mixed.detailed_summaries(UID);
    assert!(
        said.len() == 1 && said[0].contains("12.0s") && said[0].contains("no parts recorded"),
        "the page does not name another delivery's parts: {said:?}"
    );

    let bare = d.set();
    bare.sample(
        60,
        "spira_runtime_forge_delivery_to_act_seconds",
        12.0,
        &key,
    );
    bare.fires(UID, &key, RUNBOOK);
    let said = bare.detailed_summaries(UID);
    assert!(
        said.len() == 1 && said[0].contains("12.0s") && said[0].contains("no parts recorded"),
        "a total pushed with no parts still pages: {said:?}"
    );

    let behind = d.set();
    delivery_of(&behind, 60, "publish", 7.1, "in_flight 10s, run 7.1s");
    behind.quiet(UID, "time behind the task's own effect is not counted");
    let slow = d.set();
    delivery_of(&slow, 60, "publish", 10.5, "window 3.4s, run 7.1s");
    slow.fires(UID, &[("task", "publish"), ("kind", "issue")], RUNBOOK);

    let bound = d.set();
    delivery(&bound, 60, 10.0, "window 4s, run 6s");
    bound.quiet(UID, "a delivery at the bound is not over it");
}
