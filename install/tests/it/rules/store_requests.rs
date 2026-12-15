use crate::alert_drill::*;

pub(crate) const CASE: RuleCase = RuleCase {
    rules: &[
        Declared {
            uid: "spira-lc-requests-over-limit",
            group_by: &["verb", "caller"],
            repeat: "8760h",
            runbook: true,
        },
        Declared {
            uid: "spira-lc-requests-mostly-over-limit",
            group_by: &["verb", "caller", "task"],
            repeat: "8760h",
            runbook: true,
        },
    ],
    emitters: || {
        vec![
            testkit::manifest_dir().join("../spira-lc/src"),
        ]
    },
    drill: Some(store_requests),
};

fn store_requests(d: &Drill) {
    const UID: &str = "spira-lc-requests-over-limit";
    const MOSTLY: &str = "spira-lc-requests-mostly-over-limit";
    const VERBS: &str = "sop-slow-query-lc-request-verbs";
    for (verb, caller, runbook) in [
        ("reconciler-row", "dwarf", "pre-work-stall-writes"),
        ("publish-readiness", "gate", "pre-work-stall-writes"),
        (
            "content",
            "spira-runtime",
            "request-cut-content-create-io-copy",
        ),
        ("content", "dwarf", "request-cut-content-note"),
        ("journal", "gate", "request-cut-journal-after-activation"),
        ("dwell", "gate", "request-cut-journal-after-activation"),
        ("mend-watch", "gate", "request-cut-mend-watch"),
        ("plan", "gate", "request-cut-plan-lane"),
        ("publish-section", "gate", "request-cut-publish-section"),
        ("ship-status", "gate", "request-cut-ship-status"),
        ("work", "work", "request-work-broker"),
    ] {
        let set = d.set();
        // Two tasks, neither enough alone: a named row counts across tasks.
        set.requests(5, 3, verb, caller, "t1");
        set.requests(5, 2, verb, caller, "t2");
        set.fires(
            UID,
            &[("verb", verb), ("caller", caller)],
            &format!("sop-slow-query-{runbook}"),
        );
        let set = d.set();
        set.sustained(8, 8, verb, caller, "t1");
        set.quiet(MOSTLY, "a verb and caller with a runbook of its own");
    }
    for (verb, caller) in [("show", "dwarf"), ("content", "gate"), ("work", "gate")] {
        let set = d.set();
        set.sustained(8, 5, verb, caller, "t1");
        set.fires(
            MOSTLY,
            &[("verb", verb), ("caller", caller), ("task", "t1")],
            VERBS,
        );
        set.quiet(UID, "a verb and caller with no runbook of its own");
    }

    let set = d.set();
    // One call a push: 3 of 3 in each 15-minute window.
    set.sustained(1, 1, "show", "dwarf", "t1");
    set.fires(
        MOSTLY,
        &[("verb", "show"), ("caller", "dwarf"), ("task", "t1")],
        VERBS,
    );

    let set = d.set();
    set.requests(8, 7, "reconcile-content", "source-disk", "-");
    set.quiet(UID, "a burst of a verb with no runbook of its own");
    set.quiet(MOSTLY, "cut calls of no task");
    // One case per branch of the rule's query, each of which excludes the no-task labels itself.
    for (verb, caller) in [
        ("reconcile-content", "source-disk"),
        ("content", "gate"),
        ("work", "gate"),
    ] {
        for task in ["-", ""] {
            let set = d.set();
            set.sustained(8, 7, verb, caller, task);
            set.quiet(MOSTLY, "calls of no task, mostly cut for 15 minutes");
        }
    }
    let set = d.set();
    for (back, total, over) in [(60, 3, 3), (360, 3, 2), (660, 2, 2)] {
        set.requests_at(back, total, over, "reconcile-content", "source-disk", "t1");
    }
    set.quiet(UID, "a burst of a verb with no runbook of its own");
    set.quiet(MOSTLY, "mostly cut in one 15-minute window only");
    let set = d.set();
    set.sustained(10, 5, "show", "dwarf", "t1");
    set.quiet(MOSTLY, "exactly half over the limit");

    let set = d.set();
    set.requests(4, 4, "plan", "gate", "t1");
    set.quiet(UID, "four over the limit");
    let set = d.set();
    set.requests(11, 5, "plan", "gate", "t1");
    set.quiet(UID, "under half over the limit");
    let set = d.set();
    for task in ["t1", "t2", "t3", "t4", "t5"] {
        set.requests(1, 1, "show", "dwarf", task);
    }
    set.quiet(UID, "one over-limit request for each of five tasks");
    set.quiet(MOSTLY, "one over-limit request for each of five tasks");
}
