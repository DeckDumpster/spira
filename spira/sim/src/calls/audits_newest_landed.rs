//! `audits --newest --to-state LANDED`: the time, in seconds, of the newest landing the store recorded.

use serde_json::json;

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
        .map(|(at_ms, id, ..)| (at_ms / 1000, id.clone()))
        .max_by_key(|(secs, _)| *secs);
    Some(Ok(match newest {
        Some((secs, lc_key)) => json!({ "newest_at": secs, "lc_key": lc_key }).to_string(),
        None => json!({ "newest_at": null }).to_string(),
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
        assert_eq!(told(&asked), Ok(r#"{"newest_at":null}"#.to_string()));
    }
}
