use crate::alert_drill::*;

pub(crate) const CASE: RuleCase = RuleCase {
    rules: &[
        Declared {
            uid: "spira-metrics-store-unreachable",
            group_by: &[],
            repeat: "8760h",
            runbook: true,
        },
    ],
    emitters: || {
        vec![
        ]
    },
    drill: Some(metrics_store),
};

/// The store rule fires only on an evaluation error, so a store that answers leaves it quiet.
fn metrics_store(d: &Drill) {
    d.set()
        .quiet("spira-metrics-store-unreachable", "the store answers");
}
