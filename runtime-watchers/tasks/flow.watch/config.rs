use super::ReconcilerFlow;
use crate::config::Read;

pub type Pinned = ReconcilerFlow;

pub fn read(r: &Read) -> Result<Pinned, String> {
    Ok(ReconcilerFlow {
        look_gap_ms: r.secs("SPIRA_RUNTIME_RECONCILER_BACKSTOP_SECS")? * 1000,
        window_hours: r.hours("SPIRA_FLOW_WINDOW_HOURS")?,
        baseline_hours: r.hours("SPIRA_FLOW_BASELINE_HOURS")?,
        grace_secs: r.count("SPIRA_FLOW_GRACE_SECS")?,
        unobservable_grace_secs: r.count("SPIRA_FLOW_UNOBSERVABLE_GRACE_SECS")?,
        rework_window_hours: r.hours("SPIRA_FLOW_REWORK_WINDOW_HOURS")?,
        sentinel_timer_secs: r.secs("SPIRA_FLOW_SENTINEL_PERIOD_SECS")?,
        shadow_kinds: (r.get)("SPIRA_RECONCILER_SHADOW_KINDS")?
            .split_whitespace()
            .map(String::from)
            .collect(),
    })
}
