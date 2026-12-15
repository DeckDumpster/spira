use crate::alert_drill::*;

pub(crate) const CASE: RuleCase = RuleCase {
    rules: &[
        Declared {
            uid: "spira-lifecycle-refusal-repeats",
            group_by: &["event", "refusal", "actor", "from_state", "key"],
            repeat: "8760h",
            runbook: true,
        },
    ],
    emitters: || {
        vec![
            testkit::manifest_dir().join("../tsd/src"),
        ]
    },
    drill: Some(lifecycle_refusals),
};

fn lifecycle_refusals(d: &Drill) {
    const UID: &str = "spira-lifecycle-refusal-repeats";
    let t = |event, refusal, actor, from, key| Transition {
        event,
        refusal,
        actor,
        from,
        key,
    };
    // (driven transition, the label sets' fields beside event and refusal, runbook)
    type Case = (Transition, &'static [&'static str], &'static str);
    let mut cases: Vec<Case> = vec![
        (
            t(
                "ContentOnBase",
                "Terminal",
                "landing-pass",
                "LANDED",
                "sp-a",
            ),
            &["actor", "from_state"],
            "sop-refused-contentonbase-from-landed",
        ),
        (
            t(
                "Supersede",
                "Terminal",
                "supersede-duty",
                "SUPERSEDED",
                "sp-a",
            ),
            &["actor", "from_state"],
            "sop-supersede-duty-terminal-refusal",
        ),
    ];
    for actor in ["queue", "queue.sh", "reconcile"] {
        cases.push((
            t("Delivered", "Terminal", actor, "LANDED", "sp-a"),
            &["from_state"],
            "sop-refused-delivered-from-landed",
        ));
    }
    cases.push((
        t("GatePass", "TipMismatch", "gate", "SUBMITTED", "sp-a"),
        &["from_state", "key"],
        "sop-refused-gatepass-tipmismatch",
    ));
    cases.push((
        t("StackOn", "StackStale", "dwarf-x", "WORKING", "sp-a"),
        &["from_state", "key"],
        "sop-refused-stackon-stackstale",
    ));
    cases.push((
        t(
            "Release",
            "IllegalTransition",
            "reconciler",
            "REWORK",
            "sp-a",
        ),
        &["from_state"],
        "sop-refused-release-from-rework",
    ));
    // The rows that name no from_state, each from two of them.
    for from in ["SUBMITTED", "LANDED"] {
        cases.push((
            t("ContentOnBase", "AwaitingReply", "hel", from, "sp-a"),
            &["actor"],
            "sop-refused-contentonbase-awaiting-reply",
        ));
        cases.push((
            t("Supersede", "AwaitingReply", "supersede-duty", from, "sp-a"),
            &["actor", "key"],
            "sop-supersede-duty-awaiting-reply",
        ));
        cases.push((
            t("Hold", "Terminal", "dwarf-x", from, "sp-a"),
            &["key"],
            "sop-refused-hold-dropped-by-dwarf",
        ));
        cases.push((
            t("Unhold", "Terminal", "reconciler", from, "sp-a"),
            &["actor"],
            "sop-reconciler-unhold-terminal",
        ));
    }
    for (driven, fields, runbook) in &cases {
        let set = d.set();
        set.refused(3, driven);
        let mut expected = vec![("event", driven.event), ("refusal", driven.refusal)];
        expected.extend(fields.iter().map(|&f| {
            let value = match f {
                "actor" => driven.actor,
                "from_state" => driven.from,
                _ => driven.key,
            };
            (f, value)
        }));
        set.fires(UID, &expected, runbook);
    }

    let set = d.set();
    for key in ["sp-a", "sp-b", "sp-c"] {
        set.refused(1, &t("GatePass", "TipMismatch", "gate", "SUBMITTED", key));
    }
    set.quiet(UID, "one refusal on each of three beads");

    let set = d.set();
    let twice = t("Unhold", "Terminal", "reconciler", "LANDED", "sp-a");
    set.refused(2, &twice);
    for _ in 0..3 {
        set.event(&twice, true);
    }
    set.quiet(UID, "two refusals, and applied transitions");

    let outside = [
        t("Close", "Terminal", "probe", "LANDED", "sp-a"),
        t(
            "ContentOnBase",
            "Terminal",
            "landing-pass",
            "CLOSED",
            "sp-a",
        ),
        t("Delivered", "Terminal", "queue", "CLOSED", "sp-a"),
        t("GatePass", "TipMismatch", "gate", "WORKING", "sp-a"),
        t("StackOn", "StackStale", "dwarf-x", "SUBMITTED", "sp-a"),
        t("Supersede", "Terminal", "supersede-duty", "CLOSED", "sp-a"),
        t(
            "Release",
            "IllegalTransition",
            "reconciler",
            "WORKING",
            "sp-a",
        ),
    ];
    for refused in &outside {
        let set = d.set();
        set.refused(3, refused);
        set.quiet(
            UID,
            &format!(
                "{} {} from {}",
                refused.event, refused.refusal, refused.from
            ),
        );
    }
}
