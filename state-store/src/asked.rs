//! The call a thread's txns are made for: what asked for it is kept on each audited txn's
//! event, and the revisions that applied a change are told back.

use std::cell::RefCell;
use std::collections::BTreeSet;

use serde_json::Value;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Made {
    /// Revisions whose txn applied at least one audited change.
    pub revs: BTreeSet<u64>,
    /// The highest revision the call reached.
    pub seen: u64,
}

thread_local! {
    static CALL: RefCell<Option<(String, Made)>> = const { RefCell::new(None) };
}

/// Runs `f` as asked for by `because`, and says what its txns made.
pub fn within<T>(because: &str, f: impl FnOnce() -> T) -> (T, Made) {
    struct Restore(Option<(String, Made)>);
    impl Drop for Restore {
        fn drop(&mut self) {
            CALL.with(|c| *c.borrow_mut() = self.0.take());
        }
    }
    let restore = Restore(CALL.with(|c| c.replace(Some((because.to_string(), Made::default())))));
    let out = f();
    let made = CALL.with(|c| c.borrow_mut().as_mut().map(|(_, m)| std::mem::take(m)));
    drop(restore);
    (out, made.unwrap_or_default())
}

pub(crate) fn because() -> Option<String> {
    CALL.with(|c| c.borrow().as_ref().map(|(b, _)| b.clone()))
}

/// A txn at `rev` ran the branch `ok` says, carrying `evidence`.
pub(crate) fn committed(rev: u64, ok: bool, evidence: &Value) {
    let side = if ok { "then" } else { "else" };
    let applied = evidence[side]
        .as_array()
        .is_some_and(|a| a.iter().any(|a| a["applied"] == true));
    CALL.with(|c| {
        if let Some((_, made)) = c.borrow_mut().as_mut() {
            made.seen = made.seen.max(rev);
            if applied {
                made.revs.insert(rev);
            }
        }
    });
}
