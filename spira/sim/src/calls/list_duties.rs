//! `list-duties --limit N --after CURSOR`: the world files no duties, so the first page is empty.

use crate::storefacts::Asked;

pub(crate) fn answer(_at: &Asked, argv: &[&str]) -> Option<Result<String, String>> {
    let ["list-duties", "--limit", _, "--after", "."] = argv else {
        return None;
    };
    Some(Ok(r#"{"duties":[],"next":null}"#.into()))
}

#[cfg(test)]
mod tests {
    use crate::storefacts::probe::told;

    #[test_id(thu8ng8)]
    #[test]
    fn the_world_has_no_open_duty_on_the_first_page() {
        assert_eq!(
            told(&["list-duties", "--limit", "500", "--after", "."]),
            Ok(r#"{"duties":[],"next":null}"#.to_string())
        );
    }
}
