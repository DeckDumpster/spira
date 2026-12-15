use crate::alert_drill::*;

pub(crate) const CASE: RuleCase = RuleCase {
    rules: &[Declared {
        uid: "spira-rowless-items",
        group_by: &[],
        repeat: "8760h",
        runbook: true,
    }],
    emitters: || vec![testkit::manifest_dir().join("../source-disk/src")],
    drill: Some(lifecycle_rows),
};

fn lifecycle_rows(d: &Drill) {
    const UID: &str = "spira-rowless-items";
    const SERIES: &str = "spira_rowless_open_items";
    const RUNBOOK: &str = "sop-lifecycle-rowless-beads";
    let pushed = |value: f64, evaluations: u64| {
        let set = d.set();
        for n in 0..evaluations {
            set.sample(n * EVERY + 10, SERIES, value, &[]);
        }
        set
    };
    pushed(1.0, 2).fires(UID, &[], RUNBOOK);
    pushed(0.0, 2).quiet(UID, "none counted");
    pushed(1.0, 1).quiet(UID, "one evaluation short of the for");
    let set = d.set();
    set.sample(2 * EVERY + 10, SERIES, 1.0, &[]);
    set.sample(EVERY + 10, SERIES, 1.0, &[]);
    set.sample(10, SERIES, 0.0, &[]);
    set.quiet(UID, "a later reading counted none");
    let set = d.set();
    set.sample(EVERY + 10, SERIES, 0.0, &[]);
    set.sample(10, SERIES, 1.0, &[]);
    set.quiet(UID, "it was none at the earlier evaluation");
    d.set().quiet(UID, "no reading");
}
