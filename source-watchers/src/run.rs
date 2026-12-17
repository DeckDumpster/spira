//! What the deciders ask the program to run: the operator's ask, the SOP attempt and the mail
//! check, each through the same watchd call the scheduler's `inbox.notify` made. The SOP attempt
//! can run for minutes, so it is started by one message and its ending read by another.

use std::collections::BTreeMap;
use std::sync::{Arc, Condvar, Mutex};

use watcher_pure::facts::{Ask, AskKind, Attempt, Offer, Started, Tried};

/// The operator question, in-process through watchd's mail library.
pub fn ask(input: &str) -> Result<String, String> {
    let a: Ask = serde_json::from_str(input).map_err(|e| format!("ask: bad input: {e}"))?;
    watchd::send::alert_operator_configured(&a.subject, &a.body)?;
    Ok(format!("asked {}", a.fingerprint))
}

/// Each candidate offered to a SOP through `sop_run`: the verdicts in offer order. The leftover
/// check's note says what was run and what it answered, or why nothing was.
pub fn tried(
    ops: &dyn watchd::ops::Ops,
    ctx: &watchd::context::Context,
    offer: &Offer,
) -> Vec<Tried> {
    offer
        .candidates
        .iter()
        .map(|c| {
            let (verdict, said) =
                watchd::sop_run::attempt_saying(ops, ctx, &c.row, &c.key, &c.payload);
            let (handled, why) = match verdict {
                watchd::sop_run::Verdict::Handled => (true, None),
                watchd::sop_run::Verdict::Escalate(note) => (false, note),
            };
            let note = match (offer.from, said) {
                (AskKind::Leftover, Some(said)) => Some(format!("ran {said}")),
                (AskKind::Leftover, None) => Some(format!(
                    "nothing was run: {}",
                    why.as_deref().unwrap_or("no runbook matches this title")
                )),
                _ => why,
            };
            Tried { handled, note }
        })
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

    /// One SOP whose `MATCH:` is "FAIL" and whose `RUN:` tool exits with `exit`.
    struct OneSop {
        exit: i32,
    }

    const SOP: &str = "MATCH: FAIL\nSYMPTOM: s\nCHECK: c\nFIX: f\nRUN: recert\nDEADLINE: 60";

    impl watchd::ops::Ops for OneSop {
        fn is_active(&self, units: &[String]) -> Vec<String> {
            units.iter().map(|_| "?".into()).collect()
        }
        fn show(&self, _: &[String]) -> std::collections::HashMap<String, (String, String)> {
            Default::default()
        }
        fn spira_unit(&self, _: &str, _: &str, _: &str) -> String {
            "?".into()
        }
        fn orphan_lock(&self, _: &str) -> Option<String> {
            None
        }
        fn mail_ask(&self, _: &str, _: &str, _: &str, _: &str) -> Result<(), String> {
            Ok(())
        }
        fn mail_health(&self) -> i32 {
            0
        }
        fn sop_match(&self, payload: &str) -> Result<Vec<watchd::ops::SopMatch>, String> {
            Ok(payload
                .contains("FAIL")
                .then(|| watchd::ops::SopMatch {
                    slug: "sop-recert".into(),
                    runs: true,
                })
                .into_iter()
                .collect())
        }
        fn sop_show(&self, _: &str) -> Result<String, String> {
            Ok(SOP.into())
        }
        fn run_tool(&self, _: &str, _: &[String], _: u64) -> watchd::ops::ToolRun {
            watchd::ops::ToolRun::Exited {
                code: self.exit,
                output: String::new(),
            }
        }
        fn sop_applied(
            &self,
            _: &str,
            _: &watchd::ops::Target,
            _: &str,
            _: &str,
        ) -> Result<(), String> {
            Ok(())
        }
        fn mail_concierge(&self, _: &str, _: &str, _: &str) -> Result<(), String> {
            Ok(())
        }
    }

    fn offer_of(payloads: &[&str]) -> Offer {
        Offer {
            from: watcher_pure::facts::AskKind::Backlog,
            candidates: payloads
                .iter()
                .enumerate()
                .map(|(i, p)| watcher_pure::facts::Candidate {
                    kind: watcher_pure::facts::AskKind::Backlog,
                    row: format!("r{i}"),
                    key: format!("r{i}|1|{p}\n"),
                    payload: p.to_string(),
                    evidence: String::new(),
                })
                .collect(),
        }
    }

    #[test_id(tsbsgb3)]
    #[test]
    fn an_attempt_hands_back_one_verdict_per_candidate_in_offer_order_as_the_sop_run_decided() {
        let dir = testkit::TempDir::new("source-watchers-tried");
        let ctx = watchd::context::Context {
            run: dir.path().display().to_string(),
            watchers: String::new(),
            watchers_overlay: String::new(),
            conf_file: String::new(),
            actionable: "FAIL".into(),
            health_timeout: "1".into(),
            notify_age: "1800".into(),
            id_prefix: String::new(),
            placeholders: Default::default(),
            systemctl: "systemctl".into(),
            systemctl_override: None,
            instance: "prod".into(),
            now: 0,
        };
        let attempts = Arc::new(Attempts::default());
        let verdicts = |exit: i32| {
            let ctx = ctx.clone();
            let started = attempts.start(move || {
                tried(
                    &OneSop { exit },
                    &ctx,
                    &offer_of(&["FAIL one", "quiet", "FAIL two"]),
                )
            });
            attempts.await_end(started.id);
            let Attempt::Done(tried) = attempts.result(started.id) else {
                panic!("the attempt ended");
            };
            tried
        };
        let ran = verdicts(0);
        assert_eq!(
            ran.iter()
                .map(|t| (t.handled, t.note.is_some()))
                .collect::<Vec<_>>(),
            [(true, false), (false, false), (true, false)]
        );
        let failed = verdicts(1);
        assert!(!failed[0].handled);
        let note = failed[0].note.as_deref().unwrap_or_default();
        assert!(
            note.contains("sop-recert") && note.contains("exit code 1"),
            "{note}"
        );
        assert_eq!(
            (failed[1].handled, failed[1].note.is_some()),
            (false, false)
        );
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
