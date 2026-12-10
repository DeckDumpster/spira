//! `plan items --label <ask label> --status open --full`: the world keeps no ask items, so it
//! answers only while no bead is held on an ask.

use serde_json::json;

use crate::storefacts::Asked;
use lifecycle::bead::HoldKind;

pub(crate) fn answer(at: &Asked, argv: &[&str]) -> Option<Result<String, String>> {
    let ["plan", "items", "--label", _, filter @ ..] = argv else {
        return None;
    };
    if filter.len() != 3 || filter[0] != "--status" || filter[1] != "open" || filter[2] != "--full" {
        return None;
    }
    let held = at
        .world
        .lc()
        .rows
        .values()
        .filter(|r| r.holds.iter().any(|&h| h == HoldKind::Ask))
        .count();
    if held > 0 {
        return Some(Err(format!(
            "the asks of {held} beads held on one are not modelled"
        )));
    }
    Some(Ok(json!({ "items": [] }).to_string()))
}

#[cfg(test)]
mod tests {
    use crate::storefacts::probe::told;

    #[test_id(tnq3a7m)]
    #[test]
    fn no_open_ask_item_while_no_bead_is_held_on_one_whatever_the_label() {
        for label in ["", "ask"] {
            assert_eq!(
                told(&["plan", "items", "--label", label, "--status", "open", "--full"]),
                Ok("{\"items\":[]}".to_string())
            );
        }
    }

    #[test_id(tr5k2vd)]
    #[test]
    fn another_status_of_the_same_verb_is_still_refused() {
        assert!(
            told(&["plan", "items", "--label", "ask", "--status", "closed", "--full"])
                .is_err_and(|why| why.contains("not modelled"))
        );
    }
}
