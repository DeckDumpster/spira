//! The one rule for "waiting on a live dependency", shared by `watch.transitions` and
//! `watch.throughput`: a bead with an unlanded prerequisite is waiting, not stalled, only while
//! that prerequisite is itself being worked. A prerequisite sitting idle or under a hold, or one
//! whose state is unknown, is not a reason to stay quiet.
//!
//! The bead → prerequisite map is each lifecycle row's `blocked_by` plus the batchers' refusals,
//! whose entry wins. The row covers a bead no batcher has pooled.

use std::collections::BTreeMap;



pub const LIVE: [&str; 4] = ["WORKING", "SUBMITTED", "CERTIFIED", "IN_DELIVERY"];

/// What a prerequisite under any hold counts as, whatever its lifecycle state.
pub const HELD: &str = "held";

pub fn prerequisite_state(state: &str, held: bool) -> String {
    if held { HELD } else { state }.to_string()
}

/// Each lifecycle row's bead mapped to the first prerequisite its `blocked_by` names.
pub fn store_blocks(rows: &[serde_json::Value]) -> BTreeMap<String, String> {
    rows.iter()
        .filter_map(|r| {
            Some((
                r["bead_id"].as_str()?.to_string(),
                r["blocked_by"].get(0)?.as_str()?.to_string(),
            ))
        })
        .collect()
}

/// The prerequisite `bead` is blocked by and that one's state, whatever it is; `None` for the state when unknown.
pub fn blocker_of(
    bead: &str,
    blocked: &BTreeMap<String, String>,
    state_of: &dyn Fn(&str) -> Option<String>,
) -> Option<(String, Option<String>)> {
    let dep = blocked.get(bead)?;
    Some((dep.clone(), state_of(dep)))
}

/// `(dep, state)` when `bead` is blocked by a prerequisite whose state is live.
pub fn live_blocker(
    bead: &str,
    blocked: &BTreeMap<String, String>,
    state_of: &dyn Fn(&str) -> Option<String>,
) -> Option<(String, String)> {
    let (dep, state) = blocker_of(bead, blocked, state_of)?;
    Some((dep, state.filter(|s| LIVE.contains(&s.as_str()))?))
}

/// `blocked by <dep> (<state>)`.
pub fn blocked_by_text(dep: &str, state: Option<&str>) -> String {
    format!("blocked by {dep} ({})", state.unwrap_or("unknown"))
}

/// `waiting on a dependency: <bead> waiting on <dep> (<state>), …` over (bead, dep, dep state) triples.
pub fn clause(waits: &[(String, String, String)]) -> Option<String> {
    let parts: Vec<String> = waits
        .iter()
        .map(|(b, d, s)| format!("{b} waiting on {d} ({s})"))
        .collect();
    (!parts.is_empty()).then(|| format!("waiting on a dependency: {}", parts.join(", ")))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn blocked() -> BTreeMap<String, String> {
        [("sp-a".to_string(), "sp-b".to_string())].into()
    }

    #[test_id(tgijqvq)]
    #[test]
    fn a_prerequisite_in_work_is_a_live_blocker_and_an_idle_one_is_not() {
        let working = |_: &str| Some("WORKING".to_string());
        let idle = |_: &str| Some("READY".to_string());
        assert_eq!(
            live_blocker("sp-a", &blocked(), &working),
            Some(("sp-b".into(), "WORKING".into()))
        );
        assert_eq!(live_blocker("sp-a", &blocked(), &idle), None);
        assert_eq!(live_blocker("sp-z", &blocked(), &working), None);
    }

    #[test_id(tzft3kh)]
    #[test]
    fn the_clause_names_each_wait_and_is_absent_when_nothing_waits() {
        assert_eq!(clause(&[]), None);
        let waits = [("sp-a".into(), "sp-b".into(), "WORKING".into())];
        assert_eq!(
            clause(&waits).as_deref(),
            Some("waiting on a dependency: sp-a waiting on sp-b (WORKING)")
        );
    }
}
