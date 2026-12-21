use crate::alert_drill::*;

pub(crate) const CASE: RuleCase = RuleCase {
    rules: &[
        Declared {
            uid: FAILED,
            group_by: &["unit"],
            repeat: "8760h",
            runbook: true,
        },
        Declared {
            uid: OOM,
            group_by: &["unit"],
            repeat: "8760h",
            runbook: true,
        },
        Declared {
            uid: OFF,
            group_by: &["unit"],
            repeat: "8760h",
            runbook: true,
        },
    ],
    emitters: || vec![testkit::manifest_dir().join("../source-disk/src")],
    drill: Some(unit_state),
};

const FAILED: &str = "spira-unit-failed";
const OOM: &str = "spira-unit-oom-killed";
const OFF: &str = "spira-unit-off-release";

fn unit_state(d: &Drill) {
    let unit = [("unit", "spira-loom.service")];
    // A series that holds a time, so an age is set from the evaluation.
    let aged = |series: &str, age: u64, bound: &str, secs: f64| {
        let set = d.set();
        set.sample(60, series, (set.at - age) as f64, &unit);
        set.sample(60, bound, secs, &[]);
        set
    };

    let failed = |age| {
        aged(
            "spira_unit_failed_since",
            age,
            "spira_unit_failed_bound_seconds",
            700.0,
        )
    };
    failed(701).fires(FAILED, &unit, "sop-alarm-unit-failed");
    failed(699).quiet(FAILED, "standing for less than the bound");
    let runs = |n: f64| {
        let set = d.set();
        set.sample(60, "spira_unit_failed_since", 0.0, &unit);
        set.sample(60, "spira_unit_failed_runs", n, &unit);
        set.sample(60, "spira_unit_failed_runs_bound", 4.0, &[]);
        set
    };
    runs(4.0).fires(FAILED, &unit, "sop-alarm-unit-failed");
    runs(3.0).quiet(FAILED, "one run short");
    runs(0.0).quiet(FAILED, "recovered");

    let killed = |age| {
        aged(
            "spira_unit_oom_killed_at",
            age,
            "spira_unit_oom_hold_seconds",
            7200.0,
        )
    };
    killed(60).fires(OOM, &unit, "sop-alarm-unit-oom-killed");
    killed(7201).quiet(OOM, "the hold has passed");

    let off = |age| {
        aged(
            "spira_unit_off_release_since",
            age,
            "spira_unit_off_release_bound_seconds",
            1800.0,
        )
    };
    off(1801).fires(OFF, &unit, "sop-alarm-unit-off-release");
    off(1799).quiet(OFF, "off for less than the bound");
    for uid in [FAILED, OOM, OFF] {
        d.set().quiet(uid, "no unit is told");
    }
}
