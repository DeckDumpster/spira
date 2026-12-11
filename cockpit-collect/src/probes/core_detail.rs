//! `core_detail_keys` — the slow-tier AWAITING-CI counts the watchtower sweep reads.

use super::{inputs, push, Cfg, Kv};
use crate::io;
use crate::quoting::parse_iso8601;
use serde_json::Value;
use spira_config::nonwork::{self, Kind};

pub fn core_detail_keys(cfg: &Cfg) -> Kv {
    awaiting_ci_keys(gate_rows(), cfg.ci_park_max, io::now())
}

fn gate_rows() -> Option<Vec<Value>> {
    let raw = io::content(&["gate", "list", "--json"])?;
    let t = raw.trim();
    if t.is_empty() {
        return Some(vec![]);
    }
    serde_json::from_str::<Value>(t).ok().map(|v| match v {
        Value::Null => vec![],
        Value::Array(a) => a,
        other => vec![other],
    })
}

/// `ci_max` of `0` disables the deadline; a park is overdue from `ci_max` seconds old, and the
/// first such time still to come is the answer's [`inputs::DUE`]. A park whose `created_at` cannot be parsed is overdue
/// regardless, being a data fault and not a timing one.
fn awaiting_ci_keys(rows: Option<Vec<Value>>, ci_max: i64, now: i64) -> Kv {
    let mut out = Kv::new();
    let Some(rows) = rows else {
        for k in ["SP_AWAITING_N", "SP_AWAITING_STUCK", "SP_AWAITING_AGE"] {
            push(&mut out, k, "?");
        }
        return out;
    };
    let mut gated: Vec<&Value> = rows
        .iter()
        .filter(|i| {
            !nonwork::row_closed(Kind::Hold, i)
                && i.get("await_type").and_then(Value::as_str) == Some("gh:run")
        })
        .collect();
    gated.sort_by_key(|i| {
        i.get("created_at")
            .and_then(Value::as_str)
            .and_then(parse_iso8601)
            .unwrap_or(now)
    });

    let (mut watch, mut stuck) = (0, 0);
    let mut due: Option<i64> = None;
    let mut age = "-".to_string();
    for (n, i) in gated.iter().take(20).enumerate() {
        let t = i
            .get("created_at")
            .and_then(Value::as_str)
            .and_then(parse_iso8601);
        if n == 0 {
            age = t.map_or_else(|| "?".to_string(), |t| t.to_string());
        }
        if t.is_none_or(|t| ci_max > 0 && (now - t) >= ci_max) {
            stuck += 1;
        } else {
            watch += 1;
            if let Some(at) = t.filter(|_| ci_max > 0).map(|t| t + ci_max) {
                due = Some(due.map_or(at, |d| d.min(at)));
            }
        }
    }
    push(&mut out, "SP_AWAITING_N", watch.to_string());
    push(&mut out, "SP_AWAITING_STUCK", stuck.to_string());
    push(&mut out, "SP_AWAITING_AGE", age);
    if let Some(at) = due {
        push(&mut out, inputs::DUE, at.to_string());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn gate(id: &str, created: &str) -> Value {
        serde_json::json!({"id": id, "await_type": "gh:run", "created_at": created})
    }

    fn get<'a>(kv: &'a Kv, k: &str) -> &'a str {
        kv.iter()
            .find(|(n, _)| n == k)
            .map_or("absent", |(_, v)| v.as_str())
    }

    #[test_id(tkb447n)]
    #[test]
    fn awaiting_ci_counts_the_parks_within_and_past_the_deadline_and_dates_the_oldest() {
        let now = parse_iso8601("2026-01-01T01:00:00Z").unwrap();
        let rows = vec![
            gate("g-new", "2026-01-01T00:59:00Z"),
            gate("g-old", "2026-01-01T00:00:00Z"),
        ];
        let kv = awaiting_ci_keys(Some(rows.clone()), 600, now);
        assert_eq!(
            (get(&kv, "SP_AWAITING_N"), get(&kv, "SP_AWAITING_STUCK")),
            ("1", "1")
        );
        assert_eq!(
            get(&kv, "SP_AWAITING_AGE"),
            parse_iso8601("2026-01-01T00:00:00Z").unwrap().to_string()
        );
        let kv = awaiting_ci_keys(Some(rows), 0, now);
        assert_eq!(
            (get(&kv, "SP_AWAITING_N"), get(&kv, "SP_AWAITING_STUCK")),
            ("2", "0"),
            "0 disables the deadline"
        );
        assert_eq!(awaiting_ci_keys(Some(vec![]), 600, now).len(), 3);
    }

    #[test_id(tt2ubbq)]
    #[test]
    fn a_park_inside_its_deadline_names_the_second_it_turns_overdue() {
        let now = parse_iso8601("2026-01-01T01:00:00Z").unwrap();
        let rows = vec![
            gate("g-newer", "2026-01-01T00:59:00Z"),
            gate("g-over", "2026-01-01T00:00:00Z"),
            gate("g-next", "2026-01-01T00:55:00Z"),
        ];
        let due = parse_iso8601("2026-01-01T01:05:00Z").unwrap();
        let kv = awaiting_ci_keys(Some(rows.clone()), 600, now);
        assert_eq!(get(&kv, inputs::DUE), due.to_string());
        let kv = awaiting_ci_keys(Some(rows), 600, due);
        assert_eq!(get(&kv, "SP_AWAITING_STUCK"), "2", "overdue at that second");
        assert_eq!(get(&kv, inputs::DUE), (due + 240).to_string());
        let past = vec![gate("g-over", "2026-01-01T00:00:00Z")];
        assert_eq!(
            get(&awaiting_ci_keys(Some(past), 600, now), inputs::DUE),
            "absent"
        );
    }

    #[test_id(t3dmvuf)]
    #[test]
    fn awaiting_ci_names_exactly_the_three_keys_the_sweep_reads_and_is_unknown_when_unread() {
        let kv = awaiting_ci_keys(None, 600, 0);
        assert_eq!(
            kv.iter().map(|(k, _)| k.as_str()).collect::<Vec<_>>(),
            ["SP_AWAITING_N", "SP_AWAITING_STUCK", "SP_AWAITING_AGE"]
        );
        assert!(kv.iter().all(|(_, v)| v == "?"));
    }
}
