//! What asked for this thread's store calls, and what the store answered them. Carried and
//! kept, never read to decide anything.

use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};

/// The store numbers one asker's calls made, and the highest it was told of.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Answered {
    pub revs: BTreeSet<u64>,
    pub seen: u64,
}

pub struct Ask {
    because: String,
    answered: Mutex<Option<Answered>>,
}

impl Ask {
    pub fn new(because: &str) -> Arc<Ask> {
        Arc::new(Ask {
            because: because.to_string(),
            answered: Mutex::new(None),
        })
    }

    pub fn because(&self) -> &str {
        &self.because
    }

    /// `None` while no store call was answered with what it made.
    pub fn answered(&self) -> Option<Answered> {
        self.answered
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub fn hear(&self, revs: impl IntoIterator<Item = u64>, seen: u64) {
        let mut answered = self.answered.lock().unwrap_or_else(|e| e.into_inner());
        let a = answered.get_or_insert_with(Answered::default);
        a.revs.extend(revs);
        a.seen = a.seen.max(seen);
    }
}

thread_local! {
    static ASK: std::cell::RefCell<Option<Arc<Ask>>> = const { std::cell::RefCell::new(None) };
}

/// Runs `f` with this thread's store calls asked by `ask`; the outer asker returns afterwards,
/// on unwind too. A thread `f` spawns has none unless handed [`current`].
pub fn within<T>(ask: Option<Arc<Ask>>, f: impl FnOnce() -> T) -> T {
    struct Restore(Option<Arc<Ask>>);
    impl Drop for Restore {
        fn drop(&mut self) {
            ASK.with(|a| *a.borrow_mut() = self.0.take());
        }
    }
    let _restore = Restore(ASK.with(|a| a.replace(ask)));
    f()
}

pub fn current() -> Option<Arc<Ask>> {
    ASK.with(|a| a.borrow().clone())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(tp4s7ev)]
    #[test]
    fn what_a_scope_hears_is_its_own_and_the_outer_asker_returns() {
        let outer = Ask::new("outer");
        within(Some(outer.clone()), || {
            let inner = Ask::new("inner");
            within(Some(inner.clone()), || {
                current().unwrap().hear([3, 4], 4);
                current().unwrap().hear([4, 5], 2);
            });
            assert_eq!(current().unwrap().because(), "outer");
            assert_eq!(inner.answered().unwrap().revs.len(), 3);
            assert_eq!(inner.answered().unwrap().seen, 4);
        });
        assert!(outer.answered().is_none());
        assert!(current().is_none());
    }
}
