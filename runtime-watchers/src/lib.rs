//! The watchers that used to poll as scripts, now handlers that subscribe to events. A handler
//! here is pure: what the world looks like arrives as the outcome of an observe effect, and
//! what it has to say, and the conditions it holds, leave as `watch.publish`.

#[cfg(test)]
#[macro_use]
extern crate spira_test_id;

pub mod asks;
pub mod bead_sweep;
pub mod brain_dirty;
pub mod claim_count;
pub mod cr_cadence;
pub mod dependency;
pub mod deploy_verdict;
pub mod design_asks;
pub mod forge_hook;
pub mod halt;
pub mod margin_comments;
pub mod overrides;
pub mod publish_backlog;
pub mod readiness_dependents;
pub mod reconciler;
pub mod reconciler_flow;
pub mod reconciler_rows;
pub mod skuld_drafts;
pub mod standing;
pub mod steward_change;
pub mod supersede_duty;
pub mod topic_feed;
pub mod wake_audit;
pub mod writer_grants;

pub use task_kernel::answers::*;

/// What the sentinel call's carried state says of the task room, read without linking the call.
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Deserialize)]
#[serde(default)]
pub struct Called {
    pub room_since_ms: Option<u64>,
    pub room_at_ms: Option<u64>,
    pub task_limit: Option<sentinel::plan::TaskLimit>,
    pub slot_refusal: Option<String>,
}

pub fn called(view: &runtime::event::Projection) -> Called {
    carried(
        view,
        &runtime::event::StreamKey(task_kernel::shape::SENTINEL_CALL_STREAM.into()),
        task_kernel::shape::SENTINEL_CALL_STATE,
    )
}

/// The newest `Activated` entry among the release machine records under `run_dir`, epoch seconds.
pub fn last_activation(run_dir: &std::path::Path) -> Option<u64> {
    last_activation_in(&release::machine::all(&run_dir.join("release")).ok()?)
}

/// [`last_activation`] over release records already read.
pub fn last_activation_in(releases: &[release::machine::Release]) -> Option<u64> {
    releases
        .iter()
        .flat_map(|r| r.events.iter())
        .filter(|e| e.to == release::machine::ReleaseState::Activated)
        .map(|e| e.at)
        .max()
}

/// A release activation whose store restart may still be under way.
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Activation {
    pub sha: String,
    pub since: u64,
}

/// The newest release record whose newest entry is `Published` or `Activated`, when that entry is at most `bound_s` before `now`.
pub fn activation_window(run_dir: &std::path::Path, now: u64, bound_s: u64) -> Option<Activation> {
    activation_window_in(
        &release::machine::all(&run_dir.join("release")).ok()?,
        now,
        bound_s,
    )
}

/// [`activation_window`] over release records already read.
pub fn activation_window_in(
    releases: &[release::machine::Release],
    now: u64,
    bound_s: u64,
) -> Option<Activation> {
    use release::machine::ReleaseState::{Activated, Published};
    let (sha, last) = releases
        .iter()
        .filter_map(|r| r.events.last().map(|e| (&r.sha, e)))
        .filter(|(_, e)| matches!(e.to, Published | Activated))
        .max_by_key(|(_, e)| e.at)?;
    (now.saturating_sub(last.at) <= bound_s).then(|| Activation {
        sha: sha.clone(),
        since: last.at,
    })
}

/// `activation_window` at the present, under the configured bound; `None` when the bound does not resolve.
pub fn current_activation(run_dir: &std::path::Path) -> Option<Activation> {
    current_activation_in(&release::machine::all(&run_dir.join("release")).ok()?)
}

/// [`current_activation`] over release records already read.
pub fn current_activation_in(releases: &[release::machine::Release]) -> Option<Activation> {
    let bound: u64 = spira_config::process::cfg_parse("SPIRA_ACTIVATION_STORE_BOUND").ok()?;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?
        .as_secs();
    activation_window_in(releases, now, bound)
}

/// The non-paging line a watcher logs for an unreadable store inside an activation's window.
pub fn restart_wait(a: &Activation, bound_s: u64, why: &str) -> String {
    format!(
        "WAIT BLIND: store restarting for activation of {} since {} (bound {bound_s}s): {why}",
        a.sha.chars().take(12).collect::<String>(),
        iso8601(a.since)
    )
}

/// The page for an unreadable store whose activation restart has outrun its bound.
pub fn restart_overrun(a: &Activation, bound_s: u64, why: &str) -> String {
    format!("P0 BLIND: the store restart for activation {} since {} outran its bound {bound_s}s ({why}), so landing stalls are not being checked", a.sha.chars().take(12).collect::<String>(), iso8601(a.since))
}

/// The line the transitions log keeps for an unreadable store held stopped by a live maintenance.
pub fn maintenance_wait(m: &spira_world::freeze::Maintenance) -> String {
    format!(
        "WAIT BLIND: store stopped for maintenance by {} since {}: {}",
        m.owner,
        iso8601(m.since),
        m.why
    )
}

/// The one page for a maintenance whose owning process is gone with the hold still on.
pub fn maintenance_orphaned(m: &spira_world::freeze::Maintenance) -> String {
    format!("P0 BLIND: store maintenance by {} since {} is orphaned (pid {} gone); run world thaw-store", m.owner, iso8601(m.since), m.pid)
}

pub use task_kernel::civil::civil;

/// `YYYY-MM-DDTHH:MM:SSZ` for a UTC epoch-seconds value.
pub fn iso8601(secs: u64) -> String {
    reconciler_engine::clock::iso_of(secs)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(tbmylcb)]
    #[test]
    fn epoch_seconds_render_as_utc() {
        assert_eq!(iso8601(0), "1970-01-01T00:00:00Z");
        assert_eq!(iso8601(951_782_400), "2000-02-29T00:00:00Z");
    }

    #[test_id(tr6w5g1)]
    #[test]
    fn the_sentinel_call_carry_is_read_without_the_call_linked() {
        let called: Called = serde_json::from_str(
            r#"{"state":"x","room_at_ms":9,"slot_refusal":"full","unknown":[1]}"#,
        )
        .unwrap();
        assert_eq!(
            (called.room_at_ms, called.slot_refusal.as_deref()),
            (Some(9), Some("full"))
        );
    }
}
