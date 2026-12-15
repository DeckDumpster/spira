use crate::alert_drill::*;

pub(crate) const CASE: RuleCase = RuleCase {
    rules: &[
        Declared {
            uid: "spira-unit-drift",
            group_by: &[],
            repeat: "8760h",
            runbook: true,
        },
    ],
    emitters: || {
        vec![
            testkit::manifest_dir().join("../source-disk/src"),
        ]
    },
    drill: Some(unit_drift),
};

fn unit_drift(d: &Drill) {
    const UID: &str = "spira-unit-drift";
    let held = |set: &Set, evaluations: u64| {
        for n in 0..evaluations {
            set.sample(n * EVERY + 10, "spira_unit_drift_unshipped", 1.0, &[]);
        }
    };
    let set = d.set();
    held(&set, 7);
    set.fires(UID, &[], "sop-unit-drift-deliberate-local-units");
    let set = d.set();
    held(&set, 6);
    set.quiet(UID, "one evaluation short of 30 minutes");
}
