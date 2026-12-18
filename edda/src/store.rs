//! The lifecycle store, through `spira-lc audits`: one entry per change, numbered by the store.

use crate::entry::{about_of, Class, Entry, STORE};
use serde::Deserialize;
use serde_json::{json, Value};

/// Runs one `spira-lc` read verb and returns what it printed.
pub type Lc<'a> = dyn Fn(&[&str]) -> Result<String, String> + 'a;

const PAGE: u64 = 1000;

#[derive(Clone, Debug, Deserialize)]
pub struct Audit {
    pub seq: u64,
    pub machine: String,
    pub lc_key: String,
    pub event: String,
    pub from_state: String,
    pub to_state: String,
    pub applied: bool,
    #[serde(default)]
    pub refusal: Value,
    #[serde(default)]
    pub evidence: Value,
    pub actor: String,
    /// Seconds since the epoch.
    pub at: u64,
    /// What asked for the change, as the store kept it; none for a change from before that.
    #[serde(default)]
    pub because: Option<String>,
}

#[derive(Deserialize)]
struct Page {
    rows: Vec<Audit>,
    #[serde(default)]
    next: Option<u64>,
}

fn page(lc: &Lc, after: u64, limit: u64) -> Result<Page, String> {
    let out = lc(&[
        "audits",
        "--after",
        &after.to_string(),
        "--limit",
        &limit.to_string(),
    ])?;
    serde_json::from_str(&out).map_err(|e| format!("spira-lc audits: {e}"))
}

pub fn head(lc: &Lc) -> Result<u64, String> {
    let out = lc(&["event-seq", "--head"])?;
    serde_json::from_str::<Value>(&out)
        .ok()
        .and_then(|v| v["seq"].as_u64())
        .ok_or_else(|| format!("spira-lc event-seq --head answered {out:?}"))
}

/// The first audit past `after`, or none.
fn first_after(lc: &Lc, mut after: u64) -> Result<Option<Audit>, String> {
    loop {
        let p = page(lc, after, 1)?;
        match (p.rows.into_iter().next(), p.next) {
            (Some(row), _) => return Ok(Some(row)),
            (None, Some(next)) if next > after => after = next,
            _ => return Ok(None),
        }
    }
}

/// The first change at or after `secs`. This is the only use of a clock in choosing a point.
pub fn first_at(lc: &Lc, secs: u64) -> Result<Option<Audit>, String> {
    let (mut lo, mut hi) = (0, head(lc)?);
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        match first_after(lc, mid)? {
            Some(a) if a.at < secs => lo = a.seq,
            _ => hi = mid,
        }
    }
    Ok(first_after(lc, lo)?.filter(|a| a.at >= secs))
}

/// Every audit of the changes `from..=to`.
pub fn audits(lc: &Lc, from: u64, to: u64) -> Result<Vec<Audit>, String> {
    let mut out: Vec<Audit> = Vec::new();
    let mut after = from.saturating_sub(1);
    loop {
        let p = page(lc, after, PAGE)?;
        let full = p.rows.len() as u64 == PAGE;
        let last = p.rows.last().map(|a| a.seq);
        let past = last.is_some_and(|s| s > to);
        let mut rows = p.rows;
        // A full page may end inside a change: leave that change for the next read.
        let resume = match last {
            Some(last) if full && !past && rows[0].seq < last => {
                rows.retain(|a| a.seq < last);
                Some(last - 1)
            }
            Some(last) if full => Some(last),
            _ => p.next,
        };
        out.extend(rows.into_iter().filter(|a| a.seq >= from && a.seq <= to));
        match resume {
            Some(next) if !past && next > after && next < to => after = next,
            _ => return Ok(out),
        }
    }
}

const NAMED: [&str; 7] = [
    "bead_id",
    "batch_id",
    "tip",
    "merge_sha",
    "sha",
    "head",
    "holder",
];

fn named(evidence: &Value, out: &mut Vec<String>) {
    match evidence {
        Value::Object(o) => {
            for (k, v) in o {
                match v.as_str() {
                    Some(s) if NAMED.contains(&k.as_str()) => out.push(s.to_string()),
                    _ => named(v, out),
                }
            }
        }
        Value::Array(a) => a.iter().for_each(|v| named(v, out)),
        _ => {}
    }
}

/// One entry per change: a transaction's audits are one thing the store did.
pub fn entries(audits: &[Audit]) -> Vec<Entry> {
    audits
        .chunk_by(|a, b| a.seq == b.seq)
        .map(|change| {
            let rev = change[0].seq;
            let mut about = Vec::new();
            let rows: Vec<Value> = change
                .iter()
                .map(|a| {
                    about.push(a.lc_key.clone());
                    named(&a.evidence, &mut about);
                    json!({
                        "machine": a.machine, "key": a.lc_key, "event": a.event,
                        "from": a.from_state, "to": a.to_state, "applied": a.applied,
                        "refusal": a.refusal, "evidence": a.evidence,
                    })
                })
                .collect();
            let refused = change.iter().all(|a| !a.applied);
            Entry {
                id: format!("{STORE}:{rev}"),
                class: if refused { Class::Decided } else { Class::Done },
                because: change[0]
                    .because
                    .iter()
                    .map(|b| crate::askers::entry_of(b))
                    .collect(),
                seen: Some(rev),
                at: Some(change[0].at * 1000),
                who: change[0].actor.clone(),
                about: about_of(about),
                what: json!({"kind": if refused { "refusal" } else { "change" }, "rows": rows}),
                writer: STORE.into(),
                n: rev,
            }
        })
        .collect()
}

fn last_states<'a>(audits: &'a [Audit], machine: &str) -> Vec<&'a Audit> {
    let mut last = std::collections::BTreeMap::new();
    let applied = audits.iter().filter(|a| a.applied && a.machine == machine);
    applied.for_each(|a| {
        last.insert(a.lc_key.as_str(), a);
    });
    last.into_values().collect()
}

/// What was live when the edda opens, from the changes before it.
#[derive(Debug, Default, PartialEq, Eq, serde::Serialize)]
pub struct Live {
    pub items: Vec<String>,
    pub sessions: Vec<String>,
    pub rounds: Vec<String>,
}

pub fn live(before: &[Audit]) -> Live {
    const ITEM: [&str; 5] = ["WORKING", "SUBMITTED", "CERTIFIED", "IN_DELIVERY", "REWORK"];
    const ROUND: [&str; 5] = ["OPEN", "CI_RUNNING", "GREEN", "ATTRIBUTING", "REBUILDING"];
    let mut live = Live::default();
    for a in last_states(before, "bead") {
        if !ITEM.contains(&a.to_state.as_str()) {
            continue;
        }
        live.items.push(format!("{} {}", a.lc_key, a.to_state));
        if a.to_state == "WORKING" {
            live.sessions.push(format!("{} on {}", a.actor, a.lc_key));
        }
    }
    live.rounds = last_states(before, "batch")
        .into_iter()
        .filter(|a| ROUND.contains(&a.to_state.as_str()))
        .map(|a| format!("{} {}", a.lc_key, a.to_state))
        .collect();
    live
}

/// The rounds `item` was a member of, so that what a round did concerns its members.
pub fn rounds_of(entries: &[Entry], item: &str) -> Vec<String> {
    let rows = entries
        .iter()
        .filter(|e| e.writer == STORE && e.about.iter().any(|a| a == item))
        .filter_map(|e| e.what["rows"].as_array())
        .flatten();
    let mut out: Vec<String> = rows
        .filter_map(|r| {
            r["evidence"]["Cut"]["batch_id"]
                .as_str()
                .or_else(|| (r["machine"] == "batch").then(|| r["key"].as_str())?)
        })
        .map(str::to_string)
        .collect();
    out.sort();
    out.dedup();
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use spira_test_id::test_id;

    #[test_id(t0u5bge)]
    #[test]
    fn a_change_split_across_two_pages_is_read_once_and_whole() {
        // 999 changes of one row each, then one change of three rows that a page cuts.
        let rows: Vec<Value> = (1..1000)
            .chain([1000, 1000, 1000])
            .map(|seq| {
                json!({"seq": seq, "machine": "bead", "lc_key": "it-1", "event": "E",
                       "from_state": "A", "to_state": "B", "applied": true, "actor": "a", "at": seq})
            })
            .collect();
        let lc = |argv: &[&str]| {
            let after: u64 = argv[2].parse().unwrap();
            let limit: usize = argv[4].parse().unwrap();
            let page: Vec<&Value> = rows
                .iter()
                .filter(|r| r["seq"].as_u64() > Some(after))
                .take(limit)
                .collect();
            Ok(json!({ "rows": page }).to_string())
        };
        let got = entries(&audits(&lc, 1, 1000).unwrap());
        assert_eq!(got.len(), 1000);
        assert_eq!(got[999].id, "store:1000");
        assert_eq!(got[999].what["rows"].as_array().unwrap().len(), 3);
    }

    #[test_id(tc5m2xe)]
    #[test]
    fn a_change_names_what_asked_for_it_as_an_entry_and_an_old_change_names_none() {
        let audit = |seq, because: Option<&str>| Audit {
            seq,
            machine: "bead".into(),
            lc_key: "it-1".into(),
            event: "E".into(),
            from_state: "A".into(),
            to_state: "B".into(),
            applied: true,
            refusal: Value::Null,
            evidence: Value::Null,
            actor: "d".into(),
            at: seq,
            because: because.map(String::from),
        };
        let asked = "local/watch.x/x.tick/17/4/t/1";
        let got = entries(&[
            audit(1, None),
            audit(2, Some("work:call-1")),
            audit(3, Some(asked)),
        ]);
        assert!(got[0].because.is_empty());
        assert_eq!(got[1].because, ["work:call-1"]);
        assert_eq!(got[2].because, [crate::scheduler::entry_id(asked)]);
        let none: Audit = serde_json::from_value(json!({
            "seq": 1, "machine": "bead", "lc_key": "k", "event": "E", "from_state": "A",
            "to_state": "B", "applied": true, "actor": "d", "at": 1
        }))
        .unwrap();
        assert_eq!(none.because, None, "a row from before this reads as it did");
    }

    #[test_id(tw8d5ak)]
    #[test]
    fn what_was_live_and_which_rounds_an_item_was_in_come_from_the_changes() {
        let audit = |seq, machine: &str, key: &str, to: &str, evidence: Value| Audit {
            seq,
            machine: machine.into(),
            lc_key: key.into(),
            event: "E".into(),
            from_state: "X".into(),
            to_state: to.into(),
            applied: true,
            refusal: Value::Null,
            evidence,
            actor: "d".into(),
            at: seq,
            because: None,
        };
        let cut = json!({"Cut": {"batch_id": "round-1"}});
        let changes = [
            audit(1, "bead", "it-1", "WORKING", Value::Null),
            audit(2, "bead", "it-2", "LANDED", Value::Null),
            audit(3, "batch", "round-1", "CI_RUNNING", Value::Null),
            audit(4, "delivery", "it-1", "BATCHED", cut),
        ];
        let got = live(&changes);
        assert_eq!(got.items, ["it-1 WORKING"]);
        assert_eq!(got.sessions, ["d on it-1"]);
        assert_eq!(got.rounds, ["round-1 CI_RUNNING"]);
        assert_eq!(rounds_of(&entries(&changes), "it-1"), ["round-1"]);
        assert_eq!(first_at(&fake(&changes), 3).unwrap().unwrap().seq, 3);
        assert!(first_at(&fake(&changes), 9).unwrap().is_none());
    }

    fn fake(changes: &[Audit]) -> impl Fn(&[&str]) -> Result<String, String> + '_ {
        move |argv| {
            if argv[0] == "event-seq" {
                return Ok(json!({"seq": changes.last().map_or(0, |a| a.seq)}).to_string());
            }
            let after: u64 = argv[2].parse().unwrap();
            let rows: Vec<Value> = changes
                .iter()
                .filter(|a| a.seq > after)
                .take(argv[4].parse().unwrap())
                .map(|a| {
                    json!({"seq": a.seq, "machine": a.machine, "lc_key": a.lc_key,
                           "event": a.event, "from_state": a.from_state,
                           "to_state": a.to_state, "applied": true, "actor": a.actor, "at": a.at})
                })
                .collect();
            Ok(json!({ "rows": rows }).to_string())
        }
    }
}
