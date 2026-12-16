use crate::alert_drill::*;

pub(crate) const CASE: RuleCase = RuleCase {
    rules: &[
        Declared {
            uid: UID,
            group_by: &[],
            repeat: "8760h",
            runbook: true,
        },
        Declared {
            uid: MISSING,
            group_by: &[],
            repeat: "8760h",
            runbook: true,
        },
    ],
    emitters: || vec![testkit::manifest_dir().join("../runtime-host/src")],
    drill: Some(scheduler_turn),
};

const UID: &str = "spira-scheduler-not-turning";
const MISSING: &str = "spira-scheduler-not-turning-no-series";
const SERIES: &str = "spira_scheduler_turn_at";
const RUNBOOK: &str = "sop-alarm-scheduler-not-turning";

fn scheduler_turn(d: &Drill) {
    // The gauge as the scheduler pushes it: the turn's time, `age` seconds before the evaluation.
    let turned = |age: u64| {
        let set = d.set();
        set.sample(10, SERIES, (set.at - age) as f64, &[]);
        set
    };

    turned(WATCHDOG_BOUND + 60).fires(UID, &[], RUNBOOK);
    turned(WATCHDOG_BOUND - 60).quiet(UID, "a turn inside the bound");
    turned(0).quiet(UID, "the evaluation's own time");

    // The last sample is inside the rule's window, and its value is older than the bound.
    let set = d.set();
    set.sample(500, SERIES, (set.at - 520) as f64, &[]);
    set.fires(UID, &[], RUNBOOK);
    d.set().quiet(UID, "no series is the other rule's page");
    d.set().loaded(0).quiet(UID, "no series is the other rule's page, at the first evaluation after loading");

    let page = turned(WATCHDOG_BOUND + 61).aged_page(UID);
    assert!(
        page.contains("scheduler") && page.contains(&format!("{}s", WATCHDOG_BOUND + 61)),
        "{page}"
    );
    for bad in ["[no value]", "%!", "<nil>"] {
        assert!(!page.contains(bad), "{bad}: {page}");
    }

    // The producer's start-up and first turn, rounded up to a whole evaluation.
    let bound = EVERY;
    let missing = [
        ("spira_escalate_after", "1h"),
        ("spira_liveness", "true"),
        ("spira_page", "true"),
        ("spira_rule", MISSING),
    ];
    turned(0).quiet(MISSING, "the series answers");
    for loaded in [0, EVERY / 2, bound - 1] {
        d.set().loaded(loaded).quiet(
            MISSING,
            "a series never pushed within the bound since loading",
        );
    }
    d.set().loaded(bound).fires(MISSING, &missing, RUNBOOK);
    d.set().fires(MISSING, &missing, RUNBOOK);

    let restart = |back: u64| {
        let set = d.set();
        set.sample(back, SERIES, (set.at - back) as f64, &[]);
        set
    };
    restart(400).quiet(MISSING, "a restart's absence is shorter than the bound");
    restart(700).fires(MISSING, &missing, RUNBOOK);

    let page = d.set().missing_page(MISSING);
    assert!(
        page.contains(SERIES) && page.contains("scheduler") && page.contains("missing"),
        "{page}"
    );
    for bad in ["[no value]", "%!"] {
        assert!(!page.contains(bad), "{bad}: {page}");
    }
}
