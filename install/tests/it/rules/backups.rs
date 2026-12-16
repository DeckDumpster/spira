use std::time::{Duration, UNIX_EPOCH};

use spira_otel::metrics::{MetricsSink, Series};

use crate::alert_drill::*;

pub(crate) const CASE: RuleCase = RuleCase {
    rules: &[
        Declared {
            uid: STALE,
            group_by: &["store"],
            repeat: "8760h",
            runbook: true,
        },
        Declared {
            uid: DRILL_STALE,
            group_by: &["store"],
            repeat: "8760h",
            runbook: true,
        },
        Declared {
            uid: MISSING,
            group_by: &[],
            repeat: "8760h",
            runbook: true,
        },
    ],
    emitters: || vec![testkit::manifest_dir().join("../spira-lc/src")],
    drill: Some(backups),
};

const STALE: &str = "spira-backup-stale";
const DRILL_STALE: &str = "spira-restore-drill-stale";
const MISSING: &str = "spira-backup-stale-no-series";
const RUNBOOK: &str = "sop-alarm-backup-stale";
const DRILL_RUNBOOK: &str = "sop-alarm-restore-drill-stale";
const OK_AT: &str = "spira_backup_ok_at";
const DRILL_AT: &str = "spira_restore_drill_ok_at";
const DRILL_BOUND: u64 = 691200;

/// One run's push `back` seconds before the evaluation: every sample shares its timestamp.
fn push(set: &Set, back: u64, samples: &[(&str, u64, Option<&str>)]) {
    let at = UNIX_EPOCH + Duration::from_secs(set.at - back);
    let series: Vec<Series> = samples
        .iter()
        .map(|(name, value, store)| Series {
            name: (*name).into(),
            value: *value as f64,
            labels: store
                .map(|s| ("store".to_string(), s.to_string()))
                .into_iter()
                .collect(),
            at,
        })
        .collect();
    MetricsSink::new(Some(&set.drill.addr), "drill", Duration::from_secs(5))
        .try_push_series(&series)
        .unwrap();
}

/// A run `back` seconds before the evaluation telling that `store` was last good `age` seconds
/// before the evaluation, or never (`None`), with the backup rule's bound.
fn told(set: &Set, back: u64, series: &str, age: Option<u64>, store: &str, bound: u64) {
    let value = age.map_or(0, |a| set.at - a);
    let mut samples = vec![(series, value, Some(store))];
    if series == OK_AT {
        samples.push(("spira_backup_max_age_seconds", bound, None));
    }
    push(set, back, &samples);
}

fn backups(d: &Drill) {
    let beads = [("store", "beads")];
    for (uid, series, bound, runbook) in [
        (STALE, OK_AT, 50400, RUNBOOK),
        (DRILL_STALE, DRILL_AT, DRILL_BOUND, DRILL_RUNBOOK),
    ] {
        for age in [Some(bound + 1), None] {
            let set = d.set();
            told(&set, 60, series, age, "beads", bound);
            set.fires(uid, &beads, runbook);
            let page = set.summaries(uid).join("\n");
            assert!(page.contains("beads"), "{page}");
            for bad in ["[no value]", "%!", "{{"] {
                assert!(!page.contains(bad), "{bad}: {page}");
            }
        }
        let set = d.set();
        told(&set, 60, series, Some(bound - 1), "beads", bound);
        set.quiet(uid, "one second inside the bound");
        d.set().quiet(uid, "no sample at all");

        // Inside the bound when pushed two days ago, past it now.
        let set = d.set();
        told(&set, 2 * 86400, series, Some(2 * 86400 + bound - 100), "beads", bound);
        set.fires(uid, &beads, runbook);

        let set = d.set();
        told(&set, 600, series, Some(2 * bound), "gone", bound);
        told(&set, 60, series, Some(60), "beads", bound);
        set.quiet(uid, "a store absent from the newest push");
    }

    for (bound, fires) in [(1000, true), (10000, false)] {
        let set = d.set();
        told(&set, 60, OK_AT, Some(5000), "beads", bound);
        if fires {
            set.fires(STALE, &beads, RUNBOOK);
        } else {
            set.quiet(STALE, "the same age under a larger bound");
        }
    }

    let missing = [
        ("spira_escalate_after", "1h"),
        ("spira_liveness", "true"),
        ("spira_page", "true"),
        ("spira_rule", MISSING),
    ];
    d.set().fires(MISSING, &missing, RUNBOOK);
    d.set()
        .loaded(3600 - EVERY)
        .quiet(MISSING, "loaded less than an hour ago");
    for series in [OK_AT, DRILL_AT] {
        let set = d.set();
        told(&set, 60, series, Some(60), "beads", 50400);
        set.fires(MISSING, &missing, RUNBOOK);
    }
    let set = d.set();
    told(&set, 60, OK_AT, Some(60), "beads", 50400);
    told(&set, 60, DRILL_AT, Some(60), "beads", 50400);
    set.quiet(MISSING, "both series answer");

    let page = d.set().missing_page(MISSING);
    assert!(
        page.contains("missing") && page.contains("lc-backup.service"),
        "{page}"
    );
    for bad in ["[no value]", "%!"] {
        assert!(!page.contains(bad), "{bad}: {page}");
    }
}
