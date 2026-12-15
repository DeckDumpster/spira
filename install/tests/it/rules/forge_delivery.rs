use crate::alert_drill::*;

pub(crate) const CASE: RuleCase = RuleCase {
    rules: &[
        Declared {
            uid: "spira-forge-delivery-over-bound",
            group_by: &["task", "kind"],
            repeat: "1h",
            runbook: false,
        },
    ],
    emitters: || {
        vec![
            testkit::manifest_dir().join("../runtime-host/src"),
        ]
    },
    drill: None,
};
