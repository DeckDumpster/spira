use crate::alert_drill::*;

pub(crate) const CASE: RuleCase = RuleCase {
    rules: &[Declared {
        uid: UID,
        group_by: &[],
        repeat: "8760h",
        runbook: true,
    }],
    emitters: || vec![testkit::manifest_dir().join("../spira-lc/src")],
    drill: Some(lease_lacking),
};

const UID: &str = "spira-lease-lacking";

fn lease_lacking(d: &Drill) {
    const RUNBOOK: &str = "sop-alarm-lease-lacking";
    const UNSET: &str = "the lease is not set up: lease_key_file is empty";
    const TAKEN: &str = "installation other holds the lease";
    // What lc-serve pushes each minute, `back` seconds before the evaluation.
    let push = |set: &Set, back: u64, why: Option<&str>| match why {
        Some(why) => set.sample(back, "spira_lease_lacking", 1.0, &[("why", why)]),
        None => set.sample(back, "spira_lease_lacking", 0.0, &[]),
    };
    for why in [TAKEN, UNSET] {
        let lacking = d.set();
        push(&lacking, 60, Some(why));
        lacking.fires(UID, &[("why", why)], RUNBOOK);
        assert!(lacking.summaries(UID)[0].ends_with(why), "{why}");
    }

    let changed = d.set();
    push(&changed, 120, Some(UNSET));
    push(&changed, 60, Some(TAKEN));
    changed.fires(UID, &[("why", TAKEN)], RUNBOOK);

    let back = d.set();
    push(&back, 120, Some(TAKEN));
    push(&back, 60, None);
    back.quiet(UID, "the lease is held, or the operator's halt stands");

    d.set().quiet(UID, "lease_url is empty: no series");
}
