//! `watch.throughput.file` and `watch.throughput.close`: the incident of a stall episode.

use deciders::watch_throughput::{Closing, Filing, CLOSE, FILE};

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

/// The incident for one stall episode, keyed so a raise of the same episode counts on its alarm.
pub fn file(input: &str) -> Result<String, String> {
    let f: Filing = serde_json::from_str(input).map_err(|e| format!("{FILE}: {e}"))?;
    let reference = f.reference();
    incident::intake::file_payload_with(&f.title, f.body.as_bytes(), |env| tune(env, reference))
        .map(|()| format!("filed {}", f.title))
}

fn tune(env: &mut incident::intake::Env, reference: String) {
    env.priority = "0".into();
    env.express = true;
    env.fenrir_exempt = true;
    env.repo = Some(env.home_repo.clone());
    env.reference = Some(reference);
    env.clear = incident::clear::by(incident::clear::LANDING_STALL);
}
