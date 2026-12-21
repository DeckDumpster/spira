//! A member of a round abandoned unjudged is tried again alone: who owes, when the mark lifts,
//! and which side the next cut takes.

use std::collections::BTreeSet;

use batcher_pure::{core, cut, pace};
use serde::{Deserialize, Serialize};

use super::{select_split, Machine, Repo};

/// A member that owes a solo trial at `tip`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Owing {
    pub id: String,
    pub tip: String,
    /// The last round holding it that ended unjudged.
    pub round: String,
    /// When it was first marked at this tip.
    #[serde(default)]
    pub since_ms: u64,
}

/// What a cut takes, if anything, and what it leaves out.
pub struct Choice {
    pub picked: Option<(Vec<core::Member>, String)>,
    pub left: Vec<cut::LeftOut>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Side {
    Free,
    Solo,
}

/// `repo` without the owing members and what stacks on them, naming each of the latter.
fn free_of(repo: &Repo, owing: &[Owing]) -> (Repo, Vec<cut::LeftOut>) {
    let barred: BTreeSet<String> = owing.iter().map(|o| o.id.clone()).collect();
    let rest: Vec<core::Member> = repo
        .pool
        .iter()
        .filter(|m| !barred.contains(&m.id))
        .map(|m| m.core(&repo.blockers))
        .collect();
    let (kept, stacked) = cut::drop_stacked_on_barred(rest, barred);
    let pool = repo
        .pool
        .iter()
        .filter(|m| kept.iter().any(|k| k.id == m.id))
        .cloned()
        .collect();
    (
        Repo {
            pool,
            ..repo.clone()
        },
        stacked,
    )
}

/// The owing members that could be cut alone, in the order they are owed a turn.
fn solo_candidates(repo: &Repo, owing: &[Owing]) -> Vec<core::Member> {
    owing
        .iter()
        .filter_map(|o| repo.pool.iter().find(|m| m.id == o.id))
        .filter(|m| m.sifted_tip.as_ref() == Some(&m.tip))
        .map(|m| m.core(&repo.blockers))
        .filter(|m| {
            m.blocked_by.is_empty()
                && !m
                    .stack
                    .keys()
                    .any(|p| repo.blockers.contains(p) || repo.pool.iter().any(|x| &x.id == p))
        })
        .collect()
}

impl Machine<'_> {
    /// Owes a solo trial for every member of the round now ending unjudged, and says so.
    pub fn owe_solo(&mut self) -> String {
        let batch = self.rc.batch.clone().unwrap_or_default();
        let mut said = Vec::new();
        let solo_trial = self
            .rc
            .members
            .iter()
            .all(|(id, _)| self.rc.owing.iter().any(|o| &o.id == id));
        for (id, tip) in &self.rc.members {
            let owed = Owing {
                id: id.clone(),
                tip: tip.clone(),
                round: batch.clone(),
                since_ms: self.now_ms,
            };
            match self.rc.owing.iter_mut().find(|o| &o.id == id) {
                Some(o) => {
                    *o = Owing {
                        since_ms: o.since_ms,
                        ..owed
                    }
                }
                None => self.rc.owing.push(owed),
            }
            said.push(format!("{id} at {tip}"));
        }
        // After a solo trial the turn stays where its cut left it: the others are not passed over.
        if !solo_trial {
            self.rc.owing_turn = true;
        }
        format!(
            "each now owes a solo trial: {} — left out of any round with other members until a green round at this tip, or a new commit",
            said.join(", ")
        )
    }

    /// A round that went green holds no member to a solo trial any longer.
    pub fn lift_green(&mut self) {
        let members = &self.rc.members;
        self.rc
            .owing
            .retain(|o| !members.iter().any(|(id, tip)| id == &o.id && tip == &o.tip));
    }

    /// Lifts the mark of a member whose branch tip moved or whose branch is gone. An absence from
    /// the pool alone says neither.
    pub fn lift_moved(&mut self, repo: &Repo) {
        for o in self.rc.owing.iter_mut().filter(|o| o.since_ms == 0) {
            o.since_ms = self.now_ms;
        }
        self.rc.owing.retain(|o| {
            let pooled = repo.pool.iter().find(|m| m.id == o.id);
            let moved = pooled.is_some_and(|m| m.tip != o.tip);
            let branch = repo.marked_tips.get(&o.id);
            !moved && branch.is_none_or(|tip| tip.as_ref() == Some(&o.tip))
        });
    }

    /// Whether the cut of `key` on `base` is held or ended unjudged with no override.
    fn cannot_be_made(&self, base: &str, key: &str, recuts: &[pace::Recut]) -> bool {
        let id = super::identity(base, key);
        self.rc.held_keys.iter().any(|k| k == key)
            || self
                .rc
                .unjudged
                .iter()
                .find(|u| u.identity() == id || u.selections.contains(&id))
                .is_some_and(|u| u.allowed(recuts).is_none())
    }

    /// The free members' cut or one owing member alone, whichever side's turn it is and can be made.
    pub fn choose_cut(
        &mut self,
        max_members: usize,
        repo: &Repo,
        base: &str,
        refused: Vec<String>,
    ) -> Choice {
        let owing = self.rc.owing.clone();
        let (free, stacked) = free_of(repo, &owing);
        let (selection, mut left) = select_split(&free, max_members);
        left.extend(stacked);
        let solos = solo_candidates(repo, &owing);

        let mut sides = [Side::Free, Side::Solo];
        let base_fix = selection
            .as_ref()
            .is_ok_and(|(pool, _)| pool.iter().any(|m| m.base_fix));
        if self.rc.owing_turn && !base_fix {
            sides.reverse();
        }
        let candidates = sides.into_iter().flat_map(|side| match side {
            Side::Free => selection
                .iter()
                .map(|(pool, key)| (side, pool.clone(), key.clone()))
                .collect::<Vec<_>>(),
            Side::Solo => solos
                .iter()
                .map(|m| {
                    let key = core::round_key(&[(m.id.clone(), m.tip.clone())]);
                    (side, vec![m.clone()], key)
                })
                .collect(),
        });
        let mut held = None;
        let mut unjudged = false;
        let mut picked = None;
        for (side, pool, key) in candidates {
            if self.rc.held_keys.contains(&key) {
                held.get_or_insert(key);
            } else if self.refuses_unjudged(base, &key, None, &repo.recuts) {
                unjudged = true;
            } else {
                picked = Some((side, pool, key));
                break;
            }
        }

        match &picked {
            Some((side, pool, _)) => {
                self.rc.unjudged_refused = None;
                self.rc.skip_why = self
                    .rc
                    .assemble_failed
                    .as_ref()
                    .map(|(err, n)| super::assemble_failed_why(err, *n));
                if !owing.is_empty() {
                    self.rc.owing_turn = *side == Side::Free;
                }
                // To the back, so one whose cut never opens a round does not starve the rest.
                if *side == Side::Solo {
                    if let Some(i) = self.rc.owing.iter().position(|o| o.id == pool[0].id) {
                        let tried = self.rc.owing.remove(i);
                        self.rc.owing.push(tried);
                    }
                }
                let free_could_be_made = selection
                    .as_ref()
                    .is_ok_and(|(_, key)| !self.cannot_be_made(base, key, &repo.recuts));
                if *side == Side::Solo && free_could_be_made {
                    let alone = pool[0].id.clone();
                    let waiting = selection.iter().flat_map(|(free, _)| free);
                    let waiting: Vec<cut::LeftOut> = waiting
                        .map(|m| cut::LeftOut {
                            id: m.id.clone(),
                            tip: m.tip.clone(),
                            cause: cut::Cause::SoloRound {
                                member: alone.clone(),
                            },
                        })
                        .collect();
                    for l in &mut left {
                        if matches!(
                            l.cause,
                            cut::Cause::RoundFull { .. } | cut::Cause::OutsideFeature { .. }
                        ) {
                            l.cause = cut::Cause::SoloRound {
                                member: alone.clone(),
                            };
                        }
                    }
                    left.extend(waiting);
                }
            }
            None => {
                if let Some(key) = held {
                    self.rc.skip_why = Some(super::held_key_why(&key));
                } else if !unjudged {
                    let mut why = refused;
                    why.extend(selection.err().unwrap_or_default());
                    why.extend(owing.iter().filter(|o| repo.pool.iter().any(|m| m.id == o.id)).map(
                        |o| format!("{}: owes a solo trial and cannot be cut alone", o.id),
                    ));
                    self.rc.skip_why = (!why.is_empty()).then(|| {
                        format!(
                            "{} member(s) wait, none admissible: {}",
                            why.len(),
                            why.join("; ")
                        )
                    });
                }
            }
        }

        let cut_ids: Vec<&String> = picked
            .iter()
            .flat_map(|(_, pool, _)| pool.iter().map(|m| &m.id))
            .collect();
        for o in &owing {
            let Some(m) = repo.pool.iter().find(|m| m.id == o.id) else {
                continue;
            };
            if !cut_ids.contains(&&o.id) {
                left.retain(|l| l.id != o.id);
                left.push(cut::LeftOut {
                    id: m.id.clone(),
                    tip: m.tip.clone(),
                    cause: cut::Cause::UnjudgedSolo {
                        round: o.round.clone(),
                    },
                });
            }
        }
        Choice {
            picked: picked.map(|(_, pool, key)| (pool, key)),
            left,
        }
    }
}
