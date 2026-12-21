use crate::alert_drill::*;

pub(crate) const CASE: RuleCase = RuleCase {
    rules: &[
        Declared {
            uid: STALLED,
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
        Declared {
            uid: UNOPENED,
            group_by: &["repo", "item"],
            repeat: "8760h",
            runbook: true,
        },
        Declared {
            uid: UNGATED,
            group_by: &["repo"],
            repeat: "8760h",
            runbook: true,
        },
    ],
    emitters: || {
        vec![
            testkit::manifest_dir().join("../source-disk/src"),
            testkit::manifest_dir().join("../landing-pass/src"),
            testkit::manifest_dir().join("../spira-lc/src"),
        ]
    },
    drill: Some(landing_flow),
};

const STALLED: &str = "spira-landing-stalled";
const MISSING: &str = "spira-landing-stalled-no-series";
const UNGATED: &str = "spira-submitted-ungated";
const UNOPENED: &str = "spira-pr-unopened";
const STALLED_RUNBOOK: &str = "sop-throughput-stall-red-tip-refuses-cut";
const UNGATED_RUNBOOK: &str = "sop-landing-pass-bead-read-blinded";

fn landing_flow(d: &Drill) {
    let repo = [("repo", "spira")];
    // `spira_landing_waiting_since` holds a time, so a wait's age is set from the evaluation.
    let waited = |set: &Set, n: f64, secs: u64| {
        set.sample(60, "spira_landing_waiting", n, &repo);
        set.sample(60, "spira_landing_waiting_since", (set.at - secs) as f64, &repo);
    };
    let waiting = |set: &Set, n: f64| waited(set, n, 7300);

    let set = d.set();
    waiting(&set, 2.0);
    set.fires(STALLED, &repo, STALLED_RUNBOOK);
    let set = d.set();
    waiting(&set, 2.0);
    set.sample(700, "spira_landing_last_at", 1.0, &repo);
    set.fires(STALLED, &repo, STALLED_RUNBOOK);
    let set = d.set();
    waiting(&set, 2.0);
    set.sample(300, "spira_landing_last_at", 1.0, &repo);
    set.quiet(STALLED, "a landing five minutes back");
    let long = format!("{STALLED}@{LONG_STALL}");
    let set = d.set();
    waiting(&set, 2.0);
    set.sample(1500, "spira_landing_last_at", 1.0, &repo);
    set.quiet(&long, "a landing 1500s back is inside the 7200s stall time");
    let set = d.set();
    waited(&set, 2.0, 1500);
    set.sample(7300, "spira_landing_last_at", 1.0, &repo);
    set.quiet(&long, "an idle repository that has just received work");
    let set = d.set();
    waiting(&set, 2.0);
    set.sample(7300, "spira_landing_last_at", 1.0, &repo);
    set.fires(&long, &repo, STALLED_RUNBOOK);
    let set = d.set();
    waiting(&set, 0.0);
    set.quiet(STALLED, "nothing waits");
    let set = d.set();
    waiting(&set, 2.0);
    let land = [("repo", "spira"), ("lane", "land")];
    set.sample(60, "spira_lane_stopped", 1.0, &land);
    set.quiet(STALLED, "the land lane is stopped on purpose");
    let set = d.set();
    waiting(&set, 2.0);
    set.sample(60, "spira_lane_resumed_at", (set.at - 600) as f64, &repo);
    set.quiet(STALLED, "the wait counts from the stop's lift");
    d.set().loaded(0).quiet(STALLED, "no series is the other rule's page, at the first evaluation after loading");

    // The producer's start-up and first pass, rounded up to a whole evaluation.
    let bound = EVERY;
    let missing = [
        ("spira_escalate_after", "1h"),
        ("spira_liveness", "true"),
        ("spira_page", "true"),
        ("spira_rule", MISSING),
    ];
    let set = d.set();
    waiting(&set, 2.0);
    set.quiet(MISSING, "the series answers");
    for loaded in [0, EVERY / 2, bound - 1] {
        d.set().loaded(loaded).quiet(
            MISSING,
            "a series never pushed within the bound since loading",
        );
    }
    d.set().loaded(bound).fires(MISSING, &missing, STALLED_RUNBOOK);
    d.set().fires(MISSING, &missing, STALLED_RUNBOOK);

    let restart = |back: u64| {
        let set = d.set();
        set.sample(back, "spira_landing_waiting", 2.0, &repo);
        set
    };
    let set = restart(400);
    set.quiet(MISSING, "a restart's absence is shorter than the bound");
    set.quiet(STALLED, "no series is not a stall");
    restart(700).fires(MISSING, &missing, STALLED_RUNBOOK);

    let page = d.set().missing_page(MISSING);
    assert!(
        page.contains("spira_landing_waiting") && page.contains("sentinel") && page.contains("missing"),
        "{page}"
    );
    for bad in ["[no value]", "%!", "release ", "run "] {
        assert!(!page.contains(bad), "{bad}: {page}");
    }

    // An item with an open pull request is told no time, or 0 once it had been told one.
    let item = [("repo", "spira"), ("item", "sp-a")];
    let certified = |since: fn(u64) -> u64| {
        let set = d.set();
        set.sample(60, "spira_pr_unopened_since", since(set.at) as f64, &item);
        set.sample(60, "spira_pr_unopened_bound_seconds", 1000.0, &[]);
        set
    };
    certified(|at| at - 1001).fires(UNOPENED, &item, "sop-alarm-pr-unopened");
    certified(|at| at - 999).quiet(UNOPENED, "inside the window");
    certified(|_| 0).quiet(UNOPENED, "its pull request is open");
    d.set().quiet(UNOPENED, "nothing is waiting without one");

    // The series holds a time: `time() - value` is the age, so a value is set from the evaluation.
    let age = |set: &Set, secs: u64| {
        set.sample(60, "spira_landing_ungated_since", (set.at - secs) as f64, &repo)
    };
    let set = d.set();
    age(&set, 2701);
    set.fires(UNGATED, &repo, UNGATED_RUNBOOK);
    let set = d.set();
    age(&set, 2699);
    set.quiet(UNGATED, "under the bound");
    let set = d.set();
    set.sample(60, "spira_landing_ungated_since", 0.0, &repo);
    set.quiet(UNGATED, "the last pass found nothing ungated, however long ago it ran");
    d.set().quiet(UNGATED, "no data is not an ungated item");
}
