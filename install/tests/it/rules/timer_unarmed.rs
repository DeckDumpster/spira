use crate::alert_drill::*;

pub(crate) const CASE: RuleCase = RuleCase {
    rules: &[
        Declared {
            uid: "spira-timer-unarmed",
            group_by: &["unit"],
            repeat: "8760h",
            runbook: true,
        },
    ],
    emitters: || {
        vec![
            testkit::manifest_dir().join("../unit-run/src"),
        ]
    },
    drill: Some(timer_unarmed),
};

fn timer_unarmed(d: &Drill) {
    const UID: &str = "spira-timer-unarmed";
    let unit = [("unit", "spira-watchdog-prod.timer")];
    // `next` pushed once before each of the latest `evaluations`, the newest `ago` evaluations old.
    let pushed = |set: &Set, ago: u64, evaluations: u64, next: f64| {
        for n in ago..ago + evaluations {
            set.sample(n * EVERY + 10, "spira_timer_next_elapse_at", next, &unit);
        }
    };
    // The evaluations at 0, 5, … 60 minutes back.
    const HOUR: u64 = 13;

    let set = d.set();
    pushed(&set, 0, HOUR, 0.0);
    set.fires(UID, &unit, "sop-timer-onactivesec-rearm");

    let set = d.set();
    pushed(&set, 0, HOUR - 1, 0.0);
    set.quiet(UID, "one evaluation short of an hour");

    let set = d.set();
    pushed(&set, 0, HOUR, (set.at + 60) as f64);
    set.quiet(UID, "a real next elapse");

    let set = d.set();
    pushed(&set, 4, HOUR, 0.0);
    set.quiet(UID, "a timer no longer reported");
}
