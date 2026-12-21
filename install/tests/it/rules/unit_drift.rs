use crate::alert_drill::*;

pub(crate) const CASE: RuleCase = RuleCase {
    rules: &[
        Declared {
            uid: "spira-unit-drift",
            group_by: &["kind"],
            repeat: "8760h",
            runbook: true,
        },
        Declared {
            uid: "spira-unit-drift-no-series",
            group_by: &[],
            repeat: "8760h",
            runbook: true,
        },
    ],
    emitters: || vec![testkit::manifest_dir().join("../source-disk/src")],
    drill: Some(unit_drift),
};

fn unit_drift(d: &Drill) {
    const UID: &str = "spira-unit-drift";
    const SERIES: &str = "spira_unit_drift_files";
    for kind in ["unshipped", "retire-now", "missing", "differs"] {
        let labels = [("kind", kind)];
        let held = |set: &Set, evaluations: u64, value: f64| {
            for n in 0..evaluations {
                set.sample(n * EVERY + 10, SERIES, value, &labels);
            }
        };
        let set = d.set();
        held(&set, 7, 1.0);
        set.fires(UID, &labels, "sop-unit-drift-deliberate-local-units");
        let set = d.set();
        held(&set, 6, 1.0);
        set.quiet(UID, "one evaluation short of 30 minutes");
        let set = d.set();
        for n in 1..8 {
            set.sample(n * EVERY + 10, SERIES, 1.0, &labels);
        }
        set.sample(10, SERIES, 0.0, &labels);
        set.quiet(UID, "the drift is gone, so the page clears");
    }

    const MISSING: &str = "spira-unit-drift-no-series";
    let missing = [
        ("spira_liveness", "true"),
        ("spira_page", "true"),
        ("spira_rule", MISSING),
        ("spira_escalate_after", "1h"),
    ];
    let runbook = "sop-unit-drift-deliberate-local-units";
    // A probe with no verdict pushes nothing.
    d.set().fires(MISSING, &missing, runbook);
    d.set().loaded(EVERY - 1).quiet(MISSING, "inside the bound since loading");
    let set = d.set();
    set.sample(700, SERIES, 0.0, &[("kind", "unshipped")]);
    set.fires(MISSING, &missing, runbook);
    let set = d.set();
    set.sample(10, SERIES, 0.0, &[("kind", "unshipped")]);
    set.quiet(MISSING, "the reading is back");
    let page = d.set().missing_page(MISSING);
    assert!(page.contains(SERIES) && !page.contains("[no value]"), "{page}");
}
