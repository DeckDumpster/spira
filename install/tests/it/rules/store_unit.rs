use crate::alert_drill::*;

pub(crate) const CASE: RuleCase = RuleCase {
    rules: &[
        Declared {
            uid: STUCK,
            group_by: &["unit"],
            repeat: "8760h",
            runbook: true,
        },
        Declared {
            uid: STOPPED,
            group_by: &["unit"],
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
    emitters: || vec![testkit::manifest_dir().join("../unit-run/src")],
    drill: Some(store_unit),
};

const STUCK: &str = "spira-bead-store-unit-stuck-starting";
const STOPPED: &str = "spira-bead-store-unit-stopped";
const MISSING: &str = "spira-bead-store-unit-stopped-no-series";
const STUCK_RUNBOOK: &str = "sop-alarm-bead-store-unit-stuck-starting";
const STOPPED_RUNBOOK: &str = "sop-bead-store-unit-stopped";
const MISSING_RUNBOOK: &str = "sop-unit-run-listener-silent";

fn store_unit(d: &Drill) {
    let unit = [("unit", "dolt-beads.service")];
    // `spira_store_unit_down_since` holds a time, so it is set from the evaluation.
    let down = |set: &Set, back: u64, secs: u64, stopped: f64| {
        set.sample(back, "spira_store_unit_down_since", (set.at - secs) as f64, &unit);
        set.sample(back, "spira_store_unit_stopped", stopped, &unit);
    };

    let set = d.set();
    down(&set, 60, 301, 0.0);
    set.fires(STUCK, &unit, STUCK_RUNBOOK);
    set.quiet(STOPPED, "the unit is not stopped");
    let page = set.aged_page(STUCK);
    assert!(page.contains("301 s"), "{page}");

    let set = d.set();
    for back in [260, 160, 60] {
        down(&set, back, 320, 0.0);
    }
    set.fires(STUCK, &unit, STUCK_RUNBOOK);

    for want in ["dolt-beads.log", "SubState"] {
        assert!(page.contains(want), "{want}: {page}");
    }
    for bad in ["kill", "sop-dolt-start-post-stuck-after-lock", " du "] {
        assert!(!page.contains(bad), "{bad}: {page}");
    }

    let set = d.set();
    down(&set, 60, 299, 0.0);
    set.quiet(STUCK, "a stop time under 300s back");
    let set = d.set();
    set.sample(60, "spira_store_unit_down_since", 0.0, &unit);
    set.sample(60, "spira_store_unit_stopped", 0.0, &unit);
    set.quiet(STUCK, "the unit is active");
    let set = d.set();
    down(&set, 60, 3000, 1.0);
    set.quiet(STUCK, "a stopped unit pages as stopped");
    d.set().quiet(STUCK, "no sample");

    let set = d.set();
    down(&set, 60, 3000, 1.0);
    set.fires(STOPPED, &unit, STOPPED_RUNBOOK);
    let pages = set.summaries(STOPPED);
    assert!(pages.iter().all(|p| p.contains("systemctl --user start")), "{pages:?}");
    let set = d.set();
    down(&set, 60, 3000, 0.0);
    set.quiet(STOPPED, "the unit is not stopped");
    d.set().quiet(STOPPED, "no sample");

    let missing = [
        ("spira_escalate_after", "1h"),
        ("spira_liveness", "true"),
        ("spira_page", "true"),
        ("spira_rule", MISSING),
    ];
    let reported = |back: u64| {
        let set = d.set();
        set.sample(back, "spira_store_unit_stopped", 0.0, &unit);
        set
    };
    reported(60).quiet(MISSING, "the listener reports");
    reported(1000).quiet(MISSING, "inside the window at the evaluation before");
    d.set().loaded(EVERY - 1).quiet(MISSING, "loaded under one evaluation ago");
    reported(1260).fires(MISSING, &missing, MISSING_RUNBOOK);
    d.set().fires(MISSING, &missing, MISSING_RUNBOOK);

    let page = d.set().missing_page(MISSING);
    for want in [
        "spira_store_unit_stopped",
        "listener",
        "spira-unit-run-dbus-<SPIRA_INSTANCE>.service",
    ] {
        assert!(page.contains(want), "{want}: {page}");
    }
    for bad in ["spira-unit-run-dbus.service", "[no value]", "%!"] {
        assert!(!page.contains(bad), "{bad}: {page}");
    }
}
