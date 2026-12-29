//! A dwarf session's attempt as `sentinel-call` drives it: reserved before the unit start is sent,
//! settled from what the executor reports. The executor is the [`Units`] port; the attempt's
//! slot is the unit's name, so one invocation is found again after a lost start reply or a restart.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use dwarf::executor::{request_path, resolve_named, Cuts, Invocation, Registered, SyncAnswer};
use runtime::units::{is_live_dwarf, UnitHandle, Units};
use serde::Deserialize;
use spira_store::lc_call::LcClient;

use crate::exit_record::{self, Witnessed};

/// How long each store call of an attempt may take.
pub const VERB_DEADLINE: Duration = Duration::from_millis(2_000);

/// A reserved attempt is left alone this long before an absent unit settles it: the start that
/// reserved it may still be on its way to the executor.
pub const RESERVED_GRACE_S: i64 = 20;

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct Attempt {
    pub attempt_id: String,
    pub slot: String,
    pub state: String,
    pub reserved_at: i64,
    #[serde(default)]
    pub executor: Option<String>,
    #[serde(default)]
    pub awaiting_since: Option<i64>,
    #[serde(default)]
    pub awaiting_why: Option<String>,
    #[serde(default)]
    pub bead: Option<String>,
    /// A completed result is owed to this attempt.
    #[serde(default)]
    pub owed: bool,
    /// The final sync answered synced.
    #[serde(default)]
    pub synced: bool,
    /// The tip the invocation ended at, once Home learned it.
    #[serde(default)]
    pub tip: Option<String>,
    /// A later claim than this attempt's own holds its item.
    #[serde(default)]
    pub claim_passed: bool,
    /// Its latest submit ask is not yet answered applied or refused.
    #[serde(default)]
    pub ask_unapplied: bool,
    #[serde(default)]
    pub asks: Vec<AskView>,
}

/// An ask of an attempt as `list-attempts` shows it.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct AskView {
    pub state: String,
}

/// Submits refused under a lapsed claim before the result is stranded.
const REFUSED_ASKS_BEFORE_STRANDING: usize = 3;

/// What taking an owed attempt's lapsed claim again found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Relock {
    /// The claim's lock was live and is as it was.
    Live,
    /// The lease had lapsed with no later claim, and the lock is held again.
    Taken,
    /// The store refuses it: the item is no longer WORKING under the attempt's claim.
    Refused(String),
    Unknown(String),
}

/// What sending an attempt's unapplied ask found: `state` is `unapplied`, `applied` or `refused`.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct AskSent {
    pub ask: String,
    pub state: String,
    #[serde(default)]
    pub receipt: Option<String>,
}

impl AskSent {
    pub fn answered(&self) -> bool {
        matches!(self.state.as_str(), "applied" | "refused")
    }
}

const RESULT_OWED_HOLD: &str = "result-owed";
const NOT_SUPPORTED: &str = "this store holds no items";

pub trait Attempts: Send + Sync {
    /// Reserves an attempt on `slot`, returning the id the store allocated.
    fn reserve(&self, rune: &str, worker: &str, slot: &str) -> Result<String, String>;
    fn started(&self, id: &str) -> Result<(), String>;
    fn running(&self, id: &str) -> Result<(), String>;
    /// Asks for the attempt's stop; the executor's confirmation settles it.
    fn cancel(&self, id: &str) -> Result<(), String>;
    fn settle(&self, id: &str, to: &str, why: &str) -> Result<(), String>;
    /// Records that the pass left the attempt unsettled for want of its adapter's confirmation.
    fn awaiting(&self, id: &str, why: &str) -> Result<(), String>;
    /// Every attempt not yet terminal.
    fn open(&self) -> Result<Vec<Attempt>, String>;
    /// The invocation ended with a completed result owed and its sync not settled.
    fn pend(&self, _id: &str) -> Result<(), String> {
        Err(NOT_SUPPORTED.into())
    }
    fn synced(&self, _id: &str) -> Result<(), String> {
        Err(NOT_SUPPORTED.into())
    }
    fn tip(&self, _id: &str, _tip: &str) -> Result<(), String> {
        Err(NOT_SUPPORTED.into())
    }
    /// A later claim holds the attempt's item: it settles `SUPERSEDED` and frees its own slot.
    fn supersede(&self, _id: &str) -> Result<(), String> {
        Err(NOT_SUPPORTED.into())
    }
    /// Holds the item's claim while a result is owed (idempotent).
    fn hold_item(&self, _bead: &str) -> Result<(), String> {
        Err(NOT_SUPPORTED.into())
    }
    fn unhold_item(&self, _bead: &str) -> Result<(), String> {
        Err(NOT_SUPPORTED.into())
    }
    /// Hands the item back with no attempt charged.
    fn release_item(&self, _bead: &str) -> Result<(), String> {
        Err(NOT_SUPPORTED.into())
    }
    /// Takes the claim of an owed, pending attempt again when its lease lapsed and no later claim
    /// holds the item; a store with no items has nothing to take.
    fn relock(&self, _id: &str) -> Relock {
        Relock::Live
    }
    /// Asks again for the tip of the attempt's latest, refused ask.
    fn reask(&self, _id: &str) -> Result<(), String> {
        Err(NOT_SUPPORTED.into())
    }
    /// Settles the attempt with its result kept as evidence, its slot freed and the item held for
    /// an operator's retry or discard.
    fn strand(&self, _id: &str, _why: &str) -> Result<(), String> {
        Err(NOT_SUPPORTED.into())
    }
    /// Sends the attempt's latest unapplied ask once, or reads the answer its request finished with.
    fn send_ask(&self, _id: &str) -> Result<AskSent, String> {
        Err(NOT_SUPPORTED.into())
    }
    /// The result is no longer owed: each unapplied ask closes refused.
    fn disown(&self, _id: &str) -> Result<(), String> {
        Err(NOT_SUPPORTED.into())
    }
    /// Records that the item's claim ended with no verdict on the work, so it is not charged.
    fn unjudged(&self, _bead: &str) -> Result<(), String> {
        Err(NOT_SUPPORTED.into())
    }
}

/// [`Attempts`] over the control store's verbs.
pub struct LcAttempts(pub LcClient);

impl LcAttempts {
    pub fn socket(path: impl Into<std::path::PathBuf>) -> Self {
        LcAttempts(LcClient::socket(path).within(VERB_DEADLINE))
    }

    fn ask(&self, args: &[&str]) -> Result<String, String> {
        let r = self.0.call(args).map_err(|e| e.to_string())?;
        if r.code == 0 {
            Ok(r.out)
        } else {
            Err(format!(
                "spira-lc {} exited {}: {}",
                args.first().copied().unwrap_or(""),
                r.code,
                r.why()
            ))
        }
    }
}

impl Attempts for LcAttempts {
    /// A start retried under the same key finds its own reserved attempt, whose start never got
    /// an answer, instead of a second one.
    fn reserve(&self, rune: &str, worker: &str, slot: &str) -> Result<String, String> {
        let args = [
            "reserve-attempt",
            "--rune",
            rune,
            "--worker",
            worker,
            "--slot",
            slot,
        ];
        let r = self.0.call(&args).map_err(|e| e.to_string())?;
        if r.code == 0 {
            return serde_json::from_str::<Attempt>(&r.out)
                .map(|a| a.attempt_id)
                .map_err(|e| format!("reserve-attempt: {e}"));
        }
        self.open()?
            .into_iter()
            .find(|a| a.slot == slot && a.state == "RESERVED")
            .map(|a| a.attempt_id)
            .ok_or_else(|| format!("spira-lc reserve-attempt exited {}: {}", r.code, r.why()))
    }

    fn started(&self, id: &str) -> Result<(), String> {
        self.ask(&["start-attempt", id]).map(|_| ())
    }

    fn running(&self, id: &str) -> Result<(), String> {
        self.ask(&["run-attempt", id]).map(|_| ())
    }

    fn cancel(&self, id: &str) -> Result<(), String> {
        self.ask(&["cancel-attempt", id]).map(|_| ())
    }

    fn settle(&self, id: &str, to: &str, why: &str) -> Result<(), String> {
        self.ask(&["settle-attempt", id, "--to", to, "--why", why])
            .map(|_| ())
    }

    fn awaiting(&self, id: &str, why: &str) -> Result<(), String> {
        self.ask(&["await-attempt", id, "--why", why]).map(|_| ())
    }

    fn pend(&self, id: &str) -> Result<(), String> {
        self.ask(&["pend-attempt", id]).map(|_| ())
    }

    fn synced(&self, id: &str) -> Result<(), String> {
        self.ask(&["synced-attempt", id]).map(|_| ())
    }

    fn tip(&self, id: &str, tip: &str) -> Result<(), String> {
        self.ask(&["tip-attempt", id, "--tip", tip]).map(|_| ())
    }

    fn supersede(&self, id: &str) -> Result<(), String> {
        self.ask(&["supersede-attempt", id]).map(|_| ())
    }

    fn hold_item(&self, bead: &str) -> Result<(), String> {
        self.ask(&[
            "hold",
            bead,
            RESULT_OWED_HOLD,
            "a completed result is owed",
            "sentinel-call",
        ])
        .map(|_| ())
    }

    fn unhold_item(&self, bead: &str) -> Result<(), String> {
        let r = self
            .0
            .call(&["unhold", bead, RESULT_OWED_HOLD, "sentinel-call"])
            .map_err(|e| e.to_string())?;
        match r.code {
            0 | 3 => Ok(()),
            c => Err(format!("spira-lc unhold exited {c}: {}", r.why())),
        }
    }

    fn relock(&self, id: &str) -> Relock {
        match self.0.call(&["relock-attempt", id]) {
            Ok(r) if r.code == 0 => {
                let taken = serde_json::from_str::<serde_json::Value>(&r.out)
                    .is_ok_and(|v| v["relocked"] == true);
                if taken {
                    Relock::Taken
                } else {
                    Relock::Live
                }
            }
            Ok(r) if r.code == 3 => Relock::Refused(r.why()),
            Ok(r) => Relock::Unknown(format!(
                "spira-lc relock-attempt exited {}: {}",
                r.code,
                r.why()
            )),
            Err(e) => Relock::Unknown(e.to_string()),
        }
    }

    fn reask(&self, id: &str) -> Result<(), String> {
        self.ask(&["reask-attempt", id]).map(|_| ())
    }

    fn strand(&self, id: &str, why: &str) -> Result<(), String> {
        self.ask(&["strand-attempt", id, "--why", why]).map(|_| ())
    }

    fn send_ask(&self, id: &str) -> Result<AskSent, String> {
        let out = self.ask(&["send-ask", id])?;
        serde_json::from_str(&out).map_err(|e| format!("send-ask {id}: {e}"))
    }

    fn disown(&self, id: &str) -> Result<(), String> {
        self.ask(&["disown-attempt", id]).map(|_| ())
    }

    fn unjudged(&self, bead: &str) -> Result<(), String> {
        self.ask(&[
            "fact",
            "add",
            bead,
            "--kind",
            "requeued",
            "--actor",
            "harness",
            "--cause",
            "unjudged-executor-failure",
        ])
        .map(|_| ())
    }

    fn release_item(&self, bead: &str) -> Result<(), String> {
        let shown = self.ask(&["show", bead])?;
        let holder = serde_json::from_str::<serde_json::Value>(&shown)
            .map_err(|e| format!("show {bead}: {e}"))?["bead"]["holder"]
            .as_str()
            .map(str::to_string);
        if let Some(holder) = holder {
            let r = self
                .0
                .call(&["unclaim", bead, &holder])
                .map_err(|e| e.to_string())?;
            if r.code > 1 {
                return Err(format!("spira-lc unclaim exited {}: {}", r.code, r.why()));
            }
        }
        Ok(())
    }

    fn open(&self) -> Result<Vec<Attempt>, String> {
        #[derive(Deserialize)]
        struct Open {
            attempts: Vec<Attempt>,
        }
        let out = self.ask(&["list-attempts"])?;
        serde_json::from_str::<Open>(&out)
            .map(|o| o.attempts)
            .map_err(|e| format!("list-attempts: {e}"))
    }
}

/// Asks the stop of the attempt that holds `slot`, if one is open: the unit's stop then settles it.
pub fn cancel_slot(attempts: &dyn Attempts, slot: &str) -> Result<(), String> {
    match attempts.open()?.into_iter().find(|a| a.slot == slot) {
        Some(a) => attempts.cancel(&a.attempt_id),
        None => Ok(()),
    }
}

/// The registered executors' adapters as the config read at each ask registers them.
pub struct Adapters {
    pub spec: String,
    pub run_dir: PathBuf,
    pub cuts: Cuts,
}

impl Adapters {
    fn resolve(&self, executor: &str, attempt: &str) -> Result<Registered, String> {
        match resolve_named(&self.spec, &format!("attempt {attempt}"), executor) {
            Ok(Some(r)) => Ok(Registered {
                cuts: self.cuts,
                ..r
            }),
            Ok(None) => Err(format!("executor {executor} is not an adapter")),
            Err(e) => Err(e),
        }
    }

    /// The adapter's answer about `attempt`'s own invocation; `Err` when it cannot be asked.
    fn status(&self, executor: &str, attempt: &str) -> Result<Invocation, String> {
        let exec = self.resolve(executor, attempt)?;
        let request = exec.write_attempt_request(&self.run_dir, attempt)?;
        Ok(exec.status(&request))
    }

    /// Syncs the session's result with the request dwarf wrote for `bead`; `None` when that request is gone.
    fn sync(&self, executor: &str, attempt: &str, bead: &str) -> Result<SyncAnswer, String> {
        let exec = self.resolve(executor, attempt)?;
        let request = request_path(&self.run_dir, bead);
        if !request.is_file() {
            return Err(format!(
                "the session's request {} is gone, so its result cannot be synced",
                request.display()
            ));
        }
        Ok(exec.sync_answer(&request))
    }

    fn tip(&self, executor: &str, attempt: &str) -> Result<String, String> {
        let exec = self.resolve(executor, attempt)?;
        let request = exec.write_attempt_request(&self.run_dir, attempt)?;
        exec.tip(&request)
    }

    fn stop(&self, executor: &str, attempt: &str) -> Result<(), String> {
        let exec = self.resolve(executor, attempt)?;
        let request = exec.write_attempt_request(&self.run_dir, attempt)?;
        exec.stop_attempt(&request)
    }
}

/// What one reconciliation pass did, by attempt.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Reconciled {
    pub steps: Vec<(String, String)>,
    /// Attempts the executor or the store could not answer for this pass, with why; tried again next.
    pub unanswered: Vec<(String, String)>,
}

/// Reads each non-terminal attempt's invocation from the executor and takes the one idempotent step
/// that brings the attempt to what it reports. A pass that stops halfway is finished by the next.
/// An attempt that records a registered executor ends only on that adapter's `ended`. How it
/// ended is the exit its unit recorded, or the unit's own while the manager still holds it.
pub fn reconcile(
    attempts: &dyn Attempts,
    units: &dyn Units,
    adapters: &Adapters,
    now_s: i64,
) -> Result<Reconciled, String> {
    pass(attempts, units, adapters, now_s, true, |_| true)
}

/// [`reconcile`] of the attempts that record no executor: settled from their units' facts, asking
/// no adapter.
pub fn reconcile_local(
    attempts: &dyn Attempts,
    units: &dyn Units,
    adapters: &Adapters,
    now_s: i64,
    sweep: bool,
) -> Result<Reconciled, String> {
    pass(attempts, units, adapters, now_s, sweep, |a| {
        a.executor.is_none()
    })
}

/// [`reconcile`] of the attempts that record an executor, whose adapter is asked.
pub fn reconcile_executed(
    attempts: &dyn Attempts,
    units: &dyn Units,
    adapters: &Adapters,
    now_s: i64,
) -> Result<Reconciled, String> {
    pass(attempts, units, adapters, now_s, false, |a| {
        a.executor.is_some()
    })
}

fn pass(
    attempts: &dyn Attempts,
    units: &dyn Units,
    adapters: &Adapters,
    now_s: i64,
    sweep: bool,
    only: impl Fn(&Attempt) -> bool,
) -> Result<Reconciled, String> {
    let mut done = Reconciled::default();
    // Listed before the attempts are read: a record is only ever written for an attempt already
    // reserved, so one listed here and not open is finished with.
    let records = sweep.then(|| exit_record::listed(&adapters.run_dir));
    let open = attempts.open()?;
    if let Some(records) = records {
        exit_record::sweep(records, |id| open.iter().any(|a| a.attempt_id == id));
    }
    for a in open.into_iter().filter(|a| only(a)) {
        let handle = UnitHandle::named(&a.slot);
        let facts = match units.facts(&handle) {
            Ok(f) => f,
            Err(e) => {
                done.unanswered.push((a.attempt_id, e.to_string()));
                continue;
            }
        };
        let live = is_live_dwarf(&a.slot, facts.state);
        // A live unit has not ended, so there is no record to look for.
        let exit = (!live)
            .then(|| exit_record::read(&adapters.run_dir, &a.attempt_id))
            .flatten()
            .or_else(|| facts.exit.and_then(Witnessed::of));
        let (ended_what, ended_to) = if exit.as_ref().is_some_and(Witnessed::clean) {
            ("completed", "COMPLETED")
        } else {
            ("failed", "FAILED")
        };
        let ended = format!("unit ended: {}", Witnessed::say(exit.as_ref()));
        let redrives =
            a.owed && !live && matches!(a.state.as_str(), "STARTED" | "RUNNING" | "PENDING");
        if let (Some(executor), true) = (a.executor.as_deref(), redrives) {
            match redrive(attempts, adapters, &a, executor, ended_to, &ended) {
                Redriven::Settled(what) => {
                    exit_record::forget(&adapters.run_dir, &a.attempt_id);
                    done.steps.push((a.attempt_id, what.into()));
                }
                Redriven::Waiting(mut why) => {
                    if a.awaiting_why.as_deref() != Some(&why) {
                        if let Err(e) = attempts.awaiting(&a.attempt_id, &why) {
                            why = format!("{why}; not recorded as awaiting: {e}");
                        }
                    }
                    done.unanswered.push((a.attempt_id, why));
                }
            }
            continue;
        }
        let step = match (a.executor.as_deref(), a.state.as_str(), live) {
            (_, "RESERVED" | "STARTED", true) => Some(("run", attempts.running(&a.attempt_id))),
            (_, "CANCELLING", true) => Some(("stop", units.stop(&handle).map_err(|e| e.to_string()))),
            (_, "RUNNING", true) => None,
            (_, "RESERVED", false) if now_s - a.reserved_at < RESERVED_GRACE_S => None,
            (None, "RESERVED", false) => Some((
                "failed",
                attempts.settle(&a.attempt_id, "FAILED", "its unit was never started"),
            )),
            (None, "STARTED" | "RUNNING", false) => Some((
                ended_what,
                attempts.settle(&a.attempt_id, ended_to, &ended),
            )),
            (None, "CANCELLING", false) => Some((
                "cancelled",
                attempts.settle(&a.attempt_id, "CANCELLED", "its unit is gone"),
            )),
            (Some(executor), state @ ("RESERVED" | "STARTED" | "RUNNING" | "CANCELLING"), false) => {
                match adapters.status(executor, &a.attempt_id) {
                    Ok(Invocation::Ended) => Some(match state {
                        "CANCELLING" => (
                            "cancelled",
                            lift_hold(attempts, &a).and_then(|()| {
                                attempts.settle(
                                    &a.attempt_id,
                                    "CANCELLED",
                                    &format!("executor {executor} confirmed the invocation ended"),
                                )
                            }),
                        ),
                        "RESERVED" => (
                            "failed",
                            attempts.settle(
                                &a.attempt_id,
                                "FAILED",
                                &format!(
                                    "its unit was never started; executor {executor} confirmed the invocation ended"
                                ),
                            ),
                        ),
                        _ => (
                            ended_what,
                            attempts.settle(
                                &a.attempt_id,
                                ended_to,
                                &format!("{ended}; executor {executor} confirmed the invocation ended"),
                            ),
                        ),
                    }),
                    unconfirmed => {
                        let why = match unconfirmed {
                            Ok(Invocation::Running) => {
                                format!("executor {executor} answered `running` for {}", a.attempt_id)
                            }
                            Ok(Invocation::Unanswered(why)) | Err(why) => why,
                            Ok(Invocation::Ended) => unreachable!("handled above"),
                        };
                        let mut why = why;
                        if state == "CANCELLING" {
                            if let Err(e) = adapters.stop(executor, &a.attempt_id) {
                                why = format!("{why}; its stop was not confirmed: {e}");
                            }
                        }
                        if a.awaiting_why.as_deref() != Some(&why) {
                            if let Err(e) = attempts.awaiting(&a.attempt_id, &why) {
                                why = format!("{why}; not recorded as awaiting: {e}");
                            }
                        }
                        done.unanswered.push((a.attempt_id, why));
                        continue;
                    }
                }
            }
            _ => None,
        };
        match step {
            Some((what, Ok(()))) => {
                if matches!(what, "completed" | "failed" | "cancelled") {
                    exit_record::forget(&adapters.run_dir, &a.attempt_id);
                }
                done.steps.push((a.attempt_id, what.into()));
            }
            Some((_, Err(why))) => done.unanswered.push((a.attempt_id, why)),
            None => {}
        }
    }
    Ok(done)
}

enum Redriven {
    Settled(&'static str),
    Waiting(String),
}

/// Lifts the result-owed hold of an attempt that owed a result, while the attempt's own claim still
/// holds the item; a successor's hold is never touched.
fn lift_hold(attempts: &dyn Attempts, a: &Attempt) -> Result<(), String> {
    match a.bead.as_deref().filter(|_| a.owed && !a.claim_passed) {
        Some(bead) => attempts.unhold_item(bead),
        None => Ok(()),
    }
}

/// One redrive of an attempt that owes a completed result and whose dwarf is gone. Every step is
/// bound to the attempt's own id and recorded tip; a pass that cannot go on leaves it pending.
fn redrive(
    attempts: &dyn Attempts,
    adapters: &Adapters,
    a: &Attempt,
    executor: &str,
    ended_to: &str,
    ended: &str,
) -> Redriven {
    let id = a.attempt_id.as_str();
    let Some(bead) = a.bead.as_deref() else {
        return Redriven::Waiting(format!("attempt {id} owes a result but names no item"));
    };
    let pending = a.state == "PENDING";
    let confirmed = if pending {
        Ok(())
    } else {
        match adapters.status(executor, id) {
            Ok(Invocation::Ended) => Ok(()),
            Ok(Invocation::Running) => {
                Err(format!("executor {executor} answered `running` for {id}"))
            }
            Ok(Invocation::Unanswered(why)) | Err(why) => Err(why),
        }
    };
    if a.claim_passed {
        return match confirmed {
            Ok(()) => settled("superseded", attempts.supersede(id)),
            Err(why) => Redriven::Waiting(why),
        };
    }
    if let Err(why) = confirmed {
        return Redriven::Waiting(why);
    }
    if let Err(e) = attempts.hold_item(bead) {
        return Redriven::Waiting(format!("{bead} not held for its result: {e}"));
    }
    if !a.synced {
        if !pending {
            if let Err(e) = attempts.pend(id) {
                return Redriven::Waiting(format!("attempt {id} not recorded pending: {e}"));
            }
        }
        let mut known = a.tip.clone();
        match adapters.tip(executor, id) {
            Ok(named) => match &known {
                Some(held) if *held != named => {
                    return Redriven::Waiting(format!(
                        "executor {executor} names tip {named} for {id}, which records {held}; nothing was imported"
                    ));
                }
                Some(_) => {}
                None => {
                    if let Err(e) = attempts.tip(id, &named) {
                        return Redriven::Waiting(format!(
                            "tip {named} not recorded for {id}: {e}"
                        ));
                    }
                    known = Some(named);
                }
            },
            Err(why) => return Redriven::Waiting(why),
        }
        match adapters.sync(executor, id, bead) {
            Ok(SyncAnswer::Synced(said)) => {
                if let (Some(said), Some(held)) = (said, &known) {
                    if said != *held {
                        return Redriven::Waiting(format!(
                            "executor {executor} synced tip {said} for {id}, which records {held}"
                        ));
                    }
                }
                if let Err(e) = attempts.synced(id) {
                    return Redriven::Waiting(format!("attempt {id} not recorded synced: {e}"));
                }
            }
            Ok(SyncAnswer::Invalid(why)) => {
                return fail_invalid(attempts, adapters, a, executor, bead, &why)
            }
            Ok(SyncAnswer::Unknown(why)) | Err(why) => return Redriven::Waiting(why),
        }
    }
    if a.ask_unapplied {
        if a.state != "PENDING" {
            if let Err(e) = attempts.pend(id) {
                return Redriven::Waiting(format!("attempt {id} not recorded pending: {e}"));
            }
        }
        let retaken = match attempts.relock(id) {
            Relock::Live => false,
            Relock::Taken => true,
            Relock::Refused(why) => return strand(attempts, a, &why),
            Relock::Unknown(why) => return Redriven::Waiting(why),
        };
        match attempts.send_ask(id) {
            Ok(sent) if sent.answered() => {
                if sent.state == "refused" {
                    if let Some(next) = lapsed_refusal(attempts, a, retaken) {
                        return next;
                    }
                }
            }
            Ok(sent) => {
                return Redriven::Waiting(format!(
                    "attempt {id}'s result is synced and its submit {} is not yet applied{}; it stays pending",
                    sent.ask,
                    sent.receipt
                        .map_or(String::new(), |r| format!(" (request {r})"))
                ))
            }
            Err(e) => {
                return Redriven::Waiting(format!("attempt {id}'s submit not sent: {e}"));
            }
        }
    }
    if let Err(e) = attempts.unhold_item(bead) {
        return Redriven::Waiting(format!("{bead} still held for its result: {e}"));
    }
    let what = if ended_to == "COMPLETED" {
        "completed"
    } else {
        "failed"
    };
    settled(
        what,
        attempts.settle(
            id,
            ended_to,
            &format!("{ended}; the result was synced to Home"),
        ),
    )
}

/// A submit refused while the attempt's claim had lapsed is not an answer about the result: the
/// claim is taken again and the submit asked anew, until the refusals run out. A live claim
/// leaves the refusal as it was.
fn lapsed_refusal(attempts: &dyn Attempts, a: &Attempt, retaken: bool) -> Option<Redriven> {
    let id = a.attempt_id.as_str();
    let relock = if retaken {
        Relock::Taken
    } else {
        attempts.relock(id)
    };
    match relock {
        Relock::Live => None,
        Relock::Unknown(why) => Some(Redriven::Waiting(why)),
        Relock::Refused(why) => Some(strand(attempts, a, &why)),
        Relock::Taken => {
            let refused = a.asks.iter().filter(|k| k.state == "Refused").count() + 1;
            if refused >= REFUSED_ASKS_BEFORE_STRANDING {
                return Some(strand(
                    attempts,
                    a,
                    &format!("{refused} submits were refused under a lapsed claim"),
                ));
            }
            Some(match attempts.reask(id) {
                Ok(()) => Redriven::Waiting(format!(
                    "attempt {id}'s submit was refused under a lapsed claim; the claim is taken again and the submit asked anew"
                )),
                Err(e) => Redriven::Waiting(format!("attempt {id}'s submit not asked anew: {e}")),
            })
        }
    }
}

fn strand(attempts: &dyn Attempts, a: &Attempt, why: &str) -> Redriven {
    settled("stranded", attempts.strand(&a.attempt_id, why))
}

fn settled(what: &'static str, r: Result<(), String>) -> Redriven {
    match r {
        Ok(()) => Redriven::Settled(what),
        Err(e) => Redriven::Waiting(e),
    }
}

/// A sync that states invalid output is the executor's failure: the item goes back uncharged and
/// nothing is imported or submitted.
fn fail_invalid(
    attempts: &dyn Attempts,
    adapters: &Adapters,
    a: &Attempt,
    executor: &str,
    bead: &str,
    why: &str,
) -> Redriven {
    let id = a.attempt_id.as_str();
    let stopped = adapters
        .stop(executor, id)
        .err()
        .map_or(String::new(), |e| {
            format!("; its stop was not confirmed: {e}")
        });
    if let Err(e) = attempts
        .disown(id)
        .and_then(|()| attempts.unhold_item(bead))
        .and_then(|()| attempts.release_item(bead))
    {
        return Redriven::Waiting(format!("{bead} not released: {e}"));
    }
    match attempts.settle(id, "FAILED", &format!("{why}{stopped}")) {
        Ok(()) => {
            let _ = attempts.unjudged(bead);
            Redriven::Settled("failed")
        }
        Err(e) => Redriven::Waiting(e),
    }
}

static APART: AtomicBool = AtomicBool::new(false);

/// Starts [`reconcile_executed`] on its own thread so an executor's slow answer holds no request.
/// One pass runs at a time; a start while one runs is declined and the next observe starts it
/// again. Whether a pass was started.
pub fn reconcile_apart(
    attempts: Arc<dyn Attempts>,
    units: Arc<dyn Units>,
    adapters: Adapters,
    now_s: i64,
) -> bool {
    if APART.swap(true, Ordering::SeqCst) {
        return false;
    }
    let spawned = std::thread::Builder::new()
        .name("attempt-reconcile".into())
        .spawn(move || {
            say(reconcile_executed(&*attempts, &*units, &adapters, now_s));
            APART.store(false, Ordering::SeqCst);
        });
    if spawned.is_err() {
        APART.store(false, Ordering::SeqCst);
    }
    spawned.is_ok()
}

/// What a pass left unanswered, said where the program's stderr goes.
pub fn say(pass: Result<Reconciled, String>) {
    match pass {
        Ok(done) if done.unanswered.is_empty() => {}
        Ok(done) => eprintln!(
            "worker-host: attempts not answered this pass: {}",
            done.unanswered
                .iter()
                .map(|(id, why)| format!("{id} ({why})"))
                .collect::<Vec<_>>()
                .join(", ")
        ),
        Err(e) => eprintln!("worker-host: attempt reconciliation: {e}"),
    }
}
