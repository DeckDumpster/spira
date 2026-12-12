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
    use crate::loopworld::{parse, run_with_fixtures};
    use crate::storefacts::probe::{fixture, told, Seen};

    #[test_id(txz24gw)]
    #[test]
    fn no_bias_in_force_reads_as_null() {
        assert_eq!(told(&["bias", "show"]), Ok("null".to_string()));
    }

    #[test_id(ts4mgz0)]
    #[test]
    fn a_bias_set_before_the_ask_reads_as_its_rules() {
        let script = || {
            parse(
                "driver = \"loop\"\nuntil = 120000\n[[bead]]\nid = \"sp-a\"\nsubmits = [1000]\n\
                 [[bias]]\nat = 0\nrules = [\"label:a\", \"label:b\"]\n",
            )
            .expect("a scenario")
        };
        let seen = Seen::default();
        let asking = fixture("asking", "answer", &["bias", "show"], &seen);
        run_with_fixtures(7, script(), vec![asking], |d, _| d).expect("the run");
        let told = seen.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let [(_, Ok(answer))] = &told[..] else {
            panic!("one answer was expected: {told:?}");
        };
        let parsed: serde_json::Value = serde_json::from_str(answer).expect("json");
        assert_eq!(parsed["rules"], serde_json::json!(["label:a", "label:b"]));
    }
}
