//! The hold sweep: every held bead is visited each pass and moved one step for its kind.
//! [`decide`] is the pure rule; [`sweep`] walks the holds through an [`Env`] seam so a fixture
//! stands in for the lifecycle store and the mailboxes.
//!
//! The sweep never lifts an `ask`, a `poison` or a `wait`: it routes the first two to someone who can decide, and the
//! reconciler's hold-lift row lifts an elapsed wait.
//! A tripped breaker and a poison hold are first given to an agent to diagnose
//! ([`Env::diagnosis`]); the sweep acts on its verdict, and sends today's message only when none
//! arrives, saying why. A missing timestamp is never old — a hold with no recorded `since` gets
//! no time-based action, because treating it as ancient would act on beads it cannot account for.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use spira_config::hold_diagnosis::Answer;

pub const ASK_RESURFACE_SECS: u64 = 24 * 3600;
pub const MANUAL_REMIND_SECS: u64 = 72 * 3600;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Kind {
    Wait,
    Ask,
    Poison,
    Operator,
}

impl Kind {
    pub const ALL: [Kind; 4] = [Kind::Wait, Kind::Ask, Kind::Poison, Kind::Operator];

    pub fn as_str(self) -> &'static str {
        match self {
            Kind::Wait => "wait",
            Kind::Ask => "ask",
            Kind::Poison => "poison",
            Kind::Operator => "operator",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Hold {
    pub bead: String,
    pub kind: Kind,
    /// When this hold was placed; `None` when the store carries no record of it.
    pub since: Option<u64>,
    /// The hold's own reason text, verbatim.
    pub detail: Option<String>,
    /// Who placed it, when the store records that.
    pub actor: Option<String>,
}

impl Hold {
    pub fn key(&self) -> String {
        key_of(&self.bead, self.kind)
    }
}

pub fn key_of(bead: &str, kind: Kind) -> String {
    format!("holds:{bead}:{}", kind.as_str())
}

/// The newest open ask about a bead, when it was opened, and the mailbox its question went to.
/// `delivered_at` is `None` when the store records no open time.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AskMail {
    pub delivered_at: Option<u64>,
    pub mailbox: String,
}

/// One claim that ended without a Submit and without a fault of the machinery's own.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Exit {
    pub ended_at: u64,
    pub note: String,
}

/// `claims` no-progress exits inside `window_secs` trip the breaker. Neither is defaulted:
/// [`Breaker::new`] refuses a zero, and the caller reads both from the config.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Breaker {
    claims: usize,
    window_secs: u64,
}

impl Breaker {
    pub fn new(claims: u32, window_minutes: u32) -> Result<Breaker, String> {
        if claims == 0 || window_minutes == 0 {
            return Err(format!("no-progress breaker needs claims >= 1 and a window >= 1 minute, got {claims} and {window_minutes}"));
        }
        Ok(Breaker {
            claims: claims as usize,
            window_secs: u64::from(window_minutes) * 60,
        })
    }

    pub fn window_secs(&self) -> u64 {
        self.window_secs
    }

    /// The first run of `claims` consecutive exits, oldest first, whose ends fit the window.
    pub fn tripped(&self, exits: &[Exit]) -> Option<Vec<Exit>> {
        self.tripped_after(exits, None)
    }

    /// [`Breaker::tripped`] over the runs whose last exit ended after `handled`.
    pub fn tripped_after(&self, exits: &[Exit], handled: Option<u64>) -> Option<Vec<Exit>> {
        exits
            .windows(self.claims)
            .find(|w| {
                w[self.claims - 1].ended_at.saturating_sub(w[0].ended_at) <= self.window_secs
                    && handled.is_none_or(|h| w[self.claims - 1].ended_at > h)
            })
            .map(<[Exit]>::to_vec)
    }
}

/// What the agent is asked to diagnose.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Subject {
    Breaker { exits: Vec<Exit>, window_secs: u64 },
    Poison,
}

/// Why no verdict was read, and the session that was to give it when one ran.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NoVerdict {
    pub reason: String,
    pub session: Option<String>,
}

impl NoVerdict {
    pub fn line(&self) -> String {
        match &self.session {
            Some(s) => format!(
                "No agent verdict was read: {} (diagnosing session {s}).",
                self.reason
            ),
            None => format!("No agent verdict was read: {}.", self.reason),
        }
    }
}

/// Where the one diagnosis of a hold stands. A hold has one for its life: a session already
/// started or answered is never started again.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Diagnosis {
    /// A session was started by this call.
    Started(String),
    /// A session is live and its deadline has not passed.
    Pending,
    Answered(Answer),
    Missing(NoVerdict),
}

/// A session started for a hold, as the report says it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Started {
    pub key: String,
    pub bead: String,
    pub session: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Action {
    /// The breaker's question to the Concierge and the ask hold; `no_verdict` says why no agent's verdict replaced it.
    TripBreaker {
        exits: Vec<Exit>,
        window_secs: u64,
        no_verdict: Option<NoVerdict>,
    },
    LiftWait {
        until: u64,
    },
    RaiseAsk,
    ResurfaceAsk {
        delivered_at: Option<u64>,
        mailbox: String,
    },
    /// The poison note to the Concierge; `no_verdict` says why no agent's verdict replaced it.
    DiagnosePoison {
        no_verdict: Option<NoVerdict>,
    },
    RemindManual,
    /// The act an agent's verdict names.
    Execute {
        subject: Subject,
        answer: Answer,
    },
    /// The fallback is off and no verdict came: nothing is sent, and this is the fault.
    NoVerdictFault {
        subject: Subject,
        no_verdict: NoVerdict,
    },
}

impl Action {
    pub fn name(&self) -> &'static str {
        match self {
            Action::TripBreaker { .. } => "trip-breaker",
            Action::Execute { answer, .. } => match answer.kind {
                spira_config::hold_diagnosis::Kind::Split => "execute-split",
                spira_config::hold_diagnosis::Kind::MissingInput => "execute-missing-input",
                spira_config::hold_diagnosis::Kind::Harness => "execute-harness",
                spira_config::hold_diagnosis::Kind::Rewrite => "execute-rewrite",
            },
            Action::NoVerdictFault { .. } => "no-verdict-fault",
            Action::LiftWait { .. } => "lift-wait",
            Action::RaiseAsk => "raise-ask",
            Action::ResurfaceAsk { .. } => "resurface-ask",
            Action::DiagnosePoison { .. } => "diagnose-poison",
            Action::RemindManual => "remind-manual",
        }
    }
}

/// `ask` is the newest open ask for this bead; `last_acted` is when the sweep last
/// acted on this hold. Each kind acts at its threshold and not before.
pub fn decide(
    now: u64,
    hold: &Hold,
    ask: Option<&AskMail>,
    last_acted: Option<u64>,
) -> Option<Action> {
    let age = hold.since.map(|s| now.saturating_sub(s));
    match hold.kind {
        Kind::Wait => {
            let until = spira_store::lc_state::snooze_until(hold.detail.as_deref()?)?;
            let until = u64::try_from(until).ok()?;
            (now > until).then_some(Action::LiftWait { until })
        }
        Kind::Ask => match ask {
            None => {
                let recently =
                    last_acted.is_some_and(|t| now.saturating_sub(t) < ASK_RESURFACE_SECS);
                (!recently).then_some(Action::RaiseAsk)
            }
            Some(m) => {
                // An undated ask cannot be aged, so it is said to be undated at once.
                let stale = m
                    .delivered_at
                    .is_none_or(|at| now.saturating_sub(at) >= ASK_RESURFACE_SECS);
                let done = last_acted
                    .is_some_and(|t| m.delivered_at.or(hold.since).is_none_or(|from| t >= from));
                (stale && !done).then(|| Action::ResurfaceAsk {
                    delivered_at: m.delivered_at,
                    mailbox: m.mailbox.clone(),
                })
            }
        },
        Kind::Poison => {
            let done = last_acted.is_some_and(|t| hold.since.is_none_or(|s| t >= s));
            (!done).then_some(Action::DiagnosePoison { no_verdict: None })
        }
        Kind::Operator => {
            let due = match last_acted {
                Some(t) => now.saturating_sub(t) >= MANUAL_REMIND_SECS,
                None => true,
            };
            (age? >= MANUAL_REMIND_SECS && due).then_some(Action::RemindManual)
        }
    }
}

/// The first second after `now` at which [`decide`] would act on a hold it leaves alone until
/// then; `None` when no passage of time alone would make it act.
pub fn next_act_at(
    now: u64,
    hold: &Hold,
    ask: Option<&AskMail>,
    last_acted: Option<u64>,
) -> Option<u64> {
    let at = match hold.kind {
        Kind::Wait | Kind::Poison => return None,
        Kind::Ask => match ask {
            None => last_acted? + ASK_RESURFACE_SECS,
            Some(m) => m.delivered_at? + ASK_RESURFACE_SECS,
        },
        Kind::Operator => {
            let aged = hold.since? + MANUAL_REMIND_SECS;
            last_acted.map_or(aged, |t| aged.max(t + MANUAL_REMIND_SECS))
        }
    };
    (at > now && decide(at, hold, ask, last_acted).is_some()).then_some(at)
}

/// Persisted between passes: when the sweep last ran, when it last acted on each hold, and the
/// time it last knew it would next have to act.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SweepState {
    pub last_pass: u64,
    pub acted: BTreeMap<String, u64>,
    pub next_due: Option<u64>,
}

pub fn load_state(path: &std::path::Path) -> SweepState {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

pub fn save_state(path: &std::path::Path, state: &SweepState) -> std::io::Result<()> {
    std::fs::write(
        path,
        serde_json::to_string_pretty(state).unwrap_or_else(|_| "{}".to_string()),
    )
}

/// What the sweep reads and does. Reads fail closed: an `Err` means "could not tell", and the
/// sweep skips what depends on it rather than reading it as "nothing there".
pub trait Env {
    fn holds(&mut self) -> Result<Vec<Hold>, String>;
    /// The newest open ask per work bead.
    fn asks(&mut self) -> Result<BTreeMap<String, AskMail>, String>;
    /// The bead's no-progress exits since its last sign of progress or answer; empty while an
    /// ask on it is live, so a tripped bead is not tripped again.
    fn exits(&mut self, bead: &str) -> Result<Vec<Exit>, String>;
    fn act(&mut self, hold: &Hold, action: &Action) -> Result<(), String>;
    /// The one diagnosis of this hold: starts a session when the hold has none, otherwise says
    /// where its session stands. Never starts a second one.
    fn diagnosis(&mut self, hold: &Hold, subject: &Subject) -> Diagnosis;
    /// Whether today's message may stand in for a verdict that did not come.
    fn fallback_allowed(&self) -> bool;
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Taken {
    pub key: String,
    pub bead: String,
    pub kind: Kind,
    pub action: Action,
    pub outcome: Outcome,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    Done,
    /// The kill switch held the action back.
    Shadowed,
    Failed(String),
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Report {
    pub visited: usize,
    pub taken: Vec<Taken>,
    /// Keys whose hold needed a step when this pass read it, whether or not the step was taken:
    /// a key acted on last pass and wanted again now is a step that did not take.
    pub wanted: BTreeSet<String>,
    /// Keys of every hold seen this pass.
    pub seen: BTreeSet<String>,
    pub skipped: Vec<String>,
    /// The earliest [`next_act_at`] over the holds this pass could read.
    pub next_due: Option<u64>,
    pub started: Vec<Started>,
    /// Each use of today's message in place of a verdict: the key and why.
    pub fallbacks: Vec<(String, NoVerdict)>,
}

/// Visits every hold once. `shadow` records what would be done and does none of it.
pub fn sweep(
    now: u64,
    env: &mut dyn Env,
    state: &mut SweepState,
    shadow: bool,
    breaker: Option<Breaker>,
) -> Result<Report, String> {
    let holds = env.holds()?;
    let asks = env.asks();
    let mut report = Report {
        visited: holds.len(),
        ..Report::default()
    };
    for hold in &holds {
        let key = hold.key();
        report.seen.insert(key.clone());
        let ask = match (hold.kind, &asks) {
            (Kind::Ask, Err(e)) => {
                report.skipped.push(format!("{key}: asks unreadable: {e}"));
                continue;
            }
            (Kind::Ask, Ok(m)) => m.get(&hold.bead),
            _ => None,
        };
        let tripped = match hold.kind {
            Kind::Wait => match (breaker, env.exits(&hold.bead)) {
                (None, _) => {
                    report.skipped.push(format!(
                        "{key}: no-progress breaker unconfigured, wait not lifted"
                    ));
                    continue;
                }
                (Some(b), Ok(exits)) => {
                    let handled = state.acted.get(&key).copied();
                    match b.tripped_after(&exits, handled) {
                        Some(t) => Some((t, b.window_secs())),
                        None if handled.is_some() && b.tripped(&exits).is_some() => continue,
                        None => None,
                    }
                }
                (Some(_), Err(e)) => {
                    report
                        .skipped
                        .push(format!("{key}: history unreadable: {e}"));
                    continue;
                }
            },
            _ => None,
        };
        let candidate = match tripped {
            Some((exits, window_secs)) => Some(Action::TripBreaker {
                exits,
                window_secs,
                no_verdict: None,
            }),
            None => decide(now, hold, ask, state.acted.get(&key).copied()),
        };
        let Some(candidate) = candidate else { continue };
        if matches!(candidate, Action::LiftWait { .. }) {
            continue;
        }
        report.wanted.insert(key.clone());
        let subject = match &candidate {
            Action::TripBreaker {
                exits, window_secs, ..
            } => Some(Subject::Breaker {
                exits: exits.clone(),
                window_secs: *window_secs,
            }),
            Action::DiagnosePoison { .. } => Some(Subject::Poison),
            _ => None,
        };
        let mut fallback = None;
        let action = match subject {
            Some(subject) if !shadow => match env.diagnosis(hold, &subject) {
                Diagnosis::Started(session) => {
                    report.started.push(Started {
                        key,
                        bead: hold.bead.clone(),
                        session,
                    });
                    continue;
                }
                Diagnosis::Pending => continue,
                Diagnosis::Answered(answer) => Action::Execute { subject, answer },
                Diagnosis::Missing(no_verdict) if env.fallback_allowed() => {
                    fallback = Some(no_verdict.clone());
                    match candidate {
                        Action::TripBreaker {
                            exits, window_secs, ..
                        } => Action::TripBreaker {
                            exits,
                            window_secs,
                            no_verdict: Some(no_verdict),
                        },
                        _ => Action::DiagnosePoison {
                            no_verdict: Some(no_verdict),
                        },
                    }
                }
                Diagnosis::Missing(no_verdict) => {
                    let why = no_verdict.line();
                    report.taken.push(Taken {
                        key,
                        bead: hold.bead.clone(),
                        kind: hold.kind,
                        action: Action::NoVerdictFault {
                            subject,
                            no_verdict,
                        },
                        outcome: Outcome::Failed(why),
                    });
                    continue;
                }
            },
            _ => candidate,
        };
        let outcome = if shadow {
            Outcome::Shadowed
        } else {
            match env.act(hold, &action) {
                Ok(()) => {
                    state.acted.insert(key.clone(), now);
                    if let Some(no_verdict) = fallback {
                        report.fallbacks.push((key.clone(), no_verdict));
                    }
                    Outcome::Done
                }
                Err(e) => Outcome::Failed(e),
            }
        };
        report.taken.push(Taken {
            key,
            bead: hold.bead.clone(),
            kind: hold.kind,
            action,
            outcome,
        });
    }
    state.acted.retain(|k, _| report.seen.contains(k));
    report.next_due = holds
        .iter()
        .filter_map(|hold| {
            let ask = match hold.kind {
                Kind::Ask => asks.as_ref().ok()?.get(&hold.bead),
                _ => None,
            };
            next_act_at(now, hold, ask, state.acted.get(&hold.key()).copied())
        })
        .min();
    state.last_pass = now;
    Ok(report)
}

#[cfg(test)]
mod tests;
