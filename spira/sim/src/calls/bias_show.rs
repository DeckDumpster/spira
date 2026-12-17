//! `bias show`: the operator's bias as the last `bias set` left it, `null` with none in force.

use serde_json::{json, Value};

use crate::loopworld::Lc;
use crate::storefacts::Asked;

pub(crate) fn answer(at: &Asked, argv: &[&str]) -> Option<Result<String, String>> {
    let ["bias", "show"] = argv else {
        return None;
    };
    Some(Ok(json!(current(at, &at.world.lc())).to_string()))
}

/// The bias in force as the store records it: the scenario's operator, at its latest `bias set`.
pub(super) fn current(at: &Asked, lc: &Lc) -> Option<Value> {
    let rules = lc.bias.clone()?;
    let now = at.world.now();
    let set_at = at
        .world
        .script
        .biases
        .iter()
        .filter(|b| b.at <= now)
        .map(|b| b.at / 1000)
        .max();
    Some(json!({ "rules": rules, "set_by": "operator", "set_at": set_at }))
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
