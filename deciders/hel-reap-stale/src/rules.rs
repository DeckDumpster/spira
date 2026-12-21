//! The worktree reaper's rules, which the `hel` binary's own reaper reads too: a worktree under
//! `$SPIRA_RUN/worktree` is removed when its item is finished, or, when no item names it, when
//! nothing has touched it for the idle window. A worktree with a holder is never a candidate.

use std::time::Duration;

pub const DEFAULT_IDLE_SECS: u64 = 48 * 3600;
/// The most a tree no bead names waits: it has no finished state to wait for.
pub const UNBEADED_IDLE_SECS: u64 = 4 * 3600;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    BeadFinished(String),
    Idle(u64),
    Keep,
}

/// `idle` is the worktree's age since its last activity. An open item's tree has no idle limit.
pub fn decide(bead_state: Option<&str>, idle: Duration, idle_secs: u64) -> Verdict {
    match bead_state {
        Some(s @ ("closed" | "LANDED" | "SUPERSEDED" | "DROPPED" | "DONE")) => {
            Verdict::BeadFinished(s.to_string())
        }
        None if idle.as_secs() >= idle_secs => Verdict::Idle(idle.as_secs()),
        _ => Verdict::Keep,
    }
}

/// A scanned tree's verdict: a holder keeps it; otherwise [`decide`].
pub fn verdict(state: Option<&str>, idle_secs: u64, live: bool, window_secs: u64) -> Verdict {
    if live {
        return Verdict::Keep;
    }
    decide(
        state,
        Duration::from_secs(idle_secs),
        window_secs.min(UNBEADED_IDLE_SECS),
    )
}

/// Why a verdict removes a tree, or None for Keep.
pub fn reason(v: &Verdict) -> Option<String> {
    match v {
        Verdict::BeadFinished(s) => Some(format!("bead is {s}")),
        Verdict::Idle(s) => Some(format!("no activity for {}h", s / 3600)),
        Verdict::Keep => None,
    }
}
