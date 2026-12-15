//! The rule the hold sweep acts by: each held bead is moved one step for its kind. The sweep never
//! lifts an `ask`, a `poison` or a `wait`: it routes the first two to someone who can decide, and
//! the `hold-lift` decider lifts an elapsed wait. A tripped breaker and a poison hold are first
//! given to an agent to diagnose; the sweep acts on its verdict, and sends today's message only
//! when none arrives, saying why. A missing timestamp is never old: a hold with no recorded `since`
//! gets no time-based action.

use serde::{Deserialize, Serialize};

pub const ASK_RESURFACE_SECS: u64 = 24 * 3600;
pub const MANUAL_REMIND_SECS: u64 = 72 * 3600;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum Kind {
    Wait,
    Ask,
    Poison,
    Operator,
    #[serde(rename = "issue-match")]
    Match,
}

impl Kind {
    pub const ALL: [Kind; 5] = [
        Kind::Wait,
        Kind::Ask,
        Kind::Poison,
        Kind::Operator,
        Kind::Match,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Kind::Wait => "wait",
            Kind::Ask => "ask",
            Kind::Poison => "poison",
            Kind::Operator => "operator",
            Kind::Match => "issue-match",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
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

/// The question delivered about a bead, when, and the mailbox it went to.
/// `delivered_at` is `None` when the store records no open time.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AskMail {
    pub delivered_at: Option<u64>,
    pub mailbox: String,
}

/// One claim that ended without a Submit and without a fault of the machinery's own.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Exit {
    pub ended_at: u64,
    pub note: String,
}

/// `claims` no-progress exits inside `window_secs` trip the breaker. Neither is defaulted:
/// [`Breaker::new`] refuses a zero.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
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
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Subject {
    Breaker { exits: Vec<Exit>, window_secs: u64 },
    Poison,
}

/// Why no verdict was read, and the session that was to give it when one ran.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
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

/// The four things a diagnosing agent can find; the words are the agent's verbs'.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum VerdictKind {
    Split,
    MissingInput,
    Harness,
    Rewrite,
}

impl VerdictKind {
    pub fn word(self) -> &'static str {
        match self {
            VerdictKind::Split => "split",
            VerdictKind::MissingInput => "missing-input",
            VerdictKind::Harness => "harness",
            VerdictKind::Rewrite => "rewrite",
        }
    }
}

/// An agent's answer; `detail` is the split proposed, the question asked, the defect found, or what
/// the item gets wrong.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Answer {
    pub kind: VerdictKind,
    pub detail: String,
    /// What happens if nobody answers a `missing-input` question; empty for the others.
    pub default: String,
    pub diagnosis: String,
    pub evidence: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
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
    /// A held tip has had time to get its match pass from whatever moved it.
    FileMatch,
    /// The match pass gave no verdict on the held tip by its deadline.
    ReportUnmatched,
    /// The act an agent's verdict names.
    Execute {
        subject: Subject,
        answer: Answer,
    },
}

impl Action {
    pub fn name(&self) -> &'static str {
        match self {
            Action::TripBreaker { .. } => "trip-breaker",
            Action::Execute { answer, .. } => match answer.kind {
                VerdictKind::Split => "execute-split",
                VerdictKind::MissingInput => "execute-missing-input",
                VerdictKind::Harness => "execute-harness",
                VerdictKind::Rewrite => "execute-rewrite",
            },
            Action::LiftWait { .. } => "lift-wait",
            Action::RaiseAsk => "raise-ask",
            Action::ResurfaceAsk { .. } => "resurface-ask",
            Action::DiagnosePoison { .. } => "diagnose-poison",
            Action::RemindManual => "remind-manual",
            Action::FileMatch => "file-match",
            Action::ReportUnmatched => "report-unmatched",
        }
    }
}

const SNOOZE_PREFIX: &str = "snooze-until:";
const CHECKPOINT_PREFIX: &str = "checkpoint-until:";

pub fn is_checkpoint(reason: &str) -> bool {
    reason.starts_with(CHECKPOINT_PREFIX)
}

pub fn snooze_until(reason: &str) -> Option<i64> {
    let rest = reason
        .strip_prefix(SNOOZE_PREFIX)
        .or_else(|| reason.strip_prefix(CHECKPOINT_PREFIX))?;
    rest.split_whitespace().next()?.parse().ok()
}

/// How long the verb that moved a tip has to file its match pass itself.
pub const MATCH_FILE_GRACE_SECS: u64 = 120;

/// What a tip held since `hold.since` is owed next, and from when: its pass filed, then a report
/// that no verdict came. `None` once reported, or when the store records no time for the tip.
pub fn match_due(hold: &Hold, deadline_secs: u64, last_acted: Option<u64>) -> Option<(u64, Action)> {
    let since = hold.since?;
    let report = since.saturating_add(deadline_secs);
    let filing = since.saturating_add(MATCH_FILE_GRACE_SECS);
    match last_acted.filter(|t| *t >= since) {
        Some(t) if t >= report => None,
        None if filing < report => Some((filing, Action::FileMatch)),
        _ => Some((report, Action::ReportUnmatched)),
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
            let until = snooze_until(hold.detail.as_deref()?)?;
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
        // Its deadline is configured: `match_due` judges it.
        Kind::Match => None,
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
        Kind::Wait | Kind::Poison | Kind::Match => return None,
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
