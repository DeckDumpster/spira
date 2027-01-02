//! The forge deliveries a task has heard and not yet acted on: saved with its wake row, so a
//! restart wakes it for them.

use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::event::ForgeKind;

/// One owed delivery as the wake row saves it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct OwedDelivery {
    pub kind: ForgeKind,
    pub repository: String,
    /// When the oldest delivery still owed under this kind and repository was journaled.
    pub journaled: u64,
    /// See `ForgeHeard::before`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub before: Option<(u64, u64)>,
    /// The latest action heard on each issue, by number.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub issues: BTreeMap<u64, String>,
}

type Heard = BTreeMap<(ForgeKind, String), OwedDelivery>;

/// Adds `later` to `held`: the oldest journaling stands, and each issue's newest action.
fn add(held: &mut Heard, later: OwedDelivery) {
    match held.entry((later.kind, later.repository.clone())) {
        Entry::Vacant(e) => {
            e.insert(later);
        }
        Entry::Occupied(mut e) => e.get_mut().issues.extend(later.issues),
    }
}

/// One entry per kind and repository on each side, however many deliveries arrive.
#[derive(Default)]
pub(crate) struct Owed {
    /// Heard, and taken by no run yet.
    waiting: Heard,
    /// Taken by a run that has not finished acting on them.
    carried: Heard,
    /// That run's memory-only requests with no answer yet.
    awaiting: BTreeSet<String>,
}

impl Owed {
    pub fn hear(&mut self, delivery: OwedDelivery) {
        add(&mut self.waiting, delivery);
    }

    /// A run decides and takes what waits.
    pub fn take(&mut self) {
        for delivery in std::mem::take(&mut self.waiting).into_values() {
            add(&mut self.carried, delivery);
        }
    }

    /// The carrying run asked for something only memory holds.
    pub fn asked(&mut self, request: &str) {
        self.awaiting.insert(request.into());
    }

    pub fn answered(&mut self, request: &str) {
        self.awaiting.remove(request);
    }

    /// Clears what was carried once nothing of its run is unanswered; `true` when it did.
    pub fn settle(&mut self) -> bool {
        let done = self.awaiting.is_empty() && !self.carried.is_empty();
        if done {
            self.carried.clear();
        }
        done
    }

    pub fn saved(&self) -> Vec<OwedDelivery> {
        let mut all = self.carried.clone();
        for delivery in self.waiting.values() {
            add(&mut all, delivery.clone());
        }
        all.into_values().collect()
    }
}
