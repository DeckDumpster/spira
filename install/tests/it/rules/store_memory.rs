use crate::alert_drill::*;

pub(crate) const CASE: RuleCase = RuleCase {
    rules: &[
        Declared {
            uid: "spira-store-memory-near-limit",
            group_by: &["why"],
            repeat: "8760h",
            runbook: true,
        },
        Declared {
            uid: "spira-store-killed-for-memory",
            group_by: &[],
            repeat: "8760h",
            runbook: true,
        },
    ],
    emitters: || {
        vec![
            testkit::manifest_dir().join("../worker-host/src"),
            testkit::manifest_dir().join("../store-persist/src"),
        ]
    },
    drill: Some(store_memory),
};

const NEAR: &str = "spira-store-memory-near-limit";
const KILLED: &str = "spira-store-killed-for-memory";
const OWN: &str = "its own memory is near its target";
const HARD: &str = "its own memory and files in RAM are near the hard stop";
const NEAR_RUNBOOK: &str = "sop-store-memory-near-limit";
const KILL_RUNBOOK: &str = "sop-store-killed-for-memory";

fn store_memory(d: &Drill) {
    let held = |own: f64, ram: f64, evaluations: u64| {
        let set = d.set();
        for n in 0..evaluations {
            let back = n * EVERY + 10;
            for (part, v) in [("own", own), ("ram_files", ram), ("file_cache", 90.0)] {
                set.sample(back, "spira_store_memory_bytes", v, &[("part", part)]);
            }
            for (limit, v) in [("target", 100.0), ("hard", 130.0)] {
                set.sample(back, "spira_store_memory_limit_bytes", v, &[("limit", limit)]);
            }
        }
        set
    };
    held(91.0, 0.0, 3).fires(NEAR, &[("why", OWN)], NEAR_RUNBOOK);
    held(90.0, 0.0, 3).quiet(NEAR, "own memory at exactly nine tenths of the target");
    held(91.0, 0.0, 2).quiet(NEAR, "near the target for one evaluation short of ten minutes");
    held(60.0, 58.0, 3).fires(NEAR, &[("why", HARD)], NEAR_RUNBOOK);
    held(60.0, 56.0, 3).quiet(NEAR, "file cache does not count toward the hard stop");
    d.set().quiet(NEAR, "no store reading");

    let set = d.set();
    set.sample(10, "spira_store_oom_kill", 1.0, &[]);
    set.fires(KILLED, &[], KILL_RUNBOOK);
    d.set().quiet(KILLED, "no kill reported");
}
