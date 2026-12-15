//! A dwarf session's attempt as `sentinel-call` drives it: reserved before the unit start is sent,
//! settled from what the executor reports. The executor is the [`Units`] port; the attempt's
//! slot is the unit's name, so one invocation is found again after a lost start reply or a restart.

use std::path::PathBuf;
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use dwarf::executor::{resolve_named, Invocation, Registered};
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
}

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
}

impl Adapters {
    fn resolve(&self, executor: &str, attempt: &str) -> Result<Registered, String> {
        match resolve_named(&self.spec, &format!("attempt {attempt}"), executor) {
            Ok(Some(r)) => Ok(r),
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
    let mut done = Reconciled::default();
    // Listed before the attempts are read: a record is only ever written for an attempt already
    // reserved, so one listed here and not open is finished with.
    let records = exit_record::listed(&adapters.run_dir);
    let open = attempts.open()?;
    exit_record::sweep(records, |id| open.iter().any(|a| a.attempt_id == id));
    for a in open {
        let handle = UnitHandle::named(&a.slot);
        let facts = match units.facts(&handle) {
            Ok(f) => f,
            Err(e) => {
                done.unanswered.push((a.attempt_id, e.to_string()));
                continue;
            }
        };
        let live = is_live_dwarf(&a.slot, facts.state);
        let exit = exit_record::read(&adapters.run_dir, &a.attempt_id)
            .or_else(|| facts.exit.and_then(Witnessed::of));
        let (ended_what, ended_to) = if exit.as_ref().is_some_and(Witnessed::clean) {
            ("completed", "COMPLETED")
        } else {
            ("failed", "FAILED")
        };
        let ended = format!("unit ended: {}", Witnessed::say(exit.as_ref()));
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
                            attempts.settle(
                                &a.attempt_id,
                                "CANCELLED",
                                &format!("executor {executor} confirmed the invocation ended"),
                            ),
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

#[derive(Default)]
struct Gate {
    busy: bool,
    passes: u64,
}

static GATE: (Mutex<Gate>, Condvar) = (
    Mutex::new(Gate {
        busy: false,
        passes: 0,
    }),
    Condvar::new(),
);

/// The longest [`wait_for_pass`] waits for a pass to end.
const PASS_WAIT: Duration = Duration::from_secs(60);

/// Starts [`reconcile`] on its own thread so an executor's slow answer holds no request. One pass
/// runs at a time and each asks every open attempt; a start while one runs is not queued, and the
/// next observe starts it again. Whether a pass was started.
pub fn reconcile_apart(
    attempts: Arc<dyn Attempts>,
    units: Arc<dyn Units>,
    adapters: Adapters,
    now_s: i64,
) -> bool {
    {
        let mut gate = GATE.0.lock().unwrap_or_else(|p| p.into_inner());
        if gate.busy {
            return false;
        }
        gate.busy = true;
    }
    let ended = || {
        let mut gate = GATE.0.lock().unwrap_or_else(|p| p.into_inner());
        gate.busy = false;
        gate.passes += 1;
        GATE.1.notify_all();
    };
    let spawned = std::thread::Builder::new()
        .name("attempt-reconcile".into())
        .spawn(move || {
            match reconcile(&*attempts, &*units, &adapters, now_s) {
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
            ended();
        });
    if spawned.is_err() {
        let mut gate = GATE.0.lock().unwrap_or_else(|p| p.into_inner());
        gate.busy = false;
    }
    spawned.is_ok()
}

/// How many apart passes have ended.
pub fn passes_ended() -> u64 {
    GATE.0.lock().unwrap_or_else(|p| p.into_inner()).passes
}

/// Waits until more than `seen` passes have ended, which [`passes_ended`] counts.
pub fn wait_for_pass(seen: u64) -> bool {
    let gate = GATE.0.lock().unwrap_or_else(|p| p.into_inner());
    let (gate, _) = GATE
        .1
        .wait_timeout_while(gate, PASS_WAIT, |g| g.passes <= seen)
        .unwrap_or_else(|p| p.into_inner());
    gate.passes > seen
}
