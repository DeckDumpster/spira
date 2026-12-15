//! The names a task's decision is written in: the act it asks for, the fixed names of its stream and
//! tick, and the hand-offs the batchers hear.

use serde::{Deserialize, Serialize};

pub type EventKindTag = &'static str;

/// The outcome text of an effect that was in flight when the scheduler restarted.
pub const LOST_AT_RESTART: &str = "lost at restart";

/// The outcome text of an act the scheduler recorded and did not run, because the task observes.
pub const SHADOWED: &str = "not run: the task observes";

/// One act `decide` asks for: the effect by its contract name, the idempotency key the
/// contract's Act table gives it, and its input.
#[derive(Clone, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Act {
    pub effect: String,
    pub key: String,
    pub input: String,
}

impl Act {
    pub fn new(effect: &str, key: impl Into<String>) -> Self {
        Act {
            effect: effect.into(),
            key: key.into(),
            input: String::new(),
        }
    }

    pub fn with_input(mut self, input: impl Into<String>) -> Self {
        self.input = input.into();
        self
    }
}

/// The fixed names of one task: its stream, its tick, the tag its carry is emitted under, and
/// its observe probe with that probe's deadline.
pub struct Shape {
    pub name: &'static str,
    pub stream: &'static str,
    pub tick: EventKindTag,
    pub state: EventKindTag,
    pub observe: &'static str,
    pub observe_deadline_ms: u64,
}

/// `work.submitted`: a submission became cuttable (sift recorded its pass), so the batchers look now.
pub const WORK_SUBMITTED: EventKindTag = "work.submitted";
pub const CUT_WANTED: EventKindTag = "queue.step.cut_wanted";
pub const PUBLISH_WANTED: EventKindTag = "queue.step.publish_wanted";
/// A batcher recorded that `queue round land` refused a green round, so `watch.throughput` looks now.
pub const ROUND_LAND_REFUSED: EventKindTag = "batcher.local.land_refused";
pub const WATCH_THROUGHPUT_STREAM: &str = "watch.throughput";
pub const BATCHER_LOCAL_STREAM: &str = "task.batcher.local";
