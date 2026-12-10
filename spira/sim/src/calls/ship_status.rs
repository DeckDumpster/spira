//! `ship-status`: the head of the world's history, with nothing waiting to ship.

use serde_json::json;

use crate::storefacts::Asked;

pub(crate) fn answer(at: &Asked, argv: &[&str]) -> Option<Result<String, String>> {
    let ["ship-status"] = argv else {
        return None;
    };
    Some(Ok(json!({
        "head": at.world.lc().history.len(), "oldest_unshipped": null
    })
    .to_string()))
}

#[cfg(test)]
mod tests {
    use crate::storefacts::probe::told;

    #[test_id(tcu8k55)]
    #[test]
    fn nothing_is_waiting_to_ship() {
        assert!(told(&["ship-status"]).is_ok_and(|a| a.contains("\"oldest_unshipped\":null")));
    }
}
