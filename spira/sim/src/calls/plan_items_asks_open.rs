//! `plan items --label <ask label> --status open --full`: the world files no decision bead for an
//! ask, so there is no item.

use serde_json::json;

use crate::storefacts::Asked;

pub(crate) fn answer(_at: &Asked, argv: &[&str]) -> Option<Result<String, String>> {
    let ["plan", "items", "--label", _, filter @ ..] = argv else {
        return None;
    };
    if filter.len() != 3 || filter[0] != "--status" || filter[1] != "open" || filter[2] != "--full" {
        return None;
    }
    Some(Ok(json!({ "items": [] }).to_string()))
}

#[cfg(test)]
mod tests {
    use crate::storefacts::probe::told;

    #[test_id(tnq3a7m)]
    #[test]
    fn no_open_ask_item_whatever_the_label() {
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
