//! `plan edges --ids <ids> --dependents`: the scenario's `blocks` edges onto those ids.

use serde_json::{json, Value};

use crate::storefacts::{flag, has, Asked};

pub(crate) fn answer(at: &Asked, argv: &[&str]) -> Option<Result<String, String>> {
    let ["plan", "edges", args @ ..] = argv else {
        return None;
    };
    let (Some(ids), true) = (flag(args, "--ids"), has(args, "--dependents")) else {
        return Some(Err(format!("plan edges {args:?} is not modelled")));
    };
    let edges: Vec<Value> = at
        .world
        .script
        .beads
        .iter()
        .flat_map(|b| {
            b.blocks
                .iter()
                .filter(|&on| ids.split(',').any(|i| i == on))
                .map(|on| json!({ "issue_id": b.id, "depends_on_id": on, "type": "blocks" }))
        })
        .collect();
    Some(Ok(json!({ "edges": edges }).to_string()))
}
