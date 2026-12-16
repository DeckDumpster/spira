//! The forge deliveries a task has heard and not yet acted on: saved with its wake row, so a
//! restart wakes it for them.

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
}

type Heard = BTreeMap<(ForgeKind, String), OwedDelivery>;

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
        let key = (delivery.kind, delivery.repository.clone());
        self.waiting.entry(key).or_insert(delivery);
    }

    /// A run begins and takes what waits; `false` when nothing did.
    pub fn take(&mut self) -> bool {
        let took = !self.waiting.is_empty();
        for (key, delivery) in std::mem::take(&mut self.waiting) {
            self.carried.entry(key).or_insert(delivery);
        }
        took
    }

    /// The carrying run asked for something only memory holds.
    pub fn asked(&mut self, request: &str) {
        self.awaiting.insert(request.into());
    }

    /// `true` when `request` was one of the carrying run's.
    pub fn answered(&mut self, request: &str) -> bool {
        self.awaiting.remove(request)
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
        let mut all = self.waiting.clone();
        all.extend(self.carried.clone());
        all.into_values().collect()
    }
}
