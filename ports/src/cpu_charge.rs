//! CPU spent and read calls made for one piece of work by threads other than the one that runs it.

use std::cell::RefCell;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use crate::tally::{read_calls_since, thread_cpu_us, thread_read_calls};

#[derive(Debug, Default)]
struct Totals {
    cpu_us: AtomicU64,
    read_calls: AtomicU64,
}

/// CPU microseconds and read calls, added to by whichever thread does the work.
#[derive(Clone, Debug, Default)]
pub struct Charge(Arc<Totals>);

impl Charge {
    pub fn add(&self, us: u64) {
        self.0.cpu_us.fetch_add(us, Ordering::Relaxed);
    }

    /// The CPU it holds, leaving none.
    pub fn take(&self) -> u64 {
        self.0.cpu_us.swap(0, Ordering::Relaxed)
    }

    pub fn add_read_calls(&self, n: u64) {
        self.0.read_calls.fetch_add(n, Ordering::Relaxed);
    }

    /// The read calls it holds, leaving none.
    pub fn take_read_calls(&self) -> u64 {
        self.0.read_calls.swap(0, Ordering::Relaxed)
    }

    /// `f`, with the CPU this thread spends and the read calls it makes in it added.
    pub fn measure<T>(&self, f: impl FnOnce() -> T) -> T {
        // The CPU samples sit inside the read samples, so reading the counter is not billed as CPU.
        let reads_before = thread_read_calls();
        let before = thread_cpu_us();
        let out = f();
        if let (Some(before), Some(after)) = (before, thread_cpu_us()) {
            self.add(after.saturating_sub(before));
        }
        if let Some(n) = reads_before.and_then(read_calls_since) {
            self.add_read_calls(n);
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
