use crate::alert_drill::*;

pub(crate) const CASE: RuleCase = RuleCase {
    rules: &[
        Declared {
            uid: "spira-bead-store-error-burst",
            group_by: &[],
            repeat: "8760h",
            runbook: true,
        },
        Declared {
            uid: "spira-bead-store-all-failing",
            group_by: &[],
            repeat: "8760h",
            runbook: true,
        },
    ],
    emitters: || {
        vec![
            testkit::manifest_dir().join("../spira-lc/src"),
        ]
    },
    drill: Some(bead_store),
};

fn bead_store(d: &Drill) {
    const BURST: &str = "spira-bead-store-error-burst";
    const ALL: &str = "spira-bead-store-all-failing";
    let calls = |set: &Set, back, times: usize, outcome| {
        for _ in 0..times {
            let labels = [("verb", "show"), ("outcome", outcome)];
            set.sample(back, "spira_bead_store_calls", 1.0, &labels);
        }
    };

    let mixed = d.set();
    for back in [60, 360] {
        calls(&mixed, back, 10, "error");
        calls(&mixed, back, 1, "ok");
    }
    mixed.fires(BURST, &[], "sop-dolt-client-drop-bursts");
    mixed.quiet(ALL, "some calls succeed");

    let all = d.set();
    for back in [60, 360] {
        calls(&all, back, 12, "error");
    }
    all.fires(ALL, &[], "sop-dolt-groupby-leak-blocks-shutdown");
    all.quiet(BURST, "no call succeeds");

    let few = d.set();
    calls(&few, 60, 9, "error");
    calls(&few, 60, 1, "ok");
    few.quiet(BURST, "nine errors");

    let brief = d.set();
    calls(&brief, 60, 3, "error");
    calls(&brief, 360, 1, "ok");
    brief.quiet(ALL, "all failing for one evaluation only");
}
