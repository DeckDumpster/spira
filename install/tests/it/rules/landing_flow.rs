use crate::alert_drill::*;

pub(crate) const CASE: RuleCase = RuleCase {
    rules: &[
        Declared {
            uid: STALLED,
            group_by: &["repo"],
            repeat: "8760h",
            runbook: true,
        },
        Declared {
            uid: UNGATED,
            group_by: &["repo"],
            repeat: "8760h",
            runbook: true,
        },
    ],
    emitters: || {
        vec![
            testkit::manifest_dir().join("../source-disk/src"),
            testkit::manifest_dir().join("../landing-pass/src"),
            testkit::manifest_dir().join("../spira-lc/src"),
        ]
    },
    drill: Some(landing_flow),
};

const STALLED: &str = "spira-landing-stalled";
const UNGATED: &str = "spira-submitted-ungated";
const STALLED_RUNBOOK: &str = "sop-throughput-stall-red-tip-refuses-cut";
const UNGATED_RUNBOOK: &str = "sop-landing-pass-bead-read-blinded";

fn landing_flow(d: &Drill) {
    let repo = [("repo", "spira")];
    let waiting = |set: &Set, n: f64| set.sample(60, "spira_landing_waiting", n, &repo);

    let set = d.set();
    waiting(&set, 2.0);
    set.fires(STALLED, &repo, STALLED_RUNBOOK);
    let set = d.set();
    waiting(&set, 2.0);
    set.sample(700, "spira_landing_last_at", 1.0, &repo);
    set.fires(STALLED, &repo, STALLED_RUNBOOK);
    let set = d.set();
    waiting(&set, 2.0);
    set.sample(300, "spira_landing_last_at", 1.0, &repo);
    set.quiet(STALLED, "a landing five minutes back");
    let set = d.set();
    waiting(&set, 0.0);
    set.quiet(STALLED, "nothing waits");
    d.set().fires(
        STALLED,
        &[
            ("spira_escalate_after", "1h"),
            ("spira_liveness", "true"),
            ("spira_page", "true"),
            ("spira_rule", STALLED),
        ],
        STALLED_RUNBOOK,
    );

    // The series holds a time: `time() - value` is the age, so a value is set from the evaluation.
    let age = |set: &Set, secs: u64| {
        set.sample(60, "spira_landing_ungated_since", (set.at - secs) as f64, &repo)
    };
    let set = d.set();
    age(&set, 2701);
    set.fires(UNGATED, &repo, UNGATED_RUNBOOK);
    let set = d.set();
    age(&set, 2699);
    set.quiet(UNGATED, "under the bound");
    d.set().quiet(UNGATED, "no data is not an ungated item");
}
