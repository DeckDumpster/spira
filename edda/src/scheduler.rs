//! The scheduler's event history in VictoriaLogs. An event names at most one cause. A record
//! that names its writer is ordered by that writer's numbers as well; one written before
//! writers were named stands alone, ordered by its cause.

use crate::entry::{about_of, words, Class, Entry};
use serde_json::{json, Value};
use spira_otel::vlogs::{EventRecord, Logs, Select};
use std::collections::HashSet;
use std::time::Duration;

const DEADLINE: Duration = Duration::from_secs(60);
const PREFIX: &str = "sched:";
/// Under the store's limit on a query's length; ids carry their whole chain and run long.
const QUERY_BYTES: usize = 12_000;
/// Times a chain of causes is followed back before the read stops asking.
const HOPS: usize = 64;
/// How long after the span a turn's commit is looked for: a bound on the read, never an order.
const COMMIT_SLACK_SECS: u64 = 600;
const STARTED: &str = "writer.started";
const COMMITTED: &str = "turn.committed";
const START_PREFIX: &str = "sched:start/";

fn digest(s: &str) -> u32 {
    // FNV-1a: an id printed by one run must be found by the next.
    s.bytes().fold(0x811c_9dc5, |h, b| {
        (h ^ u32::from(b)).wrapping_mul(0x0100_0193)
    })
}

/// An event id carries the whole chain that led to it, too long to read or type. Its entry id
/// keeps the root `<millis>/<n>`, which finds it again, and a digest of the whole.
pub fn entry_id(event_id: &str) -> String {
    let parts: Vec<&str> = event_id.splitn(6, '/').collect();
    let number = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    match parts.as_slice() {
        [_, _, _, ms, n, ..] if number(ms) => {
            let n = n.split('>').next().unwrap_or(n);
            format!("{PREFIX}{ms}/{n}#{:08x}", digest(event_id))
        }
        _ => format!("{PREFIX}{event_id}"),
    }
}

/// The ids an id was built from, itself included: each cut at a separator past the root.
fn chain(event_id: &str) -> impl Iterator<Item = String> + '_ {
    let cuts = event_id.match_indices(['/', '>']).map(|(at, _)| at).skip(4);
    cuts.chain([event_id.len()])
        .map(|at| event_id[..at].to_string())
}

fn class_of(kind: &str) -> Class {
    match kind {
        "effect.requested" => Class::Asked,
        // A deadline passing is the scheduler giving up, not an answer.
        "effect.succeeded" | "effect.failed" => Class::Answered,
        "unit.ran" => Class::Done,
        "forge.changed" | "work.submitted" => Class::CameIn,
        k if k.ends_with(".heard") || k.ends_with(".arrived") => Class::CameIn,
        _ => Class::Decided,
    }
}

/// Such an entry is about one item only as a link in another's chain.
pub fn snapshot(kind: &str) -> bool {
    kind.ends_with(".state")
}

fn values_name(v: &Value, known: &HashSet<String>, out: &mut Vec<String>) {
    match v {
        Value::String(s) => out.extend(words(s).filter(|w| known.contains(*w)).map(str::to_string)),
        Value::Array(a) => a.iter().for_each(|v| values_name(v, known, out)),
        Value::Object(o) => o.values().for_each(|v| values_name(v, known, out)),
        _ => {}
    }
}

/// The turns of the scheduler's writers that were committed, over the clocks the read covered.
pub struct Turns {
    from_ms: u64,
    committed: HashSet<String>,
}

fn millis(time: &str) -> Option<u64> {
    let t = time.parse::<jiff::Timestamp>().ok()?;
    u64::try_from(t.as_millisecond()).ok()
}

fn turn_of(r: &EventRecord, turns: Option<&Turns>) -> Option<&'static str> {
    if r.memory_only == "true" {
        return Some("memory only");
    }
    let turns = turns.filter(|_| !r.writer.is_empty())?;
    if millis(&r.time)? < turns.from_ms {
        return None;
    }
    Some(if turns.committed.contains(&r.event_id) {
        "committed"
    } else {
        "not committed"
    })
}

fn started(r: &EventRecord) -> Entry {
    let id = format!("{START_PREFIX}{}", r.writer);
    let body = serde_json::from_str::<Value>(&r.body).unwrap_or_else(|_| r.body.clone().into());
    Entry {
        writer: format!("{PREFIX}{}", r.writer),
        n: r.n.parse().unwrap_or(0),
        class: Class::Done,
        because: Vec::new(),
        seen: None,
        at: millis(&r.time),
        who: format!("scheduler {}", r.stream),
        about: Vec::new(),
        what: json!({"kind": STARTED, "writer": r.writer, "body": body}),
        id,
    }
}

pub fn entry(r: &EventRecord, known: &HashSet<String>, turns: Option<&Turns>) -> Option<Entry> {
    if r.message == STARTED && !r.writer.is_empty() {
        return Some(started(r));
    }
    if r.event_id.is_empty() {
        return None;
    }
    let body = serde_json::from_str::<Value>(&r.body).unwrap_or_else(|_| r.body.clone().into());
    let id = entry_id(&r.event_id);
    // A task's saved state, and a map keyed by item, name many items and concern none of them
    // in particular; `bead_id` is only the first id the shipper found.
    let mut about = Vec::new();
    if !snapshot(&r.message) {
        values_name(&body, known, &mut about);
    }
    let because = (!r.cause.is_empty()).then(|| entry_id(&r.cause));
    let mut what = json!({"kind": r.message, "event_id": r.event_id, "body": body});
    if let Some(turn) = turn_of(r, turns) {
        what["turn"] = turn.into();
    }
    let writer = match r.writer.is_empty() {
        true => id.clone(),
        false => format!("{PREFIX}{}", r.writer),
    };
    Some(Entry {
        writer,
        n: r.n.parse().unwrap_or(0),
        class: class_of(&r.message),
        because: because.into_iter().collect(),
        seen: None,
        at: r
            .time
            .parse::<jiff::Timestamp>()
            .ok()
            .and_then(|t| u64::try_from(t.as_millisecond()).ok()),
        who: format!("scheduler {}", r.stream),
        about: about_of(about),
        what,
        id,
    })
}

fn quoted(s: &str) -> String {
    Value::from(s).to_string()
}

fn read(
    logs: &Logs,
    filter: &str,
    between: Option<(&str, &str)>,
) -> Result<Vec<EventRecord>, String> {
    let mut select = Select::query(filter).time_limit(DEADLINE);
    if let Some((start, end)) = between {
        select = select.between(start, Some(end));
    }
    logs.event_records(&select, DEADLINE)
        .map_err(|e| e.to_string())
}

/// The records of the scheduler from `start` to before `end`, both RFC 3339: its events, and
/// each writer's starts and commits.
pub fn span(logs: &Logs, start: &str, end: &str) -> Result<Vec<EventRecord>, String> {
    read(logs, "event_id:* or writer:*", Some((start, end)))
}

/// Which of the events of `records` were committed, from the writers' records of their turns
/// to `slack` after `end`. A record before `start` is not covered, and says nothing.
pub fn turns(
    logs: &Logs,
    records: &[EventRecord],
    start: (&str, u64),
    end: u64,
) -> Result<Turns, String> {
    let writers: std::collections::BTreeSet<&str> = records
        .iter()
        .map(|r| r.writer.as_str())
        .filter(|w| !w.is_empty())
        .collect();
    let mut committed = HashSet::new();
    if !writers.is_empty() {
        let list: Vec<String> = writers.iter().map(|w| quoted(w)).collect();
        let upto = jiff::Timestamp::from_second(
            i64::try_from(end + COMMIT_SLACK_SECS).map_err(|e| e.to_string())?,
        )
        .map_err(|e| e.to_string())?
        .to_string();
        let filter = format!("_msg:={} writer:in({})", quoted(COMMITTED), list.join(","));
        for r in read(logs, &filter, Some((start.0, &upto)))? {
            let ids: Vec<String> = serde_json::from_str(&r.body).unwrap_or_default();
            committed.extend(ids);
        }
    }
    Ok(Turns {
        from_ms: start.1 * 1000,
        committed,
    })
}

/// Each writer that lost records, and how many: the numbers missing between its first and last
/// of `records`, which must be the records of one read of a span.
pub fn lost(records: &[EventRecord]) -> Vec<(String, u64)> {
    let mut by: std::collections::BTreeMap<&str, std::collections::BTreeSet<u64>> =
        Default::default();
    for r in records.iter().filter(|r| !r.writer.is_empty()) {
        if let Ok(n) = r.n.parse() {
            by.entry(&r.writer).or_default().insert(n);
        }
    }
    by.into_iter()
        .filter_map(|(w, ns)| {
            let (first, last) = (*ns.first()?, *ns.last()?);
            let missing = last - first + 1 - u64::try_from(ns.len()).ok()?;
            (missing > 0).then(|| (w.to_string(), missing))
        })
        .collect()
}

/// The events that may be the one an entry id names; the caller keeps the one whose id it is.
pub fn find(logs: &Logs, id: &str) -> Result<Vec<EventRecord>, String> {
    if let Some(writer) = id.strip_prefix(START_PREFIX) {
        let filter = format!("_msg:={} writer:={}", quoted(STARTED), quoted(writer));
        return read(logs, &filter, None);
    }
    let rest = id.strip_prefix(PREFIX).unwrap_or(id);
    let filter = match rest.split_once('#') {
        Some((root, _)) if root.bytes().all(|b| b.is_ascii_digit() || b == b'/') => {
            let pattern = format!("^[^/]*/[^/]*/[^/]*/{root}(/|>|$)");
            format!("event_id:~{}", quoted(&pattern))
        }
        _ => format!("event_id:={}", quoted(rest)),
    };
    read(logs, &filter, None)
}

fn filters(ids: &[String]) -> Vec<String> {
    let mut lists: Vec<String> = Vec::new();
    for id in ids.iter().map(|i| quoted(i)) {
        match lists.last_mut() {
            Some(list) if list.len() + id.len() < QUERY_BYTES => {
                list.push(',');
                list.push_str(&id);
            }
            _ => lists.push(id),
        }
    }
    lists
        .into_iter()
        .map(|l| format!("event_id:in({l})"))
        .collect()
}

fn by_event_id(logs: &Logs, ids: &[String]) -> Result<Vec<EventRecord>, String> {
    let mut out = Vec::new();
    for filter in filters(ids) {
        out.extend(read(logs, &filter, None)?);
    }
    Ok(out)
}

/// The id the engine gives a request's outcome: a long one is cut and given a digest.
fn outcome_of(request: &str) -> String {
    runtime::event::derive_id(format!("{request}/outcome"))
}

/// Adds the causes the read span left out, and the answers to what it saw asked, so that what
/// is counted missing is missing from the history and not merely from the read.
pub fn close(logs: &Logs, records: &mut Vec<EventRecord>) -> Result<(), String> {
    let mut have: HashSet<String> = records.iter().map(|r| r.event_id.clone()).collect();
    let answers: Vec<String> = records
        .iter()
        .filter(|r| r.message == "effect.requested")
        .map(|r| outcome_of(&r.event_id))
        .filter(|id| !have.contains(id))
        .collect();
    let mut wanted = answers;
    wanted.extend(records.iter().map(|r| r.cause.clone()));
    let mut asked = HashSet::new();
    for _ in 0..HOPS {
        let whole: Vec<String> = wanted.iter().flat_map(|id| chain(id)).collect();
        wanted = whole;
        wanted.retain(|id| !id.is_empty() && !have.contains(id) && !asked.contains(id));
        wanted.sort();
        wanted.dedup();
        asked.extend(wanted.iter().cloned());
        if wanted.is_empty() {
            break;
        }
        let found = by_event_id(logs, &wanted)?;
        wanted = found.iter().map(|r| r.cause.clone()).collect();
        for r in found {
            if have.insert(r.event_id.clone()) {
                records.push(r);
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use spira_test_id::test_id;

    fn record(id: &str, kind: &str, cause: &str) -> EventRecord {
        EventRecord {
            time: "2030-01-02T03:04:05.5Z".into(),
            message: kind.into(),
            event_id: id.into(),
            cause: cause.into(),
            stream: "watch.x".into(),
            bead_id: "it-1".into(),
            body: r#"{"done":"it-2","alive":{"it-3":true}}"#.into(),
            ..EventRecord::default()
        }
    }

    #[test_id(ti9yqh7)]
    #[test]
    fn an_outcome_is_answered_because_of_what_was_asked() {
        let asked = "local/watch.x/x.tick/17/4/t/1";
        let e = entry(
            &record(&format!("{asked}/outcome"), "effect.succeeded", asked),
            &HashSet::from(["it-2".to_string(), "it-3".to_string()]),
            None,
        )
        .unwrap();
        assert!(e.id.starts_with("sched:17/4#"), "{}", e.id);
        assert_eq!(e.because, [entry_id(asked)]);
        assert_ne!(e.id, e.because[0]);
        assert_eq!(e.class, Class::Answered);
        assert_eq!(e.about, ["it-2"], "a key of a map names nothing");
        let state = entry(
            &record("local/a/b/1/2", "x.state", ""),
            &HashSet::from(["it-2".to_string()]),
            None,
        );
        assert!(state.unwrap().about.is_empty());
        assert_eq!(e.seen, None, "nothing records what it had seen");
        assert_eq!(entry_id("forge/delivery-9"), "sched:forge/delivery-9");
    }
}
