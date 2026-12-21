//! STRAND CHECK: work that exists and is not moving. `source-strand` classifies every partition into
//! strand rows; this decides, row by row, whether to run the mechanical fix, and carries each
//! episode's marks.

use std::collections::BTreeMap;

use decider::{Ask, Decider, Decision, Effect, Event, Input, Outcome, Request, Values, Watch};
use serde::{Deserialize, Serialize};

pub const NAME: &str = "strand-check";
pub const PROGRAM: &str = "source-strand";
/// The fact `source-strand` publishes: the live classification.
pub const CLASSIFIED: &str = "classified";
/// Clears the retained alarm an earlier release raised for an unrostered episode.
pub const ALARM: &str = "strand.alarm";
/// Records the standing episodes where `strand condition` and `strand report` read them.
pub const RECORD: &str = "strand.record";
/// The partition of READY beads no rostered persona can claim.
pub const UNROSTERED: &str = "unrostered";
/// The only kind with a mechanical fix: the store's cached blocked flag, recomputed.
pub const STALE_BLOCKED: &str = "stale-blocked";
/// The least time between two reads: the sentinel pass's cadence, which strand ran in.
pub const EVERY_MS: u64 = 120_000;
const ACT_DEADLINE_MS: u64 = 30_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Disposition {
    Act,
    Escalate,
    Info,
}

/// One classified row: a kind, the bead or `-` it is about, and the partition it was found in.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Strand {
    pub part: String,
    pub kind: String,
    pub id: String,
    pub disp: Disposition,
    pub detail: String,
    pub action: String,
}

impl Strand {
    pub fn key(&self) -> String {
        key(&self.part, &self.kind, &self.id)
    }
}

/// What `source-strand` publishes as [`CLASSIFIED`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Classified {
    pub strands: Vec<Strand>,
    /// Whether unrostered beads were looked for: where not, an absent row ends no such episode.
    pub unrostered_judged: bool,
    /// When the first snooze or deferral among the beads read ends, epoch seconds.
    #[serde(default)]
    pub snooze_end_s: Option<i64>,
}

/// One episode: a row standing continuously since `first`, and when it was acted on and escalated
/// (zero for never), epoch seconds.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Episode {
    pub first: i64,
    #[serde(default)]
    pub acted: i64,
    #[serde(default)]
    pub escalated: i64,
}

pub type Episodes = BTreeMap<String, Episode>;

pub fn key(part: &str, kind: &str, id: &str) -> String {
    format!("{part}:{kind}:{id}")
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct State {
    pub episodes: Episodes,
    /// The retained alarms an earlier release raised, each cleared once and then forgotten.
    #[serde(default)]
    pub alarms: BTreeMap<String, String>,
}

/// [`ALARM`]'s input.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Clear {
    pub key: String,
}

fn request(name: &str, what: &str, input: &impl Serialize, now_ms: u64) -> Effect {
    Effect::Request(Request {
        name: name.into(),
        key: format!("{name}:{what}:{now_ms}"),
        input: serde_json::to_string(input).unwrap_or_default(),
        deadline_ms: ACT_DEADLINE_MS,
    })
}

/// The episodes of the rows that stand, aged from what was carried; a pass that did not look for
/// unrostered beads keeps those episodes as they were.
fn age(c: &Classified, was: &Episodes, now_s: i64) -> Episodes {
    let mut episodes: Episodes = c
        .strands
        .iter()
        .map(|r| {
            let e = was.get(&r.key()).copied().unwrap_or(Episode {
                first: now_s,
                ..Episode::default()
            });
            (r.key(), e)
        })
        .collect();
    if !c.unrostered_judged {
        for (k, e) in was.iter().filter(|(k, _)| is_unrostered(k)) {
            episodes.entry(k.clone()).or_insert(*e);
        }
    }
    episodes
}

fn is_unrostered(key: &str) -> bool {
    key.strip_prefix(UNROSTERED)
        .is_some_and(|rest| rest.starts_with(':'))
}

/// One read of the classification: the episodes aged and pruned to what stands, the fix once an
/// episode, and when to read again.
pub fn pass(c: &Classified, was: &State, now_ms: u64) -> Decision<State> {
    let now_s = (now_ms / 1000) as i64;
    let mut next = State {
        episodes: age(c, &was.episodes, now_s),
        alarms: was.alarms.clone(),
    };
    let mut effects: Vec<Effect> = was
        .alarms
        .keys()
        .map(|key| request(ALARM, key, &Clear { key: key.clone() }, now_ms))
        .collect();
    for r in c.strands.iter().filter(|r| r.disp == Disposition::Act) {
        let k = r.key();
        let Some(e) = next.episodes.get_mut(&k).filter(|e| e.acted == 0) else {
            continue;
        };
        e.acted = now_s;
        if r.kind == STALE_BLOCKED {
            effects.push(Effect::Request(Request::store_call(
                &format!("strand.recompute:{k}:{now_ms}"),
                &["content", "recompute-blocked"],
                ACT_DEADLINE_MS,
            )));
        }
    }
    if was.episodes != next.episodes {
        effects.push(request(RECORD, "episodes", &next.episodes, now_ms));
    }
    Decision {
        effects,
        next_wake_ms: c
            .snooze_end_s
            .map(|s| s.max(0) as u64 * 1000)
            .filter(|t| *t > now_ms),
        carry: next,
    }
}

#[derive(Clone, Debug, Default)]
pub struct Decide;

impl Decider for Decide {
    type State = State;
    type Config = ();

    const WATCHES: &'static [Watch] = &[];
    const TOPICS: &'static [&'static str] = &["ref/@land"];

    fn min_gap_ms(_: &()) -> u64 {
        EVERY_MS
    }

    fn configure(_: &Values) -> Result<(), String> {
        Ok(())
    }

    fn declares(&self) -> &[Ask] {
        &[Ask::Published { fact: CLASSIFIED }]
    }

    fn decide(&self, input: &Input<'_, State, ()>) -> Decision<State> {
        let classified = input
            .facts
            .ok()
            .map(|f| f.published::<Classified>(CLASSIFIED));
        match (input.event, classified) {
            (Event::Woke, Some(Ok(c))) => pass(&c, input.carried, input.now_ms),
            (Event::Answered { asked, outcome }, _) if asked.name == ALARM => {
                let mut carry = input.carried.clone();
                if let (Outcome::Succeeded(_), Ok(clear)) =
                    (outcome, serde_json::from_str::<Clear>(&asked.input))
                {
                    carry.alarms.remove(&clear.key);
                }
                Decision {
                    effects: vec![],
                    carry,
                    next_wake_ms: None,
                }
            }
            _ => Decision {
                effects: vec![],
                carry: input.carried.clone(),
                next_wake_ms: None,
            },
        }
    }
}

#[cfg(test)]
mod tests;
