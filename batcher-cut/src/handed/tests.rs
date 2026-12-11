use super::*;
use spira_test_id::test_id;

fn listed() -> String {
    serde_json::json!([
        {"batch_id": "B2", "repo": "r", "state": "CI_RUNNING", "head": "h2", "base": "b",
         "members": [{"batch_id": "B2", "bead_id": "sp-b", "tip": "t2"}],
         "round": {"members": "sp-b:t2", "head": "h2", "worktree": "wt", "red": "unit, e2e",
                   "ejected": "sp-x ", "ejected_by": "batcher ", "opened": "200"}},
        {"batch_id": "B1", "repo": "r", "state": "OPEN", "head": "h1", "base": "b",
         "members": [{"batch_id": "B1", "bead_id": "sp-a", "tip": "t1"}],
         "round": {"members": "sp-a:t1", "head": "h1", "worktree": "wt", "opened": "100"}},
        {"batch_id": "B0", "repo": "r", "state": "LANDED", "round": {"opened": "50"}},
        {"batch_id": "B9", "repo": "other", "state": "OPEN", "round": {"opened": "10"}},
        {"batch_id": "B8", "repo": "r", "state": "OPEN", "round": {"opened": "10", "ended": "no-reader"}},
    ])
    .to_string()
}

fn handed(rows: Option<&str>, rows_for: &[&str]) -> Handed {
    let rows_for: Vec<String> = rows_for.iter().map(|s| s.to_string()).collect();
    Handed::new(Some(&listed()), rows, &rows_for, &BTreeMap::new())
}

#[test_id(tyh99z0)]
#[test]
fn the_open_rounds_of_a_repo_are_its_unended_listed_rounds_oldest_first_as_the_queue_lists_them() {
    let open = handed(None, &[]).open_rounds("r", 1_000).unwrap();
    assert_eq!(
        open.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(),
        ["B1", "B2"]
    );
    let b2 = &open[1];
    assert_eq!(b2.phase, "certifying");
    assert_eq!(b2.members, ["sp-b"]);
    assert_eq!(b2.tips, ["t2"]);
    assert_eq!(b2.worktree, "wt");
    assert_eq!(b2.red_suites, ["unit", "e2e"]);
    assert_eq!(b2.ejected, ["sp-x"]);
    assert_eq!(b2.age_secs, 800);
    assert_eq!(open[0].phase, "opened");
}

#[test_id(tsmuyug)]
#[test]
fn a_round_listing_that_was_not_handed_is_no_open_round_to_act_on() {
    let none = Handed::new(None, None, &[], &BTreeMap::new());
    assert!(none.open_rounds("r", 1).is_err());
}

#[test_id(th8ceq1)]
#[test]
fn an_id_the_rows_cover_but_do_not_hold_has_no_row_and_one_they_do_not_cover_is_refused_and_remembered(
) {
    let rows = r#"[{"bead_id":"sp-a","state":"LANDED"}]"#;
    let h = handed(Some(rows), &["sp-a", "sp-gone"]);
    let got = h.rows_of(&["sp-a".into(), "sp-gone".into()]).unwrap();
    assert_eq!(got.len(), 1);
    let err = h.rows_of(&["sp-new".into()]).unwrap_err();
    assert!(err.contains("sp-new"), "{err}");
    assert_eq!(h.asked(), ["sp-a", "sp-gone", "sp-new"]);
    assert_eq!(h.covered(), ["sp-a", "sp-gone"]);
}

#[test_id(t7iymkx)]
#[test]
fn rows_the_store_could_not_give_cover_nothing() {
    let h = handed(None, &["sp-a"]);
    assert!(h.rows_of(&["sp-a".into()]).is_err());
    assert!(h.covered().is_empty());
}

#[test_id(tg770zs)]
#[test]
fn a_round_the_store_lists_as_landed_is_settled_and_one_it_does_not_list_is_unknown() {
    let shown: BTreeMap<String, String> = [
        (
            "B0".to_string(),
            r#"[{"batch_id":"B0","state":"LANDED"}]"#.to_string(),
        ),
        ("B7".to_string(), "[]".to_string()),
    ]
    .into();
    let h = Handed::new(None, None, &[], &shown);
    assert_eq!(h.round_state("B0").as_deref(), Some("LANDED"));
    assert_eq!(h.round_state("B7"), None);
    assert_eq!(h.round_state("B3"), None);
}

#[test_id(tg4n0ne)]
#[test]
fn a_carried_id_the_store_lists_no_row_for_is_covered_and_never_unhanded() {
    let h = handed(Some("[]"), &["sp-gone"]);
    assert_eq!(h.rows_of(&["sp-gone".into()]).unwrap(), Vec::<Value>::new());
    assert_eq!(h.covered(), ["sp-gone"]);
    assert!(h.unhanded().is_empty());
}

#[test_id(tu5h4nd)]
#[test]
fn an_id_asked_after_that_was_never_handed_is_unhanded_and_still_asked() {
    let h = handed(Some("[]"), &["sp-gone"]);
    assert!(h.rows_of(&["sp-parent".into()]).is_err());
    assert_eq!(h.unhanded(), ["sp-parent"]);
    assert_eq!(h.asked(), ["sp-parent"]);
}
