//! The one rule for "waiting on a live dependency", shared by `watch.transitions` and
//! `watch.throughput`: a bead with an unlanded prerequisite is waiting, not stalled, only while
//! that prerequisite is itself being worked. A prerequisite sitting idle or under a hold, or one
//! whose state is unknown, is not a reason to stay quiet.
//!
//! The bead → prerequisite map is each lifecycle row's `blocked_by` plus the batchers' refusals,
//! whose entry wins. The row covers a bead no batcher has pooled.

use std::collections::BTreeMap;

use runtime::event::Projection;

use crate::peers;

pub const LIVE: [&str; 4] = ["WORKING", "SUBMITTED", "CERTIFIED", "IN_DELIVERY"];

/// What a prerequisite under any hold counts as, whatever its lifecycle state.
pub const HELD: &str = "held";

pub fn prerequisite_state(state: &str, held: bool) -> String {
    if held { HELD } else { state }.to_string()
}

/// Every pool member either batcher refused, mapped to its first unlanded prerequisite.
pub fn batcher_blocks(view: &Projection) -> BTreeMap<String, String> {
    [peers::BATCHER_LOCAL, peers::BATCHER_FORGE]
        .iter()
        .flat_map(|b| peers::batcher_carry(b, view).repos.into_values())
        .flat_map(|rc| rc.blocked)
        .collect()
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
        BTreeMap::from([("b".to_string(), "d".to_string())])
    }

    fn live_with(state: &'static str) -> Option<(String, String)> {
        live_blocker("b", &blocked(), &|id| {
            (id == "d").then(|| state.to_string())
        })
    }

    #[test_id(tg7rv9p)]
    #[test]
    fn a_prerequisite_in_each_live_state_is_a_live_blocker() {
        for s in LIVE {
            assert_eq!(live_with(s), Some(("d".to_string(), s.to_string())), "{s}");
        }
    }

    #[test_id(ts0u61s)]
    #[test]
    fn an_idle_or_unknown_prerequisite_is_not_a_live_blocker() {
        assert_eq!(live_with("READY"), None);
        assert_eq!(live_blocker("b", &blocked(), &|_| None), None);
    }

    #[test_id(tea3rbd)]
    #[test]
    fn a_row_waits_on_the_first_of_its_blocked_by_and_a_row_with_none_has_no_entry() {
        let rows = vec![
            serde_json::json!({"bead_id": "sp-a", "blocked_by": ["sp-p", "sp-q"]}),
            serde_json::json!({"bead_id": "sp-b", "blocked_by": []}),
        ];
        assert_eq!(
            store_blocks(&rows),
            BTreeMap::from([("sp-a".to_string(), "sp-p".to_string())])
        );
    }
}
