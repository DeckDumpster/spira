//! `plan items --external-prefix github --full`: the world files no item from the forge.

use serde_json::json;

use crate::storefacts::Asked;

pub(crate) fn answer(_: &Asked, argv: &[&str]) -> Option<Result<String, String>> {
    let ["plan", "items", "--external-prefix", "github", "--full"] = argv else {
        return None;
    };
    Some(Ok(json!({ "items": [] }).to_string()))
}

#[cfg(test)]
mod tests {
    use crate::storefacts::probe::told;

    #[test_id(tvcxvtt)]
    #[test]
    fn the_world_has_no_item_from_the_forge() {
        assert_eq!(
            told(&["plan", "items", "--external-prefix", "github", "--full"]),
            Ok("{\"items\":[]}".to_string())
        );
    }
}
