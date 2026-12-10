//! The one rule for "waiting on a live dependency", shared by `watch.transitions` and
//! `watch.throughput`: a bead with an unlanded prerequisite is waiting, not stalled, only while
//! that prerequisite is itself being worked. A prerequisite sitting idle or under a hold, or one
//! whose state is unknown, is not a reason to stay quiet.

use std::collections::BTreeMap;

pub const LIVE: [&str; 4] = ["WORKING", "SUBMITTED", "CERTIFIED", "IN_DELIVERY"];

/// What a prerequisite under any hold counts as, whatever its lifecycle state.
pub const HELD: &str = "held";

pub fn prerequisite_state(state: &str, held: bool) -> String {
    if held { HELD } else { state }.to_string()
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

    fn states(known: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let known: BTreeMap<String, String> = known
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        move |id| known.get(id).cloned()
    }

    fn blocked(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        pairs
            .iter()
            .map(|(b, d)| (b.to_string(), d.to_string()))
            .collect()
    }

    #[test_id(tmx72t2)]
    #[test]
    fn a_prerequisite_in_each_of_the_four_worked_states_is_a_live_blocker_and_any_other_is_not() {
        for live in LIVE {
            let found = live_blocker("b", &blocked(&[("b", "d")]), &states(&[("d", live)]));
            assert_eq!(found, Some(("d".to_string(), live.to_string())), "{live}");
        }
        for idle in ["READY", "BLOCKED", "LANDED", HELD] {
            assert_eq!(
                live_blocker("b", &blocked(&[("b", "d")]), &states(&[("d", idle)])),
                None,
                "{idle}"
            );
        }
        assert_eq!(
            live_blocker("b", &blocked(&[("b", "d")]), &states(&[])),
            None
        );
        assert_eq!(
            live_blocker(
                "other",
                &blocked(&[("b", "d")]),
                &states(&[("d", "WORKING")])
            ),
            None
        );
    }

    #[test_id(tfuynz6)]
    #[test]
    fn the_blocker_is_reported_whatever_its_state_and_none_when_the_state_is_unknown() {
        assert_eq!(
            blocker_of("b", &blocked(&[("b", "d")]), &states(&[("d", "READY")])),
            Some(("d".to_string(), Some("READY".to_string())))
        );
        assert_eq!(
            blocker_of("b", &blocked(&[("b", "d")]), &states(&[])),
            Some(("d".to_string(), None))
        );
        assert_eq!(blocker_of("b", &blocked(&[]), &states(&[])), None);
    }

    #[test_id(tda7en2)]
    #[test]
    fn a_prerequisite_under_any_hold_counts_as_held_whatever_its_state() {
        assert_eq!(prerequisite_state("WORKING", true), HELD);
        assert_eq!(prerequisite_state("WORKING", false), "WORKING");
    }

    #[test_id(twnimwk)]
    #[test]
    fn the_text_says_unknown_when_the_state_is_not_known_and_the_clause_joins_each_wait_in_order() {
        assert_eq!(
            blocked_by_text("d", Some("WORKING")),
            "blocked by d (WORKING)"
        );
        assert_eq!(blocked_by_text("d", None), "blocked by d (unknown)");
        assert_eq!(clause(&[]), None);
        let waits = [
            ("a".to_string(), "x".to_string(), "WORKING".to_string()),
            ("b".to_string(), "y".to_string(), "SUBMITTED".to_string()),
        ];
        assert_eq!(
            clause(&waits).as_deref(),
            Some("waiting on a dependency: a waiting on x (WORKING), b waiting on y (SUBMITTED)")
        );
    }
}
