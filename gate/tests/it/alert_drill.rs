//! The shipped alert rules and their drills, read as `gate alert-drill` reads them.

use gate::alert_drill::{read_drill, read_provisioning, DRILLS};
use std::collections::BTreeSet;
use std::path::Path;

fn files(dir: &Path) -> Vec<(String, String)> {
    let mut v: Vec<(String, String)> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| {
            let e = e.unwrap();
            let name = e.file_name().to_string_lossy().into_owned();
            (name, std::fs::read_to_string(e.path()).unwrap())
        })
        .collect();
    v.sort();
    v
}

#[test_id(td6vyi9)]
#[test]
fn every_provisioned_rule_has_a_drill_and_every_drill_a_rule() {
    let tree = testkit::manifest_dir().join("..");
    let mut alerting = files(&tree.join("spira/metrics/grafana/provisioning/alerting"));
    for (name, content) in &mut alerting {
        if name == alert_routes::POLICIES {
            *content = alert_routes::assemble_tree(&tree).unwrap();
        }
    }
    let provisioned = read_provisioning(&alerting).unwrap();
    let rules: BTreeSet<String> = provisioned
        .rules
        .iter()
        .map(|r| format!("{}.toml", r.uid))
        .collect();
    assert!(!rules.is_empty());
    let drills = files(&tree.join(DRILLS));
    for (name, content) in &drills {
        read_drill(content).unwrap_or_else(|e| panic!("{name}: {e}"));
    }
    let drilled: BTreeSet<String> = drills.into_iter().map(|d| d.0).collect();
    assert_eq!(drilled, rules);
}
