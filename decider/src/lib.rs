//! The contract a scheduler task decides under. A decider is called with the event that woke it,
//! the time the scheduler says it is and the facts it declared, and answers with effects, the
//! state to carry and, if it wants one, when to wake next. The scheduler fetches the facts and
//! runs the effects: a decider holds no store handle, clock, file, network or child process,
//! because this crate and the crates of its deciders depend on nothing that does.

#[cfg(test)]
#[macro_use]
extern crate spira_test_id;

use std::collections::BTreeMap;
use std::str::FromStr;

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

pub use conditions::{Change, Condition, Published};

/// The name a [`Effect::Publish`] runs under, as an [`Asked`] names it.
pub const PUBLISH: &str = "watch.publish";

/// One kind of fact a decider declares it decides from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ask {
    /// Every live lifecycle row: [`Facts::live`].
    LiveLifecycle,
    /// The wiki checkout's dirty paths, read by a source program: [`Facts::wiki`].
    WikiDirty,
}

impl Ask {
    /// The name of the fact a source program publishes for this ask, when one does; the scheduler
    /// fetches every other ask itself, before the turn.
    pub fn published(&self) -> Option<&'static str> {
        match self {
            Ask::LiveLifecycle => None,
            Ask::WikiDirty => Some(WIKI_DIRTY),
        }
    }
}

/// The fact a source program publishes for [`Ask::WikiDirty`].
pub const WIKI_DIRTY: &str = "wiki.dirty";

/// The wiki checkout as a source program read it. `not_repo` says git does not own the directory;
/// `dirty` is (path, mtime in epoch seconds) of every changed path that still exists. An unset
/// wiki is empty.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Wiki {
    pub wiki: String,
    pub not_repo: bool,
    pub dirty: Vec<(String, u64)>,
}

/// One live lifecycle row, as the store holds it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LiveItem {
    pub id: String,
    /// How many times a builder has claimed it.
    pub builder_claims: u32,
    /// How each kept earlier builder session ended, oldest first.
    pub session_ends: Vec<serde_json::Value>,
}

/// What the scheduler fetched for the asks a decider declared; what was not asked for is empty.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Facts {
    pub live: Vec<LiveItem>,
    pub wiki: Option<Wiki>,
}

/// A request a decider's earlier turn made, as the answer to it names it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Asked {
    pub name: String,
    pub input: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    Succeeded(String),
    Failed(String),
    /// It ended with no answer; `lost_at_restart` says the process that asked did not live to
    /// hear it, so whether it ran is unknown.
    TimedOut {
        lost_at_restart: bool,
    },
}

/// What woke the decider.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    /// Its own wake: the time it asked for, or a change it declared it reads.
    Woke,
    /// The end of a request it made.
    Answered { asked: Asked, outcome: Outcome },
}

/// The values the scheduler read for the config keys a decider declared, by key.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Values(BTreeMap<String, String>);

impl Values {
    pub fn of<'a>(pairs: impl IntoIterator<Item = (&'a str, &'a str)>) -> Values {
        Values(
            pairs
                .into_iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
        )
    }

    pub fn get(&self, key: &str) -> Result<&str, String> {
        self.0
            .get(key)
            .map(String::as_str)
            .ok_or_else(|| format!("{key} is not among the keys the decider declared"))
    }

    /// The value of `key` as a number above zero; anything else is refused naming the key.
    pub fn positive<T: FromStr + PartialOrd + Default>(&self, key: &str) -> Result<T, String> {
        let raw = self.get(key)?;
        raw.trim()
            .parse::<T>()
            .ok()
            .filter(|v| *v > T::default())
            .ok_or_else(|| format!("{key} must be a positive integer, got {raw:?}"))
    }
}

/// What a turn is given. `facts` is `Err` with the reason when the scheduler could not fetch what
/// the decider declared.
pub struct Input<'a, S, C> {
    pub event: &'a Event,
    /// Epoch milliseconds, as the scheduler's clock says.
    pub now_ms: u64,
    pub facts: Result<&'a Facts, &'a str>,
    /// What the decider's previous turn asked to carry; the default before the first.
    pub carried: &'a S,
    /// What [`Decider::configure`] made of the declared config keys' values at start.
    pub config: &'a C,
}

/// A request to the outside or a write to the store, which the scheduler runs under `key`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Request {
    pub name: String,
    pub key: String,
    pub input: String,
    pub deadline_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Effect {
    /// Take the broker to this set of held conditions.
    Publish(Change),
    Request(Request),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Decision<S> {
    pub effects: Vec<Effect>,
    /// The state to carry into the next turn.
    pub carry: S,
    /// Epoch milliseconds to wake at next; `None` asks for no wake of its own.
    pub next_wake_ms: Option<u64>,
}

/// A top-level field of a decider's carried state, stored as rows of its own.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Row {
    /// The field as one row.
    Field(&'static str),
    /// An object field, one row for each entry.
    Map(&'static str),
}

/// Where a path a decider watches is rooted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Root {
    /// The wiki checkout.
    Wiki,
    Run,
    Queue,
}

/// What on disk wakes a decider when it changes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Watch {
    /// One file, by its path under the root.
    File(Root, &'static str),
    /// Every directory under the root, outside `.git`.
    Tree(Root),
}

pub trait Decider: Send + Sync {
    type State: Default + PartialEq + Serialize + DeserializeOwned;
    /// The decider's config keys' values, read once at start.
    type Config: Send + Sync;

    /// How the scheduler stores `State`: the top-level fields it keeps as rows of their own. Empty
    /// keeps the whole state as one row.
    const ROWS: &'static [Row] = &[];

    /// What on disk wakes the decider besides what its declaration says wakes it.
    const WATCHES: &'static [Watch] = &[];

    /// The least time between two turns of the decider, from its config; zero for none.
    fn min_gap_ms(_config: &Self::Config) -> u64 {
        0
    }

    /// Reads the values of the keys the declaration names; a value it refuses stops the start.
    fn configure(values: &Values) -> Result<Self::Config, String>;

    /// The facts a turn is given.
    fn declares(&self) -> &[Ask];

    fn decide(&self, input: &Input<'_, Self::State, Self::Config>) -> Decision<Self::State>;
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Idle;

    impl Decider for Idle {
        type State = u32;
        type Config = u64;

        fn configure(values: &Values) -> Result<u64, String> {
            values.positive("STEP_MS")
        }

        fn declares(&self) -> &[Ask] {
            &[]
        }

        fn decide(&self, input: &Input<'_, u32, u64>) -> Decision<u32> {
            Decision {
                effects: vec![],
                carry: input.carried + 1,
                next_wake_ms: Some(input.now_ms + input.config),
            }
        }
    }

    #[test_id(tn8r3dy)]
    #[test]
    fn a_decider_is_called_with_an_event_a_time_and_facts_and_answers_what_it_carries_and_when_it_wakes(
    ) {
        let facts = Facts::default();
        let got = Idle.decide(&Input {
            event: &Event::Woke,
            now_ms: 1_000,
            facts: Ok(&facts),
            carried: &4,
            config: &10,
        });
        assert_eq!((got.carry, got.next_wake_ms), (5, Some(1_010)));
    }

    #[test_id(tt64x7u)]
    #[test]
    fn a_declared_key_reads_as_a_positive_number_and_anything_else_is_refused_by_name() {
        let values = Values::of([("A", " 7 "), ("B", "0"), ("C", "x")]);
        assert_eq!(values.positive::<u64>("A"), Ok(7));
        for key in ["B", "C", "D"] {
            let why = values.positive::<u64>(key).unwrap_err();
            assert!(why.contains(key), "{why}");
        }
        assert_eq!(Idle::configure(&Values::of([("STEP_MS", "5")])), Ok(5));
    }
}
