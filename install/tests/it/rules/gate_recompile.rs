use crate::alert_drill::*;

pub(crate) const CASE: RuleCase = RuleCase {
    rules: &[
        Declared {
            uid: "spira-gate-unit-test-recompiled",
            group_by: &["repo"],
            repeat: "8760h",
            runbook: false,
        },
    ],
    emitters: || {
        vec![
            testkit::manifest_dir().join("../gate/src"),
        ]
    },
    drill: None,
};
