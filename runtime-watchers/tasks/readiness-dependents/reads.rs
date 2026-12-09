use crate::world::{Watched, EVENT_SEQ_SPAN};
use serde_json::Value;

impl Watched<'_> {
    /// The readiness look: the records with an event in the one slice after `input`'s revision, and
    /// the revision read to. With no revision yet it only reads the head, and names no keys.
    pub fn readiness_look(&self, input: &str) -> Result<String, String> {
        use crate::readiness_dependents::Pass;
        let asked: Pass =
            serde_json::from_str(input).map_err(|e| format!("readiness-dependents input: {e}"))?;
        if spira_config::process::cfg("SPIRA_LC_STORE_PATH")?.is_empty() {
            return serde_json::to_string(&Pass {
                keys: vec![],
                ..asked
            })
            .map_err(|e| e.to_string());
        }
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
        let keys = seen["keys"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(str::to_string)
            .collect();
        serde_json::to_string(&Pass {
            through: Some(through),
            changed: 0,
            keys,
        })
        .map_err(|e| e.to_string())
    }

    /// One readiness-dependents pass: the dependents of `input`'s keys are judged again.
    pub fn readiness_dependents(&self, input: &str) -> Result<String, String> {
        use crate::readiness_dependents::Pass;
        const CHUNK: usize = 100;
        let asked: Pass =
            serde_json::from_str(input).map_err(|e| format!("readiness-dependents input: {e}"))?;
        for chunk in asked.keys.chunks(CHUNK) {
            let argv = [
                "republish-dependents".to_string(),
                "--changed".into(),
                chunk.join(","),
            ];
            let out = spira_claim::cli::dispatch_in(&argv, &mut std::io::empty(), &|k| {
                std::env::var(k).ok()
            });
            if out.code != 0 {
                return Err(format!(
                    "republish-dependents: exit {}: {}",
                    out.code,
                    out.err.lines().next().unwrap_or("no message")
                ));
            }
        }
        serde_json::to_string(&Pass {
            through: asked.through,
            changed: asked.keys.len() as u64,
            keys: vec![],
        })
        .map_err(|e| e.to_string())
    }
}
