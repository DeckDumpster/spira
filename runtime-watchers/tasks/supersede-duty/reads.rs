use std::collections::{BTreeMap, BTreeSet};
use bead::hold_review::manual_hold_of;
use serde_json::Value;
use task_kernel::world::lc_call;
use crate::supersede_duty::{self, Act, Held, Reading, Verb};
use crate::world::Watched;

impl Watched<'_> {
    fn state_of(&self, id: &str) -> String {
        self.lc(&["state", id])
            .map(|s| s.trim().to_string())
            .unwrap_or_default()
    }

    /// Every bead under a manual hold, read unless `input` says its version was already read as no request.
    pub fn supersede_snapshot(&self, input: &str) -> Result<String, String> {
        let known: BTreeMap<String, String> = serde_json::from_str(input).unwrap_or_default();
        let listed = crate::reconcile_host::lc_read(
            &self.lc_socket,
            &["list", "--live", "--hold", "manual"],
        )?;
        let rows: Vec<Value> =
            serde_json::from_str(&listed).map_err(|e| format!("held list unparsed: {e}"))?;
        let text = |v: &Value| {
            v.as_str()
                .map(str::to_string)
                .unwrap_or_else(|| v.to_string())
        };
        let mut held = Vec::new();
        for r in rows.iter().filter(|r| !r["bead_id"].is_null()) {
            let (id, version) = (text(&r["bead_id"]), text(&r["version"]));
            let reading = if known.get(&id) == Some(&version) {
                Reading::Skipped
            } else {
                let raise = manual_hold_of(r).ok_or_else(|| format!("{id}: held manual but its record has no manual_hold; the store has not applied the manual_hold migration"))?;
                match supersede_duty::request_of(raise) {
                    None => Reading::NotARequest,
                    Some(succ) => Reading::Request {
                        succ,
                        own: r["state"].as_str().unwrap_or("").to_string(),
                        succ_state: String::new(),
                    },
                }
            };
            held.push(Held {
                id,
                version,
                reading,
            });
        }
        let successors: BTreeSet<String> = held
            .iter()
            .filter_map(|h| match &h.reading {
                Reading::Request { succ, own, .. }
                    if !own.is_empty() && !supersede_duty::terminal(own) =>
                {
                    Some(succ.clone())
                }
                _ => None,
            })
            .collect();
        if !successors.is_empty() {
            let ids: Vec<String> = successors.into_iter().collect();
            let client = spira_store::lc_call::LcClient::socket(&self.lc_socket);
            let states: BTreeMap<String, String> = store_view::rows_by_ids(&client, &ids)?
                .into_iter()
                .map(|r| (r.bead_id, r.state))
                .collect();
            for h in &mut held {
                if let Reading::Request {
                    succ,
                    own,
                    succ_state,
                } = &mut h.reading
                {
                    if !own.is_empty() && !supersede_duty::terminal(own) {
                        *succ_state = states.get(succ.as_str()).cloned().unwrap_or_default();
                    }
                }
            }
        }
        serde_json::to_string(&supersede_duty::Snapshot { held }).map_err(|e| e.to_string())
    }

    /// One adjudication write through the lifecycle, then the evidence note on the bead.
    pub fn supersede_act(&self, input: &str) -> Result<String, String> {
        let act: Act = serde_json::from_str(input).map_err(|e| e.to_string())?;
        let done = match act.verb {
            Verb::Unhold => lc_call(
                &self.lc_socket,
                &["unhold", &act.id, "manual", supersede_duty::ACTOR],
            ),
            Verb::Supersede => lc_call(
                &self.lc_socket,
                &["supersede", &act.id, &act.succ, supersede_duty::ACTOR],
            ),
        };
        if let Err(e) = done {
            return if act.verb == Verb::Supersede
                && supersede_duty::terminal(&self.state_of(&act.id))
            {
                Ok(supersede_duty::SETTLED.into())
            } else {
                Err(e.to_string())
            };
        }
        let mut flags = vec![];
        if act.verb == Verb::Supersede && self.lc(&["bd-supersede", &act.id, &act.succ]).is_none() {
            flags.push(supersede_duty::BD_FAILED);
        }
        if self.lc(&["bd-note", &act.id, &act.note]).is_none() {
            flags.push(supersede_duty::NOTE_FAILED);
        }
        Ok(if flags.is_empty() {
            supersede_duty::DONE.into()
        } else {
            flags.join(" ")
        })
    }
}
