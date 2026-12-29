//! The store reads the decider's observe is handed as facts. In this mode a read of the open
//! rounds, a round's state, or lifecycle rows by id is answered from what was handed; an id
//! that was not handed is recorded as asked and refused, so the decider fetches it for the next
//! turn and does not decide on a row it never saw.

use spira_config::round_ended::{HOST_WAIT, HOST_WAIT_SINCE};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Mutex;

use lifecycle::batch::BatchState;
use serde_json::Value;

use crate::io::{ejected_of, red_suites_of, split_members, OpenRound};

#[derive(Debug, Default)]
pub struct Handed {
    rows: BTreeMap<String, Value>,
    covered: BTreeSet<String>,
    batches: Option<Vec<Value>>,
    shown: BTreeMap<String, Value>,
    asked: Mutex<BTreeSet<String>>,
}

/// The rows of a `list` answer, by bead id.
fn rows_by_id(text: &str) -> Result<BTreeMap<String, Value>, String> {
    let rows: Vec<Value> =
        serde_json::from_str(text).map_err(|e| format!("handed rows are unreadable: {e}"))?;
    Ok(rows
        .into_iter()
        .filter_map(|r| Some((r.get("bead_id")?.as_str()?.to_string(), r)))
        .collect())
}

impl Handed {
    /// `rows` is the answer of `list --ids <rows_for>`; `batches` the answer of `list --batches
    /// --window 1`; `shown` the answer of `list --batches --batch <id>` for each id. A fact that
    /// is `None` or unreadable is one the handler could not read.
    pub fn new(
        batches: Option<&str>,
        rows: Option<&str>,
        rows_for: &[String],
        shown: &BTreeMap<String, String>,
    ) -> Handed {
        let (rows, covered) = match rows.map(rows_by_id) {
            Some(Ok(rows)) => (rows, rows_for.iter().cloned().collect()),
            _ => Default::default(),
        };
        let listed = |text: &str| serde_json::from_str::<Vec<Value>>(text).ok();
        Handed {
            rows,
            covered,
            batches: batches.and_then(listed),
            shown: shown
                .iter()
                .filter_map(|(id, text)| {
                    let row = listed(text)?.into_iter().next()?;
                    Some((id.clone(), row))
                })
                .collect(),
            asked: Mutex::default(),
        }
    }

    /// The rows of `ids`, as `list --ids` prints them; an id never handed is an error, its
    /// absence from a handed answer is no row.
    pub fn rows_of(&self, ids: &[String]) -> Result<Vec<Value>, String> {
        self.asked
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .extend(ids.iter().cloned());
        let unhanded: Vec<&str> = ids
            .iter()
            .filter(|id| !self.rows.contains_key(*id) && !self.covered.contains(*id))
            .map(String::as_str)
            .collect();
        if !unhanded.is_empty() {
            return Err(format!("rows of {} are not handed yet", unhanded.join(",")));
        }
        Ok(ids
            .iter()
            .filter_map(|id| self.rows.get(id).cloned())
            .collect())
    }

    /// Every id a read asked for.
    pub fn asked(&self) -> Vec<String> {
        self.asked
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .cloned()
            .collect()
    }

    /// The ids a read asked for whose rows were never handed.
    pub fn unhanded(&self) -> Vec<String> {
        self.asked()
            .into_iter()
            .filter(|id| !self.rows.contains_key(id) && !self.covered.contains(id))
            .collect()
    }

    /// The ids whose rows were handed, found or not.
    pub fn covered(&self) -> Vec<String> {
        self.covered.iter().cloned().collect()
    }

    /// The word the store gives round `batch`, when it was handed.
    pub fn round_state(&self, batch: &str) -> Option<String> {
        self.shown
            .get(batch)?
            .get("state")?
            .as_str()
            .map(String::from)
    }

    /// `repo`'s open rounds, oldest first, as `queue round status` lists them.
    pub fn open_rounds(&self, repo: &str, now: u64) -> Result<Vec<OpenRound>, String> {
        let listed = self
            .batches
            .as_ref()
            .ok_or("the rounds the store holds were not handed")?;
        let mut open: Vec<(u64, OpenRound)> = listed
            .iter()
            .filter(|r| r["repo"] == repo)
            .filter(|r| {
                !r["state"]
                    .as_str()
                    .and_then(BatchState::from_str)
                    .is_some_and(BatchState::is_terminal)
            })
            .filter_map(|row| {
                let round = open_round_of(row, now)?;
                let at = row["round"]["opened"]
                    .as_str()
                    .or(row["opened_at"].as_str())
                    .and_then(|t| t.parse().ok())
                    .unwrap_or(0);
                row["round"]["ended"]
                    .as_str()
                    .is_none_or(str::is_empty)
                    .then_some((at, round))
            })
            .collect();
        open.sort_by(|a, b| (a.0, &a.1.id).cmp(&(b.0, &b.1.id)));
        Ok(open.into_iter().map(|(_, r)| r).collect())
    }
}

/// `round status`'s name for a machine state.
fn phase_of(state: &str) -> String {
    match state {
        "OPEN" => "opened".into(),
        "CI_RUNNING" => "certifying".into(),
        other => other.to_lowercase(),
    }
}

fn open_round_of(row: &Value, now: u64) -> Option<OpenRound> {
    let get = |k: &str| row["round"][k].as_str().unwrap_or_default();
    let own = |k: &str, from: &str| match get(k) {
        "" => row[from].as_str().unwrap_or_default().to_string(),
        text => text.to_string(),
    };
    let (members, tips) = match get("members") {
        "" => row["members"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|m| {
                (
                    m["bead_id"].as_str().unwrap_or_default().to_string(),
                    m["tip"].as_str().unwrap_or_default().to_string(),
                )
            })
            .unzip(),
        text => split_members(text),
    };
    Some(OpenRound {
        id: row["batch_id"].as_str()?.to_string(),
        forge_pr: None,
        members,
        tips,
        head: own("head", "head"),
        base: own("base", "base"),
        worktree: get("worktree").to_string(),
        phase: phase_of(row["state"].as_str()?),
        red: !get("red").is_empty(),
        red_suites: red_suites_of(get("red")),
        ejected: ejected_of(get("ejected")),
        ejected_by: ejected_of(get("ejected_by")),
        age_secs: get("opened")
            .parse()
            .map_or(0, |t: u64| now.saturating_sub(t)),
        host_wait: crate::io::host_wait_of(get(HOST_WAIT), get(HOST_WAIT_SINCE)),
    })
}

#[cfg(test)]
mod tests;
