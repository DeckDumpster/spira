use crate::alert_drill::*;

pub(crate) const CASE: RuleCase = RuleCase {
    rules: &[
        Declared {
            uid: "spira-builder-sessions-timing-out",
            group_by: &["bead"],
            repeat: "8760h",
            runbook: true,
        },
        Declared {
            uid: "spira-builder-sessions-not-submitting",
            group_by: &["bead"],
            repeat: "8760h",
            runbook: true,
        },
    ],
    emitters: || vec![testkit::manifest_dir().join("../tsd/src")],
    drill: Some(builder_sessions),
};

fn builder_sessions(d: &Drill) {
    const TIMEOUT: &str = "spira-builder-sessions-timing-out";
    const NO_SUBMIT: &str = "spira-builder-sessions-not-submitting";

    let set = d.set();
    set.session("sp-a", "timeout");
    set.session("sp-a", "timeout");
    set.session("sp-a", "released");
    set.fires(
        TIMEOUT,
        &[("bead", "sp-a")],
        "sop-oversized-task-wall-stall",
    );
    set.quiet(NO_SUBMIT, "a bead that timed out twice is the other rule's");

    let set = d.set();
    set.session("sp-b", "timeout");
    set.session("sp-b", "released");
    set.session("sp-b", "released");
    set.fires(
        NO_SUBMIT,
        &[("bead", "sp-b"), ("rune", "builder")],
        "sop-escalation-staleness-wall-burn",
    );
    set.quiet(TIMEOUT, "one timeout");

    let set = d.set();
    for bead in ["sp-c", "sp-d"] {
        set.session(bead, "timeout");
        set.session(bead, "released");
    }
    set.quiet(TIMEOUT, "one timeout on each of two beads");
    set.quiet(NO_SUBMIT, "two sessions each");

    for done in ["submitted", "closed"] {
        let set = d.set();
        set.session("sp-e", "released");
        set.session("sp-e", "released");
        set.session("sp-e", done);
        set.quiet(NO_SUBMIT, done);
    }

    let five_steward_sessions = |set: &Set| {
        for _ in 0..5 {
            set.session_of("steward", "sp-f", "released");
        }
    };
    for terminal in ["LANDED", "SUPERSEDED", "DROPPED", "DONE"] {
        let set = d.set();
        five_steward_sessions(&set);
        set.moved("bead", "sp-f", terminal, true);
        set.quiet(NO_SUBMIT, terminal);
    }

    let set = d.set();
    five_steward_sessions(&set);
    set.moved("bead", "sp-f", "DROPPED", false);
    set.moved("bead", "sp-f", "REWORK", true);
    set.moved("bead", "sp-other", "DROPPED", true);
    set.moved("batch", "sp-f", "LANDED", true);
    set.fires(
        NO_SUBMIT,
        &[("bead", "sp-f"), ("rune", "steward")],
        "sop-escalation-staleness-wall-burn",
    );
    let summaries = set.summaries(NO_SUBMIT);
    assert!(
        summaries[0].starts_with("sp-f has had ") && summaries[0].contains(" steward sessions "),
        "{summaries:?}"
    );

    let set = d.set();
    for _ in 0..3 {
        set.session("sp-g", "released");
    }
    set.fires(
        NO_SUBMIT,
        &[("bead", "sp-g"), ("rune", "builder")],
        "sop-escalation-staleness-wall-burn",
    );

    let set = d.set();
    set.session_of("skuld", "sp-i", "operator-wait");
    set.session_of("skuld", "sp-i", "decision-blocked");
    set.session_of("skuld", "sp-i", "handed-on");
    set.quiet(NO_SUBMIT, "sessions that ended on an ask or a hand-on");

    let set = d.set();
    for rune in ["builder", "steward"] {
        set.session_of(rune, "sp-h", "released");
        set.session_of(rune, "sp-h", "released");
    }
    set.quiet(NO_SUBMIT, "two sessions of each rune");
}
