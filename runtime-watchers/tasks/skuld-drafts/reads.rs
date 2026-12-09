use std::collections::{BTreeMap, BTreeSet};
use serde_json::Value;
use task_kernel::world::lc_call;
use crate::world::{Watched, EVENT_SEQ_SPAN};

impl Watched<'_> {
    /// The skuld-drafts look: with no revision only the head, and no request. Otherwise the requests among the
    /// records with an event in one slice after it, and those already held, each read as DONE or not, and its drafts counted.
    pub fn skuld_drafts_snapshot(&self, input: &str) -> Result<String, String> {
        use crate::skuld_drafts::{Asked, Owed, Request, Snapshot};
        let asked: Asked =
            serde_json::from_str(input).map_err(|e| format!("skuld-drafts input: {e}"))?;
        let seen = match asked.through {
            Some(since) => self.lc_json(&[
                "event-seq",
                "--since",
                &since.to_string(),
                "--through",
                &since.saturating_add(EVENT_SEQ_SPAN).to_string(),
            ])?,
            None => self.lc_json(&["event-seq", "--head"])?,
        };
        let through = seen["seq"].as_u64().ok_or("event-seq: no seq")?;
        let mut snap = Snapshot {
            through: Some(through),
            ..Snapshot::default()
        };
        if asked.through.is_none() {
            return serde_json::to_string(&snap).map_err(|e| e.to_string());
        }
        let label = spira_config::process::cfg("SPIRA_SKULD_LABEL")?;
        if label.is_empty() {
            return Err("SPIRA_SKULD_LABEL is not set — refusing".into());
        }
        let mut ids: BTreeSet<String> = seen["keys"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(str::to_string)
            .collect();
        ids.extend(asked.held.iter().cloned());
        let ids: Vec<String> = ids.into_iter().collect();
        if ids.is_empty() {
            return serde_json::to_string(&snap).map_err(|e| e.to_string());
        }
        let client = spira_store::lc_call::LcClient::socket(&self.lc_socket);
        let states: BTreeMap<String, String> =
            match spira_store::lc_state::list_bare_ids_on(&client, &ids) {
                Ok(rows) => rows.into_iter().map(|r| (r.bead_id, r.state)).collect(),
                Err(_) => {
                    snap.unreadable = ids;
                    return serde_json::to_string(&snap).map_err(|e| e.to_string());
                }
            };
        for id in &ids {
            let done = states.get(id).is_some_and(|s| {
                s.chars()
                    .take_while(char::is_ascii_uppercase)
                    .collect::<String>()
                    == "DONE"
            });
            if !done {
                continue;
            }
            let shown = lc_call(&self.lc_socket, &["content", "show", id, "--json"])
                .map_err(|e| e.to_string())
                .and_then(|text| {
                    let at = text.find(['[', '{']).ok_or("no JSON")?;
                    match serde_json::from_str::<Value>(&text[at..]).map_err(|e| e.to_string())? {
                        Value::Array(a) => a.into_iter().next().ok_or_else(|| "empty".to_string()),
                        o => Ok(o),
                    }
                });
            let Ok(row) = shown else {
                snap.unreadable.push(id.clone());
                continue;
            };
            if !row["labels"]
                .as_array()
                .into_iter()
                .flatten()
                .any(|l| l.as_str() == Some(label.as_str()))
            {
                continue;
            }
            let notes = row["notes"].as_str().unwrap_or("");
            let metadata = row["metadata"].as_object().cloned().unwrap_or_default();
            let drafts = bead::draft_dispositions(notes, &metadata);
            let unfiled = drafts
                .iter()
                .filter(|(_, d)| matches!(d, bead::Disposition::Unfiled))
                .count();
            let steward = match bead::steward::Called::recorded(&metadata) {
                Some(called) => {
                    let waiting = bead::steward::unjudged(notes, &metadata).len();
                    let allowed =
                        spira_config::process::cfg_parse::<u64>("SPIRA_STEWARD_DEADLINE_SECS")?;
                    (waiting > 0).then(|| Owed {
                        pass: called.pass,
                        drafts: waiting,
                        due_ms: (called.ready.max(0) as u64 + allowed) * 1000,
                    })
                }
                None => None,
            };
            let priority = row["priority"].as_u64().map_or(2, |p| p.min(3) as u8);
            snap.requests.push(Request {
                id: id.clone(),
                title: row["title"].as_str().unwrap_or("").to_string(),
                priority,
                done: true,
                drafts: drafts.len(),
                unfiled,
                steward,
            });
        }
        serde_json::to_string(&snap).map_err(|e| e.to_string())
    }
}
