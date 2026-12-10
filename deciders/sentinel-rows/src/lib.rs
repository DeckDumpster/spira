//! The lifecycle rows `spira-lc list --live` prints, read as the sentinel's detectors read them,
//! and the predicates over them that more than one detector shares. It decides nothing.

use std::collections::{BTreeMap, HashMap};

use serde_json::{Map, Value};

/// One lifecycle row, with the fields the detectors read.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LcRow {
    pub bead_id: String,
    pub state: String,
    pub tip: Option<String>,
    pub known_red: bool,
    /// Each prerequisite the row is stacked on, with the tip it was stacked at.
    pub stack_tips: BTreeMap<String, String>,
}

/// Dolt prints columns as strings, so a field is read as a string or as its native JSON type.
fn scalar(v: Option<&Value>) -> Option<String> {
    match v? {
        Value::Null => None,
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        Value::Bool(b) => Some(b.to_string()),
        other => Some(other.to_string()),
    }
}

/// The `stack` column: an object, or a string holding one.
fn stack_object(v: Option<&Value>) -> Map<String, Value> {
    match v {
        Some(Value::Object(m)) => m.clone(),
        Some(Value::String(s)) if !s.trim().is_empty() => match serde_json::from_str::<Value>(s) {
            Ok(Value::Object(m)) => m,
            _ => Map::new(),
        },
        _ => Map::new(),
    }
}

/// The rows a `list` printed; an answer that is not JSON is refused, one that is not a list has none.
pub fn parse_rows(printed: &str) -> Result<Vec<LcRow>, String> {
    let v: Value = serde_json::from_str(printed.trim())
        .map_err(|e| format!("spira-lc list: not JSON: {e}"))?;
    let Value::Array(rows) = v else {
        return Ok(Vec::new());
    };
    Ok(rows
        .iter()
        .map(|r| LcRow {
            bead_id: scalar(r.get("bead_id")).unwrap_or_default(),
            state: scalar(r.get("state")).unwrap_or_default(),
            tip: scalar(r.get("tip")).filter(|x| !x.is_empty()),
            known_red: matches!(scalar(r.get("known_red")).as_deref(), Some("1" | "true")),
            stack_tips: stack_object(r.get("stack"))
                .into_iter()
                .filter_map(|(k, t)| Some((k, t.as_str()?.to_string())))
                .collect(),
        })
        .filter(|r| !r.bead_id.is_empty())
        .collect())
}

/// A WORKING row stacked on a prerequisite's current tip while that prerequisite is known red:
/// `(bead, prereq, tip)`. A prerequisite whose tip moved, or that is not red, is not doomed.
pub fn doomed(rows: &[LcRow]) -> Vec<(String, String, String)> {
    let red: HashMap<&str, &str> = rows
        .iter()
        .filter(|r| r.known_red)
        .filter_map(|r| Some((r.bead_id.as_str(), r.tip.as_deref()?)))
        .collect();
    rows.iter()
        .filter(|r| r.state == "WORKING")
        .flat_map(|r| {
            r.stack_tips
                .iter()
                .filter(|(p, t)| red.get(p.as_str()) == Some(&t.as_str()))
                .map(|(p, t)| (r.bead_id.clone(), p.clone(), t.clone()))
        })
        .collect()
}
