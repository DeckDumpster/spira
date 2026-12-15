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
    // `since` is seconds before the evaluation the drain began; None pushes 0, a resume.
    let pushed = |since: Option<u64>| {
        let set = d.set();
        let value = since.map_or(0, |s| set.at - s);
        set.sample(10, SERIES, value as f64, &[]);
        set
    };
    pushed(Some(960)).fires(DRAIN_STALL, &[], "sop-world-drain-stall");
    pushed(Some(840)).quiet(DRAIN_STALL, "a drain of fourteen minutes");
    pushed(None).quiet(DRAIN_STALL, "a resumed world");
}
