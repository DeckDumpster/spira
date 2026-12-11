//! `content list --limit 1 --brief --json`: the store answering a list at all, the first item the
//! world files or none.

use serde_json::{json, Value};

use crate::storefacts::Asked;

pub(crate) fn answer(at: &Asked, argv: &[&str]) -> Option<Result<String, String>> {
    let ["content", "list", "--limit", "1", "--brief", "--json"] = argv else {
        return None;
    };
    let lc = at.world.lc();
    Some(Ok(Value::Array(
        lc.items
            .iter()
            .take(1)
            .map(|(id, title)| json!({ "id": id, "title": title, "status": "open", "issue_type": "task", "labels": [] }))
            .collect(),
    )
    .to_string()))
}

#[cfg(test)]
mod tests {
    use crate::storefacts::probe::told;

    #[test_id(tgny4ph)]
    #[test]
    fn a_list_of_one_is_answered_with_at_most_one_bead() {
        let told = told(&["content", "list", "--limit", "1", "--brief", "--json"]);
        assert!(told.is_ok_and(|a| a.starts_with('[')));
    }
}
