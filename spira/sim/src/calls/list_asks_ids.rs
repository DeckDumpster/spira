//! `list-asks --bare --ids none`: what a task that waits on no ask reads.

use crate::storefacts::Asked;

pub(crate) fn answer(_at: &Asked, argv: &[&str]) -> Option<Result<String, String>> {
    let ["list-asks", "--bare", "--ids", "none"] = argv else {
        return None;
    };
    Some(Ok("[]".into()))
}

#[cfg(test)]
mod tests {
    use crate::storefacts::probe::told;

    #[test_id(t89idpg)]
    #[test]
    fn a_read_of_no_ask_answers_none_and_a_named_ask_is_not_modelled() {
        assert_eq!(
            told(&["list-asks", "--bare", "--ids", "none"]),
            Ok("[]".to_string())
        );
        assert!(told(&["list-asks", "--bare", "--ids", "sp-q"]).is_err());
    }
}
