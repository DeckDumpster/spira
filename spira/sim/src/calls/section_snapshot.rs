//! `section snapshot`: the sections the store holds, of which the world files none.

use crate::storefacts::Asked;

pub(crate) fn answer(_: &Asked, argv: &[&str]) -> Option<Result<String, String>> {
    let ["section", "snapshot"] = argv else {
        return None;
    };
    Some(Ok(r#"{"sections":[]}"#.into()))
}

#[cfg(test)]
mod tests {
    use crate::storefacts::probe::told;

    #[test_id(tkil7nb)]
    #[test]
    fn the_section_snapshot_is_answered_with_no_sections() {
        assert_eq!(
            told(&["section", "snapshot"]),
            Ok(r#"{"sections":[]}"#.to_string())
        );
    }
}
