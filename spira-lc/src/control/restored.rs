//! The record a restore leaves in the store. While it names a repository, nothing of that
//! repository is claimed or put in a round: `admin-restore check --apply` looks its items up.

use lifecycle::bead::BeadState;
use serde::{Deserialize, Serialize};
use state_store::{Backend, Object, Request, Result, Txn};

use super::records::{decode, encode};
use super::store::Store;
use crate::control::keys;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Unexamined {
    /// Repository names as the records hold them; empty for a record that names none.
    #[serde(default)]
    pub pending: Vec<String>,
    /// Lines of the list not yet sent.
    #[serde(default)]
    pub owed: Vec<String>,
}

/// A record naming no repository is the home repository's.
fn named(repo: &str) -> String {
    if repo.is_empty() {
        crate::repo_config::home_repo().unwrap_or_default()
    } else {
        repo.to_string()
    }
}

impl Unexamined {
    pub fn blocks(&self, repo: &str) -> bool {
        let repo = named(repo);
        self.pending.iter().any(|p| named(p) == repo)
    }
}

pub fn refusal(repo: &str) -> String {
    format!(
        "refused: the store was restored and the items of {:?} have not been looked up: run `spira-lc admin-restore check --apply`",
        named(repo)
    )
}

impl<B: Backend> Store<B> {
    pub fn unexamined(&self) -> Result<Unexamined> {
        match self.contract().get(keys::UNEXAMINED)? {
            Some(i) => decode(keys::UNEXAMINED, &i.value),
            None => Ok(Unexamined::default()),
        }
    }

    pub fn set_unexamined(&self, u: &Unexamined, req: &Request) -> Result<()> {
        let t = if u.pending.is_empty() && u.owed.is_empty() {
            if self.contract().get(keys::UNEXAMINED)?.is_none() {
                return Ok(());
            }
            Txn::new().delete(keys::UNEXAMINED)
        } else {
            Txn::new().put(keys::UNEXAMINED, Object::new(encode(u)?))
        };
        self.contract().txn(&t, req)?;
        Ok(())
    }

    /// Marks every repository with a live item as not yet looked up.
    pub fn mark_restored(&self, req: &Request) -> Result<()> {
        let live: Vec<BeadState> = [
            BeadState::Open,
            BeadState::Ready,
            BeadState::Working,
            BeadState::Submitted,
            BeadState::Certified,
            BeadState::InDelivery,
            BeadState::Rework,
        ]
        .into();
        let head = self.contract().head()?;
        let records = self.records_page(head, Some(&live), None, None, None, |_| true)?;
        let pending: std::collections::BTreeSet<String> = records
            .into_iter()
            .map(|r| r.value.repo.unwrap_or_default())
            .collect();
        let u = Unexamined {
            pending: pending.into_iter().collect(),
            owed: self.unexamined()?.owed,
        };
        self.set_unexamined(&u, req)
    }
}
