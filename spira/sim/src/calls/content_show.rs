//! `content show <id> --json`: the item as the world files it, which carries no external
//! reference; an empty list for an id the world does not file.

use serde_json::{json, Value};

use crate::storefacts::Asked;

pub(crate) fn answer(at: &Asked, argv: &[&str]) -> Option<Result<String, String>> {
    let ["content", "show", id, "--json"] = argv else {
        return None;
    };
    let lc = at.world.lc();
    Some(Ok(Value::Array(
        lc.items
            .get(*id)
            .map(|title| json!({ "id": id, "title": title, "status": "open", "issue_type": "task", "labels": [] }))
            .into_iter()
            .collect(),
    )
    .to_string()))
}

#[cfg(test)]
mod tests {
    use crate::storefacts::probe::told;

    #[test_id(tcs8hw1)]
    #[test]
    fn a_filed_item_is_shown_without_a_reference_and_an_unfiled_one_as_an_empty_list() {
        assert_eq!(
            told(&["content", "show", "sp-z", "--json"]),
            Ok("[]".to_string())
        );
        let shown = told(&["content", "show", "sp-a", "--json"]).expect("an answer");
        assert!(shown.contains("\"id\":\"sp-a\""), "{shown}");
        assert!(!shown.contains("external_ref"), "{shown}");
    }
}
