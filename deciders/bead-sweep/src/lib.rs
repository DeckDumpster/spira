//! BEAD SWEEP: every live bead is classified (OK, BLOCKED, HELD, ASK, SUSPECT). A woken turn asks
//! the row's observe for what lies in files (scoped stops, open integrations, the repositories
//! that land by pull request); the turn that hears it is given the live content beads and the live
//! lifecycle rows as declared reads, and the rows of the beads the sweep names that hold no
//! live row, asked of the store by id. An open bead with no lifecycle row, or a READY or REWORK row
//! whose claim inputs were never written, is repaired, and the world observed again. Each item's
//! standing SUSPECT lines are held on `watch/bead-sweep/<id>`.

mod hold;

use std::collections::{BTreeMap, BTreeSet};

use conditions::{report, resend, Change, Published};
use decider::{
    Arg, Ask, Decider, Decision, Effect, Event, Facts, Input, Outcome, Request, Root, Values, Watch,
};
use serde::{Deserialize, Serialize};
use nonwork_pure::{is_open, status_args, status_of, Kind, Which};
use serde_json::Value;

use crate::hold_sweep::delivered::{Delivery, Known, Looked};
use crate::hold_sweep::open_asks;
use crate::sentinel_call::plan::{Rank, TaskLimit};
pub use hold::{hold_review_of, review};

pub const NAME: &str = "bead-sweep";
pub const STREAM: &str = "watch.bead-sweep";
pub const TICK: &str = "bead-sweep.tick";
pub const STATE: &str = "bead-sweep.state";
pub const OBSERVE: &str = "bead-sweep.observe";
pub const REPAIR: &str = "bead-sweep.repair";

pub const INTERVAL_KEY: &str = "SPIRA_RUNTIME_BEAD_SWEEP_SECS";
pub const ASK_LABEL_KEY: &str = "SPIRA_ASK_LABEL";
pub const HOME_REPO_KEY: &str = "SPIRA_HOME_REPO";
pub const HOLD_KEY: &str = "SPIRA_BEAD_SWEEP_HOLD_MIN";
pub const REWORK_KEY: &str = "SPIRA_BEAD_SWEEP_REWORK_MIN";
pub const CERT_KEY: &str = "SPIRA_BEAD_SWEEP_CERT_MIN";
pub const WAIT_KEY: &str = "SPIRA_BEAD_SWEEP_WAIT_MIN";
pub const BATCH_KEY: &str = "SPIRA_BEAD_SWEEP_BATCH_MIN";
pub const STOP_REVIEW_KEY: &str = "SPIRA_SCOPED_STOP_REVIEW_SECS";
pub use bias_pure::REPAIR_LABEL_KEYS;
/// The topics of the scoped stops, overload holds and capacity pauses.
pub const STOPS_TOPIC: &str = "stop/#";

/// The declared reads: the live rows, the live content beads, and the rows of the ids the last
/// turn carried.
pub const ROWS: &str = "rows";
pub const CONTENT: &str = "content";
pub const TERMINAL: &str = "terminal";
pub const BIAS: &str = "bias";
pub const ASKS: &str = "asks";
/// The lifecycle states a sweep reads.
pub const SWEPT_STATES: &str = "READY,REWORK,SUBMITTED,CERTIFIED,WORKING,OPEN,IN_DELIVERY";
/// Stands for no id until the carry holds the ids to read.
pub const NO_IDS: &str = "none";
/// The task whose carry says what the scheduler judged of the task room.
pub const CALL: &str = crate::sentinel_call::NAME;

const DEADLINE_MS: u64 = 10_000;
const DONE: [&str; 4] = ["LANDED", "DONE", "DROPPED", "SUPERSEDED"];

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Config {
    pub interval_ms: u64,
    pub ask_label: String,
    pub home_repo: String,
    pub hold_min: u64,
    pub rework_min: u64,
    pub cert_min: u64,
    pub wait_min: u64,
    pub batch_min: u64,
    pub stop_review_secs: u64,
    /// The labels that mark an item a repair under a bias.
    pub repair_labels: Vec<String>,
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
    /// When the last hold on the row was lifted.
    #[serde(default)]
    pub unheld_at: Option<f64>,
    /// When the readiness judgement last turned the row claimable, which a landed blocker does.
    #[serde(default)]
    pub claimable_at: Option<f64>,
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
    /// When the standing ask hold was placed.
    #[serde(default)]
    pub ask_since: Option<u64>,
    #[serde(default)]
    pub tip: Option<String>,
}

/// The call scheduler's judgement of task room: since when a slot has been open, and when it last judged.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Room {
    pub since_ms: Option<u64>,
    pub at_ms: u64,
    pub limit: Option<TaskLimit>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Bead {
    pub id: String,
    pub labels: Vec<String>,
    pub issue_type: Option<String>,
    /// Its bd status is `open`, as judged through the non-work scope: a decider compares no bd
    /// status itself.
    pub open: bool,
    pub priority: i64,
    pub title: String,
    #[serde(default)]
    pub parent: Option<String>,
    #[serde(default)]
    pub external_ref: Option<String>,
    #[serde(default)]
    pub drafted_by: Option<String>,
    #[serde(default)]
    pub came_from: Option<String>,
}

impl bias_pure::Facts for Bead {
    fn id(&self) -> &str {
        &self.id
    }
    fn parent(&self) -> Option<&str> {
        self.parent.as_deref()
    }
    fn labels(&self) -> &[String] {
        &self.labels
    }
    fn external_ref(&self) -> Option<&str> {
        self.external_ref.as_deref()
    }
    fn drafted_by(&self) -> Option<&str> {
        self.drafted_by.as_deref()
    }
    fn came_from(&self) -> Option<&str> {
        self.came_from.as_deref()
    }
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
    /// The rules of the operator's bias, in order; empty with none set.
    #[serde(default)]
    pub bias: Vec<String>,
    /// What was delivered for the ask holds.
    #[serde(default)]
    pub asks: Known,
    /// The stacked bases that cannot be built.
    #[serde(default)]
    pub waits: Vec<StackWait>,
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
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Carry {
    pub seen: BTreeSet<String>,
    pub published: Published,
    /// The ids the next turn's terminal read asks the store for, comma-joined; [`NO_IDS`] for none.
    pub asking: String,
    /// The passes in a row that could not read their facts.
    #[serde(skip_serializing_if = "is_zero")]
    pub failures: u32,
}

fn is_zero(n: &u32) -> bool {
    *n == 0
}

impl Default for Carry {
    fn default() -> Self {
        Carry {
            seen: BTreeSet::new(),
            published: Published::new(),
            asking: NO_IDS.to_string(),
            failures: 0,
        }
    }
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
        .filter(|b| is_ours(ask_label, b, &rows, &term) && b.open)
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
                    && b.open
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
    p: &Config,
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
    let mut blind: Option<&str> = None;
    let mut unanswered = |r: &Row| match snap.asks.delivery(&r.id, r.ask_since) {
        Ok(d) => d == Delivery::Nowhere,
        Err(e) => {
            blind = Some(e);
            false
        }
    };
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
            unanswered(r).then(|| format!("ASK HOLD unanswered ({why})"))
        } else if let Some((due, text)) =
            hold_review_of(&r.holds, &r.reason, r.hold_review.as_deref())
        {
            (due as f64 <= now).then(|| {
                format!(
                    "HOLD REVIEW OVERDUE since {} ({text})",
                    iso(due.max(0) as u64)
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
        } else if let Some((tail, line)) = pool_wait(p, snap, &content, r, room, now) {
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
        if matches!(st, "READY" | "REWORK") {
            let stack: BTreeMap<String, String> = r
                .blocked_by
                .iter()
                .filter_map(|b| rows.get(b.as_str()))
                .filter(|b| matches!(b.state.as_str(), "CERTIFIED" | "IN_DELIVERY"))
                .filter_map(|b| Some((b.id.clone(), b.tip.clone()?)))
                .collect();
            let held = |w: &&StackWait| w.parties.iter().all(|(p, t)| stack.get(p) == Some(t));
            if let Some(w) = snap.waits.iter().find(held) {
                let line = format!("{i} {st} {}", w.text);
                out.push((line.clone(), line));
            }
        }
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
    if let Some(e) = blind {
        let l = format!("- ASK HOLDS cannot tell whether their questions were delivered: {e}");
        out.push(("- ASK HOLDS cannot tell".to_string(), l));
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
pub fn crossing(p: &Config, snap: &Snapshot, now_ms: u64) -> Option<u64> {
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
        if r.holds.iter().any(|h| h == "ask")
            && snap.asks.delivery(&r.id, r.ask_since) == Ok(Delivery::Unseen)
        {
            at.push((now_ms / 1000 + 1) as f64);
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
    p: &Config,
    snap: &Snapshot,
    content: &BTreeMap<&str, &Bead>,
    r: &Row,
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
    if !(full && eligible && r.claim.as_deref() == Some("claimable")) {
        return None;
    }
    let claimable = claimable_since(r, now);
    let age = ((now - claimable) / 60.0).trunc() as i64;
    if age <= p.rework_min as i64 || holders_outrank(snap, content, r, room, claimable) {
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
    let group = group_note(&snap.bias, &p.repair_labels, &snap.content, &r.id);
    let holders: Vec<String> = ids
        .iter()
        .map(|id| format!("{id} {}", priority(id)))
        .collect();
    let judged = room.map_or(String::new(), |x| iso(x.at_ms / 1000));
    let limit = match room.and_then(|x| x.limit.as_ref()) {
        Some(l) => format!("{} {} of {} held, judged {judged}", l.name, l.held, l.limit),
        None => format!("limit unknown, judged {judged}"),
    };
    Some((
        format!("{head} for a builder slot: pool full"),
        format!(
            "{head} over {age}m for a builder slot: pool full ({limit}), working: {}{group}",
            holders.join(", ")
        ),
    ))
}

/// Under a bias, `; repair`, `; group <rule> (<n> of <m>)` or `; group rest`; with none, nothing.
fn group_note(rules: &[String], repairs: &[String], content: &[Bead], id: &str) -> String {
    if rules.is_empty() {
        return String::new();
    }
    let bias = bias_pure::Bias::new(rules, repairs, |p| content.iter().find(|x| x.id == p));
    let place = content
        .iter()
        .find(|b| b.id == id)
        .map_or(bias_pure::Place { repair: false, group: rules.len() }, |b| bias.place(b));
    match (place.repair, rules.get(place.group)) {
        (true, _) => "; repair".to_string(),
        (false, Some(rule)) => format!("; group {rule} ({} of {})", place.group + 1, rules.len()),
        (false, None) => "; group rest".to_string(),
    }
}

/// When the row became claimable: the latest of its state entry, its readiness turning claimable (its last blocker landing) and its last hold's lifting.
fn claimable_since(r: &Row, now: f64) -> f64 {
    r.since
        .into_iter()
        .chain(r.unheld_at)
        .chain(r.claimable_at)
        .fold(r.since.unwrap_or(now), f64::max)
}

/// Every holder of the full pool is known, and each either took its slot before the item became claimable or ranks at or above it. Any holder the sweep cannot read, or a holder count the scheduler did not name in full, is not this.
fn holders_outrank(
    snap: &Snapshot,
    content: &BTreeMap<&str, &Bead>,
    r: &Row,
    room: Option<&Room>,
    claimable: f64,
) -> bool {
    let Some(limit) = room.and_then(|x| x.limit.as_ref()) else {
        return false;
    };
    if limit.holders.is_empty() || (limit.holders.len() as i64) < limit.held {
        return false;
    }
    let Some(item) = content.get(r.id.as_str()) else {
        return false;
    };
    let item = Rank {
        express: r.express,
        rework: r.state == "REWORK",
        repair: false,
        priority: item.priority,
    };
    limit.holders.iter().all(|h| {
        let (Some(row), Some(bead)) = (
            snap.rows.iter().find(|x| x.id == *h && x.state == "WORKING"),
            content.get(h.as_str()),
        ) else {
            return false;
        };
        let Some(took) = row.since else {
            return false;
        };
        took <= claimable
            || Rank {
                express: row.express,
                rework: false,
                repair: false,
                priority: bead.priority,
            }
            .at_least(item)
    })
}

/// The row for a REWORK bead past the threshold, or none while the claim rule or a full scheduler explains the wait.
fn unclaimed_rework(
    p: &Config,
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
            format!("judged at {}", iso(x.at_ms / 1000))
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
    conditions::settle_levelled(NAME, &carry.published, conditions.collect(), now_ms)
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
    p: &Config,
    carry: &Carry,
    snap: &Snapshot,
    room: Option<&Room>,
    repaired: &Repaired,
    now: f64,
) -> (Carry, Option<Change>) {
    let found: Vec<Suspect> = suspects(p, snap, room, &repaired.claimed, now)
        .into_iter()
        .chain(unchecked(carry, snap))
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
        asking: carry.asking.clone(),
        failures: 0,
    };
    (next, change)
}


/// The ask holds already named whose delivery cannot be read now: they stand, since dropping
/// one would say it again when the read recovers.
fn unchecked<'a>(carry: &'a Carry, snap: &'a Snapshot) -> impl Iterator<Item = Suspect> + 'a {
    carry
        .seen
        .iter()
        .filter(|key| {
            key.contains(" ASK HOLD unanswered")
                && snap.rows.iter().any(|r| {
                    key.split_whitespace().nth(1) == Some(r.id.as_str())
                        && r.holds.iter().any(|h| h == "ask")
                        && snap.asks.delivery(&r.id, r.ask_since).is_err()
                })
        })
        .map(|key| Suspect {
            key: key.clone(),
            line: key.clone(),
        })
}

/// `YYYY-MM-DDTHH:MM:SSZ` of an epoch second.
fn iso(secs: u64) -> String {
    crate::sentinel_wire::iso_utc(secs as i64)
}

/// A stacked base that cannot be built: the prerequisites at their tips, and what ends the wait.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StackWait {
    pub parties: BTreeMap<String, String>,
    pub text: String,
}

/// What the observe answers: what lies in files.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Files {
    pub stops: Vec<Stop>,
    pub reserved: Vec<Reservation>,
    /// Open integrations and their members, in record order.
    pub carried: Vec<(String, Vec<String>)>,
    pub pr_repos: BTreeSet<String>,
    /// The Concierge's mail about the beads held on an ask. Required: an answer without it is
    /// not one that read no questions.
    pub concierge: Looked,
    #[serde(default)]
    pub waits: Vec<StackWait>,
}

/// What the sentinel call's carried state says of the task room.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct Called {
    pub room_since_ms: Option<u64>,
    pub room_at_ms: Option<u64>,
    pub task_limit: Option<TaskLimit>,
}

/// A JSON number, or a string of digits, as a float; anything else is zero.
fn as_num(v: &Value) -> f64 {
    v.as_f64()
        .or_else(|| v.as_str().and_then(|s| s.trim().parse().ok()))
        .unwrap_or(0.0)
}

/// A list column, as an array or as JSON text.
fn strings(v: &Value) -> Vec<String> {
    let parsed = v
        .as_str()
        .and_then(|s| serde_json::from_str::<Value>(s).ok());
    parsed
        .as_ref()
        .unwrap_or(v)
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|x| x.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
}

/// The lifecycle row's Express column as a flag.
fn express(v: Option<&Value>) -> bool {
    match v {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(Value::String(s)) => s == "1" || s == "true",
        Some(Value::Number(n)) => n.as_u64() == Some(1),
        Some(_) => false,
    }
}

fn sweep_row(r: &Value) -> Option<Row> {
    let since = [&r["since"], &r["updated_at"]]
        .into_iter()
        .map(as_num)
        .find(|n| *n != 0.0);
    Some(Row {
        id: r["bead_id"].as_str()?.to_string(),
        state: r["state"].as_str().unwrap_or("").to_string(),
        holds: strings(&r["holds"]),
        since,
        blocked_by: strings(&r["blocked_by"]),
        reason: r["reason"].as_str().unwrap_or("").to_string(),
        lease_until: as_num(&r["lease_until"]),
        holder: match &r["holder"] {
            Value::Null => None,
            Value::String(s) => Some(s.clone()),
            other => Some(other.to_string()),
        },
        hold_review: None,
        held_at: None,
        unheld_at: Some(as_num(&r["unheld_at"])).filter(|n| *n != 0.0),
        claimable_at: r["claimable_since"]
            .as_str()
            .and_then(crate::sentinel_wire::parse_iso_utc)
            .map(|t| t as f64),
        claim: r["claim_view"]["verdict"].as_str().map(str::to_string),
        claim_unset: r["claim"].is_null(),
        claim_why: claim_why(&r["claim_view"]),
        express: express(r.get("express")),
        ask_since: Some(as_num(&r["ask_since"]) as u64).filter(|n| *n != 0),
        tip: r["tip"].as_str().filter(|t| !t.is_empty()).map(str::to_string),
    })
}

fn claim_why(view: &Value) -> Option<String> {
    let missing = strings(&view["missing"]);
    if missing.is_empty() {
        return view["error"].as_str().map(str::to_string);
    }
    Some(
        missing
            .iter()
            .map(|m| format!("no {m}"))
            .collect::<Vec<_>>()
            .join(", "),
    )
}

/// The arguments of the live content beads read: every live status, no limit, and only what
/// [`live_beads`] takes from a row.
pub fn content_argv() -> Vec<String> {
    let [flag, filter] = status_args(Kind::Ask, Which::Live);
    ["content", "list"]
        .map(String::from)
        .into_iter()
        .chain([flag, filter])
        .chain(["--lineage", "--json", "--limit", "0"].map(String::from))
        .collect()
}

/// The live content beads `content list` printed, each judged open through the non-work scope.
pub fn live_beads(printed: &str) -> Result<Vec<Bead>, String> {
    Ok(listed(CONTENT, printed)?
        .iter()
        .filter_map(|b| {
            Some(Bead {
                id: b["id"].as_str()?.to_string(),
                labels: strings(&b["labels"]),
                issue_type: b["issue_type"].as_str().map(str::to_string),
                open: is_open(Kind::Ask, status_of(Kind::Ask, b)),
                priority: b["priority"].as_i64().unwrap_or(2),
                title: b["title"].as_str().unwrap_or("").to_string(),
                parent: parent_of(b),
                external_ref: b["external_ref"]
                    .as_str()
                    .filter(|r| !r.is_empty())
                    .map(str::to_string),
                drafted_by: metadata_str(b, drafts::DRAFTED_BY_KEY),
                came_from: metadata_str(b, drafts::CAME_FROM_KEY),
            })
        })
        .collect())
}

fn parent_of(b: &Value) -> Option<String> {
    b["parent"]
        .as_str()
        .map(str::to_string)
        .or_else(|| {
            b["dependencies"].as_array()?.iter().find_map(|d| {
                (d["type"].as_str().or(d["dependency_type"].as_str()) == Some("parent-child"))
                    .then(|| d["depends_on_id"].as_str().or(d["id"].as_str()))
                    .flatten()
                    .map(str::to_string)
            })
        })
        .filter(|p| !p.is_empty())
}

fn metadata_str(b: &Value, key: &str) -> Option<String> {
    let meta: Value = match b.get("metadata")? {
        Value::String(text) => serde_json::from_str(text).ok()?,
        other => other.clone(),
    };
    meta.get(key)?
        .as_str()
        .filter(|r| !r.is_empty())
        .map(str::to_string)
}

/// The rules of the bias `bias show` printed; none when no bias is set.
pub fn bias_rules(printed: &str) -> Result<Vec<String>, String> {
    let v: Value = serde_json::from_str(printed.trim()).map_err(|e| format!("{BIAS} unparsed: {e}"))?;
    Ok(strings(&v["rules"]))
}

fn listed(fact: &str, printed: &str) -> Result<Vec<Value>, String> {
    match serde_json::from_str::<Value>(printed.trim()) {
        Ok(Value::Array(list)) => Ok(list),
        Ok(_) => Err(format!("{fact} is not an array")),
        Err(e) => Err(format!("{fact} unparsed: {e}")),
    }
}

/// The live rows the store printed: each manual hold that is the sweep's to judge read with when
/// it was raised and the review date it was raised with.
pub fn store_part(ask_label: &str, rows: &str, beads: &[Bead]) -> Result<Vec<Row>, String> {
    let labels_of: BTreeMap<&str, &Vec<String>> =
        beads.iter().map(|b| (b.id.as_str(), &b.labels)).collect();
    let mut out = vec![];
    for raw in listed(ROWS, rows)? {
        let Some(mut r) = sweep_row(&raw) else {
            continue;
        };
        let ours = r.holds.iter().any(|h| h == "manual")
            && !r.holds.iter().any(|h| h == "poison" || h == "ask")
            && !labels_of
                .get(r.id.as_str())
                .is_some_and(|l| l.iter().any(|x| x == ask_label));
        if ours && review(&r.reason).is_none() {
            let raise = Some(&raw["manual_hold"]).filter(|m| m.is_object()).ok_or_else(|| format!("{}: held manual but its record has no manual_hold; the store has not applied the manual_hold migration", r.id))?;
            if let Some(at) = raise["at"].as_f64() {
                r.held_at = Some(at);
                r.hold_review = raise["detail"]
                    .as_str()
                    .filter(|d| review(d).is_some())
                    .map(str::to_string);
            }
        }
        out.push(r);
    }
    Ok(out)
}

/// The beads the sweep names that hold no live row: the store is asked their rows by id.
pub fn unrowed(rows: &[Row], beads: &[Bead]) -> BTreeSet<String> {
    let live: BTreeSet<&str> = rows.iter().map(|r| r.id.as_str()).collect();
    beads
        .iter()
        .map(|b| b.id.as_str())
        .chain(rows.iter().flat_map(|r| r.blocked_by.iter().map(String::as_str)))
        .filter(|i| !live.contains(i))
        .map(str::to_string)
        .collect()
}

/// The terminal rows among those the store printed for an ids read.
pub fn terminal_of(printed: &str) -> Result<Vec<(String, String)>, String> {
    Ok(listed(TERMINAL, printed)?
        .iter()
        .filter_map(|r| {
            Some((
                r["bead_id"].as_str()?.to_string(),
                r["state"].as_str()?.to_string(),
            ))
        })
        .filter(|(_, st)| DONE.contains(&st.as_str()))
        .collect())
}

fn asking_of(ids: &BTreeSet<String>) -> String {
    if ids.is_empty() {
        return NO_IDS.to_string();
    }
    ids.iter().cloned().collect::<Vec<_>>().join(",")
}

/// What one turn's rows read says: the rows, and the ids still to be asked by id.
struct Read {
    rows: Vec<Row>,
    content: Vec<Bead>,
    bias: Vec<String>,
    want: BTreeSet<String>,
}

fn read(cfg: &Config, facts: &Facts) -> Result<Read, String> {
    let content = live_beads(facts.read(CONTENT)?)?;
    let rows = store_part(&cfg.ask_label, facts.read(ROWS)?, &content)?;
    let want = unrowed(&rows, &content);
    let bias = facts
        .read(BIAS)
        .ok()
        .and_then(|printed| bias_rules(printed).ok())
        .unwrap_or_default();
    Ok(Read {
        rows,
        content,
        bias,
        want,
    })
}

/// The ids a repair is asked for: rowless beads first, then unwritten claims, each list cut to
/// [`REPAIR_BATCH`] beads and the input to [`REPAIR_BYTES`].
fn repair_of(ask_label: &str, snap: &Snapshot) -> Repair {
    let mut spent = "{\"ids\":[]}".len();
    let first = spent;
    let ids: Vec<String> = repairable(ask_label, snap)
        .into_iter()
        .take(REPAIR_BATCH)
        .map(|r| r.id)
        .take_while(|id| {
            let next = spent + serde_json::to_string(id).map_or(0, |j| j.len()) + 1;
            (next <= REPAIR_BYTES || spent == first)
                .then(|| spent = next)
                .is_some()
        })
        .collect();
    let mut claims = vec![];
    for id in claim_unset(snap)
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
    Repair { ids, claims }
}

/// One publish input's most bytes, well under the store's column once journaled.
const CHANGE_BYTES: usize = 16 * 1024;

/// `change` as changes whose inputs each fit [`CHANGE_BYTES`]; one value past it goes alone.
fn parts(change: Change) -> Vec<Change> {
    fn bytes(v: &impl Serialize) -> usize {
        serde_json::to_string(v).map_or(0, |s| s.len()) + 1
    }
    let empty = || Change {
        prefix: change.prefix.clone(),
        set: BTreeMap::new(),
        clear: vec![],
        seq: change.seq,
        event: None,
    };
    let (mut out, mut part, mut spent) = (vec![], empty(), 0);
    part.event.clone_from(&change.event);
    for (subject, value) in change.set.clone() {
        let cost = bytes(&subject) + bytes(&value);
        if spent > 0 && spent + cost > CHANGE_BYTES {
            out.push(std::mem::replace(&mut part, empty()));
            spent = 0;
        }
        spent += cost;
        part.set.insert(subject, value);
    }
    for subject in change.clear.clone() {
        let cost = bytes(&subject);
        if spent > 0 && spent + cost > CHANGE_BYTES {
            out.push(std::mem::replace(&mut part, empty()));
            spent = 0;
        }
        spent += cost;
        part.clear.push(subject);
    }
    out.push(part);
    out
}

fn probe(input: String) -> Effect {
    Effect::Probe(Request {
        name: OBSERVE.into(),
        key: OBSERVE.into(),
        input,
        deadline_ms: DEADLINE_MS,
    })
}

fn unchanged(carry: &Carry) -> Decision<Carry> {
    Decision {
        effects: vec![],
        carry: carry.clone(),
        next_wake_ms: None,
    }
}

/// Decides nothing and takes the pass again on the shared retry schedule.
fn retry(carry: &Carry, now_ms: u64) -> Decision<Carry> {
    let failures = carry.failures.saturating_add(1).min(decider::RETRIES + 1);
    Decision {
        effects: vec![],
        carry: Carry {
            failures,
            ..carry.clone()
        },
        next_wake_ms: decider::retry_at_ms(failures, now_ms),
    }
}

/// Carries `asking` to the next turn's read without journaling it.
fn asking(carry: &Carry, ids: &BTreeSet<String>) -> (Carry, Vec<Effect>) {
    let next = Carry {
        asking: asking_of(ids),
        ..carry.clone()
    };
    let quiet = (next != *carry)
        .then_some(Effect::CarryUnjournaled)
        .into_iter()
        .collect();
    (next, quiet)
}

pub struct Decide {
    asks: Vec<Ask>,
}

impl Default for Decide {
    fn default() -> Self {
        let text = |words: &[&str]| words.iter().map(|w| Arg::text(w)).collect::<Vec<_>>();
        let mut ids = text(&["list", "--ids"]);
        ids.push(Arg::carried("/asking", NO_IDS)); // not a path: a JSON pointer into the carry
        Decide {
            asks: vec![
                Ask::read(ROWS, text(&["list", "--state", SWEPT_STATES])),
                Ask::read(
                    CONTENT,
                    content_argv().iter().map(|w| Arg::text(w)).collect(),
                ),
                Ask::read(TERMINAL, ids),
                Ask::read(BIAS, text(&["bias", "show"])),
                Ask::read(ASKS, text(&["list-asks", "--state", "OPEN"])),
                Ask::carry(CALL),
            ],
        }
    }
}

impl Decide {
    /// Asks the observe.
    fn woke(&self, input: &Input<'_, Carry, Config>) -> Decision<Carry> {
        let carry = input.carried;
        Decision {
            effects: vec![probe(conditions::carried(NAME, &carry.published))],
            ..unchanged(carry)
        }
    }

    /// The observe's answer: the world is whole once the ids read covers every bead the sweep
    /// names that holds no live row; else it is asked again with those ids carried.
    fn observed(&self, input: &Input<'_, Carry, Config>, asked: &str, body: &str) -> Decision<Carry> {
        let (carry, cfg, now_ms) = (input.carried, input.config, input.now_ms);
        let Ok(files) = serde_json::from_str::<Files>(body) else {
            return unchanged(carry);
        };
        let Ok(facts) = input.facts else {
            return retry(carry, now_ms);
        };
        let Ok(read) = read(cfg, facts) else {
            return unchanged(carry);
        };
        let asked_ids: BTreeSet<String> = carry
            .asking
            .split(',')
            .filter(|i| *i != NO_IDS)
            .map(str::to_string)
            .collect();
        if !read.want.is_subset(&asked_ids) {
            let (next, mut effects) = asking(carry, &read.want);
            effects.push(probe(asked.to_string()));
            return Decision {
                effects,
                carry: next,
                next_wake_ms: None,
            };
        }
        let Ok(terminal) = facts.read(TERMINAL).and_then(terminal_of) else {
            return unchanged(carry);
        };
        let asks = Known::new(
            facts.read(ASKS).and_then(open_asks),
            &files.concierge,
            files.concierge.at,
        );
        let snap = Snapshot {
            rows: read.rows,
            content: read.content,
            terminal,
            stops: files.stops,
            reserved: files.reserved,
            carried: files.carried,
            pr_repos: files.pr_repos,
            waits: files.waits,
            bias: read.bias,
            asks,
        };
        if let Ok(repaired) = serde_json::from_str::<Repaired>(asked) {
            return self.finish(input, facts, &snap, &repaired);
        }
        let repair = repair_of(&cfg.ask_label, &snap);
        if repair.ids.is_empty() && repair.claims.is_empty() {
            return self.finish(input, facts, &snap, &Repaired::default());
        }
        Decision {
            effects: vec![Effect::Request(Request {
                name: REPAIR.into(),
                key: format!("{NAME}:repair:{now_ms}"),
                input: serde_json::to_string(&repair).unwrap_or_default(),
                deadline_ms: DEADLINE_MS,
            })],
            carry: carry.clone(),
            next_wake_ms: None,
        }
    }

    /// The pass over a whole world: its findings held, its repairs reported, and a wake at the
    /// next threshold the world crosses by time alone.
    fn finish(
        &self,
        input: &Input<'_, Carry, Config>,
        facts: &Facts,
        snap: &Snapshot,
        repaired: &Repaired,
    ) -> Decision<Carry> {
        let (carry, cfg, now_ms) = (input.carried, input.config, input.now_ms);
        let called: Called = facts.carry(CALL).ok().flatten().unwrap_or_default();
        let room = called.room_at_ms.map(|at_ms| Room {
            since_ms: called.room_since_ms,
            at_ms,
            limit: called.task_limit.clone(),
        });
        let (next, change) = pass(cfg, carry, snap, room.as_ref(), repaired, now_ms as f64 / 1000.0);
        let mut effects: Vec<Effect> = repair_reports(snap, repaired)
            .iter()
            .map(|line| Effect::Publish(report(NAME, line, now_ms)))
            .collect();
        effects.extend(change.into_iter().flat_map(parts).map(Effect::Publish));
        let wake = crossing(cfg, snap, now_ms);
        Decision {
            effects,
            carry: next,
            next_wake_ms: wake,
        }
    }
}

impl Decider for Decide {
    type State = Carry;
    type Config = Config;

    const ROWS: &'static [decider::Row] = &[
        decider::Row::Map("published"),
        decider::Row::Set("seen"),
        decider::Row::Field("asking"),
        decider::Row::Field("failures"),
    ];
    const WATCHES: &'static [Watch] = &[
        Watch::RepoMap,
        Watch::EachDirFile(Root::Queue, "integrations"),
        Watch::UnderTo(Root::Run, "scoped-stops", 0),
    ];
    const TOPICS: &'static [&'static str] = &[STOPS_TOPIC];

    fn min_gap_ms(config: &Config) -> u64 {
        config.interval_ms
    }

    fn configure(values: &Values) -> Result<Config, String> {
        Ok(Config {
            interval_ms: values.positive::<u64>(INTERVAL_KEY)? * 1000,
            ask_label: values.get(ASK_LABEL_KEY)?.to_string(),
            home_repo: values.get(HOME_REPO_KEY)?.to_string(),
            hold_min: values.positive(HOLD_KEY)?,
            rework_min: values.positive(REWORK_KEY)?,
            cert_min: values.positive(CERT_KEY)?,
            wait_min: values.positive(WAIT_KEY)?,
            batch_min: values.positive(BATCH_KEY)?,
            stop_review_secs: values.positive(STOP_REVIEW_KEY)?,
            repair_labels: REPAIR_LABEL_KEYS
                .iter()
                .map(|k| values.get(k).map(str::to_string))
                .collect::<Result<_, _>>()?,
        })
    }

    fn declares(&self) -> &[Ask] {
        &self.asks
    }

    fn decide(&self, input: &Input<'_, Carry, Config>) -> Decision<Carry> {
        let carry = input.carried;
        let Event::Answered { asked, outcome } = input.event else {
            return self.woke(input);
        };
        match (asked.name.as_str(), outcome) {
            (OBSERVE, Outcome::Succeeded(body)) => self.observed(input, &asked.input, body),
            (REPAIR, Outcome::Succeeded(body)) => match serde_json::from_str::<Repaired>(body) {
                Ok(r) => Decision {
                    effects: vec![probe(serde_json::to_string(&r).unwrap_or_default())],
                    ..unchanged(carry)
                },
                Err(_) => unchanged(carry),
            },
            (
                decider::PUBLISH,
                Outcome::TimedOut {
                    lost_at_restart: true,
                },
            ) => {
                let again = serde_json::from_str(&asked.input)
                    .ok()
                    .and_then(|lost| resend(&lost, &carry.published));
                Decision {
                    effects: again.map(Effect::Publish).into_iter().collect(),
                    ..unchanged(carry)
                }
            }
            _ => unchanged(carry),
        }
    }
}

#[cfg(test)]
mod tests;
