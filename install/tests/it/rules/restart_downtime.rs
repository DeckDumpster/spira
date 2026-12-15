use crate::alert_drill::*;

pub(crate) const CASE: RuleCase = RuleCase {
    rules: &[
        Declared {
            uid: "spira-restart-downtime-over-bound",
            group_by: &["unit"],
            repeat: "8760h",
            runbook: false,
        },
        Declared {
            uid: "spira-restart-downtime-without-bound",
            group_by: &["unit"],
            repeat: "8760h",
            runbook: false,
        },
    ],
    emitters: || {
        vec![
            testkit::manifest_dir().join("../release/src"),
        ]
    },
    drill: None,
};
