//! SUSPECT findings: every live bead is classified (OK, BLOCKED, HELD, ASK, SUSPECT). The world
//! supplies one snapshot per pass; `pass` does no IO. An open bead with no lifecycle row is
//! repaired between observing and deciding. Each item's standing SUSPECT lines are held on
//! `watch/bead-sweep/<id>`.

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
        let called: crate::Called =
            crate::called(view);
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
