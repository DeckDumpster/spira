//! The heartbeat's ping.

use std::time::Duration;

/// One GET to the heartbeat URL, bounded by the effect's deadline.
pub fn ping(url: &str, spec: &runtime::EffectSpec) -> Result<String, String> {
    if url.is_empty() {
        return Ok("no heartbeat url configured".into());
    }
    let r = ureq::AgentBuilder::new()
        .timeout(Duration::from_millis(spec.deadline_ms))
        .build()
        .get(url)
        .call()
        .map_err(|e| e.to_string())?;
    Ok(format!("status {}", r.status()))
}
