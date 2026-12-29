use crate::alert_drill::*;

pub(crate) const CASE: RuleCase = RuleCase {
    rules: &[
        Declared {
            uid: STALLED,
            group_by: &["repo", "edge", "item"],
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
    emitters: || {
        vec![
            testkit::manifest_dir().join("../spira-lc/src"),
            testkit::manifest_dir().join("../source-disk/src"),
        ]
    },
    drill: Some(lifecycle_wait),
};

const STALLED: &str = "spira-lifecycle-edge-stalled";
const MISSING: &str = "spira-lifecycle-edge-stalled-no-series";
const RUNBOOK: &str = "sop-alarm-lifecycle-edge-stalled";

fn lifecycle_wait(d: &Drill) {
    let labels = |edge: &'static str| [("repo", "spira"), ("edge", edge), ("item", "sp-a")];
    // Both evaluations of the five-minute hold, each with the sample the store told then.
    let waiting = |edge: &'static str, age: u64| {
        let set = d.set();
        for back in [30, EVERY + 30] {
            let since = (set.at - age) as f64;
            set.sample(back, "spira_lifecycle_wait_since", since, &labels(edge));
        }
        set
    };
    let told = |set: &Set, series: &str, v: f64, more: &[(&str, &str)]| {
        let mut l = vec![("repo", "spira")];
        l.extend_from_slice(more);
        for back in [30, EVERY + 30] {
            set.sample(back, series, v, &l);
        }
    };
    // Each edge against its own bound, as the drill renders the keys.
    for (edge, bound) in [
        ("SUBMITTED→CERTIFIED", 2000),
        ("CERTIFIED→IN_DELIVERY", 2000),
        ("SUBMITTED→LANDED", 700),
    ] {
        waiting(edge, bound + EVERY + 40).fires(STALLED, &labels(edge), RUNBOOK);
        waiting(edge, bound - 10).quiet(STALLED, "inside the bound");
    }

    let edge = "SUBMITTED→CERTIFIED";
    let old = 5000;
    for (lane, excused) in [("land", true), ("rounds", true), ("claims", false)] {
        let set = waiting(edge, old);
        told(&set, "spira_lane_stopped", 1.0, &[("lane", lane)]);
        match excused {
            true => set.quiet(STALLED, "a deliberate stop"),
            false => set.fires(STALLED, &labels(edge), RUNBOOK),
        }
    }
    // The drill renders two rounds as a full set.
    let delivery = "CERTIFIED→IN_DELIVERY";
    for (edge, open, excused) in [
        (delivery, 2.0, true),
        (delivery, 1.0, false),
        (delivery, 0.0, false),
        ("SUBMITTED→CERTIFIED", 2.0, false),
    ] {
        let set = waiting(edge, old);
        told(&set, "spira_lifecycle_rounds_open", open, &[]);
        match excused {
            true => set.quiet(STALLED, "a full set of open rounds"),
            false => set.fires(STALLED, &labels(edge), RUNBOOK),
        }
    }
    let ask = "ASK→ANSWERED";
    let week = 7 * 24 * 3600;
    waiting(ask, week).quiet(STALLED, "only the operator can answer their open question");
    let set = waiting(ask, week);
    for back in [30, EVERY + 30] {
        let since = (set.at - old) as f64;
        set.sample(back, "spira_lifecycle_wait_since", since, &labels(edge));
    }
    set.fires(STALLED, &labels(edge), RUNBOOK);

    let set = waiting(edge, old);
    told(&set, "spira_lane_resumed_at", (set.at - 600) as f64, &[]);
    set.quiet(STALLED, "the wait counts from the stop's lift");
    let set = waiting(edge, old);
    told(&set, "spira_lane_resumed_at", 0.0, &[]);
    set.fires(STALLED, &labels(edge), RUNBOOK);

    for (live, excused) in [(1.0, true), (0.0, false)] {
        let set = waiting(edge, old);
        let item = [("item", "sp-a"), ("prerequisite", "sp-b")];
        told(&set, "spira_lifecycle_prerequisite_live", live, &item);
        match excused {
            true => set.quiet(STALLED, "its prerequisite is being worked"),
            false => set.fires(STALLED, &labels(edge), RUNBOOK),
        }
    }
    // The gate gave way: held is the times the store tells while a round holds the host, then 0.
    // The drill renders three as the most that excuses.
    let gave = [("repo", "spira"), ("edge", edge), ("item", "sp-a"), ("round", "b-1")];
    for (held, excused) in [(1.0, true), (3.0, true), (4.0, false), (0.0, false)] {
        let set = d.set();
        for back in [30, EVERY + 30] {
            let since = (set.at - old) as f64;
            set.sample(back, "spira_lifecycle_wait_since", since, &gave);
        }
        told(&set, "spira_lifecycle_gave_way", held, &[("item", "sp-a")]);
        match excused {
            true => set.quiet(STALLED, "its gate gave way and the round holds the host"),
            false => set.fires(STALLED, &gave, RUNBOOK),
        }
    }

    let set = waiting(edge, old);
    set.sample(10, "spira_lifecycle_wait_since", 0.0, &labels(edge));
    set.quiet(STALLED, "the store told the wait over");

    let missing = [
        ("spira_escalate_after", "1h"),
        ("spira_liveness", "true"),
        ("spira_page", "true"),
        ("spira_rule", MISSING),
    ];
    let set = d.set();
    set.sample(60, "spira_lifecycle_waits", 0.0, &[("repo", "spira")]);
    set.quiet(MISSING, "the series answers");
    d.set().loaded(0).quiet(MISSING, "the first evaluation after loading");
    d.set().fires(MISSING, &missing, "sop-alarm-lifecycle-wait-series-missing");
}
