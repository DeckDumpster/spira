//! `incident.probe.send`: `alarms_pass::probe` through the primary path alone, in-process.

use deciders::incident_probe::{Send, MAILBOX, SEND};

/// Refuses any mailbox but the probe's own; the outcome body is the line the loop printed.
pub fn send(
    env: Option<&mail::env::Env>,
    clock: &dyn runtime::ports::Clock,
    run_dir: &std::path::Path,
    input: &str,
) -> Result<String, String> {
    let s: Send = serde_json::from_str(input).map_err(|e| format!("{SEND}: bad input: {e}"))?;
    if s.mailbox != MAILBOX {
        return Err(format!(
            "{SEND}: refused: mailbox {} is not {MAILBOX}",
            s.mailbox
        ));
    }
    let env = env.ok_or("no mail environment configured")?.clone();
    let bd = mail::bead::BdCli::configured(env.bd_conn_retries)?;
    let primary = incident::alarms_pass::MailPrimary { env, bd };
    let host = incident::intake::hostname();
    match incident::alarms_pass::probe_primary(&primary, clock, run_dir, &host, &s.mailbox) {
        Ok(id) => Ok(format!("probe delivered as {id}")),
        Err(e) => Err(format!("probe FAILED: {e}")),
    }
}
