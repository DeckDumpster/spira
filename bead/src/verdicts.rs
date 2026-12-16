//! The landing-contract verdicts a process remembers, and the one check per state that makes them.

use std::cell::RefCell;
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

impl ContractState {
    /// ` at <commit>`, as a message names the state.
    pub fn at(&self) -> String {
        format!(" at {}", self.commit.chars().take(12).collect::<String>())
    }
}

pub type Settled = Result<CheckRun, String>;

/// A verdict is a check that judged: met, or not met naming a clause. Anything else is the
/// checker's own fault and is not remembered.
pub fn is_verdict(run: &Settled) -> bool {
    match run {
        Ok(r) => {
            r.code == Some(0)
                || (r.code == Some(1) && r.stdout.lines().any(|l| l.starts_with("not met ")))
        }
        Err(_) => false,
    }
}

type Waiter = Box<dyn FnOnce(Settled) + Send>;

#[derive(Default)]
struct Slot {
    done: Mutex<Option<Settled>>,
    finished: Condvar,
    waiting: Mutex<Vec<Waiter>>,
}

type Key = (String, Option<ContractState>);

#[derive(Default)]
pub struct Verdicts {
    slots: Mutex<HashMap<Key, Arc<Slot>>>,
}

/// A check an ask stopped waiting on.
#[derive(Clone)]
pub struct Pending {
    pub repo: String,
    pub state: Option<ContractState>,
    slot: Arc<Slot>,
}

thread_local! {
    static UNSETTLED: RefCell<Option<Pending>> = const { RefCell::new(None) };
    static REPLAY: RefCell<Option<(Key, Settled)>> = const { RefCell::new(None) };
}

/// The check this thread's last unsettled ask left running, if it has not been taken.
pub fn take_unsettled() -> Option<Pending> {
    UNSETTLED.with(|u| u.borrow_mut().take())
}

impl Pending {
    /// Calls `then` with the verdict once, when the check settles: on the check's own thread, or
    /// here if it already has.
    pub fn on_settle(&self, then: impl FnOnce(Settled) + Send + 'static) {
        let done = self.slot.done.lock().unwrap_or_else(|e| e.into_inner());
        match done.clone() {
            Some(settled) => {
                drop(done);
                then(settled)
            }
            None => self
                .slot
                .waiting
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push(Box::new(then)),
        }
    }

    /// Runs `f` with this thread's asks for this check answered `settled`, so work held for a
    /// verdict is judged on it even when it is one that is not remembered.
    pub fn replaying<T>(&self, settled: Settled, f: impl FnOnce() -> T) -> T {
        struct Restore(Option<(Key, Settled)>);
        impl Drop for Restore {
            fn drop(&mut self) {
                REPLAY.with(|r| *r.borrow_mut() = self.0.take());
            }
        }
        let key = (self.repo.clone(), self.state.clone());
        let _restore = Restore(REPLAY.with(|r| r.borrow_mut().replace((key, settled))));
        f()
    }
}

/// What asking for a verdict came to.
pub enum Asked {
    Settled(Settled),
    StillRunning,
}

impl Verdicts {
    /// The verdict for `repo` at `state`, running `check` on a thread of its own when none is
    /// recorded or running. Waits at most `wait`: a check that outlasts it is left running to its
    /// own bound, and [`take_unsettled`] gives this thread the handle to wait on it.
    pub fn ask(
        self: &Arc<Self>,
        repo: &str,
        state: Option<&ContractState>,
        wait: Duration,
        check: impl FnOnce() -> Settled + Send + 'static,
    ) -> Asked {
        let key = (repo.to_string(), state.cloned());
        let replayed = REPLAY.with(|r| {
            let r = r.borrow();
            r.as_ref()
                .filter(|(k, _)| *k == key)
                .map(|(_, settled)| settled.clone())
        });
        if let Some(settled) = replayed {
            return Asked::Settled(settled);
        }
        let (slot, starts) = self.slot_for(&key);
        if starts {
            let (slot, verdicts, key) = (slot.clone(), self.clone(), key.clone());
            let remember = state.is_some();
            std::thread::spawn(move || {
                let settled = std::panic::catch_unwind(std::panic::AssertUnwindSafe(check))
                    .unwrap_or_else(|_| Err("the contract check panicked".to_string()));
                if !(remember && is_verdict(&settled)) {
                    let mut slots = verdicts.slots.lock().unwrap_or_else(|e| e.into_inner());
                    if slots.get(&key).is_some_and(|s| Arc::ptr_eq(s, &slot)) {
                        slots.remove(&key);
                    }
                }
                let waiting = {
                    let mut done = slot.done.lock().unwrap_or_else(|e| e.into_inner());
                    *done = Some(settled.clone());
                    std::mem::take(&mut *slot.waiting.lock().unwrap_or_else(|e| e.into_inner()))
                };
                slot.finished.notify_all();
                for then in waiting {
                    let settled = settled.clone();
                    if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| then(settled)))
                        .is_err()
                    {
                        eprintln!("bead: work waiting on a contract check panicked");
                    }
                }
            });
        }
        let guard = slot.done.lock().unwrap_or_else(|e| e.into_inner());
        let (guard, _) = slot
            .finished
            .wait_timeout_while(guard, wait, |d| d.is_none())
            .unwrap_or_else(|e| e.into_inner());
        match guard.as_ref() {
            Some(settled) => Asked::Settled(settled.clone()),
            None => {
                drop(guard);
                let pending = Pending {
                    repo: key.0,
                    state: key.1,
                    slot: slot.clone(),
                };
                UNSETTLED.with(|u| *u.borrow_mut() = Some(pending));
                Asked::StillRunning
            }
        }
    }

    /// The slot for `key`, and whether the caller must start its check. A repo's slots at any
    /// other state are dropped: that verdict no longer applies.
    fn slot_for(&self, key: &Key) -> (Arc<Slot>, bool) {
        let mut slots = self.slots.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(slot) = slots.get(key) {
            return (slot.clone(), false);
        }
        if key.1.is_some() {
            slots.retain(|(repo, state), _| *repo != key.0 || state.is_none());
        }
        let slot = Arc::new(Slot::default());
        slots.insert(key.clone(), slot.clone());
        (slot, true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Mutex;

    fn state(commit: &str) -> ContractState {
        ContractState {
            commit: commit.into(),
            registration: "r".into(),
        }
    }

    #[test_id(t8hv2dm)]
    #[test]
    fn a_checker_fault_records_no_verdict_so_the_next_ask_runs_the_check_again() {
        let verdicts = Arc::new(Verdicts::default());
        let calls = Arc::new(AtomicUsize::new(0));
        for _ in 0..2 {
            let calls = calls.clone();
            let asked = verdicts.ask(
                "deck",
                Some(&state("a")),
                Duration::from_secs(5),
                move || {
                    calls.fetch_add(1, Ordering::SeqCst);
                    Ok(CheckRun {
                        code: Some(2),
                        ..Default::default()
                    })
                },
            );
            assert!(matches!(asked, Asked::Settled(Ok(r)) if r.code == Some(2)));
        }
        assert_eq!(calls.load(Ordering::SeqCst), 2);
    }

    #[test_id(tm3q9ua)]
    #[test]
    fn concurrent_asks_for_one_state_share_one_check() {
        let verdicts = Arc::new(Verdicts::default());
        let calls = Arc::new(AtomicUsize::new(0));
        let (release, held) = std::sync::mpsc::channel::<()>();
        let held = Arc::new(Mutex::new(held));
        let ask = |wait: Duration| {
            let (calls, held) = (calls.clone(), held.clone());
            verdicts.ask("deck", Some(&state("a")), wait, move || {
                calls.fetch_add(1, Ordering::SeqCst);
                held.lock().unwrap().recv().ok();
                Ok(CheckRun {
                    code: Some(0),
                    ..Default::default()
                })
            })
        };
        assert!(matches!(
            ask(Duration::from_millis(20)),
            Asked::StillRunning
        ));
        assert!(matches!(
            ask(Duration::from_millis(20)),
            Asked::StillRunning
        ));
        release.send(()).unwrap();
        assert!(matches!(ask(Duration::from_secs(5)), Asked::Settled(Ok(_))));
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    #[test_id(tn7r4we)]
    #[test]
    fn a_check_with_no_readable_state_is_shared_while_it_runs_and_not_remembered() {
        let verdicts = Arc::new(Verdicts::default());
        let calls = Arc::new(AtomicUsize::new(0));
        for _ in 0..2 {
            let calls = calls.clone();
            let asked = verdicts.ask("deck", None, Duration::from_secs(5), move || {
                calls.fetch_add(1, Ordering::SeqCst);
                Ok(CheckRun {
                    code: Some(0),
                    ..Default::default()
                })
            });
            assert!(matches!(asked, Asked::Settled(Ok(_))));
        }
        assert_eq!(calls.load(Ordering::SeqCst), 2);
    }
}
