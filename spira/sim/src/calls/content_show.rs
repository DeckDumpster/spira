//! `content show <id> --json`: the item as the world files it, which carries no external
//! reference; an error for an id the world does not file, as spira-lc answers.

use serde_json::{json, Value};

use crate::storefacts::Asked;

pub(crate) fn answer(at: &Asked, argv: &[&str]) -> Option<Result<String, String>> {
    let ["content", "show", id, "--json"] = argv else {
        return None;
    };
    let lc = at.world.lc();
    Some(match lc.items.get(*id) {
        Some(title) => Ok(Value::Array(vec![
            json!({ "id": id, "title": title, "status": "open", "issue_type": "task", "labels": [] }),
        ])
        .to_string()),
        None => Err(format!("no issue found matching \"{id}\"")),
    })
}

#[cfg(test)]
mod tests {
    use crate::storefacts::probe::told;

    #[test_id(tcs8hw1)]
    #[test]
    fn a_filed_item_is_shown_without_a_reference_and_an_unfiled_one_is_refused() {
        let refused = told(&["content", "show", "none", "--json"]).expect_err("an error");
        assert!(refused.contains("no issue found matching \"none\""), "{refused}");
        let shown = told(&["content", "show", "sp-a", "--json"]).expect("an answer");
        assert!(shown.contains("\"id\":\"sp-a\""), "{shown}");
        assert!(!shown.contains("external_ref"), "{shown}");
    }
}
