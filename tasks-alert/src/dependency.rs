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

    use runtime::event::{CorrelationId, Event, EventId, EventKind, StreamKey};

    fn row(bead: &str, by: &[&str]) -> serde_json::Value {
        serde_json::json!({"bead_id": bead, "blocked_by": by})
    }

    fn at_stream(view: &mut Projection, stream: &str, tag: &str, body: &str) {
        view.push(&Event {
            id: EventId(format!("{stream}/{tag}")),
            stream: StreamKey(stream.into()),
            kind: EventKind::new(tag, body),
            at: 0,
            cause: None,
            correlation: CorrelationId("c".into()),
        });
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

    #[test_id(t36ro59)]
    #[test]
    fn batcher_refusals_from_both_batchers_are_gathered_and_the_row_covers_the_rest() {
        let mut view = Projection::default();
        at_stream(
            &mut view,
            peers::BATCHER_LOCAL.stream,
            peers::BATCHER_LOCAL.state,
            r#"{"repos":{"r1":{"blocked":{"sp-a":"sp-x"}}}}"#,
        );
        at_stream(
            &mut view,
            peers::BATCHER_FORGE.stream,
            peers::BATCHER_FORGE.state,
            r#"{"repos":{"r2":{"blocked":{"sp-b":"sp-y"}},"r3":{"blocked":{"sp-c":"sp-z"}}}}"#,
        );
        assert_eq!(
            batcher_blocks(&view),
            BTreeMap::from([
                ("sp-a".to_string(), "sp-x".to_string()),
                ("sp-b".to_string(), "sp-y".to_string()),
                ("sp-c".to_string(), "sp-z".to_string()),
            ])
        );
        assert!(batcher_blocks(&Projection::default()).is_empty());
    }
}
