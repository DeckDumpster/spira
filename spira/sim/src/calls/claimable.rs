//! `claimable`: each READY or REWORK row with the claim verdict its stack gives.

use serde_json::{json, Value};

use super::bias_show;
use crate::storefacts::{judged, row_json, Asked};
use lifecycle::bead::{known_red, BeadState};

pub(crate) fn answer(at: &Asked, argv: &[&str]) -> Option<Result<String, String>> {
    let ["claimable"] = argv else {
        return None;
    };
    let lc = at.world.lc();
    let beads: Vec<Value> = lc
        .rows
        .values()
        .filter(|r| matches!(r.state, BeadState::Ready | BeadState::Rework))
        .map(|r| {
            let j = judged(at.world, &lc, r);
            let blocks = at.world.bead(&r.bead_id).map(|b| b.blocks.clone()).unwrap_or_default();
            let gates: serde_json::Map<String, Value> = blocks
                .into_iter()
                .map(|b| {
                    let gate = lc.rows.get(&b).map(|x| {
                        spira_config::edges::gate(x.state, x.tip.as_deref(), known_red(x))
                    });
                    (b, json!(gate))
                })
                .collect();
            json!({
                "claimable_since": null,
                "bead_id": r.bead_id,
                "verdict": j.verdict,
                "blocker": j.blocker,
                "runes": j.runes(),
                "missing": [],
                "ready_but_for_scope": false,
                "depth": u32::from(!j.stack.is_empty()),
                "stack": j.stack,
                "gates": gates,
                "row": row_json(at.world, &lc, r, false),
                "content": null,
            })
        })
        .collect();
    let mut answer = json!({
        "rev": lc.history.len(), "cannot_tell": 0, "content_error": null, "beads": beads
    });
    if let Some(bias) = bias_show::current(at, &lc) {
        answer["bias"] = bias;
        answer["parents"] = json!([]);
    }
    Some(Ok(answer.to_string()))
}

#[cfg(test)]
mod tests {
    use crate::storefacts::probe::told;

    #[test_id(tcheddd)]
    #[test]
    fn a_ready_row_is_listed_with_its_verdict() {
        let answer = told(&["claimable"]).expect("an answer");
        assert!(answer.contains("\"bead_id\":\"sp-a\""), "{answer}");
    }
}
