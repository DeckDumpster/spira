//! `content list --limit 0 --brief --json`: a row per item the world files, with no labels.

use serde_json::{json, Value};

use crate::storefacts::Asked;

pub(crate) fn answer(at: &Asked, argv: &[&str]) -> Option<Result<String, String>> {
    let ["content", "list", "--limit", "0", "--brief", "--json"] = argv else {
        return None;
    };
    let lc = at.world.lc();
    Some(Ok(Value::Array(
        lc.items
            .iter()
            .map(|(id, title)| {
                json!({ "id": id, "title": title, "status": "open", "issue_type": "task", "labels": [] })
            })
            .collect(),
    )
    .to_string()))
}

#[cfg(test)]
mod tests {
    use crate::storefacts::probe::told;

    #[test_id(tw0lx3t)]
    #[test]
    fn every_bead_is_listed_with_no_label_so_no_plan_bead() {
        let told = told(&["content", "list", "--limit", "0", "--brief", "--json"]);
        assert!(told.is_ok_and(|a| a.starts_with('[') && !a.contains("\"labels\":[\"")));
    }
}
