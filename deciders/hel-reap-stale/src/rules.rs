//! The worktree reaper's rules, which the `hel` binary's own reaper reads too: a worktree under
//! `$SPIRA_RUN/worktree` is removed when its bead is finished, its branch is already in the land
//! ref, or nothing has touched it for the idle window, and a worktree with a holder is never a candidate.

use std::time::Duration;

pub const DEFAULT_IDLE_SECS: u64 = 48 * 3600;
/// A tree no bead names has no finished state to wait for, so idleness is its only rule.
pub const UNBEADED_IDLE_SECS: u64 = 4 * 3600;
/// A branch with no commits is an ancestor of the land ref the moment it is cut, so the
/// merged rule alone would reap a worktree its dwarf has just been given.
pub const MERGED_GRACE_SECS: u64 = 3600;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    BeadFinished(String),
    BranchMerged(String),
    Idle(u64),
    Keep,
}

/// The rules in order. `idle` is the worktree's age since its last activity.
pub fn decide(
    bead_state: Option<&str>,
    merged_into: Option<&str>,
    idle: Duration,
    idle_secs: u64,
) -> Verdict {
    if let Some(s) = bead_state {
        if matches!(s, "closed" | "LANDED" | "DROPPED") {
            return Verdict::BeadFinished(s.to_string());
        }
    }
    if let Some(r) = merged_into {
        if idle.as_secs() >= MERGED_GRACE_SECS {
            return Verdict::BranchMerged(r.to_string());
        }
    }
    if idle.as_secs() >= idle_secs {
        return Verdict::Idle(idle.as_secs());
    }
    Verdict::Keep
}

/// A scanned tree's verdict: a holder keeps it; a tree with no bead has the shorter
/// window; otherwise [`decide`].
pub fn verdict(
    state: Option<&str>,
    merged_into: Option<&str>,
    idle_secs: u64,
    live: bool,
    window_secs: u64,
) -> Verdict {
    if live {
        return Verdict::Keep;
    }
    let window = if state.is_none() {
        window_secs.min(UNBEADED_IDLE_SECS)
    } else {
        window_secs
    };
    decide(state, merged_into, Duration::from_secs(idle_secs), window)
}

/// Why a verdict removes a tree, or None for Keep.
pub fn reason(v: &Verdict) -> Option<String> {
    match v {
        Verdict::BeadFinished(s) => Some(format!("bead is {s}")),
        Verdict::BranchMerged(r) => Some(format!("branch is merged into {r}")),
        Verdict::Idle(s) => Some(format!("no activity for {}h", s / 3600)),
        Verdict::Keep => None,
    }
}
