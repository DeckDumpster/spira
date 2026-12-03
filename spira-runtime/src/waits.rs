//! What a task waits on outside the scheduler, decoded from its carried body when the task table is read.

use runtime::engine::Wait;

use crate::tasks::a::queue_step;

/// `None` when the task has no waits reader; otherwise the waits its carry holds, possibly none.
pub fn of(task: &str, body: &str) -> Option<Vec<Wait>> {
    match task {
        queue_step::NAME => Some(queue_step::waits(body)),
        _ => None,
    }
}
