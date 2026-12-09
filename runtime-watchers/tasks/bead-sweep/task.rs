//! SUSPECT findings: every live bead is classified (OK, BLOCKED, HELD, ASK, SUSPECT). The world
//! supplies one snapshot per pass; `pass` does no IO. An open bead with no lifecycle row is
//! repaired between observing and deciding. Each item's standing SUSPECT lines are held on
//! `watch/bead-sweep/<id>`.

pub mod config;
mod reads;
mod row;
pub use row::{TaskRow, CLASSES};

use std::collections::{BTreeMap, BTreeSet};

use runtime::event::*;
use runtime::rows::Part;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use spira_config::nonwork::{is_open, Kind};

use super::iso8601;
use task_kernel::watch_topics::{self, Change, Published};

pub const STREAM: &str = "watch.bead-sweep";
pub const TICK: EventKindTag = "bead-sweep.tick";
pub const STATE: EventKindTag = "bead-sweep.state";
pub const OBSERVE: &str = "bead-sweep.observe";
pub const REPAIR: &str = "bead-sweep.repair";
pub const NAME: &str = "bead-sweep";

const DEADLINE_MS: u64 = 10_000;
const DONE: [&str; 4] = ["LANDED", "DONE", "DROPPED", "SUPERSEDED"];

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BeadSweep {
    pub interval_ms: u64,
    pub ask_label: String,
    pub home_repo: String,
    pub hold_min: u64,
    pub rework_min: u64,
    pub cert_min: u64,
    pub wait_min: u64,
    pub batch_min: u64,
    pub stop_review_secs: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Row {
    pub id: String,
    pub state: String,
    pub holds: Vec<String>,
    pub since: Option<f64>,
    pub blocked_by: Vec<String>,
    pub reason: String,
    pub lease_until: f64,
    pub holder: Option<String>,
    /// The review-by reason read from the hold's history when the row's own reason lost it.
    pub hold_review: Option<String>,
    /// When the manual hold the bead is under now was applied.
    #[serde(default)]
    pub held_at: Option<f64>,
    /// The claim rule's verdict on this row, as the `list` read computed it.
    pub claim: Option<String>,
    /// The `list` row's `claim` is null: the record's claim inputs were never written.
    #[serde(default)]
    pub claim_unset: bool,
    /// Why the claim view cannot tell, when it said so.
    #[serde(default)]
    pub claim_why: Option<String>,
    /// The lifecycle row carries Express.
    #[serde(default)]
    pub express: bool,
}

/// The call scheduler's judgement of task room: since when a slot has been open, and when it last judged.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Room {
    pub since_ms: Option<u64>,
    pub at_ms: u64,
    pub limit: Option<sentinel::plan::TaskLimit>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Bead {
    pub id: String,
    pub labels: Vec<String>,
    pub issue_type: Option<String>,
    pub status: String,
    pub priority: i64,
    pub title: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Stop {
    pub repo: String,
    pub lanes: Vec<String>,
    pub owner: String,
    pub until: String,
    pub since: f64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Reservation {
    pub bead: String,
    pub owner: String,
    pub reason: String,
    pub until: String,
    pub since: f64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Snapshot {
    pub rows: Vec<Row>,
    pub content: Vec<Bead>,
    pub terminal: Vec<(String, String)>,
    pub stops: Vec<Stop>,
    pub reserved: Vec<Reservation>,
    /// Open integrations and their members, in record order.
    pub carried: Vec<(String, Vec<String>)>,
    pub pr_repos: BTreeSet<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rowless {
    pub id: String,
    pub priority: i64,
    pub repo: Option<String>,
    pub title: String,
}

/// The most beads one repair effect is asked to give a row, so its input stays a few KiB however long the list; the rest wait a pass.
pub const REPAIR_BATCH: usize = 100;
/// The most bytes of ids one repair effect is asked, well under the store's 65,535-byte column however long the ids.
pub const REPAIR_BYTES: usize = 16 * 1024;

/// What the repair effect is asked: the ids of the beads to give a row. It re-reads what else it needs.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Repair {
    pub ids: Vec<String>,
    /// READY/REWORK records whose claim inputs were never written.
    #[serde(default)]
    pub claims: Vec<String>,
}

/// What the repair effect hands back: the beads it gave a row.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Repaired {
    pub ids: Vec<String>,
    /// The `blocks` edges mirrored into the lifecycle store for each bead in `ids`.
    #[serde(default)]
    pub edges: BTreeMap<String, Vec<String>>,
    #[serde(default)]
    pub claimed: Vec<String>,
}

/// Carried between passes: the keys of the findings the last pass made, and what is held on the
/// broker.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Carry {
    pub seen: BTreeSet<String>,
    pub published: Published,
}

const PUBLISHED_PARTS: &[Part] = &[Part::Map {
    name: "published",
    drop: &[],
}];

fn split(body: &str) -> std::collections::BTreeMap<String, String> {
    let carry: Carry = serde_json::from_str(body).unwrap_or_default();
    let mut rows = runtime::rows::split(body, PUBLISHED_PARTS);
    rows.extend(
        carry
            .seen
            .into_iter()
            .map(|l| (runtime::rows::entry_key("seen", &l), l)),
    );
    rows
}

fn join(rows: &std::collections::BTreeMap<String, String>) -> String {
    let mut carry: Carry =
        serde_json::from_str(&runtime::rows::join(rows, PUBLISHED_PARTS)).unwrap_or_default();
    carry.seen = rows
        .iter()
        .filter(|(k, _)| k.starts_with("seen/"))
        .map(|(_, l)| l.clone())
        .collect();
    serde_json::to_string(&carry).unwrap_or_default()
}

pub use bead::hold_review::{hold_review_of, parked_until, review};

fn details(x: &Value) -> Vec<String> {
    match x {
        Value::String(s) => serde_json::from_str::<Value>(s)
            .map(|v| details(&v))
            .unwrap_or_default(),
        Value::Object(o) => o
            .iter()
            .filter_map(|(k, v)| {
                (k == "detail")
                    .then(|| v.as_str().map(str::to_string))
                    .flatten()
            })
            .chain(o.values().flat_map(details))
            .collect(),
        Value::Array(a) => a.iter().flat_map(details).collect(),
        _ => vec![],
    }
}

fn truthy(v: Option<&Value>) -> bool {
    match v {
        None | Some(Value::Null) | Some(Value::Bool(false)) => false,
        Some(Value::Number(n)) => n.as_f64() != Some(0.0),
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Array(a)) => !a.is_empty(),
        Some(Value::Object(o)) => !o.is_empty(),
        Some(Value::Bool(true)) => true,
    }
}

fn manual_kind(e: &Value) -> bool {
    let mut ev = e["evidence"].clone();
    if let Value::String(s) = &ev {
        ev = serde_json::from_str(s).unwrap_or_default();
    }
    ev[e["event"].as_str().unwrap_or_default()]["kind"] == "Manual"
}

/// When the manual hold a bead is under now was applied, and its review-by reason: the newest applied manual Hold with no applied manual Unhold after it.
pub fn hold_in_history(history: &Value) -> Option<(f64, Option<String>)> {
    for e in history.as_array()?.iter().rev() {
        if !truthy(e.get("applied")) || !manual_kind(e) {
            continue;
        }
        if e["event"] == "Unhold" {
            return None;
        }
        if e["event"] == "Hold" {
            return Some((
                e["at"].as_f64()?,
                details(&e["evidence"])
                    .into_iter()
                    .find(|d| review(d).is_some()),
            ));
        }
    }
    None
}

/// One SUSPECT line and the key the carry remembers it by.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Suspect {
    pub key: String,
    pub line: String,
}

fn py_list(items: &[String]) -> String {
    format!(
        "[{}]",
        items
            .iter()
            .map(|s| format!("'{s}'"))
            .collect::<Vec<_>>()
            .join(", ")
    )
}

fn cut(s: &str, n: usize) -> String {
    s.chars().take(n).collect()
}

/// The READY/REWORK records whose claim inputs were never written.
pub fn claim_unset(snap: &Snapshot) -> Vec<String> {
    snap.rows
        .iter()
        .filter(|r| r.claim_unset && matches!(r.state.as_str(), "READY" | "REWORK"))
        .map(|r| r.id.clone())
        .collect()
}

pub fn rowless(ask_label: &str, snap: &Snapshot) -> Vec<Rowless> {
    let rows: BTreeSet<&str> = snap.rows.iter().map(|r| r.id.as_str()).collect();
    let term: BTreeSet<&str> = snap.terminal.iter().map(|(i, _)| i.as_str()).collect();
    snap.content
        .iter()
        .filter(|b| is_ours(ask_label, b, &rows, &term) && is_open(Kind::Ask, &b.status))
        .map(|b| Rowless {
            id: b.id.clone(),
            priority: b.priority,
            repo: b
                .labels
                .iter()
                .find_map(|l| l.strip_prefix("repo:"))
                .map(str::to_string),
            title: b.title.replace(['\t', '\n'], " "),
        })
        .collect()
}

/// The beads the repair completes: those with no row, and those whose row is still OPEN because an
/// earlier pass could not read or mirror their edges.
pub fn repairable(ask_label: &str, snap: &Snapshot) -> Vec<Rowless> {
    let mut out = rowless(ask_label, snap);
    let open: BTreeSet<&str> = snap
        .rows
        .iter()
        .filter(|r| r.state == "OPEN")
        .map(|r| r.id.as_str())
        .collect();
    let term: BTreeSet<&str> = snap.terminal.iter().map(|(i, _)| i.as_str()).collect();
    let none = BTreeSet::new();
    out.extend(
        snap.content
            .iter()
            .filter(|b| {
                open.contains(b.id.as_str())
                    && is_ours(ask_label, b, &none, &term)
                    && is_open(Kind::Ask, &b.status)
            })
            .map(|b| Rowless {
                id: b.id.clone(),
                priority: b.priority,
                repo: b
                    .labels
                    .iter()
                    .find_map(|l| l.strip_prefix("repo:"))
                    .map(str::to_string),
                title: b.title.replace(['\t', '\n'], " "),
            }),
    );
    out
}

fn is_ours(ask_label: &str, b: &Bead, rows: &BTreeSet<&str>, term: &BTreeSet<&str>) -> bool {
    !rows.contains(b.id.as_str())
        && !term.contains(b.id.as_str())
        && !matches!(b.issue_type.as_deref(), Some("epic" | "event" | "proposal"))
        && !b.labels.iter().any(|l| l == ask_label)
}

/// The SUSPECT lines of one pass, in the order the sweep prints them.
pub fn suspects(
    p: &BeadSweep,
    snap: &Snapshot,
    room: Option<&Room>,
    claimed: &[String],
    now: f64,
) -> Vec<Suspect> {
    let home = format!("repo:{}", p.home_repo);
    let rows: BTreeMap<&str, &Row> = snap.rows.iter().map(|r| (r.id.as_str(), r)).collect();
    let row_ids: BTreeSet<&str> = rows.keys().copied().collect();
    let term: BTreeMap<&str, &str> = snap
        .terminal
        .iter()
        .map(|(i, s)| (i.as_str(), s.as_str()))
        .collect();
    let term_ids: BTreeSet<&str> = term.keys().copied().collect();
    let content: BTreeMap<&str, &Bead> = snap.content.iter().map(|b| (b.id.as_str(), b)).collect();
    let stop_of = |repo: &str| snap.stops.iter().rev().find(|s| s.repo == repo);
    let lane_stopped = |labels: &[String], lane: &str| {
        labels
            .iter()
            .filter_map(|l| l.strip_prefix("repo:"))
            .any(|r| stop_of(r).is_some_and(|s| s.lanes.iter().any(|l| l == lane)))
    };
    let pr_labels: BTreeSet<String> = snap.pr_repos.iter().map(|r| format!("repo:{r}")).collect();
    let mut open_batch: BTreeMap<&str, f64> = BTreeMap::new();
    for r in rows.values().filter(|r| r.state == "IN_DELIVERY") {
        let since = r.since.unwrap_or(now);
        for l in content
            .get(r.id.as_str())
            .map(|b| b.labels.as_slice())
            .unwrap_or_default()
            .iter()
            .filter(|l| l.starts_with("repo:"))
        {
            let e = open_batch.entry(l.as_str()).or_insert(since);
            *e = e.min(since);
        }
    }
    let mut out: Vec<(String, String)> = snap
        .content
        .iter()
        .filter(|b| is_ours(&p.ask_label, b, &row_ids, &term_ids))
        .map(|b| format!("{} ROWLESS open bead with no lifecycle row", b.id))
        .map(|l| (l.clone(), l))
        .collect();
    for (&i, r) in &rows {
        let st = r.state.as_str();
        let labels: &[String] = content
            .get(i)
            .map(|b| b.labels.as_slice())
            .unwrap_or_default();
        let age = ((now - r.since.unwrap_or(now)) / 60.0).trunc() as i64;
        let live: Vec<&String> = r
            .blocked_by
            .iter()
            .filter(|x| !term.get(x.as_str()).is_some_and(|s| DONE.contains(s)))
            .collect();
        let why = cut(&r.reason, 70);
        let reserved = snap.reserved.iter().rev().find(|x| x.bead == i);
        let has = |h: &str| r.holds.iter().any(|x| x == h);
        let queued_behind_batch = labels.iter().any(|l| {
            open_batch
                .get(l.as_str())
                .is_some_and(|&t| (now - t) / 60.0 <= p.batch_min as f64)
        });
        let explained = !live.is_empty()
            || reserved.is_some()
            || matches!(st, "READY" | "REWORK") && lane_stopped(labels, "claims")
            || matches!(st, "SUBMITTED" | "CERTIFIED") && lane_stopped(labels, "rounds")
            || st == "CERTIFIED" && !labels.contains(&home) && queued_behind_batch;
        let carrier = snap
            .carried
            .iter()
            .find(|(x, ms)| ms.iter().any(|m| m == i) && rows.contains_key(x.as_str()))
            .map(|(x, _)| x.as_str());
        let mut key_tail: Option<String> = None;
        let unjudged = matches!(st, "READY" | "REWORK")
            && r.claim.as_deref() == Some("cannot-tell")
            && !claimed.iter().any(|c| c == i);
        let suspect = if labels.contains(&p.ask_label) {
            None
        } else if has("poison") {
            Some(format!("POISONED ({why})"))
        } else if has("ask") {
            Some(format!("ASK HOLD unanswered ({why})"))
        } else if let Some((due, text)) =
            hold_review_of(&r.holds, &r.reason, r.hold_review.as_deref())
        {
            (due as f64 <= now).then(|| {
                format!(
                    "HOLD REVIEW OVERDUE since {} ({text})",
                    iso8601(due.max(0) as u64)
                )
            })
        } else if has("manual") {
            match r.held_at {
                None => Some(format!(
                    "MANUAL HOLD with no Hold event in its history ({why})"
                )),
                Some(at) => {
                    let held = ((now - at) / 60.0).trunc() as i64;
                    (held > p.hold_min as i64).then(|| {
                        key_tail = Some(format!("STALE HOLD manual, no review date; set one with --review-by ({why})"));
                        format!("STALE HOLD manual, held {}h{:02}m, no review date; set one with --review-by ({why})", held / 60, held % 60)
                    })
                }
            }
        } else if !r.holds.is_empty() {
            None
        } else if !r.blocked_by.is_empty() && live.is_empty() {
            Some(format!(
                "STALE EDGE blocked_by {} all terminal",
                py_list(&r.blocked_by)
            ))
        } else if explained {
            None
        } else if let Some((tail, line)) = pool_wait(p, snap, &content, r, age, room, now) {
            key_tail = Some(tail);
            Some(line)
        } else if st == "REWORK" && age > p.rework_min as i64 {
            unclaimed_rework(p, r, room, &why, now)
        } else if st == "CERTIFIED" && !labels.contains(&home) && age > p.cert_min as i64 {
            Some(format!("CERTIFIED outside {home}, no batch opened"))
        } else if matches!(st, "SUBMITTED" | "CERTIFIED") && carrier.is_some() {
            None
        } else if let Some((_, members)) = snap
            .carried
            .iter()
            .rev()
            .find(|(x, _)| x == i)
            .filter(|_| age > p.wait_min as i64)
        {
            Some(format!(
                "INTEGRATION STALLED over {}m in {st}; members {}",
                p.wait_min,
                members.join(" ")
            ))
        } else if matches!(st, "SUBMITTED" | "CERTIFIED")
            && age > p.wait_min as i64
            && !labels.iter().any(|l| pr_labels.contains(l))
        {
            Some(format!("WAITING over {}m for a round", p.wait_min))
        } else if st == "WORKING" && r.lease_until != 0.0 && r.lease_until < now {
            Some(format!(
                "LEASE EXPIRED holder {}",
                cut(r.holder.as_deref().unwrap_or("None"), 28)
            ))
        } else {
            None
        };
        if unjudged {
            let why = r
                .claim_why
                .as_deref()
                .map(|w| format!(": {w}"))
                .unwrap_or_default();
            let line = format!("{i} {st} CLAIM UNJUDGED (claim view cannot tell{why})");
            out.push((line.clone(), line));
        }
        if let Some(msg) = suspect {
            let line = format!("{i} {st} {msg}").trim_end().to_string();
            let key = key_tail.map_or_else(|| line.clone(), |k| format!("{i} {st} {k}"));
            out.push((key, line));
        }
    }
    for s in &snap.stops {
        if now - s.since >= p.stop_review_secs as f64 {
            let l = format!(
                "- SCOPED stop {} {} OVERDUE: owner {}, release condition: {}",
                s.repo,
                s.lanes.join(","),
                s.owner,
                if s.until.is_empty() {
                    "the bead lands"
                } else {
                    &s.until
                }
            );
            out.push((l.clone(), l));
        }
    }
    for s in &snap.reserved {
        if now - s.since >= p.stop_review_secs as f64 {
            let l = format!(
                "- SCOPED reservation {} OVERDUE: owner {}, release condition: {}",
                s.bead,
                s.owner,
                if s.until.is_empty() {
                    "the bead lands"
                } else {
                    &s.until
                }
            );
            out.push((l.clone(), l));
        }
    }
    out.into_iter()
        .map(|(k, l)| Suspect {
            key: format!("SUSPECT {k}"),
            line: format!("SUSPECT {l}"),
        })
        .collect()
}

/// The earliest epoch millisecond after `now_ms` at which a time threshold of the snapshot is crossed, so the row looks again then and not before.
/// A threshold a row's state does not use adds a look that finds the same thing.
pub fn crossing(p: &BeadSweep, snap: &Snapshot, now_ms: u64) -> Option<u64> {
    let min = |m: u64| (m + 1) as f64 * 60.0;
    let mut at: Vec<f64> = vec![];
    for r in &snap.rows {
        if let Some(since) = r.since {
            at.extend([
                since + min(p.rework_min),
                since + min(p.cert_min),
                since + min(p.wait_min),
                since + p.batch_min as f64 * 60.0,
            ]);
        }
        if r.holds.iter().any(|h| h == "manual") {
            at.extend(r.held_at.map(|held| held + min(p.hold_min)));
            at.extend(
                hold_review_of(&r.holds, &r.reason, r.hold_review.as_deref())
                    .map(|(due, _)| due as f64),
            );
        }
        if r.state == "WORKING" && r.lease_until != 0.0 {
            at.push(r.lease_until);
        }
    }
    at.extend(
        snap.stops
            .iter()
            .map(|s| s.since + p.stop_review_secs as f64),
    );
    at.extend(
        snap.reserved
            .iter()
            .map(|s| s.since + p.stop_review_secs as f64),
    );
    at.into_iter()
        .map(|t| (t * 1000.0).ceil() as u64 + 1)
        .filter(|t| *t > now_ms)
        .min()
}

/// The key tail and line for a claimable P0, express or REWORK bead that has waited past the threshold while the scheduler's fresh judgement shows no open slot, giving the limit the scheduler judged full and the beads holding it (the WORKING beads when it names none).
fn pool_wait(
    p: &BeadSweep,
    snap: &Snapshot,
    content: &BTreeMap<&str, &Bead>,
    r: &Row,
    age: i64,
    room: Option<&Room>,
    now: f64,
) -> Option<(String, String)> {
    let priority = |id: &str| {
        content
            .get(id)
            .map_or("P?".to_string(), |b| format!("P{}", b.priority))
    };
    let express = if r.express { " express" } else { "" };
    let full = room.is_some_and(|x| {
        (now - x.at_ms as f64 / 1000.0) / 60.0 <= p.rework_min as f64 && x.since_ms.is_none()
    });
    let eligible = matches!(r.state.as_str(), "READY" | "REWORK")
        && (r.express
            || r.state == "REWORK"
            || content.get(r.id.as_str()).is_some_and(|b| b.priority == 0));
    if !(full && eligible && age > p.rework_min as i64 && r.claim.as_deref() == Some("claimable")) {
        return None;
    }
    let head = format!("{}{express} WAITING", priority(&r.id));
    let mut ids: Vec<&str> = room
        .and_then(|x| x.limit.as_ref())
        .map(|l| l.holders.iter().map(String::as_str).collect())
        .unwrap_or_default();
    if ids.is_empty() {
        ids = snap
            .rows
            .iter()
            .filter(|h| h.state == "WORKING")
            .map(|h| h.id.as_str())
            .collect();
    }
    let holders: Vec<String> = ids
        .iter()
        .map(|id| format!("{id} {}", priority(id)))
        .collect();
    let judged = room.map_or(String::new(), |x| iso8601(x.at_ms / 1000));
    let limit = match room.and_then(|x| x.limit.as_ref()) {
        Some(l) => format!("{} {} of {} held, judged {judged}", l.name, l.held, l.limit),
        None => format!("limit unknown, judged {judged}"),
    };
    Some((
        format!("{head} for a builder slot: pool full"),
        format!(
            "{head} over {age}m for a builder slot: pool full ({limit}), working: {}",
            holders.join(", ")
        ),
    ))
}

/// The row for a REWORK bead past the threshold, or none while the claim rule or a full scheduler explains the wait.
fn unclaimed_rework(
    p: &BeadSweep,
    r: &Row,
    room: Option<&Room>,
    why: &str,
    now: f64,
) -> Option<String> {
    let stale = |at: f64| (now - at) / 60.0 > p.rework_min as f64;
    let head = format!("UNCLAIMED REWORK over {}m", p.rework_min);
    match r.claim.as_deref() {
        Some("claimable") => {}
        Some(_) => return None,
        None => return Some(format!("{head} ({why}; claimability unknown: no verdict)")),
    }
    let Some(room) = room.filter(|x| !stale(x.at_ms as f64 / 1000.0)) else {
        let judged = room.map_or("the scheduler has not judged".to_string(), |x| {
            format!("judged at {}", iso8601(x.at_ms / 1000))
        });
        return Some(format!("{head} ({why}; slot unknown: {judged})"));
    };
    let since = room.since_ms? as f64 / 1000.0;
    stale(r.since.unwrap_or(now).max(since)).then(|| format!("{head} ({why})"))
}

/// The item a SUSPECT line or its carry key names; `all` when it names none.
fn subject(line: &str) -> &str {
    let mut words = line.split_whitespace().skip(1);
    match words.next() {
        Some("-") => match (words.next(), words.next(), words.next()) {
            (Some("SCOPED"), Some("reservation"), Some(id)) => id,
            _ => "all",
        },
        Some(id) => id,
        None => "all",
    }
}

/// A finding's own priority: the word after its state, which only a wait for a builder has.
/// Later words can be the priorities of other items.
fn own_priority(line: &str) -> Option<&str> {
    line.split_whitespace()
        .nth(3)
        .filter(|w| matches!(*w, "P0" | "P1" | "P2" | "P3"))
}

/// The pass's topics: a finding's condition holds while the pass still finds it, said or not.
/// A subject whose findings have the keys they had keeps its first text, so the ages and judged
/// times its lines carry change nothing.
fn topics(carry: &Carry, found: &[Suspect], now_ms: u64) -> (Published, Option<Change>) {
    let mut now: BTreeMap<&str, (BTreeSet<&str>, Vec<&str>)> = BTreeMap::new();
    for s in found {
        let (keys, lines) = now.entry(subject(&s.line)).or_default();
        keys.insert(&s.key);
        lines.push(&s.line);
    }
    let mut before: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
    for key in &carry.seen {
        before.entry(subject(key)).or_default().insert(key);
    }
    let conditions = now.into_iter().map(|(subject, (keys, lines))| {
        let held = carry
            .published
            .get(subject)
            .filter(|_| before.get(subject) == Some(&keys));
        let level = lines
            .iter()
            .filter_map(|l| own_priority(l))
            .min()
            .unwrap_or("P2");
        (
            subject.to_string(),
            (
                level.to_string(),
                held.map_or_else(|| lines.join("; "), |h| h.text.clone()),
            ),
        )
    });
    watch_topics::settle_levelled(NAME, &carry.published, conditions.collect(), now_ms)
}

/// What the repair did, each line a one-off report.
fn repair_reports(snap: &Snapshot, repaired: &Repaired) -> Vec<String> {
    let mut said = vec![];
    for id in &repaired.claimed {
        if let Some(r) = snap.rows.iter().find(|r| &r.id == id) {
            said.push(format!(
                "REPAIRED {id} {} bead had no claim inputs; wrote them",
                r.state
            ));
        }
    }
    for id in &repaired.ids {
        if let Some(b) = snap.content.iter().find(|b| &b.id == id) {
            let edges = repaired
                .edges
                .get(id)
                .filter(|e| !e.is_empty())
                .map(|e| format!("; mirrored blocks edges {}", e.join(", ")))
                .unwrap_or_default();
            said.push(format!("REPAIRED {id} open bead had no lifecycle row; created it (priority {}, repo {}){edges}", b.priority, b.labels.iter().find_map(|l| l.strip_prefix("repo:")).unwrap_or("none")));
        }
    }
    said
}

fn pass(
    p: &BeadSweep,
    carry: &Carry,
    snap: &Snapshot,
    room: Option<&Room>,
    repaired: &Repaired,
    now: f64,
) -> (Carry, Option<Change>) {
    let found: Vec<Suspect> = suspects(p, snap, room, &repaired.claimed, now)
        .into_iter()
        .filter(|s| {
            !repaired
                .ids
                .iter()
                .any(|id| s.line.starts_with(&format!("SUSPECT {id} ROWLESS")))
        })
        .collect();
    let (published, change) = topics(carry, &found, (now * 1000.0) as u64);
    let next = Carry {
        published,
        seen: found.into_iter().map(|s| s.key).collect(),
    };
    (next, change)
}

impl BeadSweep {
    pub fn registration(self) -> Registration {
        Registration::new(NAME, self).with_rows(RowCodec {
            stream: STREAM,
            also: &[],
            tag: STATE,
            split,
            join,
        })
    }

    pub fn boot() -> (&'static str, &'static str, EventKind) {
        ("bead-sweep/boot", STREAM, EventKind::new(TICK, ""))
    }

    fn carry(view: &Projection, stream: &StreamKey) -> Carry {
        super::carried(view, stream, STATE)
    }

    fn finish(
        &self,
        ctx: &Ctx,
        view: &Projection,
        ev: &Event,
        snap: &Snapshot,
        repaired: &Repaired,
    ) -> Vec<Command> {
        let now = ev.at as f64 / 1000.0;
        let called: crate::Called = crate::called(view);
        let room = called.room_at_ms.map(|at_ms| Room {
            since_ms: called.room_since_ms,
            at_ms,
            limit: called.task_limit.clone(),
        });
        let (next, change) = pass(
            self,
            &Self::carry(view, &ev.stream),
            snap,
            room.as_ref(),
            repaired,
            now,
        );
        ctx.event().set("bead-sweep.found", next.seen.len() as u64);
        let mut cmds = vec![Command::Emit(EventKind::new(
            STATE,
            &serde_json::to_string(&next).unwrap_or_default(),
        ))];
        cmds.extend(
            repair_reports(snap, repaired)
                .iter()
                .map(|line| Command::Effect(watch_topics::report(NAME, line, ev.at))),
        );
        if let Some(change) = change {
            cmds.extend(
                watch_topics::effects(change, ev.at)
                    .into_iter()
                    .map(Command::Effect),
            );
        }
        cmds.extend(crossing(self, snap, ev.at).map(|at| Command::Due { at }));
        cmds
    }
}

impl Handler for BeadSweep {
    fn interests(&self) -> &[EventKindTag] {
        &[TICK, EFFECT_SUCCEEDED, EFFECT_TIMED_OUT]
    }

    fn handle(&self, ctx: &Ctx, view: &Projection, ev: &Event) -> Vec<Command> {
        if ev.stream.0 != STREAM {
            return vec![];
        }
        if ev.kind.tag == TICK {
            let held = watch_topics::carried(NAME, &Self::carry(view, &ev.stream).published);
            return vec![
                Command::Probe(EffectSpec::probe(OBSERVE, held, DEADLINE_MS)),
                Command::Timer {
                    at: ev.at + self.interval_ms,
                    kind: EventKind::new(TICK, ""),
                },
            ];
        }
        if ev.kind.tag == EFFECT_TIMED_OUT {
            return watch_topics::again(view, ev, &Self::carry(view, &ev.stream).published)
                .map(Command::Effect)
                .into_iter()
                .collect();
        }
        match super::answered_effect(view, ev).as_deref() {
            Some(OBSERVE) => {
                let Ok(snap) = serde_json::from_str::<Snapshot>(&ev.kind.body) else {
                    return vec![];
                };
                let repaired = super::answered_spec(view, ev)
                    .and_then(|s| serde_json::from_str::<Repaired>(&s.input).ok());
                if let Some(repaired) = repaired {
                    return self.finish(ctx, view, ev, &snap, &repaired);
                }
                let mut spent = "{\"ids\":[]}".len();
                let ids: Vec<String> = repairable(&self.ask_label, &snap)
                    .into_iter()
                    .take(REPAIR_BATCH)
                    .map(|r| r.id)
                    .take_while(|id| {
                        let next = spent + serde_json::to_string(id).map_or(0, |j| j.len()) + 1;
                        let first = spent == "{\"ids\":[]}".len();
                        (next <= REPAIR_BYTES || first)
                            .then(|| spent = next)
                            .is_some()
                    })
                    .collect();
                let mut claims = vec![];
                for id in claim_unset(&snap)
                    .into_iter()
                    .take(REPAIR_BATCH.saturating_sub(ids.len()))
                {
                    let next = spent + serde_json::to_string(&id).map_or(0, |j| j.len()) + 1;
                    if next > REPAIR_BYTES {
                        break;
                    }
                    spent = next;
                    claims.push(id);
                }
                if ids.is_empty() && claims.is_empty() {
                    return self.finish(ctx, view, ev, &snap, &Repaired::default());
                }
                let input = serde_json::to_string(&Repair { ids, claims }).unwrap_or_default();
                vec![Command::Effect(EffectSpec::keyed(
                    REPAIR,
                    format!("{NAME}:repair:{}", ev.at),
                    input,
                    DEADLINE_MS,
                ))]
            }
            Some(REPAIR) => match serde_json::from_str::<Repaired>(&ev.kind.body) {
                Ok(r) => vec![Command::Probe(EffectSpec::probe(
                    OBSERVE,
                    serde_json::to_string(&r).unwrap_or_default(),
                    DEADLINE_MS,
                ))],
                Err(_) => vec![],
            },
            _ => vec![],
        }
    }
}

/// What this task asks of the host's effects.
pub trait HostBinding: crate::Host {
    fn sweep_snapshot(&self) -> Result<String, String>;
    fn sweep_repair(&self, input: &str) -> Result<String, String>;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rigs::{self, *};
    use runtime::taskrig::TaskRig;

    const NOW: f64 = 1_000_000.0;

    fn sweep() -> BeadSweep {
        BeadSweep {
            interval_ms: 60_000,
            ask_label: "ask".into(),
            home_repo: "home".into(),
            hold_min: 60,
            rework_min: 30,
            cert_min: 30,
            wait_min: 30,
            batch_min: 20,
            stop_review_secs: 3600,
        }
    }

    fn ago(minutes: f64) -> Option<f64> {
        Some(NOW - minutes * 60.0)
    }

    fn row(id: &str, state: &str, age_min: f64) -> Row {
        Row {
            id: id.into(),
            state: state.into(),
            since: ago(age_min),
            ..Default::default()
        }
    }

    fn bead(id: &str, labels: &[&str]) -> Bead {
        Bead {
            id: id.into(),
            labels: labels.iter().map(|l| l.to_string()).collect(),
            status: "open".into(),
            priority: 2,
            title: format!("title of {id}"),
            ..Default::default()
        }
    }

    fn snap(rows: Vec<Row>, content: Vec<Bead>) -> Snapshot {
        Snapshot {
            rows,
            content,
            ..Default::default()
        }
    }

    fn lines(snap: &Snapshot) -> Vec<String> {
        suspects(&sweep(), snap, None, &[], NOW)
            .into_iter()
            .map(|s| s.line)
            .collect()
    }

    fn only(snap: &Snapshot) -> String {
        let all = lines(snap);
        assert_eq!(all.len(), 1, "{all:?}");
        all[0].clone()
    }

    #[test_id(t0tm5fp)]
    #[test]
    fn an_open_bead_with_no_row_is_rowless_unless_it_is_an_ask_epic_or_terminal() {
        let mut epic = bead("sp-e", &[]);
        epic.issue_type = Some("epic".into());
        let mut s = snap(
            vec![],
            vec![
                bead("sp-a", &[]),
                bead("sp-b", &["ask"]),
                epic,
                bead("sp-t", &[]),
            ],
        );
        s.terminal = vec![("sp-t".into(), "DONE".into())];
        assert_eq!(
            lines(&s),
            vec!["SUSPECT sp-a ROWLESS open bead with no lifecycle row"]
        );
    }

    #[test_id(t1p9xo7)]
    #[test]
    fn a_poisoned_or_ask_held_row_is_named_with_its_reason() {
        let mut p = row("sp-p", "READY", 1.0);
        p.holds = vec!["poison".into()];
        p.reason = "bad".into();
        assert_eq!(
            only(&snap(vec![p], vec![])),
            "SUSPECT sp-p READY POISONED (bad)"
        );
        let mut a = row("sp-q", "READY", 1.0);
        a.holds = vec!["ask".into()];
        a.reason = "waiting".into();
        assert_eq!(
            only(&snap(vec![a], vec![])),
            "SUSPECT sp-q READY ASK HOLD unanswered (waiting)"
        );
    }

    #[test_id(tv2y6r0)]
    #[test]
    fn a_row_labelled_with_the_ask_label_is_never_a_suspect() {
        let mut p = row("sp-p", "READY", 1.0);
        p.holds = vec!["poison".into()];
        assert!(lines(&snap(vec![p], vec![bead("sp-p", &["ask"])])).is_empty());
    }

    #[test_id(tavnb3a)]
    #[test]
    fn a_manual_hold_with_no_hold_event_in_history_is_a_suspect() {
        let mut r = row("sp-h", "READY", 1.0);
        r.holds = vec!["manual".into()];
        assert!(only(&snap(vec![r], vec![])).contains("MANUAL HOLD with no Hold event"));
    }

    #[test_id(tkf6wb2)]
    #[test]
    fn a_manual_hold_is_stale_only_past_the_hold_limit() {
        let mut r = row("sp-h", "READY", 1.0);
        r.holds = vec!["manual".into()];
        r.held_at = ago(125.0);
        assert!(only(&snap(vec![r.clone()], vec![])).contains("STALE HOLD manual, held 2h05m"));
        r.held_at = ago(60.0);
        assert!(lines(&snap(vec![r], vec![])).is_empty());
    }

    #[test_id(tsxcyvz)]
    #[test]
    fn a_blocked_by_edge_whose_blockers_are_all_done_is_stale() {
        let mut r = row("sp-b", "READY", 1.0);
        r.blocked_by = vec!["sp-x".into(), "sp-y".into()];
        let mut s = snap(vec![r], vec![]);
        s.terminal = vec![
            ("sp-x".into(), "LANDED".into()),
            ("sp-y".into(), "DROPPED".into()),
        ];
        assert!(only(&s).ends_with("STALE EDGE blocked_by ['sp-x', 'sp-y'] all terminal"));
    }

    #[test_id(tdtqxmc)]
    #[test]
    fn a_row_with_a_live_blocker_is_explained() {
        let mut r = row("sp-b", "SUBMITTED", 600.0);
        r.blocked_by = vec!["sp-x".into()];
        assert!(lines(&snap(vec![r], vec![])).is_empty());
    }

    #[test_id(t0l0szh)]
    #[test]
    fn a_submitted_row_waits_over_the_limit_for_a_round_unless_its_repo_has_a_pr() {
        let r = row("sp-s", "SUBMITTED", 31.0);
        let content = vec![bead("sp-s", &["repo:other"])];
        let mut s = snap(vec![r.clone()], content.clone());
        assert!(only(&s).ends_with("WAITING over 30m for a round"));
        s.pr_repos = ["other".to_string()].into();
        assert!(lines(&s).is_empty());
        assert!(lines(&snap(vec![row("sp-s", "SUBMITTED", 30.0)], content)).is_empty());
    }

    #[test_id(tdyz5p5)]
    #[test]
    fn a_certified_bead_outside_the_home_repo_is_flagged_unless_a_batch_is_open_there() {
        let content = vec![bead("sp-c", &["repo:other"]), bead("sp-d", &["repo:other"])];
        let alone = snap(vec![row("sp-c", "CERTIFIED", 31.0)], content[..1].to_vec());
        assert!(only(&alone).ends_with("CERTIFIED outside repo:home, no batch opened"));
        let batched = snap(
            vec![
                row("sp-c", "CERTIFIED", 31.0),
                row("sp-d", "IN_DELIVERY", 5.0),
            ],
            content,
        );
        assert!(lines(&batched).is_empty(), "{:?}", lines(&batched));
    }

    #[test_id(t3swe3r)]
    #[test]
    fn a_stalled_integration_names_its_members() {
        let mut s = snap(vec![row("sp-i", "SUBMITTED", 31.0)], vec![]);
        s.carried = vec![("sp-i".into(), vec!["sp-m".into(), "sp-n".into()])];
        assert!(only(&s).ends_with("INTEGRATION STALLED over 30m in SUBMITTED; members sp-m sp-n"));
    }

    #[test_id(txy8nn6)]
    #[test]
    fn a_member_of_a_live_integration_is_not_waiting() {
        let mut s = snap(
            vec![
                row("sp-i", "SUBMITTED", 1.0),
                row("sp-m", "SUBMITTED", 90.0),
            ],
            vec![],
        );
        s.carried = vec![("sp-i".into(), vec!["sp-m".into()])];
        assert!(lines(&s).is_empty());
    }

    #[test_id(thndc7o)]
    #[test]
    fn a_working_row_past_its_lease_names_its_holder_cut_to_28_chars() {
        let mut r = row("sp-w", "WORKING", 5.0);
        r.lease_until = NOW - 1.0;
        r.holder = Some("h".repeat(40));
        assert!(only(&snap(vec![r.clone()], vec![]))
            .ends_with(&format!("LEASE EXPIRED holder {}", "h".repeat(28))));
        r.lease_until = 0.0;
        assert!(lines(&snap(vec![r], vec![])).is_empty());
    }

    #[test_id(td034ca)]
    #[test]
    fn a_ready_row_the_claim_view_cannot_judge_is_unjudged_until_the_repair_wrote_its_claim() {
        let mut r = row("sp-r", "READY", 1.0);
        r.claim = Some("cannot-tell".into());
        r.claim_why = Some("no inputs".into());
        let s = snap(vec![r], vec![]);
        assert_eq!(
            only(&s),
            "SUSPECT sp-r READY CLAIM UNJUDGED (claim view cannot tell: no inputs)"
        );
        assert!(suspects(&sweep(), &s, None, &["sp-r".to_string()], NOW).is_empty());
    }

    #[test_id(t7g1qml)]
    #[test]
    fn rework_with_no_claim_verdict_is_unclaimed_after_the_limit() {
        let s = snap(vec![row("sp-w", "REWORK", 31.0)], vec![]);
        assert!(only(&s).contains("UNCLAIMED REWORK over 30m"));
        assert!(only(&s).contains("claimability unknown"));
        assert!(lines(&snap(vec![row("sp-w", "REWORK", 29.0)], vec![])).is_empty());
    }

    #[test_id(tzfhtit)]
    #[test]
    fn rework_stopped_on_the_claims_lane_is_explained() {
        let mut s = snap(
            vec![row("sp-w", "REWORK", 99.0)],
            vec![bead("sp-w", &["repo:home"])],
        );
        s.stops = vec![Stop {
            repo: "home".into(),
            lanes: vec!["claims".into()],
            owner: "o".into(),
            until: String::new(),
            since: NOW,
        }];
        assert!(lines(&s).is_empty());
    }

    #[test_id(tqudlx9)]
    #[test]
    fn claimable_rework_with_no_fresh_room_judgement_says_the_slot_is_unknown() {
        let mut r = row("sp-w", "REWORK", 31.0);
        r.claim = Some("claimable".into());
        let found = suspects(&sweep(), &snap(vec![r], vec![]), None, &[], NOW);
        assert!(found[0]
            .line
            .contains("slot unknown: the scheduler has not judged"));
    }

    #[test_id(t63ck73)]
    #[test]
    fn claimable_rework_with_an_open_slot_since_before_its_wait_is_unclaimed() {
        let mut r = row("sp-w", "REWORK", 40.0);
        r.claim = Some("claimable".into());
        let room = Room {
            since_ms: Some(((NOW - 35.0 * 60.0) * 1000.0) as u64),
            at_ms: (NOW * 1000.0) as u64,
            limit: None,
        };
        let found = suspects(
            &sweep(),
            &snap(vec![r.clone()], vec![]),
            Some(&room),
            &[],
            NOW,
        );
        assert!(
            found[0].line.ends_with("UNCLAIMED REWORK over 30m ()"),
            "{}",
            found[0].line
        );
        let fresh_slot = Room {
            since_ms: Some(((NOW - 5.0 * 60.0) * 1000.0) as u64),
            ..room
        };
        assert!(suspects(
            &sweep(),
            &snap(vec![r], vec![]),
            Some(&fresh_slot),
            &[],
            NOW
        )
        .is_empty());
    }

    #[test_id(too8lpw)]
    #[test]
    fn a_claimable_p0_waiting_on_a_full_pool_names_the_limit_and_its_holders() {
        let mut r = row("sp-p", "READY", 45.0);
        r.claim = Some("claimable".into());
        let mut b = bead("sp-p", &[]);
        b.priority = 0;
        let mut w = row("sp-w", "WORKING", 5.0);
        w.lease_until = 0.0;
        let s = snap(vec![r, w], vec![b, bead("sp-w", &[])]);
        let room = Room {
            since_ms: None,
            at_ms: (NOW * 1000.0) as u64,
            limit: None,
        };
        let found = suspects(&sweep(), &s, Some(&room), &[], NOW);
        assert_eq!(found.len(), 1);
        assert!(found[0].line.contains(
            "sp-p READY P0 WAITING over 45m for a builder slot: pool full (limit unknown"
        ));
        assert!(
            found[0].line.ends_with("working: sp-w P2"),
            "{}",
            found[0].line
        );
        assert_eq!(
            found[0].key,
            "SUSPECT sp-p READY P0 WAITING for a builder slot: pool full"
        );
    }

    #[test_id(tlpuukv)]
    #[test]
    fn a_ready_p2_is_not_a_pool_wait() {
        let mut r = row("sp-p", "READY", 45.0);
        r.claim = Some("claimable".into());
        let room = Room {
            since_ms: None,
            at_ms: (NOW * 1000.0) as u64,
            limit: None,
        };
        let s = snap(vec![r], vec![bead("sp-p", &[])]);
        assert!(suspects(&sweep(), &s, Some(&room), &[], NOW).is_empty());
    }

    #[test_id(tjmvrbe)]
    #[test]
    fn a_stop_or_reservation_past_its_review_age_is_overdue_with_its_release_condition() {
        let mut s = snap(vec![], vec![]);
        s.stops = vec![Stop {
            repo: "r".into(),
            lanes: vec!["claims".into(), "rounds".into()],
            owner: "me".into(),
            until: String::new(),
            since: NOW - 3600.0,
        }];
        s.reserved = vec![Reservation {
            bead: "sp-z".into(),
            owner: "you".into(),
            reason: String::new(),
            until: "ship".into(),
            since: NOW - 3599.0,
        }];
        assert_eq!(
            lines(&s),
            vec!["SUSPECT - SCOPED stop r claims,rounds OVERDUE: owner me, release condition: the bead lands"]
        );
        s.reserved[0].since = NOW - 3600.0;
        assert_eq!(lines(&s).len(), 2);
        assert!(
            lines(&s)[1].contains("reservation sp-z OVERDUE: owner you, release condition: ship")
        );
    }

    #[test_id(t31xffz)]
    #[test]
    fn the_next_look_is_the_earliest_threshold_crossing_after_now() {
        let r = row("sp-s", "SUBMITTED", 10.0);
        let s = snap(vec![r], vec![]);
        let since = NOW - 600.0;
        let expect = ((since + 31.0 * 60.0) * 1000.0) as u64 + 1;
        let batch = ((since + 20.0 * 60.0) * 1000.0) as u64 + 1;
        assert_eq!(
            crossing(&sweep(), &s, (NOW * 1000.0) as u64),
            Some(batch.min(expect))
        );
        assert_eq!(crossing(&sweep(), &s, expect), None);
    }

    #[test_id(tzw2oey)]
    #[test]
    fn a_working_lease_and_an_unreviewed_manual_hold_each_set_a_wake() {
        let mut w = row("sp-w", "WORKING", 0.0);
        w.since = None;
        w.lease_until = NOW + 500.0;
        let at = crossing(&sweep(), &snap(vec![w], vec![]), (NOW * 1000.0) as u64);
        assert_eq!(at, Some(((NOW + 500.0) * 1000.0) as u64 + 1));
        let mut h = row("sp-h", "READY", 0.0);
        h.since = None;
        h.holds = vec!["manual".into()];
        h.held_at = Some(NOW);
        let at = crossing(&sweep(), &snap(vec![h], vec![]), (NOW * 1000.0) as u64);
        assert_eq!(at, Some(((NOW + 61.0 * 60.0) * 1000.0) as u64 + 1));
    }

    #[test_id(twcuvea)]
    #[test]
    fn repairable_adds_beads_whose_row_is_still_open_to_the_rowless() {
        let s = snap(
            vec![row("sp-o", "OPEN", 1.0), row("sp-k", "READY", 1.0)],
            vec![
                bead("sp-n", &["repo:home"]),
                bead("sp-o", &[]),
                bead("sp-k", &[]),
            ],
        );
        let ids: Vec<String> = repairable("ask", &s).into_iter().map(|r| r.id).collect();
        assert_eq!(ids, vec!["sp-n", "sp-o"]);
        assert_eq!(rowless("ask", &s)[0].repo.as_deref(), Some("home"));
    }

    #[test_id(totsnkt)]
    #[test]
    fn claim_unset_names_only_ready_and_rework_rows() {
        let mut a = row("sp-a", "READY", 1.0);
        let mut b = row("sp-b", "WORKING", 1.0);
        let mut c = row("sp-c", "REWORK", 1.0);
        for r in [&mut a, &mut b, &mut c] {
            r.claim_unset = true;
        }
        assert_eq!(
            claim_unset(&snap(vec![a, b, c], vec![])),
            vec!["sp-a", "sp-c"]
        );
    }

    #[test_id(t7ccmoc)]
    #[test]
    fn the_hold_in_history_is_the_newest_applied_manual_hold_not_followed_by_an_unhold() {
        let ev = |event: &str, at: f64, applied: bool| {
            serde_json::json!({"event": event, "at": at, "applied": applied,
                "evidence": {event: {"kind": "Manual"}}})
        };
        let held = serde_json::json!([ev("Hold", 5.0, true), ev("Hold", 9.0, false)]);
        assert_eq!(hold_in_history(&held).map(|h| h.0), Some(5.0));
        let released = serde_json::json!([ev("Hold", 5.0, true), ev("Unhold", 6.0, true)]);
        assert_eq!(hold_in_history(&released), None);
        assert_eq!(hold_in_history(&serde_json::json!("nope")), None);
    }

    #[test_id(tny2egw)]
    #[test]
    fn a_repair_is_reported_once_per_bead_with_its_mirrored_edges() {
        let mut b = bead("sp-n", &["repo:home"]);
        b.priority = 1;
        let s = snap(vec![row("sp-c", "READY", 1.0)], vec![b]);
        let said = repair_reports(
            &s,
            &Repaired {
                ids: vec!["sp-n".into(), "sp-gone".into()],
                edges: [("sp-n".to_string(), vec!["sp-x".to_string()])].into(),
                claimed: vec!["sp-c".into()],
            },
        );
        assert_eq!(said.len(), 2);
        assert_eq!(
            said[0],
            "REPAIRED sp-c READY bead had no claim inputs; wrote them"
        );
        assert_eq!(
            said[1],
            "REPAIRED sp-n open bead had no lifecycle row; created it (priority 1, repo home); mirrored blocks edges sp-x"
        );
    }

    #[test_id(tedmkhk)]
    #[test]
    fn a_finding_is_filed_under_the_item_it_names_and_a_stop_under_all() {
        assert_eq!(subject("SUSPECT sp-a READY POISONED (x)"), "sp-a");
        assert_eq!(subject("SUSPECT - SCOPED reservation sp-z OVERDUE"), "sp-z");
        assert_eq!(subject("SUSPECT - SCOPED stop r claims OVERDUE"), "all");
        assert_eq!(subject(""), "all");
    }

    #[test_id(tzhh63g)]
    #[test]
    fn only_a_wait_for_a_builder_carries_its_own_priority() {
        assert_eq!(
            own_priority("SUSPECT sp-a READY P0 WAITING over 5m"),
            Some("P0")
        );
        assert_eq!(own_priority("SUSPECT sp-a READY POISONED (P0 sp-b)"), None);
    }

    fn found(key: &str, line: &str) -> Suspect {
        Suspect {
            key: key.into(),
            line: line.into(),
        }
    }

    #[test_id(tddbusg)]
    #[test]
    fn a_finding_keeps_its_first_text_while_its_keys_are_unchanged() {
        let first = [found("SUSPECT sp-a k", "SUSPECT sp-a READY over 31m")];
        let (published, change) = topics(&Carry::default(), &first, 1000);
        assert!(change.is_some());
        let carry = Carry {
            published,
            seen: first.iter().map(|s| s.key.clone()).collect(),
        };
        let later = [found("SUSPECT sp-a k", "SUSPECT sp-a READY over 99m")];
        let (kept, change) = topics(&carry, &later, 2000);
        assert!(change.is_none(), "an age moving republishes nothing");
        assert!(kept["sp-a"].text.contains("31m"));
    }

    #[test_id(tg5n8wz)]
    #[test]
    fn a_finding_that_is_no_longer_found_is_cleared() {
        let first = [found("SUSPECT sp-a k", "SUSPECT sp-a READY x")];
        let (published, _) = topics(&Carry::default(), &first, 1000);
        let carry = Carry {
            published,
            seen: first.iter().map(|s| s.key.clone()).collect(),
        };
        let (_, change) = topics(&carry, &[], 2000);
        assert_eq!(change.expect("a clear").clear, vec!["sp-a".to_string()]);
    }

    #[test_id(tvcdn5n)]
    #[test]
    fn a_pass_leaves_out_the_rowless_finding_of_a_bead_the_repair_just_gave_a_row() {
        let s = snap(vec![], vec![bead("sp-n", &[])]);
        let repaired = Repaired {
            ids: vec!["sp-n".into()],
            ..Default::default()
        };
        let (next, change) = pass(&sweep(), &Carry::default(), &s, None, &repaired, NOW);
        assert!(next.seen.is_empty());
        assert!(change.is_none());
        let (unrepaired, _) = pass(
            &sweep(),
            &Carry::default(),
            &s,
            None,
            &Repaired::default(),
            NOW,
        );
        assert_eq!(unrepaired.seen.len(), 1);
    }

    fn world(s: Snapshot) -> String {
        serde_json::to_string(&s).unwrap()
    }

    #[test_id(t6z11bm)]
    #[test]
    fn a_tick_asks_to_observe_and_rearms() {
        let mut rig = watching(sweep().registration(), OBSERVE, || {
            world(Snapshot::default())
        });
        tick(&mut rig, STREAM, TICK);
        rig.advance(60_000).unwrap();
        assert_eq!(rigs::asked(&rig, OBSERVE), 2);
    }

    #[test_id(tt4ppy3)]
    #[test]
    fn a_world_with_nothing_rowless_is_judged_without_a_repair() {
        let mut p = row("sp-p", "READY", 1.0);
        p.holds = vec!["poison".into()];
        let mut rig = watching(sweep().registration(), OBSERVE, move || {
            world(snap(vec![p.clone()], vec![]))
        });
        tick(&mut rig, STREAM, TICK);
        assert_eq!(rigs::asked(&rig, REPAIR), 0);
        assert!(publishes(&rig)[0].to_string().contains("POISONED"));
        assert!(rig.journaled().iter().any(|e| e.kind.tag == STATE));
    }

    #[test_id(tjitubi)]
    #[test]
    fn a_rowless_bead_is_repaired_then_observed_again_and_reported() {
        let before = snap(vec![], vec![bead("sp-n", &["repo:home"])]);
        let after = snap(
            vec![row("sp-n", "READY", 1.0)],
            vec![bead("sp-n", &["repo:home"])],
        );
        let (b, a) = (world(before), world(after));
        let mut rig = TaskRig::new(1, sweep().registration())
            .unwrap()
            .double(OBSERVE, move |input| {
                Ok(if input.contains("\"ids\"") {
                    a.clone()
                } else {
                    b.clone()
                })
            })
            .double(REPAIR, |input| {
                let asked: Repair = serde_json::from_str(input).unwrap();
                Ok(serde_json::to_string(&Repaired {
                    ids: asked.ids,
                    ..Default::default()
                })
                .unwrap())
            })
            .double(task_kernel::answers::WATCH_PUBLISH, |_| Ok(String::new()));
        tick(&mut rig, STREAM, TICK);
        let repairs: Vec<_> = rig
            .requested()
            .iter()
            .filter(|q| q.name == REPAIR)
            .collect();
        assert_eq!(repairs.len(), 1);
        assert_eq!(repairs[0].input, r#"{"ids":["sp-n"],"claims":[]}"#);
        assert_eq!(rigs::asked(&rig, OBSERVE), 2);
        assert!(publishes(&rig).iter().any(|p| p
            .to_string()
            .contains("REPAIRED sp-n open bead had no lifecycle row")));
        assert!(
            !publishes(&rig)
                .iter()
                .any(|p| p.to_string().contains("ROWLESS")),
            "a repaired bead is not a finding"
        );
    }

    #[test_id(tgnno9z)]
    #[test]
    fn one_repair_is_asked_for_at_most_a_batch_of_beads() {
        let content: Vec<Bead> = (0..REPAIR_BATCH + 50)
            .map(|n| bead(&format!("sp-{n:04}"), &[]))
            .collect();
        let w = world(snap(vec![], content));
        let mut rig = TaskRig::new(1, sweep().registration())
            .unwrap()
            .double(OBSERVE, move |_| Ok(w.clone()))
            .double(REPAIR, |_| Err("stop here".into()));
        tick(&mut rig, STREAM, TICK);
        let repair = rig.requested().iter().find(|q| q.name == REPAIR).unwrap();
        let asked: Repair = serde_json::from_str(&repair.input).unwrap();
        assert_eq!(asked.ids.len(), REPAIR_BATCH);
    }

    #[test_id(tmbnpfd)]
    #[test]
    fn unwritten_claim_inputs_are_sent_for_repair_after_the_ids() {
        let mut r = row("sp-c", "READY", 1.0);
        r.claim_unset = true;
        let w = world(snap(vec![r], vec![]));
        let mut rig = TaskRig::new(1, sweep().registration())
            .unwrap()
            .double(OBSERVE, move |_| Ok(w.clone()))
            .double(REPAIR, |_| Err("stop here".into()));
        tick(&mut rig, STREAM, TICK);
        let repair = rig.requested().iter().find(|q| q.name == REPAIR).unwrap();
        assert_eq!(repair.input, r#"{"ids":[],"claims":["sp-c"]}"#);
    }

    #[test_id(toeujqw)]
    #[test]
    fn a_failed_repair_asks_for_nothing_more_that_pass() {
        let w = world(snap(vec![], vec![bead("sp-n", &[])]));
        let mut rig = TaskRig::new(1, sweep().registration())
            .unwrap()
            .double(OBSERVE, move |_| Ok(w.clone()))
            .double(REPAIR, |_| Err("store down".into()));
        tick(&mut rig, STREAM, TICK);
        assert_eq!(rigs::asked(&rig, OBSERVE), 1);
        assert!(publishes(&rig).is_empty());
    }

    #[test_id(ton3z05)]
    #[test]
    fn a_malformed_observe_answer_decides_nothing() {
        let mut rig = watching(sweep().registration(), OBSERVE, || "{".into());
        tick(&mut rig, STREAM, TICK);
        assert!(publishes(&rig).is_empty());
        assert!(rig.journaled().iter().all(|e| e.kind.tag != STATE));
    }

    #[test_id(t4wcitd)]
    #[test]
    fn an_observe_that_times_out_decides_nothing() {
        let mut rig = TaskRig::new(1, sweep().registration())
            .unwrap()
            .timing_out();
        tick(&mut rig, STREAM, TICK);
        assert!(publishes(&rig).is_empty());
        assert!(rig.journaled().iter().all(|e| e.kind.tag != STATE));
    }
}
