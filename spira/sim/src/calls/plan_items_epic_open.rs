//! `plan items --type epic --open`: the world files no epic.

use serde_json::json;

use crate::storefacts::Asked;

pub(crate) fn answer(_: &Asked, argv: &[&str]) -> Option<Result<String, String>> {
    let ["plan", "items", "--type", "epic", "--open"] = argv else {
        return None;
    };
    Some(Ok(json!({ "items": [] }).to_string()))
}

#[cfg(test)]
mod tests {
    use crate::storefacts::probe::told;

    #[test_id(tdqonkq)]
    #[test]
    fn the_world_answers_empty_only_for_what_it_has_none_of_and_refuses_the_rest_of_the_same_verbs()
    {
        assert_eq!(
            told(&["plan", "items", "--type", "epic", "--open"]),
            Ok("{\"items\":[]}".to_string())
        );
        assert!(told(&["plan", "items", "--type", "task", "--open"])
            .is_err_and(|why| why.contains("not modelled")));
    }
}
