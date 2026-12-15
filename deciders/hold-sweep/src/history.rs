//! What the sweep makes of the store's prints: the beads a hold list names, the live hold and the
//! no-progress exits a bead's history says, and the open asks. An unreadable print is `Err`:
//! "cannot tell", never "nothing there".

use std::collections::BTreeMap;

use serde_json::Value;

use super::rule::{is_checkpoint, snooze_until, AskMail, Exit, Hold, Kind};

/// Who places the snooze that ends a session which moved nothing.
const NO_PROGRESS_ACTOR: &str = "dwarf";
/// Where a delivered ask's reminder goes: `mail send` files an operator ask and delivers it in one act.
const ASK_MAILBOX: &str = "operator";
pub const HISTORY_TAIL_LEN: usize = 8;
const TERMINAL_STATES: [&str; 4] = ["LANDED", "SUPERSEDED", "DROPPED", "DONE"];

fn field<'a>(v: &'a Value, k: &str) -> Option<&'a Value> {
    v.get(k).filter(|x| !x.is_null())
}

pub fn text(v: &Value, k: &str) -> Option<String> {
    match field(v, k)? {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

fn epoch(v: &Value, k: &str) -> Option<u64> {
    text(v, k)?
        .trim()
        .parse::<f64>()
        .ok()
        .filter(|f| *f >= 0.0)
        .map(|f| f as u64)
}

fn not_applied(e: &Value) -> bool {
    text(e, "applied").is_some_and(|a| a == "0" || a == "false")
}

fn events(history_json: &str) -> Result<Vec<Value>, String> {
    let v: Value = serde_json::from_str(history_json.trim())
        .map_err(|e| format!("spira-lc history: not JSON: {e}"))?;
    Ok(v.as_array()
        .ok_or("spira-lc history: not a JSON array")?
        .clone())
}

/// An event's name and the body its evidence carries under that name.
fn named(e: &Value) -> (String, Value) {
    let evidence = match field(e, "evidence") {
        Some(Value::String(s)) => serde_json::from_str::<Value>(s).unwrap_or(Value::Null),
        Some(other) => other.clone(),
        None => Value::Null,
    };
    let name = text(e, "event").unwrap_or_default();
    let body = evidence.get(&name).cloned().unwrap_or(Value::Null);
    (name, body)
}

fn same_kind(s: &str, k: Kind) -> bool {
    s.eq_ignore_ascii_case(k.as_str())
}

pub fn bead_ids(list_json: &str) -> Result<Vec<String>, String> {
    let v: Value = serde_json::from_str(list_json.trim())
        .map_err(|e| format!("spira-lc list: not JSON: {e}"))?;
    let rows = v.as_array().ok_or("spira-lc list: not a JSON array")?;
    Ok(rows.iter().filter_map(|r| text(r, "bead_id")).collect())
}

/// What the event log says about the live hold of `kind`: when and by whom it was placed, and
/// its reason text. A hold lifted since (or never recorded) is `None`.
pub fn live_hold_from_history(history_json: &str, kind: Kind) -> Result<Option<Hold>, String> {
    let mut live: Option<Hold> = None;
    for e in events(history_json)?.iter().filter(|e| !not_applied(e)) {
        let (name, body) = named(e);
        let hit = text(&body, "kind").is_some_and(|k| same_kind(&k, kind));
        match name.as_str() {
            "Hold" if hit => {
                live = Some(Hold {
                    bead: text(e, "lc_key").unwrap_or_default(),
                    kind,
                    since: epoch(e, "at"),
                    detail: text(&body, "detail"),
                    actor: text(e, "actor"),
                });
            }
            "Unhold" if hit => live = None,
            "Reply" | "AskWithdrawn" if kind == Kind::Ask => live = None,
            // The machine places this hold itself, with each tip it takes.
            "Submit" | "Resubmit" | "Restack" | "Absolve" | "AwaitMatch" if kind == Kind::Match => {
                live = Some(Hold {
                    bead: text(e, "lc_key").unwrap_or_default(),
                    kind,
                    since: epoch(e, "at"),
                    detail: None,
                    actor: text(e, "actor"),
                });
            }
            _ => {}
        }
    }
    Ok(live)
}

/// The claims on a bead that ended in a no-progress snooze since its last Submit or answer,
/// oldest first. A session the machinery could not judge leaves no snooze, so it is not here.
/// Empty while an ask on the bead is live.
pub fn exits_from_history(history_json: &str) -> Result<Vec<Exit>, String> {
    let (mut exits, mut ask_live) = (Vec::new(), false);
    for e in events(history_json)?.iter().filter(|e| !not_applied(e)) {
        let (name, body) = named(e);
        let kind = text(&body, "kind").unwrap_or_default();
        match name.as_str() {
            "Submit" => exits.clear(),
            "Reply" | "AskWithdrawn" => {
                exits.clear();
                ask_live = false;
            }
            "Hold" if same_kind(&kind, Kind::Ask) => ask_live = true,
            "Unhold" if same_kind(&kind, Kind::Ask) => ask_live = false,
            "Hold"
                if same_kind(&kind, Kind::Wait)
                    && text(e, "actor").is_some_and(|a| a == NO_PROGRESS_ACTOR) =>
            {
                let detail = text(&body, "detail").unwrap_or_default();
                if snooze_until(&detail).is_some() && !is_checkpoint(&detail) {
                    exits.push(Exit {
                        ended_at: epoch(e, "at").unwrap_or(0),
                        note: detail,
                    });
                }
            }
            _ => {}
        }
    }
    Ok(if ask_live { Vec::new() } else { exits })
}

/// True when the last applied event left the bead in a terminal state: the machine refuses
/// every Unhold there, so a hold it still lists is not the sweep's to lift.
pub fn ends_terminal(history_json: &str) -> Result<bool, String> {
    let all = events(history_json)?;
    let last = all.iter().rev().find(|e| !not_applied(e));
    Ok(last
        .and_then(|e| text(e, "to_state"))
        .is_some_and(|s| TERMINAL_STATES.iter().any(|t| s.eq_ignore_ascii_case(t))))
}

/// The newest open ask per work bead, from `spira-lc list-asks`; a dated ask is newer than an
/// undated one.
pub fn open_asks(list_asks_json: &str) -> Result<BTreeMap<String, AskMail>, String> {
    let v: Value = serde_json::from_str(list_asks_json).map_err(|e| format!("list-asks: {e}"))?;
    let rows = v.as_array().ok_or("list-asks: not an array")?;
    let mut out: BTreeMap<String, AskMail> = BTreeMap::new();
    for r in rows {
        let text = |k: &str| r[k].as_str().unwrap_or_default().to_string();
        if text("ask_id").is_empty() {
            return Err(format!("list-asks: row without ask_id: {r}"));
        }
        let bead = text("work_bead");
        if bead.is_empty() {
            continue;
        }
        let at = r["opened_at"]
            .as_i64()
            .or_else(|| {
                r["opened_at"]
                    .as_str()
                    .filter(|s| s.bytes().all(|b| b.is_ascii_digit()))?
                    .parse()
                    .ok()
            })
            .and_then(|t| u64::try_from(t).ok());
        if out.get(&bead).is_none_or(|m| at > m.delivered_at) {
            out.insert(
                bead,
                AskMail {
                    delivered_at: at,
                    mailbox: ASK_MAILBOX.to_string(),
                },
            );
        }
    }
    Ok(out)
}

/// The last events of a bead's history, one line each, for the note a poison sends.
pub fn history_tail(history_json: &str) -> String {
    let Ok(all) = events(history_json) else {
        return "(history unreadable)\n".into();
    };
    let start = all.len().saturating_sub(HISTORY_TAIL_LEN);
    all[start..]
        .iter()
        .map(|e| {
            format!(
                "  #{} {} {}->{} applied={} actor={} refusal={}\n",
                text(e, "seq").unwrap_or_default(),
                text(e, "event").unwrap_or_default(),
                text(e, "from_state").unwrap_or_default(),
                text(e, "to_state").unwrap_or_default(),
                text(e, "applied").unwrap_or_default(),
                text(e, "actor").unwrap_or_default(),
                text(e, "refusal").unwrap_or_else(|| "-".into()),
            )
        })
        .collect()
}
