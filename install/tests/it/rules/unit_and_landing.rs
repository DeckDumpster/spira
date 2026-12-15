use crate::alert_drill::*;

pub(crate) const CASE: RuleCase = RuleCase {
    rules: &[
        Declared {
            uid: "spira-prod-unit-timed-out",
            group_by: &["unit"],
            repeat: "8760h",
            runbook: true,
        },
        Declared {
            uid: "spira-landing-pass-slow",
            group_by: &[],
            repeat: "8760h",
            runbook: true,
        },
    ],
    emitters: || {
        vec![
            testkit::manifest_dir().join("../unit-run/src"),
            testkit::manifest_dir().join("../sccache-dav/src"),
            testkit::manifest_dir().join("../spira-otel/src"),
        ]
    },
    drill: Some(unit_and_landing),
};

fn unit_and_landing(d: &Drill) {
    const UNIT: &str = "spira-prod-unit-timed-out";
    let runs = |set: &Set, unit, result| {
        set.count(1, "spira_unit_runs", &[("unit", unit), ("result", result)])
    };
    let set = d.set();
    runs(&set, "spira-landing-pass-prod.service", "timeout");
    set.fires(
        UNIT,
        &[("unit", "spira-landing-pass-prod.service")],
        "sop-fenced-unit-timeout-host-contention",
    );
    let set = d.set();
    runs(&set, "spira-landing-pass-prod.service", "success");
    runs(&set, "spira-landing-pass-test.service", "timeout");
    set.quiet(UNIT, "a success, and another instance's timeout");

    const SLOW: &str = "spira-landing-pass-slow";
    let took = |set: &Set, operation, seconds| {
        let labels = [
            ("component", "landing-pass"),
            ("operation", operation),
            ("outcome", "ok"),
        ];
        set.sample(60, "spira_component_duration_seconds", seconds, &labels)
    };
    let set = d.set();
    took(&set, "land", 1801.0);
    set.fires(SLOW, &[], "sop-landing-pass-rebase-survivors-on2");
    let set = d.set();
    took(&set, "land", 1799.0);
    took(&set, "pass", 4000.0);
    set.quiet(SLOW, "a land under the bound, and another operation");
}
