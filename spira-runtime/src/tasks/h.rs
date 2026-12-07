//! Family H, the broker subscription's own health. Last in boot order: a row put in an earlier
//! family moves every later row's first tick.

use super::{Reads, Task};
use crate::watchers::topic_feed::{activating, watched, TopicFeedWatch, ACTIVATING, NAME};
use crate::watchers::WATCH_PUBLISH;

pub static TASKS: &[Task] = &[Task {
    name: NAME,
    reads: Reads::None,
    plane: runtime::Plane::Work,
    signal: &[],
    boot: TopicFeedWatch::boot,
    // No gap: a raise waits for nothing once the activation's record is closed.
    cadence_ms: |_| 0,
    files: |s| watched(&s.world.run_dir),
    units: |_| vec![],
    forge: &[],
    topics: &[],
    period: None,
    effects: &[ACTIVATING, WATCH_PUBLISH],
    runners: &[(ACTIVATING, |e, _, _| activating(&e.world.run_dir))],
    keys: &[],
    build: |_| TopicFeedWatch.registration(),
}];
