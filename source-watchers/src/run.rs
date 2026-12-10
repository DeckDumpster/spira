//! What the deciders ask the program to run: the operator's ask, the SOP attempt and the mail
//! check, each through the same watchd call the scheduler's `inbox.notify` made. The SOP attempt
//! can run for minutes, so it is started by one message and its ending read by another.

use std::collections::BTreeMap;
use std::sync::{Arc, Condvar, Mutex};

use watcher_pure::facts::{Ask, Attempt, Offer, Started, Tried};

/// The operator question, in-process through watchd's mail library.
pub fn ask(input: &str) -> Result<String, String> {
    let a: Ask = serde_json::from_str(input).map_err(|e| format!("ask: bad input: {e}"))?;
    watchd::send::alert_operator_configured(&a.subject, &a.body)?;
    Ok(format!("asked {}", a.fingerprint))
}

/// Each candidate offered to a SOP through `sop_run::attempt`: the verdicts in offer order.
pub fn tried(
    ops: &dyn watchd::ops::Ops,
    ctx: &watchd::context::Context,
    offer: &Offer,
) -> Vec<Tried> {
    offer
        .candidates
        .iter()
        .map(
            |c| match watchd::sop_run::attempt(ops, ctx, &c.row, &c.key, &c.payload) {
                watchd::sop_run::Verdict::Handled => Tried {
                    handled: true,
                    note: None,
                },
                watchd::sop_run::Verdict::Escalate(note) => Tried {
                    handled: false,
                    note,
                },
            },
        )
        .collect()
}

/// `watchd::mail_health`: 0 and 1 are answers, 3 is "could not check".
pub fn mail_check(ctx: &watchd::context::Context) -> Result<String, String> {
    use watchd::ops::Ops;
    match watchd::ops::Real::new(ctx.systemctl.clone(), None).mail_health() {
        3 => Err("watchd: mail-health could not check".into()),
        code => Ok(code.to_string()),
    }
}

enum Slot {
    Running,
    Done(Vec<Tried>),
}

/// The SOP attempts this process started, by id. An attempt runs on its own thread and its
/// verdicts wait here until the scheduler reads them once.
#[derive(Default)]
pub struct Attempts {
    slots: Mutex<(u64, BTreeMap<u64, Slot>)>,
    ended: Condvar,
}

impl Attempts {
    /// Runs `job` on its own thread and returns the id its verdicts are read under.
    pub fn start(self: &Arc<Self>, job: impl FnOnce() -> Vec<Tried> + Send + 'static) -> Started {
        let id = {
            let mut slots = self.slots.lock().unwrap_or_else(|e| e.into_inner());
            slots.0 += 1;
            let id = slots.0;
            slots.1.insert(id, Slot::Running);
            id
        };
        let this = Arc::clone(self);
        std::thread::spawn(move || {
            let verdicts = job();
            this.slots
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .1
                .insert(id, Slot::Done(verdicts));
            this.ended.notify_all();
        });
        Started { id }
    }

    /// How the attempt of `id` stands; a finished one is handed over once.
    pub fn result(&self, id: u64) -> Attempt {
        let mut slots = self.slots.lock().unwrap_or_else(|e| e.into_inner());
        match slots.1.get(&id) {
            None => Attempt::Unknown,
            Some(Slot::Running) => Attempt::Pending,
            Some(Slot::Done(_)) => match slots.1.remove(&id) {
                Some(Slot::Done(v)) => Attempt::Done(v),
                _ => Attempt::Unknown,
            },
        }
    }

    /// Blocks until the attempt of `id` has ended.
    pub fn await_end(&self, id: u64) {
        let mut slots = self.slots.lock().unwrap_or_else(|e| e.into_inner());
        while matches!(slots.1.get(&id), Some(Slot::Running)) {
            slots = self.ended.wait(slots).unwrap_or_else(|e| e.into_inner());
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;

    use super::*;

    fn handled() -> Vec<Tried> {
        vec![Tried {
            handled: true,
            note: None,
        }]
    }

    #[test_id(td9kb0v)]
    #[test]
    fn an_attempt_that_is_still_running_is_pending_and_its_verdicts_are_handed_over_once_it_ends() {
        let attempts = Arc::new(Attempts::default());
        let (release, held) = mpsc::channel::<()>();
        let started = attempts.start(move || {
            held.recv().ok();
            handled()
        });
        assert_eq!(attempts.result(started.id), Attempt::Pending);
        release.send(()).unwrap();
        attempts.await_end(started.id);
        assert_eq!(attempts.result(started.id), Attempt::Done(handled()));
        assert_eq!(attempts.result(started.id), Attempt::Unknown, "read once");
    }

    #[test_id(tkz6tme)]
    #[test]
    fn each_attempt_has_its_own_id_and_an_id_never_started_is_unknown() {
        let attempts = Arc::new(Attempts::default());
        let one = attempts.start(handled);
        let two = attempts.start(Vec::new);
        assert_ne!(one.id, two.id);
        attempts.await_end(one.id);
        attempts.await_end(two.id);
        assert_eq!(attempts.result(two.id), Attempt::Done(vec![]));
        assert_eq!(attempts.result(99), Attempt::Unknown);
    }
}
