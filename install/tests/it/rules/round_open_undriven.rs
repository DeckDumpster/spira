use crate::alert_drill::*;

pub(crate) const CASE: RuleCase = RuleCase {
    rules: &[
        Declared {
            uid: FORGE,
            group_by: &["repo", "pr"],
            repeat: "8760h",
            runbook: true,
        },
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
const MISSING: &str = "spira-round-open-undriven-no-series";
const FORGE: &str = "spira-forge-batch-undriven";
const FORGE_SERIES: &str = "spira_forge_batch_undriven_since";
const WAIT_SERIES: &str = "spira_forge_batch_wait_since";
const SERIES: &str = "spira_round_undriven_since";
const RUNBOOK: &str = "sop-round-open-undriven";
const FORGE_RUNBOOK: &str = "sop-forge-batch-undriven";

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

    let forge = [("repo", "spira"), ("pr", "938")];
    let batch = |minutes: u64| {
        let set = d.set();
        set.sample(10, FORGE_SERIES, (set.at - minutes * 60) as f64, &forge);
        set
    };
    batch(21).fires(FORGE, &forge, FORGE_RUNBOOK);
    batch(19).quiet(FORGE, "a forge batch inside the bound");
    batch(21).quiet(UID, "a forge batch is not a local round");
    pushed(21).quiet(FORGE, "a local round is not a forge batch");
    let running = batch(90);
    running.sample(10, WAIT_SERIES, (running.at - 3600) as f64, &[("repo", "spira"), ("wait", "hand_ci_run")]);
    running.quiet(FORGE, "the forge's own run is the driver");
    let other = batch(90);
    other.sample(10, WAIT_SERIES, (other.at - 3600) as f64, &[("repo", "elsewhere"), ("wait", "hand_ci_run")]);
    other.fires(FORGE, &forge, FORGE_RUNBOOK);
    let waiting = batch(90);
    waiting.sample(10, WAIT_SERIES, (waiting.at - 60) as f64, &[("repo", "spira"), ("wait", "auto_merge")]);
    waiting.quiet(FORGE, "a green pull request waiting to merge has its verdict");
    let unstarted = batch(90);
    unstarted.sample(10, WAIT_SERIES, (unstarted.at - 3600) as f64, &[("repo", "spira"), ("wait", "ci_not_started")]);
    unstarted.fires(FORGE, &forge, FORGE_RUNBOOK);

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

    let set = d.set();
    let page = set.summary(FORGE);
    for want in ["FORGE BATCH {{ $labels.repo }}#{{ $labels.pr }} UNDRIVEN", "no CI run in progress", "no verdict"] {
        assert!(page.contains(want), "{want}: {page}");
    }
    assert!(!page.contains("round-recert"), "{page}");
    assert!(d.set().summary(UID).contains("round-recert"));
}
