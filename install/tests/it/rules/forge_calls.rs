use crate::alert_drill::*;

pub(crate) const CASE: RuleCase = RuleCase {
    rules: &[
        Declared {
            uid: "spira-forge-calls-without-a-cause",
            group_by: &["task"],
            repeat: "1h",
            runbook: false,
        },
    ],
    emitters: || {
        vec![
            testkit::manifest_dir().join("../forge/src"),
            testkit::manifest_dir().join("../runtime-host/src"),
            testkit::manifest_dir().join("../worker-github/src"),
        ]
    },
    drill: None,
};
