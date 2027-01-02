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
    // One sample `back` seconds before the judged evaluation; the rule's `for` judges 300s earlier too.
    let sent = |set: &Set, back: u64, repo: &str| set.sample(back, METRIC, 1.0, &[("repo", repo)]);
    let steady = |set: &Set, until_back: u64, repo: &str| {
        for back in (until_back..=3600).step_by(60) {
            sent(set, back, repo);
        }
    };
    let answering = |set: &Set| steady(set, 60, "answers");

    let some = d.set();
    answering(&some);
    steady(&some, 900, "hidden");
    some.fires(UID, &[("metric", METRIC)], RUNBOOK);
    assert!(some.aged_page(UID).starts_with("1 series of "));
    assert!(some.summaries(UID)[0].contains("of spira_landing_waiting are"));

    let all = d.set();
    steady(&all, 900, "only");
    all.fires(UID, &[("metric", METRIC)], RUNBOOK);

    let once = d.set();
    answering(&once);
    sent(&once, 900, "once");
    once.quiet(UID, "a series sent once");

    let sparse = d.set();
    answering(&sparse);
    for back in [900, 1210, 1520, 1830, 2450, 2760, 3070, 3380, 3690] {
        sent(&sparse, back, "sparse");
    }
    sparse.quiet(UID, "a series sent about every five minutes with gaps");

    let stopped = d.set();
    steady(&stopped, 2200, "gone");
    stopped.quiet(UID, "a metric that stopped for good over 30 minutes ago");

    let whole = d.set();
    answering(&whole);
    whole.quiet(UID, "every series answers over 5 minutes");

    // Left out by its own rule, which looks back 15 minutes.
    let slower = d.set();
    for back in (900..=3600).step_by(60) {
        slower.sample(back, "spira_store_unit_stopped", 0.0, &[("unit", "u")]);
    }
    slower.quiet(UID, "a metric not expected every 5 minutes");
}
