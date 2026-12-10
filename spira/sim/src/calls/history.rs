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
