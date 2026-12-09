use super::*;

fn measured() -> Measured {
    Measured {
        landing_tip: "l1".into(),
        forge_tip: "f1".into(),
        count: 3,
        oldest_arrival: Some(1_700_000_000),
        read_at: 1_700_000_500,
    }
}

fn body(m: &Measurement) -> serde_json::Value {
    serde_json::from_str(&m.record("r")).unwrap()
}

#[test_id(tvm14tw)]
#[test]
fn a_repo_that_declares_it_publishes_nowhere_is_recorded_as_declared_unpublished() {
    assert_eq!(
        body(&Measurement::Declared),
        serde_json::json!({ "repo": "r", "declared_unpublished": true })
    );
}

#[test_id(tkrk1oh)]
#[test]
fn a_measured_repo_is_recorded_with_both_tips_the_count_and_when_the_forge_was_last_current() {
    let v = body(&Measurement::Measured(measured()));
    assert_eq!(v["repo"], "r");
    assert_eq!(
        (v["landing_tip"].as_str(), v["forge_tip"].as_str()),
        (Some("l1"), Some("f1"))
    );
    assert_eq!(
        (v["count"].as_u64(), v["read_at"].as_u64()),
        (Some(3), Some(1_700_000_500))
    );
    assert_eq!(v["oldest_arrival"].as_u64(), Some(1_700_000_000));
    assert!(v.get("declared_unpublished").is_none());
}

#[test_id(t5loxs0)]
#[test]
fn a_measured_repo_with_nothing_unpublished_records_a_null_arrival() {
    let m = Measured {
        count: 0,
        oldest_arrival: None,
        ..measured()
    };
    assert!(body(&Measurement::Measured(m))["oldest_arrival"].is_null());
}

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
