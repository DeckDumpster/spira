//! `incident.probe.observe`: the latest probe attempt in the alarm-attempt family, the record
//! `probe_health` reads.

use deciders::incident_probe::{Attempt, Probe, Snapshot};

pub fn observe() -> Result<String, String> {
    let run = spira_config::process::cfg("SPIRA_RUN")?;
    let last_probe = incident::alarms_pass::last_probe(std::path::Path::new(&run)).and_then(|a| {
        let outcome = match a.outcome {
            tsd::alarm::Outcome::Delivered { id } => Attempt::Delivered { id },
            tsd::alarm::Outcome::Failed { reason } => Attempt::Failed { reason },
            tsd::alarm::Outcome::DeliveredFallback => return None,
        };
        Some(Probe { at: a.at, outcome })
    });
    serde_json::to_string(&Snapshot { last_probe }).map_err(|e| e.to_string())
}
