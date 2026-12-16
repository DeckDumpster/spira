use crate::alert_drill::*;

pub(crate) const CASE: RuleCase = RuleCase {
    rules: &[
        Declared {
            uid: "spira-root-disk-filling",
            group_by: &["role"],
            repeat: "8760h",
            runbook: true,
        },
        Declared {
            uid: "spira-host-io-pressure",
            group_by: &[],
            repeat: "8760h",
            runbook: true,
        },
        Declared {
            uid: "spira-build-pool-disk-filling",
            group_by: &["branch", "role"],
            repeat: "8760h",
            runbook: true,
        },
    ],
    emitters: || {
        vec![
            testkit::manifest_dir().join("../watchtower/src"),
            testkit::manifest_dir().join("../spira-config/src"),
            testkit::manifest_dir().join("../proc-starts/src"),
        ]
    },
    drill: Some(host),
};

const ROOT: &str = "spira-root-disk-filling";
const IO: &str = "spira-host-io-pressure";
const POOL: &str = "spira-build-pool-disk-filling";
const POOL_BRANCH: &str = "the pool is well over its budget";
const BASE_BRANCH: &str = "a build base is over 90% used while the pool is within budget";

fn host(d: &Drill) {
    // The passes push every two minutes; one sample inside each lookback is all a rule needs.
    let held = |evaluations: u64, f: &dyn Fn(u64)| {
        for n in 0..evaluations {
            f(n * EVERY + 10);
        }
    };

    let fs = |role: &str, free: f64, evaluations| {
        let set = d.set();
        held(evaluations, &|back| {
            set.sample(back, "spira_host_fs_free_bytes", free, &[("role", role)]);
            set.sample(back, "spira_host_fs_size_bytes", 100.0, &[("role", role)]);
        });
        set
    };
    fs("root", 9.0, 3).fires(
        ROOT,
        &[("role", "root")],
        "sop-disk-full-container-image-accumulation",
    );
    fs("root", 11.0, 3).quiet(ROOT, "a root 89% used");
    fs("root", 9.0, 2).quiet(
        ROOT,
        "a root over 90% used for one evaluation short of ten minutes",
    );
    fs("scratch", 1.0, 3).quiet(ROOT, "a scratch disk filling is not the root");

    let io = |value: f64, evaluations| {
        let set = d.set();
        held(evaluations, &|back| {
            set.sample(back, "spira_host_io_full_avg60", value, &[]);
        });
        set
    };
    io(10.0, 2).fires(IO, &[], "sop-pressure-psi-io-recurring");
    io(9.9, 2).quiet(IO, "an avg60 just under 10");
    io(20.0, 1).quiet(IO, "an avg60 over 10 for one evaluation");
    d.set().quiet(IO, "no io reading");

    // Pressure at 20 throughout; `running` is each evaluation's work sample for one kind, if any.
    let working = |kind: &str, running: [Option<f64>; 3]| {
        let set = d.set();
        held(3, &|back| {
            set.sample(back, "spira_host_io_full_avg60", 20.0, &[]);
            if let Some(n) = running[(2 - back / EVERY) as usize] {
                set.sample(back, "spira_work_running", n, &[("kind", kind)]);
            }
        });
        set
    };
    for kind in ["build", "test", "gate", "round"] {
        working(kind, [Some(1.0); 3]).quiet(IO, "pressure beside running work");
    }
    let io_fires = |running: [Option<f64>; 3]| {
        working("build", running).fires(IO, &[], "sop-pressure-psi-io-recurring");
    };
    io_fires([None, None, None]);
    io_fires([None, Some(0.0), Some(0.0)]);
    io_fires([Some(1.0), Some(0.0), Some(0.0)]);
    // A reporter that dies stops counting as running once its last sample leaves the lookback.
    io_fires([Some(1.0), None, None]);
    d.set().quiet(ROOT, "no root reading");
    d.set().quiet(POOL, "no pool or base reading");

    let pool = |pool: f64, budget: f64, base_free: Option<(&str, f64)>, evaluations| {
        let set = d.set();
        held(evaluations, &|back| {
            set.sample(back, "build_dir_pool_bytes", pool, &[]);
            set.sample(back, "build_dir_budget_bytes", budget, &[]);
            if let Some((role, free)) = base_free {
                set.sample(back, "spira_host_fs_free_bytes", free, &[("role", role)]);
                set.sample(back, "spira_host_fs_size_bytes", 100.0, &[("role", role)]);
            }
        });
        set
    };
    let runbook = "sop-build-pool-disk-filling";
    let set = pool(130.0, 100.0, None, 3);
    set.fires(POOL, &[("branch", POOL_BRANCH)], runbook);
    assert_eq!(
        set.summaries(POOL),
        [format!("The build pool is filling: {POOL_BRANCH}")]
    );
    pool(120.0, 100.0, None, 3).quiet(POOL, "a pool at exactly 1.2 times its budget");
    pool(130.0, 100.0, None, 2).quiet(POOL, "a pool over its bound for one evaluation short");

    let set = pool(50.0, 100.0, Some(("ssd-b", 9.0)), 3);
    set.fires(POOL, &[("branch", BASE_BRANCH), ("role", "ssd-b")], runbook);
    assert_eq!(
        set.summaries(POOL),
        [format!("The build pool is filling: {BASE_BRANCH}")]
    );
    let set = d.set();
    held(3, &|back| {
        set.sample(back, "spira_host_fs_free_bytes", 9.0, &[("role", "ssd-b")]);
        set.sample(
            back,
            "spira_host_fs_size_bytes",
            100.0,
            &[("role", "ssd-b")],
        );
    });
    set.fires(POOL, &[("branch", BASE_BRANCH), ("role", "ssd-b")], runbook);
    pool(50.0, 100.0, Some(("ssd-b", 11.0)), 3).quiet(POOL, "a base 89% used");
    pool(110.0, 100.0, Some(("ssd-b", 9.0)), 3)
        .quiet(POOL, "a base filling while the pool is over its budget");
    pool(50.0, 100.0, Some(("root", 9.0)), 3)
        .quiet(POOL, "the root filesystem is not a build base");
}
