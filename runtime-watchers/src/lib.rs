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
pub mod deploy_verdict;
pub mod design_asks;
pub mod forge_hook;
pub mod margin_comments;
pub mod overrides;
pub mod publish_backlog;
pub mod readiness_dependents;
pub mod reconciler;
pub mod reconciler_flow;
pub mod reconciler_rows;
pub mod rows;
pub mod skuld_drafts;
pub mod standing;
pub mod steward_change;
pub mod supersede_duty;
pub mod topic_feed;
pub mod wake_audit;
pub mod writer_grants;

pub use rows::{Config, Host, RuntimeWatchers};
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

pub use task_kernel::civil::civil;

pub use task_kernel::time::iso8601;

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
