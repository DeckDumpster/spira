use crate::alert_drill::*;

pub(crate) const CASE: RuleCase = RuleCase {
    rules: &[
        Declared {
            uid: "spira-ci-provision-failed",
            group_by: &["repo", "reason"],
            repeat: "8760h",
            runbook: true,
        },
        Declared {
            uid: "spira-round-vm-clones-not-up",
            group_by: &[],
            repeat: "8760h",
            runbook: true,
        },
    ],
    emitters: || {
        vec![
            testkit::manifest_dir().join("../queue/src"),
            testkit::manifest_dir().join("../round-vm/src"),
        ]
    },
    drill: Some(provisioning),
};

fn provisioning(d: &Drill) {
    const CI: &str = "spira-ci-provision-failed";
    const CLONES: &str = "spira-round-vm-clones-not-up";
    let failed = |reason| [("repo", "spira"), ("reason", reason)];
    for (reason, runbook) in [
        ("never-registered", "sop-ci-provision-qga-timeout"),
        ("apt-automation", "sop-template-apt-drift"),
        ("capacity", "sop-ci-provision-host-oversubscribed"),
        ("other", "sop-ci-provision-host-oversubscribed"),
    ] {
        let set = d.set();
        set.count(1, "spira_ci_provision_failed", &failed(reason));
        set.fires(CI, &failed(reason), runbook);
    }
    let set = d.set();
    set.sample(3660, "spira_ci_provision_failed", 1.0, &failed("other"));
    set.quiet(CI, "a failure older than an hour");

    let clone = |set: &Set, times, outcome| {
        set.count(times, "spira_round_vm_clones", &[("outcome", outcome)])
    };
    let set = d.set();
    clone(&set, 2, "no-network");
    set.fires(CLONES, &[], "sop-round-vm-dhcp-exhausted");
    let set = d.set();
    clone(&set, 2, "no-network");
    clone(&set, 1, "up");
    set.quiet(CLONES, "one clone came up");
    let set = d.set();
    clone(&set, 2, "failed");
    set.quiet(CLONES, "clones that failed for another cause");
}
