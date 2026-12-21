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
const MAIN_HEALTH_MISSING: &str = "spira-main-health-unanswered-no-series";
const SOURCE_HOST_MISSING: &str = "spira-source-host-unanswered-no-series";
const AHEAD_SINCE: &str = "spira_main_ahead_of_release_since";
const ROW_ANSWERED: &str = "spira_main_health_answered_at";
const READ_ANSWERED: &str = "spira_source_host_answered_at";
const ROW_ASKED: &str = "spira_main_health_asked_since";
const ROW_WAIVED: &str = "spira_main_health_waived_at";
const READ_ASKED: &str = "spira_source_host_asked_since";
const READ_WAIVED: &str = "spira_source_host_waived_at";
const READ_DECLARED: &str = "spira_source_host_declared_at";

/// The start `ago` seconds before the evaluation declaring `read`, as it said so 10 s before it.
fn declared(set: &Set, read: &str, ago: u64) {
    set.sample(10, READ_DECLARED, (set.at - ago) as f64, &[("read", read)]);
}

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
    row_silence(d);
    read_silence(d);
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

/// A main-health row's silence runs only over time it was asked and owed an answer. An ask pushes
/// when the row was first asked, whenever that was; a row owing none, when it was found so.
fn row_silence(d: &Drill) {
    const RUNBOOK: &str = "sop-main-health-lint-unanswered";
    const LINT: &[(&str, &str)] = &[("row", "lint")];
    let answered = |set: &Set, ago: u64| {
        set.sample(ago, ROW_ANSWERED, (set.at - ago) as f64, LINT);
    };
    let asked = |set: &Set, ago: u64, first: u64| {
        set.sample(ago, ROW_ASKED, (set.at - first) as f64, LINT);
    };
    let waived = |set: &Set, ago: u64| {
        set.sample(ago, ROW_WAIVED, (set.at - ago) as f64, LINT);
    };
    let both_quiet = |set: &Set, why: &str| {
        set.quiet(MAIN_HEALTH, why);
        set.quiet(MAIN_HEALTH_MISSING, why);
    };

    let set = d.set();
    answered(&set, 680);
    asked(&set, 300, 300);
    asked(&set, 10, 300);
    both_quiet(&set, "silence from before a restart is not counted");

    let set = d.set();
    asked(&set, 610, 610);
    asked(&set, 10, 610);
    set.fires(MAIN_HEALTH, LINT, RUNBOOK);
    let page = set.aged_page(MAIN_HEALTH);
    assert!(
        page.contains("has given no judged answer for 610s"),
        "{page}"
    );

    let set = d.set();
    asked(&set, 1000, 1000);
    set.fires(MAIN_HEALTH_MISSING, &on_no_data(MAIN_HEALTH_MISSING), RUNBOOK);
    let set = d.set();
    asked(&set, 400, 400);
    set.quiet(MAIN_HEALTH_MISSING, "an ask is a push");

    let set = d.set();
    answered(&set, 680);
    set.sample(10, AHEAD_SINCE, (set.at - 600) as f64, &[]);
    asked(&set, 10, 10);
    waived(&set, 10);
    both_quiet(&set, "lint waits on an activation");

    let set = d.set();
    answered(&set, 680);
    waived(&set, 10);
    both_quiet(&set, "the world is held");
}

#[test_id(tyx5qnz)]
#[test]
#[ignore = "needs nested containers"]
fn each_reconciler_rule_fires_on_its_condition_and_not_otherwise() {
    let provisioned = crate::metrics_stack::provisioned_rules();
    let rules = CASE
        .rules
        .iter()
        .map(|r| (r.uid.to_string(), read_rule(r.uid, &provisioned[r.uid])))
        .collect();
    let (_vm, d) = drill(rules);
    reconciler(&d);
}

/// A source-host read's silence runs only since the running scheduler asked for it.
fn read_silence(d: &Drill) {
    const RUNBOOK: &str = "sop-reconciler-source-host-read-unanswered";
    const UNITS: &[(&str, &str)] = &[("read", "units.read")];
    let answered = |set: &Set, ago: u64| {
        set.sample(ago, READ_ANSWERED, (set.at - ago) as f64, UNITS);
    };
    let asked = |set: &Set, ago: u64, first: u64| {
        set.sample(ago, READ_ASKED, (set.at - first) as f64, UNITS);
    };

    let set = d.set();
    declared(&set, "units.read", 300);
    answered(&set, 680);
    asked(&set, 300, 300);
    asked(&set, 10, 300);
    set.quiet(SOURCE_HOST, "silence from before a restart is not counted");

    let set = d.set();
    declared(&set, "units.read", 320);
    answered(&set, 680);
    set.sample(320, READ_WAIVED, (set.at - 320) as f64, UNITS);
    set.quiet(SOURCE_HOST, "not yet asked since the restart");

    let set = d.set();
    declared(&set, "units.read", 900);
    asked(&set, 610, 610);
    asked(&set, 10, 610);
    set.fires(SOURCE_HOST, UNITS, RUNBOOK);
    let page = set.aged_page(SOURCE_HOST);
    assert!(page.contains("has answered nothing for 610s"), "{page}");

    let set = d.set();
    set.sample(610, READ_DECLARED, (set.at - 900) as f64, &[("read", "gone.read")]);
    declared(&set, "disk.read", 600);
    declared(&set, "units.read", 600);
    set.sample(610, READ_ANSWERED, (set.at - 610) as f64, &[("read", "gone.read")]);
    answered(&set, 10);
    set.quiet(SOURCE_HOST, "a release removed the read");

    // Past the bound and still inside the 15 minutes the answer is remembered for.
    for age in (601..900).step_by(13).chain([899]) {
        let set = d.set();
        declared(&set, "units.read", age);
        asked(&set, age + 300, age + 300);
        answered(&set, age + 300);
        asked(&set, age, age);
        answered(&set, age);
        set.quiet(SOURCE_HOST, "a release removed the read's asker");
    }

    let set = d.set();
    answered(&set, 680);
    set.quiet(SOURCE_HOST, "a read the running program never declared");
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
        if series == READ_ANSWERED {
            declared(&set, name, 900);
            declared(&set, "other", 900);
        }
        set.sample(age, series, (set.at - age) as f64, &[(label, name)]);
        if series == READ_ANSWERED {
            set.sample(10, READ_ASKED, (set.at - age) as f64, &[(label, name)]);
        }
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
