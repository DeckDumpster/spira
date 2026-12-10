//! The incident event line lib.sh's `spira_event` wrote, which the sentinel's incident runner writes
//! through strand's in-process port of it.

/// strand's configuration from the one config door.
fn strand_cfg() -> Result<strand::config::Config, String> {
    strand::config::Config::resolve(&strand::config::Live::load())
}

/// lib.sh `spira_event <kind> <target> <title> <detail>`: one `events.log` line, or `Err` if unwritten.
pub fn incident_event(
    kind: &str,
    target: &str,
    title: &str,
    detail: &str,
) -> Result<String, String> {
    let cfg = strand_cfg()?;
    strand::check::spira_event(&cfg, kind, target, title, detail)?;
    Ok(format!("{kind} {target}"))
}
