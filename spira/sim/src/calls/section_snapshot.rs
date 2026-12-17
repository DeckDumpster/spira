//! `section snapshot`: the sections the store holds, of which the world files none.

use serde_json::json;

use crate::storefacts::Asked;

pub(crate) fn answer(at: &Asked, argv: &[&str]) -> Option<Result<String, String>> {
    let ["section", "snapshot"] = argv else {
        return None;
    };
    Some(Ok(json!({
        "list_rev": at.world.lc().history.len(), "sections": [], "undecodable": []
    })
    .to_string()))
}

#[cfg(test)]
mod tests {
    use crate::storefacts::probe::told;

    #[test_id(tkil7nb)]
    #[test]
    fn the_section_snapshot_is_answered_with_no_sections() {
        assert!(told(&["section", "snapshot"]).is_ok_and(|a| a.contains("\"sections\":[]")));
    }
}
