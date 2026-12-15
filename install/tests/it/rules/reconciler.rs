use crate::alert_drill::*;

pub(crate) const CASE: RuleCase = RuleCase {
    rules: &[
        Declared {
            uid: LAGGING,
            group_by: &[],
            repeat: "8760h",
            runbook: true,
        },
        Declared {
            uid: MAIN_HEALTH,
            group_by: &["row"],
            repeat: "8760h",
            runbook: true,
        },
        Declared {
            uid: SOURCE_HOST,
            group_by: &["read"],
            repeat: "8760h",
            runbook: true,
        },
    ],
    emitters: || {
        vec![
            testkit::manifest_dir().join("../source-reconciler/src"),
            testkit::manifest_dir().join("../source-host/src"),
        ]
    },
    drill: Some(reconciler),
};

const LAGGING: &str = "spira-activation-lagging";
const MAIN_HEALTH: &str = "spira-main-health-unanswered";
const SOURCE_HOST: &str = "spira-source-host-unanswered";
const AHEAD_SINCE: &str = "spira_main_ahead_of_release_since";
const ROW_ANSWERED: &str = "spira_main_health_answered_at";
const READ_ANSWERED: &str = "spira_source_host_answered_at";

/// The labels a liveness rule fires with when its series is absent.
fn on_no_data(uid: &str) -> [(&str, &str); 4] {
    [
        ("spira_escalate_after", "1h"),
        ("spira_liveness", "true"),
        ("spira_page", "true"),
        ("spira_rule", uid),
    ]
}

fn reconciler(d: &Drill) {
    activation_lagging(d);
    unanswered(d, MAIN_HEALTH, ROW_ANSWERED, "row", "lint", "sop-main-health-lint-unanswered");
    unanswered(
        d,
        SOURCE_HOST,
        READ_ANSWERED,
        "read",
        "images.read",
        "sop-reconciler-source-host-read-unanswered",
    );
}

fn activation_lagging(d: &Drill) {
    const GRACE: u64 = 1800;
    const RUNBOOK: &str = "sop-main-health-activation-rolled-back";
    // main began leading the release `lag` seconds before the evaluation, and the read said so 10 s before it.
    let led = |lag: u64| {
        let set = d.set();
        set.sample(10, AHEAD_SINCE, (set.at - lag) as f64, &[]);
        set
    };
    led(GRACE + 10).fires(LAGGING, &[], RUNBOOK);
    led(GRACE - 10).quiet(LAGGING, "a lag inside the grace");

    let set = d.set();
    set.sample(10, AHEAD_SINCE, 0.0, &[]);
    set.quiet(LAGGING, "the heads are equal");

    d.set().quiet(LAGGING, "no read of the lag is not a lag");

    let set = d.set();
    set.sample(700, AHEAD_SINCE, (set.at - 700 - GRACE - 10) as f64, &[]);
    set.quiet(LAGGING, "a lag no read has said for ten minutes");
}

/// A row or read of `series` fires `uid` past ten minutes without an answer, and on an absent series.
fn unanswered(d: &Drill, uid: &str, series: &str, label: &str, name: &str, runbook: &str) {
    const BOUND: u64 = 600;
    const LOOKBACK: u64 = 900;
    // `name` last answered `age` seconds before the evaluation, and `other` answered a minute before it.
    let silent = |age: u64| {
        let set = d.set();
        set.sample(age, series, (set.at - age) as f64, &[(label, name)]);
        set.sample(60, series, (set.at - 60) as f64, &[(label, "other")]);
        set
    };
    silent(BOUND + 10).fires(uid, &[(label, name)], runbook);
    silent(BOUND - 10).quiet(uid, "an answer inside the bound");

    let set = d.set();
    set.fires(uid, &on_no_data(uid), runbook);

    let set = d.set();
    set.sample(LOOKBACK + 60, series, (set.at - LOOKBACK - 60) as f64, &[(label, name)]);
    set.fires(uid, &on_no_data(uid), runbook);
}
