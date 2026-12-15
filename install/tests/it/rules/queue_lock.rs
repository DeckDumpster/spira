use crate::alert_drill::*;

pub(crate) const CASE: RuleCase = RuleCase {
    rules: &[Declared {
        uid: "spira-queue-lock-held-long",
        group_by: &["repo", "verb"],
        repeat: "8760h",
        runbook: true,
    }],
    emitters: || vec![testkit::manifest_dir().join("../queue/src")],
    drill: Some(queue_lock),
};

const LOCK_HELD: &str = "spira-queue-lock-held-long";

fn queue_lock(d: &Drill) {
    const SERIES: &str = "spira_queue_lock_taken_at";
    let labels = [("repo", "spira"), ("verb", "land-local")];
    // `(seconds before the evaluation, seconds before it the lock was taken or None for a 0)`
    let pushed = |pushes: &[(u64, Option<u64>)]| {
        let set = d.set();
        for &(back, taken) in pushes {
            let value = taken.map_or(0, |t| set.at - t);
            set.sample(back, SERIES, value as f64, &labels);
        }
        set
    };

    let set = pushed(&[(30, Some(660)), (10, Some(660))]);
    set.fires(LOCK_HELD, &labels, "sop-sp-hsxk8");
    pushed(&[(30, Some(540)), (10, Some(540))]).quiet(LOCK_HELD, "a hold of nine minutes");
    pushed(&[(30, Some(660)), (10, None)]).quiet(LOCK_HELD, "a lock given back");
    pushed(&[(150, Some(900)), (130, Some(900))]).quiet(LOCK_HELD, "a holder that stopped beating");
}
