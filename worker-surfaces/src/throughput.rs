//! `watch.throughput.file` and `watch.throughput.close`: the incident of a stall episode.

use deciders::watch_throughput::{Closing, Filing, CLOSE, FILE};

/// Closes the incident of an ended episode, cause `cleared`.
pub fn close(input: &str) -> Result<String, String> {
    let c: Closing = serde_json::from_str(input).map_err(|e| format!("{CLOSE}: {e}"))?;
    let bd = incident::real::RealBd::from_env()?;
    incident::clear::close_cleared(&incident::clear::Real(bd), &c.reference, &c.evidence)
}

/// The incident for one stall episode, filed express at P0 against the home repo, keyed so a
/// refiling of the same episode bumps the existing bead rather than opening another.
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
