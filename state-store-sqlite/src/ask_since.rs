//! Gives every ask-held lifecycle record its `ask_since` from the audits in its history.
//! Run in Rust after the day files are open, because SQL on the main file cannot see them.
//! The scan runs once per store: it holds the writer for the whole of `lifecycle/`.

use rusqlite::{params, Connection};
use serde_json::Value;
use state_store::{events_key, Backend, Result};

use crate::{db, exec, meta, set_meta, SqliteBackend};

const CANDIDATES: &str = "SELECT substr(CAST(key AS TEXT), 11) FROM latest
    WHERE key >= CAST('lifecycle/' AS BLOB) AND key < CAST('lifecycle0' AS BLOB)
      AND instr(substr(CAST(key AS TEXT), 11), '/') = 0
      AND json_valid(CAST(value AS TEXT))
      AND json_type(CAST(value AS TEXT), '$.data.holds') = 'array'
      AND json_type(CAST(value AS TEXT), '$.data.ask_since') IS NULL
      AND EXISTS (SELECT 1 FROM json_each(CAST(latest.value AS TEXT), '$.data.holds') AS j WHERE j.value = 'Ask')
    ORDER BY key";

const PAGE: usize = 500;

/// Set in `meta` once a fill has committed.
const FILLED: &str = "ask_since_filled";

/// For a load that writes rows as given: the next open fills again.
pub(crate) fn unmark(conn: &Connection) -> Result<()> {
    exec(conn, "DELETE FROM meta WHERE name = ?1", [FILLED]).map(drop)
}

/// `None` once the store is marked filled, and then nothing is scanned.
fn candidates(b: &SqliteBackend) -> Result<Option<Vec<String>>> {
    let w = b.0.writer.lock();
    if meta(&w.conn, FILLED)?.is_some() {
        return Ok(None);
    }
    let mut stmt = w.conn.prepare(CANDIDATES).map_err(db)?;
    let rows = stmt.query_map([], |r| r.get::<_, String>(0)).map_err(db)?;
    rows.collect::<std::result::Result<_, _>>()
        .map(Some)
        .map_err(db)
}

fn raised_at(a: &Value, id: &str) -> Option<i64> {
    let ok = a["machine"] == "bead"
        && a["event"] == "Hold"
        && a["applied"] == true
        && a["lc_key"] == id
        && a["evidence"]["Hold"]["kind"] == "Ask";
    if ok {
        a["at"].as_i64()
    } else {
        None
    }
}

fn parse(v: &[u8]) -> Value {
    serde_json::from_slice(v).unwrap_or(Value::Null)
}

/// The newest applied Ask raise in `id`'s history, as `(at, main)`.
fn newest_raise(b: &SqliteBackend, id: &str, head: u64) -> Result<Option<(i64, u64)>> {
    let prefix = format!("history/{id}/");
    let mut best: Option<(i64, u64)> = None;
    let mut after: Option<String> = None;
    loop {
        let page = b.range(&prefix, after.as_deref(), PAGE, head)?;
        let Some((last, _)) = page.last() else { break };
        after = Some(last.clone());
        let full = page.len() == PAGE;
        let mut pending = Vec::new();
        for (_, ver) in &page {
            let data = parse(&ver.value)["data"].clone();
            let main = ver.mod_rev.main;
            if data["seq"].is_null() {
                pending.push(main);
            } else if let Some(at) = raised_at(&data["audit"], id) {
                best = best.max(Some((at, main)));
            }
        }
        let keys: Vec<String> = pending.iter().map(|m| events_key(*m)).collect();
        let refs: Vec<&str> = keys.iter().map(String::as_str).collect();
        for (main, ev) in pending.iter().zip(b.get_many(&refs, head)?) {
            let Some(ev) = ev else { continue };
            let data = parse(&ev.value)["data"].clone();
            let branch = if data["refused"] == true {
                "else"
            } else {
                "then"
            };
            for a in data["evidence"][branch].as_array().into_iter().flatten() {
                if let Some(at) = raised_at(a, id) {
                    best = best.max(Some((at, *main)));
                }
            }
        }
        if !full {
            break;
        }
    }
    Ok(best)
}

/// Fills `ask_since` on each ask-held record lacking it, and returns the ids no applied Ask
/// hold could be found for; those records stay as they were. Does nothing on a store already
/// filled.
pub(crate) fn fill(b: &SqliteBackend) -> Result<Vec<String>> {
    let Some(ids) = candidates(b)? else {
        return Ok(Vec::new());
    };
    let head = b.head()?;
    let (mut found, mut unfilled) = (Vec::new(), Vec::new());
    for id in &ids {
        match newest_raise(b, id, head)? {
            Some((at, _)) => found.push((id.as_str(), at)),
            None => unfilled.push(id.clone()),
        }
    }
    {
        let mut w = b.0.writer.lock();
        let tx = w.conn.transaction().map_err(db)?;
        for (id, at) in &found {
            let key = format!("lifecycle/{id}");
            exec(
                &tx,
                "UPDATE latest SET value = CAST(json_set(CAST(value AS TEXT), '$.data.ask_since', ?2) AS BLOB) WHERE key = ?1",
                params![key.as_bytes(), at],
            )?;
            exec(
                &tx,
                "UPDATE versions SET value = l.value FROM latest AS l
                 WHERE l.key = versions.key AND l.main = versions.main AND l.key = ?1 AND versions.value IS NOT l.value",
                params![key.as_bytes()],
            )?;
        }
        set_meta(&tx, FILLED, 1)?;
        tx.commit().map_err(db)?;
    }
    Ok(unfilled)
}

pub(crate) fn warning(unfilled: &[String]) -> Option<String> {
    (!unfilled.is_empty()).then(|| {
        format!(
            "ask_since: {} ask-held record(s) have no applied Ask hold in their history and stay without ask_since: {}",
            unfilled.len(),
            unfilled.join(", ")
        )
    })
}
