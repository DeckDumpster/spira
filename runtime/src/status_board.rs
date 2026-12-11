//! The scheduler status as of the engine's last turn, for a reader on another thread. Kept out
//! of the engine (a handler module, law-an-event-loop-never-blocks): the lock is held only for a
//! clone or a store, never across I/O, so a reader delays the engine's publish by one clone.

use crate::engine::SchedulerStatus;
use crate::firings::{FiringLog, Firings, RunCause};

#[derive(Default)]
pub struct StatusBoard(
    std::sync::Mutex<Option<SchedulerStatus>>,
    std::sync::Mutex<FiringLog>,
);

impl StatusBoard {
    pub fn get(&self) -> Option<SchedulerStatus> {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Reads the held status in place, under the lock: `f` must not do I/O. `None` before the first `put`.
    pub fn with<R>(&self, f: impl FnOnce(&SchedulerStatus) -> R) -> Option<R> {
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .map(f)
    }

    pub(crate) fn begin_record(&self, at_ms: u64) {
        self.1
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .begin(at_ms);
    }

    pub(crate) fn record_run(&self, at_ms: u64, task: &str, cause: &RunCause) {
        self.1
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .record(at_ms, task, cause);
    }

    /// The runs begun in the last `window_ms` before `now_ms`.
    pub fn firings(&self, window_ms: u64, now_ms: u64) -> Firings {
        self.1
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .since(window_ms, now_ms)
    }

    pub(crate) fn put(&self, s: SchedulerStatus) {
        *self.0.lock().unwrap_or_else(|e| e.into_inner()) = Some(s);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn status(at: u64) -> SchedulerStatus {
        SchedulerStatus {
            at,
            passed_at: None,
            ship: None,
            halted: false,
            halt: None,
            held: 0,
            store_views: Default::default(),
            tasks: vec![],
            checks: vec![],
            classes: vec![],
        }
    }

    #[test_id(tiv547i)]
    #[test]
    fn with_reads_the_held_status_in_place_and_answers_none_before_the_first_put() {
        let board = StatusBoard::default();
        assert_eq!(board.with(|s| s.at), None);
        board.put(status(7));
        assert_eq!(board.with(|s| s.at), Some(7));
    }
}
