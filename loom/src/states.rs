//! `/api/states`: the ops pane's STATES section as JSON — every lifecycle state with its count,
//! edge rates and beads. Built from the same `lcview::View` the pane draws.

use cockpit_ops::lcview::View;
use serde_json::{json, Value};

fn edge_json(e: &cockpit_ops::lcview::SmEdge) -> Value {
    json!({ "event": e.event, "to": e.to, "rate_1h": e.rate_1h, "main": e.main })
}

fn bead_json(i: &cockpit_ops::lcview::Item) -> Value {
    json!({ "id": i.id, "title": i.title, "repo": i.repo, "age": i.age, "holds": i.holds, "prio": i.prio })
}

pub fn api_json(v: &View, age_s: i64) -> Value {
    let states: Vec<Value> = v
        .machine
        .iter()
        .map(|st| {
            json!({
                "name": st.name, "count": st.count, "detail": st.detail, "red": st.red, "no_rework_exit": st.no_rework_exit,
                "edges": st.edges.iter().map(edge_json).collect::<Vec<_>>(),
                "beads": st.beads.iter().map(bead_json).collect::<Vec<_>>(),
            })
        })
        .collect();
    json!({ "age_s": age_s, "terminal": v.terminal, "states": states })
}
