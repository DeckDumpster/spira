//! Two standing duties the engine's rows do not carry: the sweep of held beads and the reminder
//! for a suspension whose date has come. Each runs on what it reads and on the deadline its
//! last look armed, and journals what it remembers only when it changes.

use std::collections::{BTreeMap, BTreeSet};

use reconciler::Observation;
use runtime::event::*;
use serde::{Deserialize, Serialize};

pub(crate) const OBSERVE_DEADLINE_MS: u64 = 280_000;
pub(crate) const EFFECT_DEADLINE_MS: u64 = 30_000;

/// What each look is asked: the instant, the keys the observers read, and what was already sent.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LookIn {
    pub at: u64,
    #[serde(default)]
    pub reminded: BTreeSet<String>,
    #[serde(default)]
    pub values: BTreeMap<String, String>,
}

pub(crate) fn spec<T: Serialize>(
    name: &str,
    key: String,
    input: &T,
    deadline_ms: u64,
) -> EffectSpec {
    EffectSpec::keyed(
        name,
        key,
        serde_json::to_string(input).unwrap_or_default(),
        deadline_ms,
    )
}

pub(crate) fn due_in(ev: &Event, obs: &Observation) -> Option<Command> {
    obs.due_secs
        .filter(|due| *due > obs.now_secs)
        .map(|due| Command::Due {
            at: ev.at + (due - obs.now_secs) * 1000,
        })
}
