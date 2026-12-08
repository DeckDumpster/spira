//! Reads of a bead's lifecycle history, as `spira-lc history <bead> --machine bead` answers it.

use serde_json::Value;
use spira_config::hold_diagnosis::Claim;

const HISTORY_LINES: usize = 60;

pub fn field<'a>(v: &'a Value, k: &str) -> Option<&'a Value> {
    v.get(k).filter(|x| !x.is_null())
}

pub fn text(v: &Value, k: &str) -> Option<String> {
    match field(v, k)? {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

pub fn epoch(v: &Value, k: &str) -> Option<u64> {
    text(v, k)?
        .trim()
        .parse::<f64>()
        .ok()
        .filter(|f| *f >= 0.0)
        .map(|f| f as u64)
}

/// Who places the snooze that ends a session which moved nothing.
pub const NO_PROGRESS_ACTOR: &str = "dwarf";

pub fn applied_events(history_json: &str) -> Result<Vec<Value>, String> {
    let v: Value = serde_json::from_str(history_json.trim())
        .map_err(|e| format!("spira-lc history: not JSON: {e}"))?;
    let events = v.as_array().ok_or("spira-lc history: not a JSON array")?;
    Ok(events
        .iter()
        .filter(|e| !text(e, "applied").is_some_and(|a| a == "0" || a == "false"))
        .cloned()
        .collect())
}

pub fn evidence_text(e: &Value) -> String {
    match field(e, "evidence") {
        Some(Value::String(s)) => s.clone(),
        Some(other) => other.to_string(),
        None => String::new(),
    }
}

/// The claims since the item's last Submit or answer, each with the note it ended on and its holder. A breaker counts the claims that ended in a no-progress
/// snooze; a poison counts every attempt.
pub fn claims_of(history_json: &str, breaker: bool) -> Result<Vec<Claim>, String> {
    let (mut claims, mut open): (Vec<Claim>, Option<Claim>) = (Vec::new(), None);
    for e in applied_events(history_json)? {
        let name = text(&e, "event").unwrap_or_default();
        let body = match field(&e, "evidence") {
            Some(Value::String(s)) => serde_json::from_str::<Value>(s).unwrap_or(Value::Null),
            Some(other) => other.clone(),
            None => Value::Null,
        }
        .get(&name)
        .cloned()
        .unwrap_or(Value::Null);
        match name.as_str() {
            "Submit" | "Reply" | "AskWithdrawn" => {
                claims.clear();
                open = None;
            }
            "Claim" => {
                if let Some(c) = open.take().filter(|_| !breaker) {
                    claims.push(c);
                }
                open = Some(Claim {
                    ended_at: epoch(&e, "at").unwrap_or(0),
                    note: "(no note recorded)".into(),
                    holder: text(&body, "holder").unwrap_or_else(|| "(unrecorded)".into()),
                });
            }
            "Hold" if text(&e, "actor").is_some_and(|a| a == NO_PROGRESS_ACTOR) => {
                let detail = text(&body, "detail").unwrap_or_default();
                let no_progress = crate::lc_state::snooze_until(&detail).is_some()
                    && !crate::lc_state::is_checkpoint(&detail);
                if let Some(mut c) = open.take().filter(|_| no_progress || !breaker) {
                    c.ended_at = epoch(&e, "at").unwrap_or(c.ended_at);
                    c.note = detail;
                    claims.push(c);
                }
            }
            _ => {}
        }
    }
    if let Some(c) = open.filter(|_| !breaker) {
        claims.push(c);
    }
    Ok(claims)
}

pub fn history_lines(history_json: &str) -> String {
    let Ok(events) = applied_events(history_json) else {
        return "(history unreadable)\n".into();
    };
    let start = events.len().saturating_sub(HISTORY_LINES);
    events[start..]
        .iter()
        .map(|e| {
            format!(
                "  #{} at {} {} {}->{} actor={} {}\n",
                text(e, "seq").unwrap_or_default(),
                text(e, "at").unwrap_or_default(),
                text(e, "event").unwrap_or_default(),
                text(e, "from_state").unwrap_or_default(),
                text(e, "to_state").unwrap_or_default(),
                text(e, "actor").unwrap_or_default(),
                evidence_text(e)
            )
        })
        .collect()
}
