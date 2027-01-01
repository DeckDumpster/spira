//! What of the forge a batch's pass reads, and what the answer makes of the batch.

use serde::{Deserialize, Serialize};

use super::{Check, OpenBatch, PrState, RepoCarry};

/// The batch record's side of [`flip_hold`]: `flip_rerun`, `flip_tests`, `judgement`, and whether
/// the check's failures are tests the flip rerun takes (read off the check answer).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct FlipRecord {
    pub rerun: bool,
    pub owed: bool,
    pub judged: bool,
    pub candidate: bool,
}

/// What the batch's check owes the verdict pass; `check` is `check-status`'s whole answer.
pub fn flip_hold(rec: &FlipRecord, merged: bool, check: &str) -> super::Flip {
    use super::Flip;
    if merged && rec.owed {
        return Flip::VerdictPass;
    }
    let flipping = rec.rerun || rec.candidate;
    match Check::of(check) {
        Check::Green if rec.owed => Flip::VerdictPass,
        Check::Red if flipping && rec.judged => Flip::Judged,
        Check::Red if flipping => Flip::VerdictPass,
        Check::Red if rec.judged => Flip::Judged,
        _ => Flip::No,
    }
}

pub fn pr_state_of(out: &str) -> PrState {
    match out.trim() {
        "OPEN" | "open" => PrState::Open,
        "MERGED" | "merged" => PrState::Merged,
        "CLOSED" | "closed" => PrState::Closed,
        _ => PrState::None,
    }
}

/// What the pass reads of one open batch's pull request.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ForgePlan {
    /// Nothing is read: the batch has no pull request, or the carry already knows how it ended or
    /// that it was settled.
    Known(PrState, Check),
    Read(Reads),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Reads {
    pub pr: String,
    pub branch: String,
    pub batcher_owned: bool,
    /// The check a batch held for its owner answered, read once.
    pub held: Option<Check>,
    /// A flip is owed or asked: an ended pull request's check is read too.
    pub check_when_ended: bool,
}

/// What of the check the pull request's state leaves to read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CheckRead {
    Held(Check),
    Skip,
    Read,
}

impl Reads {
    /// No pull request state changes whether the check is read.
    pub fn check_regardless(&self) -> bool {
        self.check_when_ended && (self.batcher_owned || self.held.is_none())
    }

    pub fn check_for(&self, pr_state: PrState) -> CheckRead {
        let ended = matches!(pr_state, PrState::Merged | PrState::Closed);
        match self.held {
            Some(check) if !ended && !self.batcher_owned => CheckRead::Held(check),
            _ if ended && !self.check_when_ended => CheckRead::Skip,
            _ => CheckRead::Read,
        }
    }
}

/// A batch the task settled or saw end is not read again; an ended PR's check is read only for a
/// flip owed.
pub fn plan_forge(b: &OpenBatch, flip: &FlipRecord, rc: Option<&RepoCarry>) -> ForgePlan {
    let Some(pr) = b.pr else {
        return ForgePlan::Known(PrState::None, Check::None);
    };
    let id = Some(format!("{}:{}", b.id, b.version));
    if let Some(rc) = rc {
        if rc.ended == id {
            return ForgePlan::Known(rc.ended_state, Check::None);
        }
        if rc.settled == id {
            return ForgePlan::Known(PrState::None, Check::None);
        }
    }
    ForgePlan::Read(Reads {
        pr: pr.to_string(),
        branch: b.branch.clone(),
        batcher_owned: b.batcher_owned,
        held: rc
            .and_then(|rc| rc.held_check.as_ref())
            .filter(|(held, _)| Some(held) == id.as_ref())
            .map(|(_, check)| *check),
        check_when_ended: flip.owed || flip.rerun,
    })
}

/// The batch's pull request state and check from what the forge answered; `status` is `None` when
/// the plan left the check unread.
pub fn settle_forge(
    b: &mut OpenBatch,
    flip: &FlipRecord,
    mode: &str,
    reads: &Reads,
    pr_state: PrState,
    status: Option<&str>,
) -> (PrState, Check) {
    if let CheckRead::Held(check) = reads.check_for(pr_state) {
        return (pr_state, check);
    }
    let status = status.unwrap_or_default();
    b.fail = super::red_suites_csv(status);
    if mode == "queue" {
        b.flip = flip_hold(flip, pr_state == PrState::Merged, status);
    }
    (pr_state, Check::of(status))
}
