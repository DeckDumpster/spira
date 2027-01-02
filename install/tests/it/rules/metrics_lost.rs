use crate::alert_drill::*;

pub(crate) const CASE: RuleCase = RuleCase {
    rules: &[Declared {
        uid: UID,
        group_by: &[],
        repeat: "8760h",
        runbook: true,
    }],
    emitters: Vec::new,
    drill: Some(metrics_lost),
};

const UID: &str = "spira-metrics-lost";

fn metrics_lost(d: &Drill) {
    const RUNBOOK: &str = "sop-alarm-metrics-lost";
    const METRIC: &str = "spira_landing_waiting";
    // One series of the metric, last found `back` seconds before the judged evaluation. The rule's
    // `for` judges it 300s earlier too, so each case holds at both.
    let sent = |set: &Set, back: u64, repo: &str| set.sample(back, METRIC, 1.0, &[("repo", repo)]);
    let answering = |set: &Set| {
        sent(set, 60, "answers");
        sent(set, 360, "answers");
    };

    let some = d.set();
    answering(&some);
    sent(&some, 900, "hidden");
    some.fires(UID, &[("metric", METRIC)], RUNBOOK);
    assert!(some.aged_page(UID).starts_with("1 series of "));
    assert!(some.summaries(UID)[0].contains("of spira_landing_waiting are"));

    let stopped = d.set();
    sent(&stopped, 2200, "gone");
    stopped.quiet(UID, "a metric that stopped for good over 30 minutes ago");

    let whole = d.set();
    answering(&whole);
    whole.quiet(UID, "every series answers over 5 minutes");

    // Left out by its own rule, which looks back 15 minutes.
    let slower = d.set();
    slower.sample(900, "spira_store_unit_stopped", 0.0, &[("unit", "u")]);
    slower.quiet(UID, "a metric not expected every 5 minutes");
}
