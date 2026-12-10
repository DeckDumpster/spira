//! `writer-grants`: the store server's grant verdict before its startup check has run, since the
//! world holds no content store.

use crate::storefacts::Asked;

const UNCHECKED: &str = r#"{"checked_at":null,"writer":false,"missing":[],"error":null}"#;

pub(crate) fn answer(_: &Asked, argv: &[&str]) -> Option<Result<String, String>> {
    let ["writer-grants"] = argv else {
        return None;
    };
    Some(Ok(UNCHECKED.to_string()))
}

#[cfg(test)]
mod tests {
    use crate::storefacts::probe::told;

    #[test_id(to37b3g)]
    #[test]
    fn the_grants_are_unchecked() {
        assert!(told(&["writer-grants"]).is_ok_and(|a| a.contains("\"checked_at\":null")));
    }
}
