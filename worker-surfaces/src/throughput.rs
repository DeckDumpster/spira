//! `watch.throughput.close`: the end of a stall episode's incident.

use deciders::watch_throughput::{Closing, CLOSE};

/// Closes the unheld item of an ended episode and clears its alarm.
pub fn close(input: &str) -> Result<String, String> {
    let c: Closing = serde_json::from_str(input).map_err(|e| format!("{CLOSE}: {e}"))?;
    let env = incident::intake::Env::load()?;
    let reporter = spira_pub::report::Reporter::new("incident");
    let bd = incident::real::RealBd::from_env()?;
    let closed = incident::clear::close_unheld(&bd, "", &c.reference, &c.evidence)?.closed;
    incident::alarm::clear_held(&env, &reporter, &c.reference)?;
    Ok(format!(
        "cleared {}, closed [{}]: {}",
        c.reference,
        closed.join(" "),
        c.evidence
    ))
}
