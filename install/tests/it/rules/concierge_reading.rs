use crate::alert_drill::*;

pub(crate) const CASE: RuleCase = RuleCase {
    rules: &[
    ],
    emitters: || {
        vec![
            testkit::manifest_dir().join("../spira-sub/src"),
        ]
    },
    drill: None,
};
