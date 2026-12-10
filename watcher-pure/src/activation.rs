//! A release activation whose store restart may still be under way, and the words a watcher says
//! of a store it cannot read because of one, or because of a maintenance.

use serde::{Deserialize, Serialize};

use crate::iso8601::stamp;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Activation {
    pub sha: String,
    pub since: u64,
}

fn short(sha: &str) -> String {
    sha.chars().take(12).collect()
}

/// The non-paging line a watcher logs for an unreadable store inside an activation's window.
pub fn restart_wait(a: &Activation, bound_s: u64, why: &str) -> String {
    format!(
        "WAIT BLIND: store restarting for activation of {} since {} (bound {bound_s}s): {why}",
        short(&a.sha),
        stamp(a.since)
    )
}

/// The page for an unreadable store whose activation restart has outrun its bound.
pub fn restart_overrun(a: &Activation, bound_s: u64, why: &str) -> String {
    format!("P0 BLIND: the store restart for activation {} since {} outran its bound {bound_s}s ({why}), so landing stalls are not being checked", short(&a.sha), stamp(a.since))
}

/// The line a watcher keeps for an unreadable store held stopped by a live maintenance.
pub fn maintenance_wait(owner: &str, since: u64, why: &str) -> String {
    format!(
        "WAIT BLIND: store stopped for maintenance by {owner} since {}: {why}",
        stamp(since)
    )
}

/// The one page for a maintenance whose owning process is gone with the hold still on.
pub fn maintenance_orphaned(owner: &str, since: u64, pid: u32) -> String {
    format!(
        "P0 BLIND: store maintenance by {owner} since {} is orphaned (pid {pid} gone); run world thaw-store",
        stamp(since)
    )
}
