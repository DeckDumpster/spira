//! `ops-refusals <window>`: the world records refusals as text only, so it answers the tally only
//! while it has none.

use serde_json::json;

use crate::storefacts::Asked;

pub(crate) fn answer(at: &Asked, argv: &[&str]) -> Option<Result<String, String>> {
    let ["ops-refusals", window] = argv else {
        return None;
    };
    if !window
        .parse::<u64>()
        .is_ok_and(|w| (1..=86_400).contains(&w))
    {
        return Some(Err(format!("ops-refusals {window} is not modelled")));
    }
    let refused = at.world.lc().refused.len();
    if refused > 0 {
        return Some(Err(format!(
            "the classes of {refused} refusals are not modelled"
        )));
    }
    Some(Ok(
        json!({ "now": at.world.now() / 1000, "classes": [] }).to_string()
    ))
}

#[cfg(test)]
mod tests {
    use crate::storefacts::probe::told;

    #[test_id(t6u3vzi)]
    #[test]
    fn a_day_has_no_refusal_class_and_a_fortnight_is_refused() {
        assert!(told(&["ops-refusals", "86400"]).is_ok_and(|a| a.contains("\"classes\":[]")));
        assert!(told(&["ops-refusals", "1209600"]).is_err_and(|why| why.contains("not modelled")));
    }
}
