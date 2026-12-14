//! `list-ask-notes-owed`: the world keeps no item notes, so none is owed.

use crate::storefacts::Asked;

pub(crate) fn answer(_at: &Asked, argv: &[&str]) -> Option<Result<String, String>> {
    let ["list-ask-notes-owed"] = argv else {
        return None;
    };
    Some(Ok("[]".into()))
}

#[cfg(test)]
mod tests {
    use crate::storefacts::probe::told;

    #[test_id(tna4bhn)]
    #[test]
    fn the_world_has_no_ask_owed_its_note() {
        assert_eq!(told(&["list-ask-notes-owed"]), Ok("[]".to_string()));
    }
}
