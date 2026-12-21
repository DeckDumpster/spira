//! The control store's rows as the throughput decider counts them.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::Value;
use batcher_pure::landing::{self, LandProgress};
use watcher_pure::dependency;

/// Each lifecycle row's bead mapped to the first prerequisite its `blocked_by` names.
pub fn store_blocks(rows: &[serde_json::Value]) -> std::collections::BTreeMap<String, String> {
    rows.iter()
        .filter_map(|r| {
            Some((
                r["bead_id"].as_str()?.to_string(),
                r["blocked_by"].get(0)?.as_str()?.to_string(),
            ))
        })
        .collect()
}

use super::{RepoLanding, RepoRounds, Unlanded, Waiting};

/// A provisional round member parked behind an unlanded or unapproved prerequisite: deliberate, not a stall.
pub const PARKED_PROVISIONAL: &str = "delivered-certifies-nothing";

/// The rows of a `list` the store printed.
pub fn listed(printed: &str) -> Result<Vec<Value>, String> {
    let rows: Value = serde_json::from_str(printed).map_err(|e| e.to_string())?;
    rows.as_array()
        .cloned()
        .ok_or_else(|| "not a list".to_string())
}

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

fn as_u64(v: &Value) -> Option<u64> {
    v.as_u64()
        .or_else(|| v.as_str().and_then(|s| s.trim().parse().ok()))
}

/// A batch row's last event. The store prints it as a string of digits.
pub fn last_at(batch: &Value) -> Option<u64> {
    as_u64(&batch["last_at"])
}

/// Every row's bead mapped to what a prerequisite in its state counts as.
pub fn prerequisite_states(rows: &[Value]) -> BTreeMap<String, String> {
    rows.iter()
        .filter_map(|r| {
            Some((
                r["bead_id"].as_str()?.to_string(),
                dependency::prerequisite_state(
                    r["state"].as_str()?,
                    !strings(&r["holds"]).is_empty(),
                ),
            ))
        })
        .collect()
}

/// A row sent back to its builder (REWORK) or whose delivery has exited awaits rework, not landing.
fn awaits_rework(r: &Value) -> bool {
    r["state"] == "REWORK" || r["delivery"] == "EXITED"
}

fn parked_provisional(r: &Value) -> bool {
    r["reason"] == PARKED_PROVISIONAL
}

/// The rows waiting to land: live, unheld, not awaiting rework and not parked.
pub fn waiting(live: &[Value]) -> Vec<Value> {
    live.iter()
        .filter(|r| {
            r["state"] != "WORKING"
                && strings(&r["holds"]).is_empty()
                && !awaits_rework(r)
                && !parked_provisional(r)
        })
        .cloned()
        .collect()
}

/// The prerequisites a waiting bead is blocked by that no live row says the state of.
pub fn idle(
    waiting: &[Value],
    blocked: &BTreeMap<String, String>,
    states: &BTreeMap<String, String>,
) -> BTreeSet<String> {
    waiting
        .iter()
        .filter_map(|r| blocked.get(r["bead_id"].as_str()?))
        .filter(|dep| !states.contains_key(*dep))
        .cloned()
        .collect()
}

/// Per repo: rounds cut over the batch rows' day and how each ended.
pub fn round_counts(batches: &[Value]) -> Vec<RepoRounds> {
    let mut by: BTreeMap<String, RepoRounds> = BTreeMap::new();
    for b in batches {
        let Some(repo) = b["repo"].as_str() else {
            continue;
        };
        let r = by.entry(repo.to_string()).or_insert_with(|| RepoRounds {
            repo: repo.to_string(),
            ..Default::default()
        });
        r.cut += 1;
        match b["state"].as_str() {
            Some("ABANDONED") => r.abandoned += 1,
            Some("LANDED" | "SETTLED") => r.landed += 1,
            _ => {}
        }
    }
    by.into_values().collect()
}

/// A round's merge commits carry its cut time, so the lifecycle's LANDED time is when the ref
/// moved. A repo with no LANDED round in the window keeps the ref's commit time.
pub fn stamp_landings(landings: &mut [RepoLanding], batches: &[Value]) {
    for l in landings {
        let landed = batches
            .iter()
            .filter(|b| b["repo"].as_str() == Some(l.repo.as_str()) && b["state"] == "LANDED")
            .filter_map(last_at)
            .max();
        if let Some(t) = landed {
            l.last_landing = l.last_landing.max(t);
        }
    }
}

/// Each repo's waiting count, its oldest dated waiting bead, and the first with a null `since`.
pub fn stamp_waiting(landings: &mut [RepoLanding], rows: &[Value]) {
    for l in landings {
        let mine: Vec<Waiting> = rows
            .iter()
            .filter(|r| r["repo"].as_str() == Some(l.repo.as_str()))
            .map(|r| Waiting {
                bead: r["bead_id"].as_str().unwrap_or_default().to_string(),
                since: as_u64(&r["since"]),
            })
            .collect();
        l.waiting = mine.len() as u64;
        l.beads = mine.iter().map(|w| w.bead.clone()).collect();
        l.undated = mine
            .iter()
            .find(|w| w.since.is_none())
            .map(|w| w.bead.clone());
        l.oldest = mine
            .into_iter()
            .filter(|w| w.since.is_some())
            .min_by_key(|w| w.since);
    }
}

/// Moves a waiting bead's `since` to when its hold was lifted, if that is later.
pub fn release(rows: &mut [Value], bead: &str, released: Option<u64>) {
    if let Some(row) = rows.iter_mut().find(|r| r["bead_id"] == bead) {
        row["since"] = as_u64(&row["since"]).max(released).into();
    }
}

/// Rounds that passed CI and sit in a state short of landed, with the seconds since their last event.
pub fn unlanded_rounds(batches: &[Value], now: u64) -> Vec<Unlanded> {
    batches
        .iter()
        .filter_map(|b| {
            let state = b["state"].as_str().filter(|s| *s == "GREEN")?;
            let last = last_at(b)?;
            Some(Unlanded {
                repo: b["repo"].as_str()?.to_string(),
                batch: b["batch_id"].as_str()?.to_string(),
                state: state.to_string(),
                head: b["head"].as_str().unwrap_or_default().to_string(),
                age_s: now.saturating_sub(last),
                refusal: None,
                landing: landing_of(b),
            })
        })
        .collect()
}

/// The land effect's record on a batch row's progress, which the store may print as a string.
fn landing_of(batch: &Value) -> Option<LandProgress> {
    let progress = &batch["progress"];
    let parsed = progress
        .as_str()
        .and_then(|s| serde_json::from_str::<Value>(s).ok());
    let land = parsed.as_ref().unwrap_or(progress).get(landing::KEY)?;
    serde_json::from_value(land.clone()).ok()
}
