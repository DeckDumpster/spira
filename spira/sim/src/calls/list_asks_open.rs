//! `list-asks --state OPEN`: the world keeps no ask rows, so it answers only while no bead is
//! held on an ask.

use crate::storefacts::Asked;
use lifecycle::bead::HoldKind;

pub(crate) fn answer(at: &Asked, argv: &[&str]) -> Option<Result<String, String>> {
    let ["list-asks", "--state", "OPEN"] = argv else {
        return None;
    };
    let held = at
        .world
        .lc()
        .rows
        .values()
        .filter(|r| r.holds.iter().any(|&h| h == HoldKind::Ask))
        .count();
    if held > 0 {
        return Some(Err(format!(
            "the asks of {held} beads held on one are not modelled"
        )));
    }
    Some(Ok("[]".into()))
}

#[cfg(test)]
mod tests {
    use crate::storefacts::probe::told;

    #[test_id(tufl54r)]
    #[test]
    fn no_open_ask_while_no_bead_is_held_on_one() {
        assert_eq!(
            told(&["list-asks", "--state", "OPEN"]),
            Ok("[]".to_string())
        );
    }
}
