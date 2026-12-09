//! The review date a manual hold carries and what it raises, read from a lifecycle row.

use std::collections::BTreeMap;

use serde_json::Value;

/// The epoch second a `review-by:<date | instant> <text>` hold falls due, and its text.
/// A bare date is due at the end of that UTC day.
pub fn review(reason: &str) -> Option<(i64, String)> {
    let rest = reason.strip_prefix("review-by:")?;
    let (token, tail) = rest.split_once(char::is_whitespace).unwrap_or((rest, ""));
    let due = crate::claimdesc::review_due(token)?;
    Some((due, tail.trim_start().chars().take(70).collect()))
}

/// When the manual hold a row stands under is due for review, and its text: from the row's own
/// reason, else from the detail the hold was raised with, which a later write does not replace.
pub fn hold_review_of(
    holds: &[String],
    reason: &str,
    raised: Option<&str>,
) -> Option<(i64, String)> {
    if !holds.iter().any(|h| h == "manual") {
        return None;
    }
    review(reason).or_else(|| raised.and_then(review))
}

/// The epoch second until which a row is deliberately parked: held, and not yet due for review.
/// Every detector of stuck work asks this, so none counts what another reads as parked.
pub fn parked_until(holds: &[String], reason: &str, raised: Option<&str>, now: f64) -> Option<i64> {
    hold_review_of(holds, reason, raised)
        .map(|(due, _)| due)
        .filter(|due| *due as f64 > now)
}

pub fn manual_hold_of(r: &Value) -> Option<&Value> {
    Some(&r["manual_hold"]).filter(|m| m.is_object())
}

/// The detail each row of a lifecycle `list` had its manual hold raised with, by bead id.
pub fn manual_raises(listed: &str) -> BTreeMap<String, String> {
    let rows: Vec<Value> = serde_json::from_str(listed.trim()).unwrap_or_default();
    rows.iter()
        .filter_map(|r| {
            Some((
                r["bead_id"].as_str()?.to_string(),
                manual_hold_of(r)?["detail"].as_str()?.to_string(),
            ))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(t40zb06)]
    #[test]
    fn a_manual_hold_parks_a_row_until_its_review_date_and_not_after() {
        let holds = vec!["manual".to_string()];
        let due = review("review-by:2026-12-31 look again").unwrap().0;
        assert_eq!(
            parked_until(&holds, "review-by:2026-12-31 x", None, (due - 1) as f64),
            Some(due)
        );
        assert_eq!(
            parked_until(&holds, "review-by:2026-12-31 x", None, due as f64),
            None
        );
    }

    #[test_id(t56xgox)]
    #[test]
    fn a_row_with_no_manual_hold_is_never_parked() {
        let holds = vec!["ask".to_string()];
        assert_eq!(
            parked_until(&holds, "review-by:2999-01-01 x", None, 0.0),
            None
        );
    }

    #[test_id(to9rmqh)]
    #[test]
    fn the_review_date_falls_back_to_the_detail_the_hold_was_raised_with() {
        let holds = vec!["manual".to_string()];
        let (_, text) = hold_review_of(
            &holds,
            "other words",
            Some("review-by:2999-01-01 raised text"),
        )
        .unwrap();
        assert_eq!(text, "raised text");
    }

    #[test_id(tnj8gfl)]
    #[test]
    fn manual_raises_reads_the_detail_of_each_row_that_has_a_manual_hold() {
        let listed = r#"[{"bead_id":"a","manual_hold":{"detail":"d"}},{"bead_id":"b"}]"#;
        let raises = manual_raises(listed);
        assert_eq!(raises.len(), 1);
        assert_eq!(raises["a"], "d");
        assert!(manual_raises("not json").is_empty());
    }
}
