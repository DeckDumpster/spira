//! `list-duty-requests`: the world files no duties, so none waits for a reply.

use crate::storefacts::Asked;

pub(crate) fn answer(_at: &Asked, argv: &[&str]) -> Option<Result<String, String>> {
    let ["list-duty-requests"] = argv else {
        return None;
    };
    Some(Ok(r#"{"requests":[]}"#.into()))
}

#[cfg(test)]
mod tests {
    use crate::storefacts::probe::told;

    #[test_id(tv2vwew)]
    #[test]
    fn the_world_has_no_duty_request_waiting() {
        assert_eq!(
            told(&["list-duty-requests"]),
            Ok(r#"{"requests":[]}"#.to_string())
        );
    }
}
