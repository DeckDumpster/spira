//! What the SWEEP thread's loops hold in memory between turns, so a turn on a store nobody has
//! written to asks it nothing. Dropping any of it is safe: the next turn reads the store again.

use std::sync::atomic::AtomicBool;
use std::sync::{Mutex, MutexGuard};

use state_store::Object;

use super::stays::Cursor;

pub(super) fn held<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

/// The latest unbroken run `(after, through]` of revisions the folds committed themselves. They
/// carry no audit and touch no record, so a loop that has seen `after` has nothing new in them.
/// Without it each fold's commit would wake every other on the next turn.
#[derive(Default)]
struct Own {
    after: u64,
    through: u64,
}

/// A fold's place in the audit log.
#[derive(Clone)]
pub(super) struct Mark {
    pub cursor: Cursor,
    /// The stored cursor row, which a fold's txn compares.
    pub guard: Object,
    /// The revision the stored cursor says, which `cursor.rev` runs ahead of while there is
    /// nothing to write.
    pub stored: u64,
    /// When the next step driven by time alone is due; `None` while there is none.
    pub due: Option<i64>,
}

impl Mark {
    pub fn due_by(&self, now: i64) -> bool {
        self.due.is_some_and(|d| d <= now)
    }
}

#[derive(Default)]
pub(super) struct Slot(Mutex<Option<Mark>>);

impl Slot {
    /// Taken for the turn: a turn that fails keeps nothing, so the next reads the cursor again.
    pub fn take(&self) -> Option<Mark> {
        held(&self.0).take()
    }

    pub fn keep(&self, mark: Mark) {
        *held(&self.0) = Some(mark);
    }
}

#[derive(Default)]
pub(super) struct Idle {
    own: Mutex<Own>,
    pub stays: Slot,
    pub edges: Slot,
    pub refusals: Slot,
    pub landed: Slot,
    pub moves: Slot,
    pub moves_fill: Mutex<super::moves::Watch>,
    /// The newest-audit index has reached the start of the log.
    pub newest_built: AtomicBool,
    /// The head the mending rows were read at, and the earliest deadline among them.
    mending: Mutex<Option<(u64, Option<i64>)>>,
}

impl Idle {
    /// Records a revision a fold committed.
    pub fn committed(&self, rev: u64) {
        let mut own = held(&self.own);
        if rev != own.through + 1 {
            own.after = rev.saturating_sub(1);
        }
        own.through = rev;
    }

    /// Whether a loop that has seen through `seen` has nothing left to read up to `head`.
    pub fn nothing_new(&self, seen: u64, head: u64) -> bool {
        let own = held(&self.own);
        head <= seen || (head == own.through && seen >= own.after)
    }

    /// Whether the mending rows are as last read and none of their deadlines has come.
    pub fn mending_waits(&self, head: u64, now: i64) -> bool {
        let mut read = held(&self.mending);
        let Some((seen, next)) = *read else {
            return false;
        };
        if !self.nothing_new(seen, head) || next.is_some_and(|d| d <= now) {
            return false;
        }
        *read = Some((head.max(seen), next));
        true
    }

    pub fn mending_read(&self, head: u64, next: Option<i64>) {
        *held(&self.mending) = Some((head, next));
    }
}
