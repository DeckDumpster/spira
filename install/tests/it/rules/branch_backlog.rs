use crate::alert_drill::*;

pub(crate) const CASE: RuleCase = RuleCase {
    rules: &[
        Declared {
            uid: "spira-unsent-branch-old",
            group_by: &["repo"],
            repeat: "8760h",
            runbook: true,
        },
        Declared {
            uid: "spira-closed-branch-stranded",
            group_by: &[],
            repeat: "8760h",
            runbook: true,
        },
        Declared {
            uid: "spira-batched-branch-stranded",
            group_by: &[],
            repeat: "8760h",
            runbook: true,
        },
        Declared {
            uid: "spira-unadopted-refs",
            group_by: &[],
            repeat: "8760h",
            runbook: true,
        },
        Declared {
            uid: "spira-orphan-work",
            group_by: &[],
            repeat: "8760h",
            runbook: true,
        },
        Declared {
            uid: "spira-duplicate-refs",
            group_by: &[],
            repeat: "8760h",
            runbook: true,
        },
    ],
    emitters: || vec![testkit::manifest_dir().join("../cockpit-collect/src")],
    drill: Some(branch_backlog),
};

fn branch_backlog(d: &Drill) {
    const DAY: u64 = 86400;
    for (uid, series, found, none, alerted, runbook) in [
        (
            "spira-unsent-branch-old",
            "spira_unsent_oldest_at",
            ("repo", "alpha"),
            ("repo", "-"),
            &[("repo", "alpha")][..],
            "sop-sp-kogm-sending-age",
        ),
        (
            "spira-closed-branch-stranded",
            "spira_closed_stranded_oldest_at",
            ("state", "stranded"),
            ("state", "none"),
            &[][..],
            "sop-closed-branch-cleanup-missed",
        ),
    ] {
        // Pushed `back` seconds before the evaluation, naming a time `age` seconds before it.
        let push = |set: &Set, back: u64, age: u64, label: (&str, &str)| {
            set.sample(back, series, (set.at - age) as f64, &[label]);
        };
        let set = d.set();
        push(&set, 60, DAY + 1, found);
        set.fires(uid, alerted, runbook);
        let set = d.set();
        push(&set, 60, DAY, found);
        set.quiet(uid, "not past a day");
        let set = d.set();
        push(&set, 2 * DAY, 2 * DAY + 60, found);
        set.fires(uid, alerted, runbook);
        let set = d.set();
        push(&set, 2 * DAY, 2 * DAY, none);
        set.quiet(uid, "an old reading that found nothing");
        let set = d.set();
        push(&set, 2 * DAY, 2 * DAY + 60, found);
        push(&set, 60, 60, none);
        set.quiet(uid, "a later reading found nothing");
        d.set().quiet(uid, "no reading");
    }

    let set = d.set();
    for (back, repo) in [(600, "alpha"), (60, "beta")] {
        set.sample(
            back,
            "spira_unsent_oldest_at",
            (set.at - 2 * DAY) as f64,
            &[("repo", repo)],
        );
    }
    set.fires(
        "spira-unsent-branch-old",
        &[("repo", "beta")],
        "sop-sp-kogm-sending-age",
    );

    for (uid, series, evaluations, runbook) in [
        (
            "spira-batched-branch-stranded",
            "spira_batched_stranded",
            4,
            "sop-batched-stranded-branch",
        ),
        (
            "spira-unadopted-refs",
            "spira_unadopted_refs",
            13,
            "sop-unadopted-ref-held-by-worktree",
        ),
        (
            "spira-orphan-work",
            "spira_orphan_work",
            4,
            "sop-round-branch-orphan-work",
        ),
        (
            "spira-duplicate-refs",
            "spira_duplicate_refs",
            1,
            "sop-dedup-meter-toctou-race",
        ),
    ] {
        let pushed = |value: f64, evaluations: u64| {
            let set = d.set();
            for n in 0..evaluations {
                set.sample(n * EVERY + 10, series, value, &[]);
            }
            set
        };
        pushed(1.0, evaluations).fires(uid, &[], runbook);
        pushed(0.0, evaluations).quiet(uid, "none counted");
        let set = d.set();
        set.sample(2 * 86400, series, 1.0, &[]);
        set.fires(uid, &[], runbook);
        set.sample(60, series, 0.0, &[]);
        set.quiet(uid, "a later reading counted none");
        if evaluations > 1 {
            pushed(1.0, evaluations - 1).quiet(uid, "one evaluation short of the for");
        }
        d.set().quiet(uid, "no reading");
    }
}
