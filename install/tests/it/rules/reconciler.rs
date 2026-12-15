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
        Declared {
            uid: MAIN_HEALTH_MISSING,
            group_by: &[],
            repeat: "8760h",
            runbook: true,
        },
        Declared {
            uid: SOURCE_HOST_MISSING,
            group_by: &[],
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
const MAIN_HEALTH_MISSING: &str = "spira-main-health-unanswered-series-missing";
const SOURCE_HOST_MISSING: &str = "spira-source-host-unanswered-series-missing";
const AHEAD_SINCE: &str = "spira_main_ahead_of_release_since";
const ROW_ANSWERED: &str = "spira_main_health_answered_at";
const READ_ANSWERED: &str = "spira_source_host_answered_at";

/// The labels a series-missing rule fires with.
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
    unanswered(
        d,
        (MAIN_HEALTH, MAIN_HEALTH_MISSING, "the reconciler"),
        ROW_ANSWERED,
        "row",
        "lint",
        "sop-main-health-lint-unanswered",
    );
    unanswered(
        d,
        (SOURCE_HOST, SOURCE_HOST_MISSING, "source-host"),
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

/// A row or read of `series` fires `uid` past ten minutes without an answer; `missing` pages once
/// the series has been absent past its bound, as it is after a restart or never pushed.
fn unanswered(
    d: &Drill,
    (uid, missing, producer): (&str, &str, &str),
    series: &str,
    label: &str,
    name: &str,
    runbook: &str,
) {
    const BOUND: u64 = 600;
    // `name` last answered `age` seconds before the evaluation, and `other` answered a minute before it.
    let silent = |age: u64| {
        let set = d.set();
        set.sample(age, series, (set.at - age) as f64, &[(label, name)]);
        set.sample(60, series, (set.at - 60) as f64, &[(label, "other")]);
        set
    };
    silent(BOUND + 10).fires(uid, &[(label, name)], runbook);
    silent(BOUND - 10).quiet(uid, "an answer inside the bound");
    silent(BOUND + 10).quiet(missing, "the series answers");

    d.set().quiet(uid, "no series is the other rule's page");
    for loaded in [0, EVERY / 2, EVERY - 1] {
        d.set().loaded(loaded).quiet(missing, "a series never pushed within the bound since loading");
    }
    d.set().loaded(EVERY).fires(missing, &on_no_data(missing), runbook);
    d.set().fires(missing, &on_no_data(missing), runbook);

    let restart = |back: u64| {
        let set = d.set();
        set.sample(back, series, (set.at - 60) as f64, &[(label, name)]);
        set
    };
    restart(400).quiet(missing, "a restart's absence is shorter than the bound");
    restart(1000).fires(missing, &on_no_data(missing), runbook);

    let page = d.set().missing_page(missing);
    assert!(page.contains(series) && page.contains(producer) && page.contains("missing"), "{page}");
    for bad in ["[no value]", "%!", "release ", "sop-"] {
        assert!(!page.contains(bad), "{bad}: {page}");
    }
}
