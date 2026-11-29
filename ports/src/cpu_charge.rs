//! CPU spent for one piece of work by threads other than the one that runs it.

use std::cell::RefCell;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use crate::tally::thread_cpu_us;

/// Microseconds, added to by whichever thread does the work.
#[derive(Clone, Debug, Default)]
pub struct Charge(Arc<AtomicU64>);

impl Charge {
    pub fn add(&self, us: u64) {
        self.0.fetch_add(us, Ordering::Relaxed);
    }

    /// What it holds, leaving it empty.
    pub fn take(&self) -> u64 {
        self.0.swap(0, Ordering::Relaxed)
    }

    /// `f`, with the CPU this thread spends in it added.
    pub fn measure<T>(&self, f: impl FnOnce() -> T) -> T {
        let before = thread_cpu_us();
        let out = f();
        if let (Some(before), Some(after)) = (before, thread_cpu_us()) {
            self.add(after.saturating_sub(before));
        }
        out
    }
}

thread_local! {
    static CURRENT: RefCell<Option<Charge>> = const { RefCell::new(None) };
}

/// The charge this thread's work is billed to, to hand to a thread that works for it.
pub fn current() -> Option<Charge> {
    CURRENT.with(|c| c.borrow().clone())
}

/// `f` with `charge` as this thread's [`current`] one.
pub fn charging<T>(charge: Charge, f: impl FnOnce() -> T) -> T {
    struct Restore(Option<Charge>);
    impl Drop for Restore {
        fn drop(&mut self) {
            CURRENT.with(|c| *c.borrow_mut() = self.0.take());
        }
    }
    let _restore = Restore(CURRENT.with(|c| c.replace(Some(charge))));
    f()
}
