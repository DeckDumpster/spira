//! The watchers that used to poll as scripts, now handlers that subscribe to events. A handler
//! here is pure: what the world looks like arrives as the outcome of an observe effect, and
//! what it has to say, and the conditions it holds, leave as `watch.publish`.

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

#[cfg(test)]
use runtime::event::*;
pub use task_kernel::answers::*;

pub use tasks_alert::activation::*;
pub use task_kernel::civil::civil;
pub use task_kernel::time::iso8601;

/// A rig for a row that keeps no period: it runs only for a `Due` it arms, a change nobody sends here, or the first tick.
#[cfg(test)]
pub fn due_rig(reg: Registration, min_gap_ms: u64) -> runtime::taskrig::TaskRig {
    runtime::taskrig::TaskRig::new(
        1,
        reg.with_wake(Wake {
            min_gap_ms,
            ..Default::default()
        }),
    )
    .unwrap()
    .with_sweep()
}

/// How many times the rig has been asked for `effect`.
#[cfg(test)]
pub fn asked_for(rig: &runtime::taskrig::TaskRig, effect: &str) -> usize {
    rig.requested().iter().filter(|q| q.name == effect).count()
}

#[cfg(test)]
mod tests {
    use super::{activation_window, iso8601, last_activation};
    use release::machine::{enter, ReleaseState};

    #[test_id(tnxw39b)]
    #[test]
    fn the_last_activation_is_the_activated_record_under_run_dir_and_nothing_else() {
        let t = testkit::TempDir::new("last-activation");
        let state = t.path().join("release");
        assert_eq!(last_activation(t.path()), None, "no records: no activation");
        enter(
            &state,
            "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            ReleaseState::Published,
            "published",
        )
        .unwrap();
        assert_eq!(
            last_activation(t.path()),
            None,
            "a published release is not an activation"
        );
        enter(
            &state,
            "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            ReleaseState::Activated,
            "current switched",
        )
        .unwrap();
        assert!(
            last_activation(t.path()).is_some(),
            "the activated record is read"
        );
    }

    fn window_with(last: ReleaseState) -> (testkit::TempDir, u64) {
        let t = testkit::TempDir::new("activation-window");
        let state = t.path().join("release");
        enter(
            &state,
            "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
            last,
            "r",
        )
        .unwrap();
        let at = release::machine::all(&state).unwrap()[0]
            .events
            .last()
            .unwrap()
            .at;
        (t, at)
    }

    #[test_id(t939xhq)]
    #[test]
    fn a_published_record_is_a_window_while_within_the_bound() {
        let (t, at) = window_with(ReleaseState::Published);
        let w = activation_window(t.path(), at + 10, 90).expect("inside the bound");
        assert_eq!(
            (w.sha.as_str(), w.since),
            ("bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb", at)
        );
        assert_eq!(
            activation_window(t.path(), at + 100, 90),
            None,
            "past the bound"
        );
    }

    #[test_id(t64rl03)]
    #[test]
    fn an_activated_record_is_a_window_and_a_rolled_back_one_is_not() {
        let (t, at) = window_with(ReleaseState::Activated);
        assert!(activation_window(t.path(), at + 10, 90).is_some());
        let (t, at) = window_with(ReleaseState::RolledBack);
        assert_eq!(activation_window(t.path(), at + 10, 90), None);
    }

    #[test_id(ti53on6)]
    #[test]
    fn epoch_seconds_render_as_utc() {
        assert_eq!(iso8601(0), "1970-01-01T00:00:00Z");
        assert_eq!(iso8601(1_793_166_343), "2026-10-28T05:45:43Z");
        assert_eq!(iso8601(951_782_400), "2000-02-29T00:00:00Z");
    }
}
