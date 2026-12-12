//! `rostered <rune>`: whether the world's roster holds the rune; its roster is its one rune.

use serde_json::json;

use crate::loopworld::RUNE;
use crate::storefacts::Asked;

pub(crate) fn answer(_: &Asked, argv: &[&str]) -> Option<Result<String, String>> {
    let ["rostered", rune] = argv else {
        return None;
    };
    Some(Ok(json!({ "rune": rune, "rostered": *rune == RUNE }).to_string()))
}

#[cfg(test)]
mod tests {
    use crate::loopworld::RUNE;
    use crate::storefacts::probe::told;

    #[test_id(topmkjb)]
    #[test]
    fn only_the_worlds_own_rune_is_rostered() {
        assert!(told(&["rostered", RUNE]).is_ok_and(|a| a.contains("\"rostered\":true")));
        assert!(told(&["rostered", "source-check"]).is_ok_and(|a| a.contains("\"rostered\":false")));
    }
}
