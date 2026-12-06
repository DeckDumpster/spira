//! Family H, the broker subscription's own health. Last in boot order: a row put in an earlier
//! family moves every later row's first tick.

use super::{Reads, Task};
use crate::watchers::topic_feed::{TopicFeedWatch, NAME};
use crate::watchers::WATCH_PUBLISH;

pub static TASKS: &[Task] = &[Task {
    name: NAME,
    reads: Reads::None,
    plane: runtime::Plane::Work,
    signal: &[],
    boot: TopicFeedWatch::boot,
    cadence_ms: |s| s.sweep_secs * 1000,
    files: |_| vec![],
    units: |_| vec![],
    forge: &[],
    topics: &[],
    period: None,
    effects: &[WATCH_PUBLISH],
    runners: &[],
    keys: &[&["SPIRA_RUNTIME_SWEEP_SECS"]],
    build: |_| TopicFeedWatch.registration(),
}];
