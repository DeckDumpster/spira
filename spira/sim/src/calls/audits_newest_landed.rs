//! `audits --newest --to-state LANDED`: the time, in seconds, of the newest landing the store recorded.

use crate::storefacts::Asked;
use lifecycle::bead::BeadState;

pub(crate) fn answer(at: &Asked, argv: &[&str]) -> Option<Result<String, String>> {
    let ["audits", "--newest", "--to-state", "LANDED", "--window", _] = argv else {
        return None;
    };
    let newest = at
        .world
        .lc()
        .history
        .iter()
        .filter(|(_, _, _, to)| to.as_str() == BeadState::Landed.as_str())
        .map(|(at_ms, ..)| at_ms / 1000)
        .max();
    Some(Ok(match newest {
        Some(secs) => format!(r#"{{"newest_at":{secs}}}"#),
        None => "{}".to_string(),
    }))
}

#[cfg(test)]
mod tests {
    use crate::storefacts::probe::told;

    #[test_id(th2fobo)]
    #[test]
    fn a_world_that_landed_nothing_names_no_newest_landing() {
        let asked = [
            "audits",
            "--newest",
            "--to-state",
            "LANDED",
            "--window",
            "315360000",
        ];
        assert_eq!(told(&asked), Ok("{}".to_string()));
    }
}
