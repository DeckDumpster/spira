//! The rule for "waiting on a live dependency" is watcher-pure's, and the read of each lifecycle
//! row's `blocked_by` the transitions decider's; the batchers' refusals reach a decider as their
//! carries.

pub use deciders::watch_transitions::store_blocks;
pub use watcher_pure::dependency::{
    blocked_by_text, blocker_of, clause, live_blocker, prerequisite_state, HELD, LIVE,
};

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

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

    fn row(bead: &str, by: &[&str]) -> serde_json::Value {
        serde_json::json!({"bead_id": bead, "blocked_by": by})
    }

    #[test_id(t1lpq27)]
    #[test]
    fn a_prerequisite_under_any_hold_counts_as_held_whatever_its_state() {
        assert_eq!(prerequisite_state("WORKING", true), HELD);
        assert_eq!(prerequisite_state("WORKING", false), "WORKING");
    }

    #[test_id(to3h1oa)]
    #[test]
    fn a_held_prerequisite_is_not_a_live_blocker_though_it_was_working() {
        let blocked = blocked();
        let held = |id: &str| (id == "d").then(|| prerequisite_state("WORKING", true));
        assert_eq!(live_blocker("b", &blocked, &held), None);
        assert_eq!(
            blocker_of("b", &blocked, &held),
            Some(("d".to_string(), Some("held".to_string())))
        );
    }

    #[test_id(tztc6gi)]
    #[test]
    fn a_bead_with_no_entry_has_no_blocker_and_an_unknown_state_is_reported_as_none() {
        assert_eq!(
            blocker_of("zz", &blocked(), &|_| Some("WORKING".into())),
            None
        );
        assert_eq!(
            blocker_of("b", &blocked(), &|_| None),
            Some(("d".to_string(), None))
        );
    }

    #[test_id(tvz60qd)]
    #[test]
    fn the_blocked_by_text_says_unknown_when_the_state_is_not_known() {
        assert_eq!(
            blocked_by_text("sp-d", Some("WORKING")),
            "blocked by sp-d (WORKING)"
        );
        assert_eq!(blocked_by_text("sp-d", None), "blocked by sp-d (unknown)");
    }

    #[test_id(txxssy3)]
    #[test]
    fn the_clause_joins_each_wait_in_order_and_is_none_with_no_waits() {
        assert_eq!(clause(&[]), None);
        let waits = vec![
            ("a".to_string(), "p".to_string(), "WORKING".to_string()),
            ("b".to_string(), "q".to_string(), "SUBMITTED".to_string()),
        ];
        assert_eq!(
            clause(&waits).as_deref(),
            Some("waiting on a dependency: a waiting on p (WORKING), b waiting on q (SUBMITTED)")
        );
    }

    #[test_id(tj00gei)]
    #[test]
    fn a_row_without_a_bead_id_or_with_a_non_string_prerequisite_has_no_entry() {
        let rows = vec![
            serde_json::json!({"blocked_by": ["sp-p"]}),
            serde_json::json!({"bead_id": "sp-a", "blocked_by": [7]}),
            serde_json::json!({"bead_id": "sp-b"}),
            row("sp-c", &["sp-z"]),
        ];
        assert_eq!(
            store_blocks(&rows),
            BTreeMap::from([("sp-c".to_string(), "sp-z".to_string())])
        );
    }

    #[test_id(t6gzxer)]
    #[test]
    fn the_live_states_are_exactly_the_four_a_worked_bead_passes_through() {
        assert_eq!(LIVE, ["WORKING", "SUBMITTED", "CERTIFIED", "IN_DELIVERY"]);
        for idle in ["READY", "BLOCKED", "LANDED", "held"] {
            assert!(!LIVE.contains(&idle));
        }
    }

}
