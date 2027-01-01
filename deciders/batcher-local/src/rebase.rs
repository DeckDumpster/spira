//! A member that does not merge with the base: rebased, and returned when the rebase ends without
//! having fixed it. `rebase-stale` returns one itself on a real conflict or a red gate.

use serde::{Deserialize, Serialize};
use unit_model::Exit;

use super::{
    unit_key, Assembled, Carry, Leg, Machine, Repo, RepoCarry, CADENCE_MS, LAND_RETRY_BASE_MS,
    LEG_MISSING_OBSERVES, LEG_START_GRACE_MS, NAME, REBASE_STALE, WITHDRAW,
};

/// `rebase-stale`'s exit for a held lock or a live holder.
pub const REBASE_BUSY_EXIT: i32 = 4;
/// How long after a busy answer the rebase is asked for again.
pub const REBASE_RETRY_MS: u64 = LAND_RETRY_BASE_MS;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum RebaseStep {
    #[default]
    Running,
    Busy,
    /// It ended, or cannot run: the member goes back if the pool still has it at that tip.
    Over,
    /// The withdrawal is asked and not answered.
    Returning,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rebase {
    /// The leg asked for: the member at its tip (`head`), what git said of it and the unit.
    pub leg: Leg,
    pub step: RebaseStep,
    /// When the unit was asked for, or answered busy.
    pub at_ms: u64,
    pub runs: u32,
    /// Observes in a row that did not list the running unit.
    pub missing: u32,
}

impl Rebase {
    pub fn due_ms(&self, now_ms: u64) -> Option<u64> {
        match self.step {
            RebaseStep::Running if self.missing > 0 => Some(now_ms + CADENCE_MS),
            // Looked at each cadence: nothing else would notice a unit that died unheard.
            RebaseStep::Running => {
                Some((self.at_ms + LEG_START_GRACE_MS).max(now_ms + CADENCE_MS))
            }
            RebaseStep::Busy => Some(self.at_ms + REBASE_RETRY_MS),
            RebaseStep::Over | RebaseStep::Returning => None,
        }
    }
}

impl RepoCarry {
    /// The answer to asking for the unit: one that did not start cannot fix anything. Of one lost
    /// at a restart, the observes read whether it runs.
    pub fn rebase_asked(&mut self, leg: &Leg, ok: bool, body: &str) {
        let Some(r) = self.rebases.get_mut(&leg.bead) else {
            return;
        };
        if !ok && body != task_names::LOST_AT_RESTART && r.leg.unit == leg.unit {
            eprintln!("{NAME} {}: the rebase of {} did not start: {body}", leg.repo, leg.bead);
            r.step = RebaseStep::Over;
        }
    }

    /// The answer to a withdrawal, whichever asked for it.
    pub fn withdrawn(&mut self, leg: &Leg, ok: bool, body: &str) {
        if ok {
            self.rebases.remove(&leg.bead);
            return;
        }
        eprintln!("{NAME} {}: {} not sent back, tried again: {body}", leg.repo, leg.bead);
        // The member is still in the pool and its cut may be held: a later one asks again.
        self.held_keys.retain(|k| *k != leg.round_key);
        if let Some(r) = self.rebases.get_mut(&leg.bead) {
            r.step = RebaseStep::Over;
        }
    }
}

/// The carry after the rebase unit `key` ended with `exit`; `None` when it is no running rebase's.
pub(super) fn ran(carry: &Carry, key: &str, exit: Exit, now_ms: u64) -> Option<Carry> {
    let (repo, bead) = carry.repos.iter().find_map(|(repo, rc)| {
        let (bead, _) = rc
            .rebases
            .iter()
            .find(|(_, r)| r.step == RebaseStep::Running && r.leg.unit == key)?;
        Some((repo.clone(), bead.clone()))
    })?;
    let mut next = carry.clone();
    let rc = next.repos.get_mut(&repo)?;
    match exit {
        // A real conflict or a red gate: rebase-stale has returned it.
        Exit::Code(1 | 2) => {
            rc.rebases.remove(&bead);
        }
        other => {
            let r = rc.rebases.get_mut(&bead)?;
            r.at_ms = now_ms;
            r.step = match other {
                Exit::Code(REBASE_BUSY_EXIT) => RebaseStep::Busy,
                _ => RebaseStep::Over,
            };
        }
    }
    Some(next)
}

impl Machine<'_> {
    /// `bead` did not merge with the base: rebased, unless its rebase at this tip is in hand.
    pub fn rebase_member(&mut self, bead: &str, a: &Assembled, leg: &Leg) {
        let Some((_, tip)) = leg.members.iter().find(|(m, _)| m == bead) else {
            return;
        };
        if self.rc.rebases.get(bead).is_some_and(|r| r.leg.head == *tip) {
            return;
        }
        let mut conflict = a.details.get(bead).cloned().unwrap_or_default();
        conflict.tip.clone_from(tip);
        self.start_rebase(Rebase {
            leg: Leg {
                bead: bead.to_string(),
                head: tip.clone(),
                base: a.base.clone(),
                round_key: leg.round_key.clone(),
                conflict,
                ..Leg::on(self.repo)
            },
            ..Rebase::default()
        });
    }

    fn start_rebase(&mut self, mut rebase: Rebase) {
        rebase.runs += 1;
        rebase.step = RebaseStep::Running;
        rebase.at_ms = self.now_ms;
        rebase.missing = 0;
        let what = format!("{}:{}:{}", rebase.leg.bead, rebase.leg.head, rebase.leg.base);
        let unit = unit_key(self.repo, &what, "rebase", rebase.runs);
        rebase.leg.key.clone_from(&unit);
        rebase.leg.unit = unit;
        self.acts.push(rebase.leg.act(REBASE_STALE));
        self.rc.rebases.insert(rebase.leg.bead.clone(), rebase);
    }

    /// Each observe: a unit that died unheard is over, a busy one is tried again, and a member
    /// whose rebase is over and is still in the pool at that tip goes back.
    pub fn tend_rebases(&mut self, repo: &Repo) {
        for (bead, mut r) in std::mem::take(&mut self.rc.rebases) {
            if r.step == RebaseStep::Running {
                let unlisted = repo.live_legs.as_ref().is_some_and(|live| {
                    self.now_ms.saturating_sub(r.at_ms) >= LEG_START_GRACE_MS
                        && !live.contains(&r.leg.unit)
                });
                r.missing = if unlisted { r.missing + 1 } else { 0 };
                if r.missing >= LEG_MISSING_OBSERVES {
                    r.step = RebaseStep::Over;
                }
            }
            let member = repo
                .pool
                .iter()
                .find(|m| m.id == bead && m.tip == r.leg.head);
            match (r.step, member) {
                (RebaseStep::Busy | RebaseStep::Over, None) => {
                    // Back at this tip later, it is cut and judged afresh.
                    self.rc.held_keys.retain(|k| *k != r.leg.round_key);
                    continue;
                }
                (RebaseStep::Busy, Some(_))
                    if !repo.stopped
                        && self.now_ms.saturating_sub(r.at_ms) >= REBASE_RETRY_MS =>
                {
                    self.start_rebase(r);
                    continue;
                }
                (RebaseStep::Over, Some(m)) if !repo.stopped => {
                    r.step = RebaseStep::Returning;
                    let leg = Leg {
                        key: format!("{bead}:{}", m.version),
                        why: "does not merge with the base, which a rebase onto it did not fix"
                            .into(),
                        versions: [(bead.clone(), m.version)].into(),
                        ..r.leg.clone()
                    };
                    self.acts.push(leg.act(WITHDRAW));
                }
                _ => {}
            }
            self.rc.rebases.insert(bead, r);
        }
    }
}
