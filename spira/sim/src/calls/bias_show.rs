//! `bias show`: the operator's bias as the last `bias set` left it, `null` with none in force.

use serde_json::json;

use crate::storefacts::Asked;

pub(crate) fn answer(at: &Asked, argv: &[&str]) -> Option<Result<String, String>> {
    let ["bias", "show"] = argv else {
        return None;
    };
    let bias = at.world.lc().bias.clone();
    Some(Ok(json!(bias.map(|rules| json!({ "rules": rules }))).to_string()))
}

#[cfg(test)]
mod tests {
    use crate::storefacts::probe::told;

    #[test_id(txz24gw)]
    #[test]
    fn no_bias_in_force_reads_as_null() {
        assert_eq!(told(&["bias", "show"]), Ok("null".to_string()));
    }
}
