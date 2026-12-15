use crate::alert_drill::*;

pub(crate) const CASE: RuleCase = RuleCase {
    rules: &[Declared {
        uid: "spira-round-open-undriven",
        group_by: &["repo"],
        repeat: "8760h",
        runbook: true,
    }],
    emitters: || vec![testkit::manifest_dir().join("../source-disk/src")],
    drill: Some(round_open_undriven),
};

fn round_open_undriven(d: &Drill) {
    const UID: &str = "spira-round-open-undriven";
    const SERIES: &str = "spira_round_undriven_since";
    let repo = [("repo", "spira")];
    // The gauge as a pass pushes it, `minutes` before the evaluation.
    let pushed = |minutes: u64| {
        let set = d.set();
        set.sample(10, SERIES, (set.at - minutes * 60) as f64, &repo);
        set
    };

    pushed(21).fires(UID, &repo, "sop-round-open-undriven");
    pushed(19).quiet(UID, "undriven for nineteen minutes");
    pushed(0).quiet(UID, "the pass's own time");
    d.set().fires(
        UID,
        &[
            ("spira_liveness", "true"),
            ("spira_page", "true"),
            ("spira_rule", UID),
            ("spira_escalate_after", "1h"),
        ],
        "sop-round-open-undriven",
    );
}
