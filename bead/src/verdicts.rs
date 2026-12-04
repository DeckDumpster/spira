//! The landing-contract verdicts a process remembers, and the one check per state that makes them.

use std::collections::HashMap;
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use crate::filing::CheckRun;

/// Everything that can change a repo's verdict within one release: the landing-ref commit and
/// the registration (with the release) it was judged under.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ContractState {
    pub commit: String,
    pub registration: String,
}

pub type Settled = Result<CheckRun, String>;

/// A verdict is a check that judged: met, or not met naming a clause. Anything else is the
/// checker's own fault and is not remembered.
pub fn is_verdict(run: &Settled) -> bool {
    match run {
        Ok(r) => r.code == Some(0) || (r.code == Some(1) && r.stdout.lines().any(|l| l.starts_with("not met "))),
        Err(_) => false,
    }
}

#[derive(Default)]
struct Slot {
    done: Mutex<Option<Settled>>,
    finished: Condvar,
}

type Key = (String, ContractState);

#[derive(Default)]
pub struct Verdicts {
    slots: Mutex<HashMap<Key, Arc<Slot>>>,
}

/// What asking for a verdict came to.
pub enum Asked {
    Settled(Settled),
    StillRunning,
}

impl Verdicts {
    /// The verdict for `repo` at `state`, running `check` on a thread of its own when none is
    /// recorded or running. Waits at most `wait`: a check that outlasts it is left running to its
    /// own bound and records its verdict for the next ask.
    pub fn ask(self: &Arc<Self>, repo: &str, state: Option<&ContractState>, wait: Duration, check: impl FnOnce() -> Settled + Send + 'static) -> Asked {
        let key = state.map(|s| (repo.to_string(), s.clone()));
        let (slot, starts) = match &key {
            Some(key) => self.slot_for(key),
            None => (Arc::new(Slot::default()), true),
        };
        if starts {
            let (slot, verdicts, key) = (slot.clone(), self.clone(), key.clone());
            std::thread::spawn(move || {
                let settled = std::panic::catch_unwind(std::panic::AssertUnwindSafe(check)).unwrap_or_else(|_| Err("the contract check panicked".to_string()));
                if let (Some(key), false) = (key, is_verdict(&settled)) {
                    let mut slots = verdicts.slots.lock().unwrap_or_else(|e| e.into_inner());
                    if slots.get(&key).is_some_and(|s| Arc::ptr_eq(s, &slot)) {
                        slots.remove(&key);
                    }
                }
                *slot.done.lock().unwrap_or_else(|e| e.into_inner()) = Some(settled);
                slot.finished.notify_all();
            });
        }
        let guard = slot.done.lock().unwrap_or_else(|e| e.into_inner());
        let (guard, _) = slot.finished.wait_timeout_while(guard, wait, |d| d.is_none()).unwrap_or_else(|e| e.into_inner());
        match guard.as_ref() {
            Some(settled) => Asked::Settled(settled.clone()),
            None => Asked::StillRunning,
        }
    }

    /// The slot for `key`, and whether the caller must start its check. A repo's slots at any
    /// other state are dropped: that verdict no longer applies.
    fn slot_for(&self, key: &Key) -> (Arc<Slot>, bool) {
        let mut slots = self.slots.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(slot) = slots.get(key) {
            return (slot.clone(), false);
        }
        slots.retain(|(repo, _), _| *repo != key.0);
        let slot = Arc::new(Slot::default());
        slots.insert(key.clone(), slot.clone());
        (slot, true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn state(commit: &str) -> ContractState {
        ContractState { commit: commit.into(), registration: "r".into() }
    }

    #[test_id(t8hv2dm)]
    #[test]
    fn a_checker_fault_records_no_verdict_so_the_next_ask_runs_the_check_again() {
        let verdicts = Arc::new(Verdicts::default());
        let calls = Arc::new(AtomicUsize::new(0));
        for _ in 0..2 {
            let calls = calls.clone();
            let asked = verdicts.ask("deck", Some(&state("a")), Duration::from_secs(5), move || {
                calls.fetch_add(1, Ordering::SeqCst);
                Ok(CheckRun { code: Some(2), ..Default::default() })
            });
            assert!(matches!(asked, Asked::Settled(Ok(r)) if r.code == Some(2)));
        }
        assert_eq!(calls.load(Ordering::SeqCst), 2);
    }
}
