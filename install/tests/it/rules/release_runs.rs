use crate::alert_drill::*;

pub(crate) const CASE: RuleCase = RuleCase {
    rules: &[
        Declared {
            uid: "spira-release-activate-failed",
            group_by: &["error_class"],
            repeat: "8760h",
            runbook: true,
        },
        Declared {
            uid: "spira-release-verify-failed",
            group_by: &["error_class"],
            repeat: "8760h",
            runbook: true,
        },
    ],
    emitters: || {
        vec![
            testkit::manifest_dir().join("../sccache-dav/src"),
            testkit::manifest_dir().join("../spira-otel/src"),
        ]
    },
    drill: Some(release_runs),
};

fn release_runs(d: &Drill) {
    for (uid, operation, other, runbook) in [
        (
            "spira-release-activate-failed",
            "activate",
            "verify",
            "sop-cockpit-prod-activate-invalidargument",
        ),
        (
            "spira-release-verify-failed",
            "verify",
            "activate",
            "sop-deploy-fault-duplicate-watcher-row",
        ),
    ] {
        let run = |operation, outcome| {
            vec![
                ("component", "release"),
                ("operation", operation),
                ("outcome", outcome),
            ]
        };
        let failed = [run(operation, "error"), vec![("error_class", "exit_1")]].concat();
        let set = d.set();
        set.count(1, "spira_component_invocations", &failed);
        set.fires(uid, &[("error_class", "exit_1")], runbook);

        let set = d.set();
        set.count(3, "spira_component_invocations", &run(operation, "ok"));
        set.count(3, "spira_component_invocations", &run(other, "error"));
        set.sample(1200, "spira_component_invocations", 1.0, &failed);
        set.quiet(uid, "ok runs, the other operation and an old failure");
    }
}
