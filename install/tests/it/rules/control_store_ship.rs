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
            uid: SNAPSHOT,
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
    emitters: || vec![testkit::manifest_dir().join("../spira-lc/src")],
    drill: Some(control_store_ship),
};

const UID: &str = "spira-control-store-unshipped";
const MISSING: &str = "spira-control-store-unshipped-no-series";
const SNAPSHOT: &str = "spira-control-store-snapshot-unshipped";
const SERIES: &str = "spira_lc_unshipped_since";
const BOUND: &str = "spira_lc_unshipped_bound_seconds";
const RUNBOOK: &str = "sop-alarm-control-store-unshipped";
const SILENT: &str = "sop-alarm-control-store-ship-silent";

fn control_store_ship(d: &Drill) {
    // The two gauges as one shipper tick pushes them: a wait `age` seconds old under `bound`.
    let waiting = |age: u64, bound: u64| {
        let set = d.set();
        set.sample(10, SERIES, (set.at - age) as f64, &[]);
        set.sample(10, BOUND, bound as f64, &[]);
        set
    };

    waiting(320, 319).fires(UID, &[], RUNBOOK);
    waiting(318, 319).quiet(UID, "inside the bound");
    waiting(320, 60).fires(UID, &[], RUNBOOK);
    waiting(320, 900).quiet(UID, "inside a larger pushed bound");

    let refused = |age: u64, refused: f64| {
        let set = waiting(age, 319);
        set.sample(10, "spira_lc_unshipped_refused_bound_seconds", 100.0, &[]);
        set.sample(10, "spira_lc_upload_refused", refused, &[]);
        set
    };
    refused(101, 1.0).fires(UID, &[], RUNBOOK);
    refused(99, 1.0).quiet(UID, "inside the bound after a refusal");
    refused(101, 0.0).quiet(UID, "nothing refused, so the healthy cycle bounds the wait");

    let staged = |age: u64| {
        let set = d.set();
        let since = "spira_lc_snapshot_staged_since";
        set.sample(10, since, (set.at - age) as f64, &[]);
        set.sample(10, "spira_lc_snapshot_staged_bound_seconds", 1000.0, &[]);
        set
    };
    let runbook = "sop-alarm-control-store-snapshot-unshipped";
    staged(1001).fires(SNAPSHOT, &[], runbook);
    staged(999).quiet(SNAPSHOT, "inside the bound");
    d.set().quiet(SNAPSHOT, "no series is the other rule's page");

    let shipped = d.set();
    shipped.sample(100, SERIES, (shipped.at - 1_000) as f64, &[]);
    shipped.sample(10, SERIES, 0.0, &[]);
    shipped.sample(10, BOUND, 319.0, &[]);
    shipped.quiet(UID, "every revision is off-box");
    d.set().quiet(UID, "no series is the other rule's page");

    let page = waiting(400, 319).aged_page(UID);
    assert!(
        page.contains("control store") && page.contains("400s"),
        "{page}"
    );
    for bad in ["[no value]", "%!", "<nil>"] {
        assert!(!page.contains(bad), "{bad}: {page}");
    }

    let missing = [
        ("spira_escalate_after", "1h"),
        ("spira_liveness", "true"),
        ("spira_page", "true"),
        ("spira_rule", MISSING),
    ];
    let told = |back: u64| {
        let set = d.set();
        set.sample(back, SERIES, 0.0, &[]);
        set
    };
    told(60).quiet(MISSING, "the series answers");
    told(400).quiet(MISSING, "a restart's absence is shorter than the bound");
    told(700).fires(MISSING, &missing, SILENT);
    for loaded in [0, EVERY / 2, EVERY - 1] {
        d.set().loaded(loaded).quiet(
            MISSING,
            "a series never pushed within the bound since loading",
        );
    }
    d.set().loaded(EVERY).fires(MISSING, &missing, SILENT);
    d.set().fires(MISSING, &missing, SILENT);

    let page = d.set().missing_page(MISSING);
    assert!(
        page.contains(SERIES) && page.contains("lc-serve") && page.contains("missing"),
        "{page}"
    );
    for bad in ["[no value]", "%!"] {
        assert!(!page.contains(bad), "{bad}: {page}");
    }
}
