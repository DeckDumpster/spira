//! Whether a SUBMITTED member changes a path its repository's gate owns: such a member joins a
//! round only once its own gate has passed it at its tip (the cut's rule, for `round open` and
//! `round stage`). A CERTIFIED member is not asked.

use std::cell::OnceCell;
use std::path::Path;

use super::round::Skip;
use super::{Ctx, World};

pub(super) const KIND: &str = "gate-unjudged";

pub(super) struct OwnGate<'a> {
    w: &'a World<'a>,
    c: &'a Ctx,
    path: &'a Path,
    base_sha: &'a str,
    owned: OnceCell<Result<Vec<String>, String>>,
}

impl<'a> OwnGate<'a> {
    pub(super) fn new(w: &'a World<'a>, c: &'a Ctx, path: &'a Path, base_sha: &'a str) -> Self {
        OwnGate {
            w,
            c,
            path,
            base_sha,
            owned: OnceCell::new(),
        }
    }

    fn owned(&self) -> &Result<Vec<String>, String> {
        self.owned.get_or_init(|| {
            gate::def::owned(
                self.w.config.gate_owned(&self.c.r.name),
                self.w
                    .git
                    .read_at(self.path, self.base_sha, gate::def::PATH),
            )
        })
    }

    fn changed(&self, tip: &str) -> Result<Vec<String>, String> {
        let base = self.c.r.landref.as_deref().unwrap_or(self.base_sha);
        let from = self
            .w
            .git
            .merge_base(self.path, base, tip)
            .unwrap_or_else(|| base.to_string());
        Ok(self
            .w
            .git
            .numstat(self.path, &from, tip)?
            .into_iter()
            .map(|(p, ..)| p)
            .collect())
    }

    /// The refusal for `id` at `tip`, a SUBMITTED member; None when it may join.
    pub(super) fn refusal(&self, id: &str, tip: &str) -> Option<Skip> {
        let why = match self.owned() {
            Err(e) => format!("{id}: whether {tip} changes a path its gate owns could not be read: {e} — not admitted; fix that, or wait for its gate to pass it at {tip}"),
            Ok(owned) if owned.is_empty() => return None,
            Ok(owned) => match self.changed(tip) {
                Err(e) => format!("{id}: its changed paths at {tip} could not be read: {e} — not admitted; fix that, or wait for its gate to pass it at {tip}"),
                Ok(changed) => match gate::def::touched(owned, &changed) {
                    hit if hit.is_empty() => return None,
                    hit => format!("{id}: changes {}, which its gate owns, and its gate has not passed {tip} — not admitted until its gate passes it at that tip (the landing pass queues the gate; `gate status {id}` says where it stands)", hit.join(" ")),
                },
            },
        };
        Some(Skip {
            id: id.to_string(),
            kind: KIND,
            image: None,
            executor: None,
            again: false,
            why,
        })
    }
}
