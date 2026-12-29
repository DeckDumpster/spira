use crate::alert_drill::*;

pub(crate) const CASE: RuleCase = RuleCase {
    rules: &[Declared {
        uid: UID,
        group_by: &["repo"],
        repeat: "8760h",
        runbook: true,
    }],
    emitters: || vec![testkit::manifest_dir().join("../source-disk/src")],
    drill: Some(round_land_waiting),
};

const UID: &str = "spira-round-land-waiting";

fn round_land_waiting(d: &Drill) {
    const RUNBOOK: &str = "sop-round-land-waiting";
    let waiting = [
        ("repo", "spira"),
        ("batch", "spira-1"),
        ("cause", "spira.reaplog is empty"),
    ];
    let pushed = |back: u64, waited: u64| {
        let set = d.set();
        set.sample(
            back,
            "spira_round_land_waiting_since",
            (set.at - waited) as f64,
            &waiting,
        );
        set
    };
    pushed(30, 301).fires(UID, &waiting, RUNBOOK);
    pushed(30, 299).quiet(UID, "a wait the next attempt may still end");
    pushed(400, 9000).quiet(UID, "the round is no longer pushed: it landed or left");
    d.set().quiet(UID, "no round is waiting");
    let set = d.set();
    let page = set.summary(UID);
    for want in ["{{ $labels.repo }}", "{{ $labels.cause }}", "passed"] {
        assert!(page.contains(want), "{want}: {page}");
    }
}
