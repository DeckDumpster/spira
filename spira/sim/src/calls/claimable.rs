//! `claimable`: each READY or REWORK row with the claim verdict its stack gives.

use serde_json::{json, Value};

use crate::loopworld::RUNE;
use crate::storefacts::{row_json, Asked};
use lifecycle::bead::BeadState;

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
            let stack = lc.stack_for(&at.world.script, &r.bead_id);
            let claimable = stack.is_some();
            json!({
                "bead_id": r.bead_id,
                "verdict": if claimable { "claimable" } else { "blocked" },
                "blocker": null,
                "runes": if claimable { vec![RUNE] } else { vec![] },
                "missing": [],
                "depth": stack.as_ref().map_or(0, |s| u32::from(!s.is_empty())),
                "stack": stack.unwrap_or_default(),
                "gates": {},
                "row": row_json(at.world, &lc, r, false),
                "content": null,
            })
        })
        .collect();
    Some(Ok(json!({
        "rev": lc.history.len(), "cannot_tell": 0, "content_error": null, "beads": beads
    })
    .to_string()))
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
