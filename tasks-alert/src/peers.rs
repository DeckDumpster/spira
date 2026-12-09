//! What the alert tasks read of other tasks' carried state: their names, and just the fields read.
//! The host pins each name and shape against the task that owns it.

use std::collections::BTreeMap;

use runtime::event::{EventKindTag, Projection, StreamKey};
use serde::{Deserialize, Serialize};
use task_kernel::answers::carried;

pub const SENTINEL_PASS: &str = "sentinel-pass";
pub const HOLD_SWEEP: &str = "hold-sweep";

/// A task whose carried state is read: its stream and the tag of its state event.
pub struct Peer {
    pub name: &'static str,
    pub stream: &'static str,
    pub state: EventKindTag,
}

pub const BATCHER_LOCAL: Peer = Peer {
    name: "batcher.local",
    stream: "task.batcher.local",
    state: "batcher.local.state",
};

pub const BATCHER_FORGE: Peer = Peer {
    name: "batcher.forge",
    stream: "task.batcher.forge",
    state: "batcher.forge.state",
};

pub const LANDING: Peer = Peer {
    name: "landing",
    stream: "task.landing",
    state: "landing.state",
};

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct BatcherCarry {
    pub repos: BTreeMap<String, BatcherRepo>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct BatcherRepo {
    pub blocked: BTreeMap<String, String>,
}

pub fn batcher_carry(batcher: &Peer, view: &Projection) -> BatcherCarry {
    carried(view, &StreamKey(batcher.stream.into()), batcher.state)
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PrStatus {
    #[default]
    Unread,
    Running,
    Green,
    Red,
    Merged,
}

/// A branch's pull request as the landing task last read it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrRead {
    pub number: u64,
    pub status: PrStatus,
    pub since: u64,
}

/// The open pull request a branch with none of its own waits behind.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Waits {
    pub number: u64,
    pub br: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct LandingCarry {
    pub prs: BTreeMap<String, PrRead>,
    pub waits: BTreeMap<String, Waits>,
}

pub fn landing_carry(view: &Projection) -> LandingCarry {
    carried(view, &StreamKey(LANDING.stream.into()), LANDING.state)
}

/// `ship-dir/last-drain.json`, the last upload pass of the off-box shipper.
pub const LAST_DRAIN: &str = "last-drain.json";

// batch-job: one upload, bounded by the object's size, not a round trip
pub const PUT_DEADLINE: std::time::Duration = std::time::Duration::from_secs(300);

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct LastDrain {
    pub at_ms: u64,
    pub kind: String,
    pub uploaded: u64,
    pub error: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(t0scd1u)]
    #[test]
    fn a_batcher_carry_with_more_fields_than_are_read_still_gives_its_blocked_map() {
        let carry: BatcherCarry = serde_json::from_str(
            r#"{"repos":{"r":{"state":"idle","blocked":{"sp-a":"sp-b"},"pace":{}}}}"#,
        )
        .unwrap();
        assert_eq!(carry.repos["r"].blocked["sp-a"], "sp-b");
    }

    #[test_id(tck490v)]
    #[test]
    fn a_landing_carry_reads_pull_request_status_by_its_snake_case_word() {
        let carry: LandingCarry = serde_json::from_str(
            r#"{"branches":{},"prs":{"sp-a":{"number":7,"status":"red","since":3}}}"#,
        )
        .unwrap();
        assert_eq!(carry.prs["sp-a"].status, PrStatus::Red);
        assert!(carry.waits.is_empty());
    }

    #[test_id(t1wnxy6)]
    #[test]
    fn a_stream_with_no_state_event_reads_as_the_empty_carry() {
        let view = Projection::default();
        assert_eq!(landing_carry(&view), LandingCarry::default());
    }

    use runtime::event::{CorrelationId, Event, EventId, EventKind};

    fn push(view: &mut Projection, stream: &str, tag: &str, body: &str, n: u64) {
        view.push(&Event {
            id: EventId(format!("{stream}/{n}")),
            stream: StreamKey(stream.into()),
            kind: EventKind::new(tag, body),
            at: n,
            cause: None,
            correlation: CorrelationId("c".into()),
        });
    }

    #[test_id(t6a0tk3)]
    #[test]
    fn each_batcher_is_read_from_its_own_stream_and_state_tag() {
        let mut view = Projection::default();
        push(
            &mut view,
            BATCHER_LOCAL.stream,
            BATCHER_LOCAL.state,
            r#"{"repos":{"r":{"blocked":{"sp-a":"sp-b"}}}}"#,
            1,
        );
        assert_eq!(
            batcher_carry(&BATCHER_LOCAL, &view).repos["r"].blocked["sp-a"],
            "sp-b"
        );
        assert_eq!(
            batcher_carry(&BATCHER_FORGE, &view),
            BatcherCarry::default()
        );
    }

    #[test_id(t53llkx)]
    #[test]
    fn the_newest_state_event_wins_and_other_tags_on_the_stream_are_passed_over() {
        let mut view = Projection::default();
        push(
            &mut view,
            "task.landing",
            "landing.state",
            r#"{"prs":{"sp-a":{"number":1,"status":"running","since":1}}}"#,
            1,
        );
        push(
            &mut view,
            "task.landing",
            "landing.state",
            r#"{"prs":{"sp-a":{"number":1,"status":"green","since":2}}}"#,
            2,
        );
        push(&mut view, "task.landing", "landing.tick", "", 3);
        assert_eq!(landing_carry(&view).prs["sp-a"].status, PrStatus::Green);
    }

    #[test_id(td4l18o)]
    #[test]
    fn a_state_body_that_does_not_parse_reads_as_the_empty_carry() {
        let mut view = Projection::default();
        push(&mut view, LANDING.stream, LANDING.state, "not json", 1);
        assert_eq!(landing_carry(&view), LandingCarry::default());
    }

    #[test_id(tmbad66)]
    #[test]
    fn a_landing_carry_reads_the_branches_that_wait_behind_another_pull_request() {
        let carry: LandingCarry =
            serde_json::from_str(r#"{"waits":{"sp-b":{"number":9,"br":"feat"}}}"#).unwrap();
        assert_eq!(
            carry.waits["sp-b"],
            Waits {
                number: 9,
                br: "feat".into()
            }
        );
        assert!(carry.prs.is_empty());
    }

    #[test_id(tqk9x00)]
    #[test]
    fn a_pull_request_status_names_each_state_in_snake_case_and_defaults_to_unread() {
        for (word, status) in [
            ("unread", PrStatus::Unread),
            ("running", PrStatus::Running),
            ("green", PrStatus::Green),
            ("red", PrStatus::Red),
            ("merged", PrStatus::Merged),
        ] {
            let back: PrStatus = serde_json::from_str(&format!("\"{word}\"")).unwrap();
            assert_eq!(back, status);
        }
        assert_eq!(PrRead::default().status, PrStatus::Unread);
    }

    #[test_id(t35gwd8)]
    #[test]
    fn a_last_drain_with_missing_fields_reads_with_defaults() {
        let d: LastDrain = serde_json::from_str(r#"{"at_ms":5,"uploaded":2}"#).unwrap();
        assert_eq!(d.at_ms, 5);
        assert_eq!(d.uploaded, 2);
        assert_eq!(d.error, None);
        assert_eq!(d.kind, "");
    }
}
