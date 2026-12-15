use crate::alert_drill::*;

pub(crate) const CASE: RuleCase = RuleCase {
    rules: &[
        Declared {
            uid: UNCLAIMABLE,
            group_by: &["reason", "rune"],
            repeat: "8760h",
            runbook: true,
        },
        Declared {
            uid: IDLE,
            group_by: &["rune"],
            repeat: "8760h",
            runbook: true,
        },
    ],
    emitters: || {
        vec![
            testkit::manifest_dir().join("../source-tower/src"),
            testkit::manifest_dir().join("../spira-claim/src"),
        ]
    },
    drill: Some(claims),
};

const UNCLAIMABLE: &str = "spira-ready-unclaimable";
const IDLE: &str = "spira-idle-while-ready";

fn claims(d: &Drill) {
    // A level: one sample in each of the `evaluations` newest evaluation intervals.
    let level = |evaluations: u64, name: &str, value: f64, labels: &[(&str, &str)]| {
        let set = d.set();
        for n in 0..evaluations {
            set.sample(n * EVERY + 10, name, value, labels);
        }
        set
    };
    // Thirty minutes held is seven evaluations.
    for (reason, rune, runbook) in [
        ("scope-label", "-", "sop-unclaimable-missing-scope-label"),
        ("rune-preference", "qa", "sop-unclaimable-partition-label"),
    ] {
        let labels = [("reason", reason), ("rune", rune)];
        level(7, "spira_claim_unclaimable", 1.0, &labels).fires(UNCLAIMABLE, &labels, runbook);
        level(6, "spira_claim_unclaimable", 1.0, &labels)
            .quiet(UNCLAIMABLE, "one evaluation short of the for");
        level(7, "spira_claim_unclaimable", 0.0, &labels).quiet(UNCLAIMABLE, "nothing counted");
    }

    let labels = [("rune", "builder")];
    level(7, "spira_rune_idle_ready", 2.0, &labels).fires(
        IDLE,
        &labels,
        "sop-idle-while-ready-unclaimable-count",
    );
    level(6, "spira_rune_idle_ready", 2.0, &labels).quiet(IDLE, "one evaluation short of the for");
    level(7, "spira_rune_idle_ready", 0.0, &labels).quiet(IDLE, "not idle");
}
