//! `incident.alarms.observe` and `incident.alarms.attempt`: the alarm-attempt record under the
//! run directory, read as the Alarms section's reading and appended with one attempt.

use std::path::Path;

/// The attempt record's reading at `now_ms`.
pub fn observe(run_dir: &Path, now_ms: u64) -> Result<String, String> {
    let all = tsd::alarm::read(run_dir);
    serde_json::to_string(&incident::alarms_pass::attempt_reading(&all, now_ms / 1000))
        .map_err(|e| e.to_string())
}

/// One attempt row, as `incident alarm` writes it, for an attempt made outside a page's own
/// record.
pub fn attempt(run_dir: &Path, input: &str) -> Result<String, String> {
    let v: serde_json::Value = serde_json::from_str(input).map_err(|e| e.to_string())?;
    let s = |k: &str| v[k].as_str().unwrap_or_default().to_string();
    let outcome = if v["delivered"].as_bool() == Some(true) {
        tsd::alarm::Outcome::Delivered { id: s("id") }
    } else {
        tsd::alarm::Outcome::Failed {
            reason: s("reason"),
        }
    };
    let a = tsd::alarm::Attempt {
        at: v["at"].as_u64().unwrap_or(0),
        caller: s("caller"),
        kind: s("kind"),
        reference: s("reference"),
        outcome,
        message: None,
    };
    a.write(run_dir, &incident::intake::hostname())
        .map(|_| "recorded".into())
        .map_err(|e| e.to_string())
}
