use crate::alert_drill::*;

pub(crate) const CASE: RuleCase = RuleCase {
    rules: &[
        Declared {
            uid: UID,
            group_by: &["repo"],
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
    emitters: || vec![testkit::manifest_dir().join("../source-disk/src")],
    drill: Some(round_open_undriven),
};

const UID: &str = "spira-round-open-undriven";
const MISSING: &str = "spira-round-open-undriven-series-missing";
const SERIES: &str = "spira_round_undriven_since";
const RUNBOOK: &str = "sop-round-open-undriven";

fn round_open_undriven(d: &Drill) {
    let repo = [("repo", "spira")];
    // The gauge as a pass pushes it, `minutes` before the evaluation.
    let pushed = |minutes: u64| {
        let set = d.set();
        set.sample(10, SERIES, (set.at - minutes * 60) as f64, &repo);
        set
    };

    pushed(21).fires(UID, &repo, RUNBOOK);
    pushed(19).quiet(UID, "undriven for nineteen minutes");
    pushed(0).quiet(UID, "the pass's own time");
    pushed(21).quiet(MISSING, "the series answers");
    d.set().loaded(0).quiet(UID, "no series is the other rule's page, at the first evaluation after loading");

    // The producer's start-up and first pass, rounded up to a whole evaluation.
    let bound = EVERY;
    let missing = [
        ("spira_liveness", "true"),
        ("spira_page", "true"),
        ("spira_rule", MISSING),
        ("spira_escalate_after", "1h"),
    ];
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
        set.sample(back, SERIES, (set.at - 60) as f64, &repo);
        set
    };
    let set = restart(400);
    set.quiet(MISSING, "a restart's absence is shorter than the bound");
    set.quiet(UID, "no series is not an undriven round");
    restart(700).fires(MISSING, &missing, RUNBOOK);

    let page = d.set().missing_page(MISSING);
    assert!(page.contains(SERIES) && page.contains("sentinel"), "{page}");
    assert!(page.contains("missing"), "{page}");
    for bad in ["[no value]", "%!", "release ", "round-recert"] {
        assert!(!page.contains(bad), "{bad}: {page}");
    }
}
