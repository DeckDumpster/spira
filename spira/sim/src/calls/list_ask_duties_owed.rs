//! `list-ask-duties-owed`: the world's asks open their duties at once, so none is owed.

use crate::storefacts::Asked;

pub(crate) fn answer(_at: &Asked, argv: &[&str]) -> Option<Result<String, String>> {
    let ["list-ask-duties-owed"] = argv else {
        return None;
    };
    Some(Ok("[]".into()))
}

#[cfg(test)]
mod tests {
    use crate::storefacts::probe::told;

    #[test_id(t5dy0hm)]
    #[test]
    fn the_world_has_no_ask_owed_its_duty() {
        assert_eq!(told(&["list-ask-duties-owed"]), Ok("[]".to_string()));
    }
}
