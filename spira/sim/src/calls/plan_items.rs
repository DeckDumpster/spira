//! `plan items`: refused for every shape no file of its own answers.

use crate::storefacts::Asked;

pub(crate) fn answer(_: &Asked, argv: &[&str]) -> Option<Result<String, String>> {
    let ["plan", "items", args @ ..] = argv else {
        return None;
    };
    Some(Err(format!("plan items {args:?} is not modelled")))
}

#[cfg(test)]
mod tests {
    use crate::storefacts::probe::told;

    #[test_id(tf4boz3)]
    #[test]
    fn a_shape_no_file_answers_is_refused_naming_its_arguments() {
        let refused = told(&["plan", "items", "--type", "task", "--open"]).expect_err("refused");
        assert!(
            refused.ends_with(r#": plan items ["--type", "task", "--open"] is not modelled"#),
            "{refused}"
        );
    }
}
