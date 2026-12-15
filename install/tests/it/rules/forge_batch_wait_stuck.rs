use crate::alert_drill::*;

pub(crate) const CASE: RuleCase = RuleCase {
    rules: &[Declared {
        uid: "spira-forge-batch-wait-stuck",
        group_by: &["repo", "wait"],
        repeat: "8760h",
        runbook: true,
    }],
    emitters: || vec![testkit::manifest_dir().join("../source-disk/src")],
    drill: Some(forge_batch_wait_stuck),
};

fn forge_batch_wait_stuck(d: &Drill) {
    const UID: &str = "spira-forge-batch-wait-stuck";
    const SERIES: &str = "spira_forge_batch_wait_since";
    const RUNBOOK: &str = "sop-forge-batch-wait-stuck";
    // The gauge as a pass pushes it, a wait's start `waited` seconds before the evaluation.
    let pushed = |wait: &str, waited: u64| {
        let set = d.set();
        set.sample(10, SERIES, (set.at - waited) as f64, &[("repo", "spira"), ("wait", wait)]);
        set
    };
    let on = |wait: &'static str| [("repo", "spira"), ("wait", wait)];

    const WAIT_BOUND: u64 = 600;
    const RUN_BOUND: u64 = 10800;
    for (wait, bound) in [
        ("ci_not_started", WAIT_BOUND),
        ("auto_merge", WAIT_BOUND),
        ("ci_run", RUN_BOUND),
    ] {
        pushed(wait, bound + 60).fires(UID, &on(wait), RUNBOOK);
        pushed(wait, bound - 60).quiet(UID, &format!("{wait} inside its bound"));
    }
    pushed("ci_run", WAIT_BOUND + 60).quiet(UID, "a run is not paged at the bound of a wait with nothing in progress");
    d.set().quiet(UID, "no series, no wait");
}
