//! The amend command's no-holder line over the shipped runes.

#[macro_use]
extern crate spira_test_id;

use bead::claimdesc::{claimants, Notified};

fn line_for(label: &str) -> String {
    let _env = testkit::env(&[
        ("SPIRA_SCOPE_LABEL", None),
        ("SPIRA_PLAN_LABEL", Some("plan")),
        ("SPIRA_CI_LABEL", Some("ci")),
        ("SPIRA_STEWARD_LABEL", Some("steward")),
        ("SPIRA_ISSUE_MATCH_LABEL", Some("issue-match")),
    ]);
    let home = testkit::manifest_dir().join("../spira");
    let found = claimants(&home, "builder issue-match steward", &[label.to_string()]);
    Notified::NoLiveHolder.report("sp-x", &found).unwrap()
}

#[test_id(t9uf9xg)]
#[test]
fn an_unheld_issue_match_item_is_said_to_reach_the_next_issue_match_pass() {
    let line = line_for("issue-match");
    assert!(
        line.ends_with("reaches the next issue-match pass"),
        "{line}"
    );
}

#[test_id(txsocvj)]
#[test]
fn an_unheld_steward_item_is_said_not_to_reach_its_session_and_what_does() {
    let line = line_for("steward");
    assert!(
        line.contains("does not reach the steward session"),
        "{line}"
    );
    assert!(line.contains("work verdict show"), "{line}");
    assert!(
        line.contains("bead.sh amend <that item> --append-body"),
        "{line}"
    );
}
