//! Cuts that take named members and no others: a person's recut of a round, and the members of a
//! round that passed, which are landed alone before anything new is batched with them.

use batcher_pure::{core, cut, pace};

use super::{select_split, Choice, Machine, Repo};

/// What the named members decide about this cut.
pub enum Named {
    Decided(Choice),
    /// Nothing named: the usual cut, of this pool.
    Open(Box<Repo>),
}

/// The entry of [`super::RepoCarry::recut_done`] an override leaves.
pub fn recut_key(r: &pace::Recut) -> String {
    format!("{}@{}", r.batch, r.at)
}

fn only(repo: &Repo, keep: impl Fn(&str, &str) -> bool) -> Repo {
    Repo {
        pool: repo
            .pool
            .iter()
            .filter(|m| keep(&m.id, &m.tip))
            .cloned()
            .collect(),
        ..repo.clone()
    }
}

fn nothing() -> Named {
    Named::Decided(Choice {
        picked: None,
        left: Vec::new(),
    })
}

/// `pool` cut, and every other member of `repo`'s told it waits for that round.
fn alone_in(repo: &Repo, pool: Vec<core::Member>, key: String) -> Named {
    let first = pool.first().map(|m| m.id.clone()).unwrap_or_default();
    let left = repo
        .pool
        .iter()
        .filter(|m| !pool.iter().any(|p| p.id == m.id))
        .map(|m| cut::LeftOut {
            id: m.id.clone(),
            tip: m.tip.clone(),
            cause: cut::Cause::SoloRound {
                member: first.clone(),
            },
        })
        .collect();
    Named::Decided(Choice {
        picked: Some((pool, key)),
        left,
    })
}

impl Machine<'_> {
    /// Keeps the members of the round that just passed, at the tips it passed them.
    pub fn prove(&mut self) {
        self.unprove();
        self.rc.proven.extend(self.rc.members.iter().cloned());
    }

    /// The members of this round are proven no longer.
    pub fn unprove(&mut self) {
        let members = &self.rc.members;
        self.rc
            .proven
            .retain(|(id, _)| !members.iter().any(|(m, _)| m == id));
    }

    pub fn spend_recut(&mut self, r: &pace::Recut) {
        self.rc.recut_done.push(recut_key(r));
        let excess = self
            .rc
            .recut_done
            .len()
            .saturating_sub(super::RELEASE_REFUSED_KEPT);
        self.rc.recut_done.drain(..excess);
    }

    pub fn named_cut(&mut self, max_members: usize, repo: &Repo, base: &str) -> Named {
        let recut = repo
            .recuts
            .iter()
            .rfind(|r| !r.members.is_empty() && !self.rc.recut_done.contains(&recut_key(r)))
            .cloned();
        match recut {
            Some(r) => self.recut_cut(r, max_members, repo),
            None => self.proven_cut(max_members, repo, base),
        }
    }

    fn recut_cut(&mut self, r: pace::Recut, max_members: usize, repo: &Repo) -> Named {
        let have: Vec<(String, String)> = repo
            .pool
            .iter()
            .map(|m| (m.id.clone(), m.tip.clone()))
            .collect();
        let mut why = cut::absent(&r.members, &have, &repo.left_out);
        if why.is_empty() {
            let named = only(repo, |id, _| r.members.iter().any(|(m, _)| m == id));
            match select_split(&named, max_members).0 {
                Ok((pool, key))
                    if pool.len() == r.members.len() && !self.rc.held_keys.contains(&key) =>
                {
                    self.rc.recut = Some(r);
                    self.rc.skip_why = None;
                    return alone_in(repo, pool, key);
                }
                Ok((pool, _)) => {
                    why.extend(
                        r.members
                            .iter()
                            .filter(|(id, _)| !pool.iter().any(|m| &m.id == id))
                            .map(|(id, _)| format!("{id}: cannot join a round with the others")),
                    );
                    if why.is_empty() {
                        why.push("the round they make is held".into());
                    }
                }
                Err(refused) => why.extend(refused),
            }
        }
        self.refuse_recut(&r, &why.join("; "));
        nothing()
    }

    /// Says why `r` cuts nothing, and spends it.
    pub fn refuse_recut(&mut self, r: &pace::Recut, why: &str) {
        let said = format!("recut of {} cuts nothing: {why}", r.batch);
        eprintln!("{} {}: {said}", super::NAME, self.repo);
        self.rc.skip_why = Some(said);
        self.spend_recut(r);
    }

    /// The recut naming members that the cut now being made is taking.
    pub fn recut_in_hand(&self) -> Option<pace::Recut> {
        self.rc.recut.clone().filter(|r| !r.members.is_empty())
    }

    /// A base fix goes first: nothing lands on a red base, proven or not.
    fn proven_cut(&mut self, max_members: usize, repo: &Repo, base: &str) -> Named {
        let proven = self.rc.proven.clone();
        let is_proven = |id: &str, tip: &str| proven.iter().any(|(m, t)| m == id && t == tip);
        let alone = only(repo, is_proven);
        if alone.pool.is_empty() || repo.pool.iter().any(|m| m.base_fix) {
            return Named::Open(Box::new(repo.clone()));
        }
        let (selection, left) = select_split(&alone, max_members);
        match selection {
            Ok((pool, key)) => {
                if self.rc.held_keys.contains(&key)
                    || self.refuses_unjudged(base, &key, None, &repo.recuts)
                {
                    // Held or unjudged together: the usual rules, solo trials too, take over.
                    self.rc
                        .proven
                        .retain(|(id, _)| !pool.iter().any(|m| &m.id == id));
                    return Named::Open(Box::new(repo.clone()));
                }
                self.rc.skip_why = None;
                alone_in(repo, pool, key)
            }
            Err(why) if left.iter().all(|l| l.cause == cut::Cause::NoSift) => {
                self.rc.skip_why = Some(format!(
                    "proven members are cut alone, once sifted: {}",
                    why.join("; ")
                ));
                nothing()
            }
            _ => Named::Open(Box::new(only(repo, |id, tip| !is_proven(id, tip)))),
        }
    }
}
