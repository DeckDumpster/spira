use crate::alert_drill::*;

pub(crate) const CASE: RuleCase = RuleCase {
    rules: &[Declared {
        uid: DRAIN_STALL,
        group_by: &[],
        repeat: "8760h",
        runbook: true,
    }],
    emitters: || vec![testkit::manifest_dir().join("../spira-world/src")],
    drill: Some(world),
};

const DRAIN_STALL: &str = "spira-world-drain-stall";

fn world(d: &Drill) {
    const SERIES: &str = "spira_world_draining_since";
    // `world drain` pushes the start time once, when the drain starts; `ago` is that long before
    // the evaluation.
    let started = |ago: u64| {
        let set = d.set();
        set.sample(ago, SERIES, (set.at - ago) as f64, &[]);
        set
    };
    for ago in [960, 75 * 60, 26 * 3600] {
        started(ago).fires(DRAIN_STALL, &[], "sop-world-drain-stall");
    }
    started(840).quiet(DRAIN_STALL, "a drain of fourteen minutes");
    let resumed = started(75 * 60);
    resumed.sample(10, SERIES, 0.0, &[]);
    resumed.quiet(DRAIN_STALL, "a resumed world");
    let labelled = d.set();
    let start = (labelled.at - 75 * 60) as f64;
    labelled.sample(75 * 60, SERIES, start, &[("operation", "drain")]);
    labelled.quiet(DRAIN_STALL, "a series labelled by its command, never cleared");
}
