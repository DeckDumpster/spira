//! `history <key> --machine bead`: empty for a bead the world does not file.

use crate::storefacts::Asked;

pub(crate) fn answer(at: &Asked, argv: &[&str]) -> Option<Result<String, String>> {
    let ["history", key, "--machine", "bead"] = argv else {
        return None;
    };
    if at.world.lc().rows.contains_key(*key) {
        return Some(Err(format!(
            "the history of {key} is not modelled: the world records only its state moves"
        )));
    }
    Some(Ok("[]".into()))
}

#[cfg(test)]
mod tests {
    use crate::storefacts::probe::told;

    #[test_id(t2ukyh6)]
    #[test]
    fn a_bead_the_world_does_not_file_has_no_history_and_a_filed_one_is_refused() {
        assert_eq!(
            told(&["history", "sp-z", "--machine", "bead"]),
            Ok("[]".to_string())
        );
        assert!(told(&["history", "sp-a", "--machine", "bead"])
            .is_err_and(|why| why.contains("not modelled")));
    }
}
