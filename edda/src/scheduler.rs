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

/// The GitHub delivery a `forge.changed` event journals, named by the id it was submitted under.
fn delivery_of(r: &EventRecord) -> Option<String> {
    let rest = r.event_id.strip_prefix("forge.changed/")?;
    let id = rest.split('/').next().filter(|d| !d.is_empty())?;
    Some(format!("{}{id}", spira_store::askers::DELIVERY))
}

/// The turns of the scheduler's writers that were committed, over the clocks the read covered.
pub struct Turns {
    from_ms: u64,
    committed: HashSet<String>,
    /// Writers with a commit record in the read; any other writer's turns cannot be told.
    heard: HashSet<String>,
    /// Writers with entries in the span and no commit record.
    pub unheard: Vec<String>,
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
    Some(if !turns.heard.contains(&r.writer) {
        "unknown"
    } else if turns.committed.contains(&r.event_id) {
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
    let because = (!r.cause.is_empty())
        .then(|| entry_id(&r.cause))
        .or_else(|| delivery_of(r));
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
        .filter(|r| r.message != COMMITTED && r.message != STARTED)
        .filter(|r| r.memory_only != "true" && millis(&r.time).is_some_and(|t| t >= start.1 * 1000))
        .map(|r| r.writer.as_str())
        .filter(|w| !w.is_empty())
        .collect();
    let mut committed = HashSet::new();
    let mut heard = HashSet::new();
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
            heard.insert(r.writer);
        }
    }
    let unheard = writers
        .into_iter()
        .filter(|w| !heard.contains(*w))
        .map(str::to_string)
        .collect();
    Ok(Turns {
        from_ms: start.1 * 1000,
        committed,
        heard,
        unheard,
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
pub fn outcome_of(request: &str) -> String {
    runtime::event::derive_id(format!("{request}/outcome"))
}

/// Adds the causes the read span left out, the requests that `asked` names, and the answers to what it saw asked, so that what
/// is counted missing is missing from the history and not merely from the read.
pub fn close(logs: &Logs, records: &mut Vec<EventRecord>, asked: &[String]) -> Result<(), String> {
    follow(records, asked, |ids| by_event_id(logs, ids))
}

fn follow(
    records: &mut Vec<EventRecord>,
    asked: &[String],
    mut fetch: impl FnMut(&[String]) -> Result<Vec<EventRecord>, String>,
) -> Result<(), String> {
    let mut have: HashSet<String> = records.iter().map(|r| r.event_id.clone()).collect();
    let answers: Vec<String> = records
        .iter()
        .filter(|r| r.message == "effect.requested")
        .map(|r| outcome_of(&r.event_id))
        .filter(|id| !have.contains(id))
        .collect();
    let mut wanted = answers;
    wanted.extend(asked.iter().cloned());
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
        let found = fetch(&wanted)?;
        wanted = found.iter().map(|r| r.cause.clone()).collect();
        for r in found {
            if have.insert(r.event_id.clone()) {
                records.push(r);
            }
        }
    }
    wanted.retain(|id| !id.is_empty() && !have.contains(id));
    if wanted.is_empty() {
        Ok(())
    } else {
        Err(format!(
            "stopped after {HOPS} rounds with causes still unfollowed"
        ))
    }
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

    #[test_id(tb5r1jw)]
    #[test]
    fn a_journaled_forge_change_comes_of_the_delivery_it_was_submitted_under() {
        let known = HashSet::new();
        let e = entry(
            &record("forge.changed/g-42", "forge.changed", ""),
            &known,
            None,
        )
        .unwrap();
        assert_eq!(e.because, ["gh:g-42"]);
        let later = entry(&record("work.x/1", "work.submitted", ""), &known, None).unwrap();
        assert!(later.because.is_empty());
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

    fn numbered(writer: &str, n: u64, id: &str, kind: &str, cause: &str) -> EventRecord {
        EventRecord {
            writer: writer.into(),
            n: n.to_string(),
            ..record(id, kind, cause)
        }
    }

    #[test_id(tq3w8nd)]
    #[test]
    fn one_writers_numbers_order_its_entries_and_its_start_names_what_started() {
        let none = HashSet::new();
        let a = entry(&numbered("w1", 1, "l/s/k/5/1", "x.tick", ""), &none, None).unwrap();
        let b = entry(&numbered("w1", 2, "l/s/k/5/2", "x.tick", ""), &none, None).unwrap();
        assert_eq!((a.writer.as_str(), a.n, b.n), ("sched:w1", 1, 2));
        assert_eq!(a.writer, b.writer);
        let start = EventRecord {
            message: STARTED.into(),
            body: r#"{"program":"prog","commit":"c0ffee","configuration":"abc"}"#.into(),
            ..numbered("w1", 0, "", STARTED, "")
        };
        let s = entry(&start, &none, None).unwrap();
        assert_eq!((s.writer.as_str(), s.n), ("sched:w1", 0));
        assert_eq!(s.what["body"]["commit"], "c0ffee");
        assert_eq!(s.what["body"]["program"], "prog");
        assert_eq!(s.what["body"]["configuration"], "abc");
        let es = [a, b, s];
        let g = crate::order::Graph::build(&es);
        assert!(g.preds[0].contains_key(&2) && g.preds[1].contains_key(&0));
        let restarted = entry(&numbered("w2", 1, "l/s/k/9/1", "x.tick", ""), &none, None).unwrap();
        assert_ne!(restarted.writer, es[0].writer, "a start is a new writer");
    }

    #[test_id(tf6m2uy)]
    #[test]
    fn an_entry_reads_as_committed_only_when_its_turn_was_said_to_be() {
        let none = HashSet::new();
        let turns = Turns {
            from_ms: 0,
            committed: HashSet::from(["l/s/k/5/1".to_string()]),
            heard: HashSet::from(["w1".to_string()]),
            unheard: vec![],
        };
        let kept = numbered("w1", 1, "l/s/k/5/1", "x.tick", "");
        let lost = numbered("w1", 2, "l/s/k/5/2", "x.tick", "");
        let only = EventRecord {
            memory_only: "true".into(),
            ..numbered("w1", 3, "l/s/k/5/3", "x.tick", "")
        };
        let turn = |r: &EventRecord, t: Option<&Turns>| {
            entry(r, &none, t).unwrap().what["turn"]
                .as_str()
                .map(str::to_string)
        };
        assert_eq!(turn(&kept, Some(&turns)).as_deref(), Some("committed"));
        assert_eq!(turn(&lost, Some(&turns)).as_deref(), Some("not committed"));
        assert_eq!(turn(&only, Some(&turns)).as_deref(), Some("memory only"));
        let deaf = Turns {
            heard: HashSet::new(),
            committed: HashSet::new(),
            from_ms: 0,
            unheard: vec!["w1".into()],
        };
        assert_eq!(turn(&kept, Some(&deaf)).as_deref(), Some("unknown"));
        assert_eq!(turn(&only, Some(&deaf)).as_deref(), Some("memory only"));
        assert_eq!(turn(&lost, None), None, "unread says nothing");
        assert_eq!(turn(&record("l/s/k/5/4", "x.tick", ""), Some(&turns)), None);
    }

    #[test_id(tf6m2uz)]
    #[test]
    fn a_writer_with_records_and_no_commit_record_reads_unknown_and_one_with_a_commit_record_does_not(
    ) {
        use spira_otel::vlogs::fake::{FakeLogs, Script};
        let none = HashSet::new();
        let records = [
            numbered("w1", 1, "l/s/k/5/1", "x.tick", ""),
            EventRecord {
                memory_only: "true".into(),
                ..numbered("w1", 2, "l/s/k/5/2", "x.tick", "")
            },
        ];
        let read_turns = |commits: &str| {
            let fake = FakeLogs::start();
            fake.answer(
                "turn.committed",
                Script {
                    status: 200,
                    body: commits.into(),
                    hang: false,
                },
            );
            let logs = Logs::new(&fake.url()).unwrap();
            turns(
                &logs,
                &records,
                ("2030-01-02T03:00:00Z", 1_893_553_200),
                1_893_553_600,
            )
            .unwrap()
        };
        let turn = |r: &EventRecord, t: &Turns| {
            entry(r, &none, Some(t)).unwrap().what["turn"]
                .as_str()
                .map(str::to_string)
        };

        let silent = read_turns("");
        assert_eq!(silent.unheard, ["w1"]);
        assert_eq!(turn(&records[0], &silent).as_deref(), Some("unknown"));
        assert_eq!(turn(&records[1], &silent).as_deref(), Some("memory only"));

        let heard = read_turns(
            "{\"_msg\":\"turn.committed\",\"writer\":\"w1\",\"body\":\"[\\\"l/s/k/5/1\\\"]\"}\n",
        );
        assert!(heard.unheard.is_empty());
        assert_eq!(turn(&records[0], &heard).as_deref(), Some("committed"));
    }

    #[test_id(tn9v5he)]
    #[test]
    fn numbers_that_skip_are_entries_the_writer_lost() {
        let rs: Vec<EventRecord> = [3, 4, 7, 8, 12]
            .iter()
            .map(|&n| numbered("w1", n, &format!("l/s/k/5/{n}"), "x.tick", ""))
            .chain([numbered("w2", 1, "l/s/k/6/1", "x.tick", "")])
            .collect();
        assert_eq!(lost(&rs), [("w1".to_string(), 5)]);
    }

    #[test_id(ta9bnln)]
    #[test]
    fn following_causes_says_so_when_it_stops_at_its_bound() {
        let mut records = vec![record("d0", "x", "d1")];
        let got = follow(&mut records, &[], |ids| {
            Ok(ids
                .iter()
                .filter_map(|id| id.strip_prefix('d').and_then(|n| n.parse::<usize>().ok()))
                .map(|n| record(&format!("d{n}"), "x", &format!("d{}", n + 1)))
                .collect())
        });
        assert!(got.unwrap_err().contains(&HOPS.to_string()));
        assert!(records.len() > 1);
    }

    #[test_id(tx2k7ra)]
    #[test]
    fn a_full_queue_shows_as_the_entries_its_writer_lost() {
        use runtime::event::{CorrelationId, Event, EventId, EventKind, StreamKey};
        use runtime::journal::Journal;
        use runtime::socket::{SocketJournal, Start};
        use std::io::{Read, Write};
        use std::sync::mpsc;

        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let (release, wait) = mpsc::channel::<()>();
        let (lines, received) = mpsc::channel::<String>();
        std::thread::spawn(move || {
            let mut held = Some(wait);
            for mut conn in listener.incoming().flatten() {
                let mut raw = Vec::new();
                let mut buf = [0u8; 4096];
                let body = loop {
                    let n = conn.read(&mut buf).unwrap_or(0);
                    raw.extend_from_slice(&buf[..n]);
                    let text = String::from_utf8_lossy(&raw).into_owned();
                    if let Some((head, body)) = text.split_once("\r\n\r\n") {
                        let len = head
                            .to_lowercase()
                            .split("content-length: ")
                            .nth(1)
                            .and_then(|l| l.split("\r\n").next()?.parse::<usize>().ok())
                            .unwrap_or(0);
                        if body.len() >= len || n == 0 {
                            break body.to_string();
                        }
                    }
                    if n == 0 {
                        break String::new();
                    }
                };
                if let Some(wait) = held.take() {
                    let _ = wait.recv();
                }
                let _ = conn.write_all(b"HTTP/1.0 200 OK\r\n\r\n");
                body.lines().for_each(|l| drop(lines.send(l.to_string())));
            }
        });
        let shipper = spira_otel::vlogs::Shipper::with_capacity(&url, 1);
        let journal = SocketJournal::new("nowhere.sock", shipper).as_writer(Start {
            writer: "w1".into(),
            program: "p".into(),
            commit: "c".into(),
            configuration: "h".into(),
            at: 1,
        });
        let event = |n: u32| Event {
            id: EventId(format!("l/s/k/5/{n}")),
            stream: StreamKey("s".into()),
            kind: EventKind::new("x.tick", ""),
            at: 2,
            cause: None,
            correlation: CorrelationId("c".into()),
        };
        for n in 0..20 {
            journal.record(&event(n));
        }
        let dropped = journal.shipped().unwrap().dropped();
        assert!(dropped >= 15, "{dropped}");
        release.send(()).unwrap();
        let mut got: Vec<EventRecord> = Vec::new();
        let read = |got: &mut Vec<EventRecord>, want: usize| {
            while got.len() < want {
                let line = received.recv_timeout(Duration::from_secs(10)).unwrap();
                let v: Value = serde_json::from_str(&line).unwrap();
                got.push(EventRecord {
                    writer: v["writer"].as_str().unwrap().into(),
                    n: v["n"].to_string(),
                    ..Default::default()
                });
            }
        };
        read(&mut got, 21 - usize::try_from(dropped).unwrap());
        journal.record(&event(99));
        read(&mut got, 22 - usize::try_from(dropped).unwrap());
        assert_eq!(lost(&got), [("w1".to_string(), dropped)]);
    }
}
