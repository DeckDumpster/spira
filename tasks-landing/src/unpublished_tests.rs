use super::*;

#[test_id(ttpyali)]
#[test]
fn the_arrival_is_the_oldest_reflog_update_whose_tip_is_in_the_range() {
    let range = "c3\nc2\n";
    let reflog = "c3 refs/heads/main@{300}\nc2 refs/heads/main@{200}\nc0 refs/heads/main@{100}\n";
    assert_eq!(arrival_in(range, reflog), Ok(200));
}

#[test_id(tymgwqk)]
#[test]
fn a_reflog_with_no_update_on_the_range_or_with_unreadable_lines_is_an_error() {
    assert!(arrival_in("c3", "c0 main@{100}\n").is_err());
    assert!(arrival_in("c3", "c3 main@{soon}\nc3\n").is_err());
    assert!(arrival_in("c3", "").is_err());
}
