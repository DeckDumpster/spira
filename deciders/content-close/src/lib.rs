//! What `content.close` decides: from the store's event head, whether to scan the beads changed
//! since its carried sequence; from the store's dry run of that scan, which content beads to
//! close; and, once the skew check is green, one close per bead. The head is a declared read; the
//! halt stamp, the dry run, the skew check and each close are requests answered by the row's
//! runners.

use std::collections::BTreeMap;

use decider::{Arg, Ask, Asked, Decider, Decision, Effect, Event, Input, Outcome, Request, Values};
use serde::{Deserialize, Serialize};

pub const NAME: &str = "content.close";
pub const STREAM: &str = "task.content.close";
pub const TICK: &str = "content.close.tick";
pub const STATE: &str = "content.close.state";

pub const OBSERVE: &str = "content.close.observe";
pub const SKEW_CHECK: &str = "content.close.skew_check";
pub const CLOSE: &str = "content.close.close";
pub const EFFECTS: &[&str] = &[OBSERVE, SKEW_CHECK, CLOSE];

pub const CADENCE_KEY: &str = "SPIRA_RUNTIME_CONTENT_CLOSE_SECS";
pub const KEYS: &[&str] = &[CADENCE_KEY, "SPIRA_DB", "SPIRA_RUN"];

/// The store's event head, as the decider declares it.
pub const HEAD: &str = "head";

pub const OBSERVE_DEADLINE_MS: u64 = 30_000;
pub const SKEW_CHECK_DEADLINE_MS: u64 = 5_000;
/// A close's deadline: bd's write bound, which the store's apply rides.
pub const CLOSE_DEADLINE_MS: u64 = 60_000;

/// How many closed ids the carry keeps once they leave the store's listing; a closed id is
/// kept so a listing that lags the close never closes it twice.
pub const CLOSED_KEEP: usize = 1_000;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Close {
    pub id: String,
    pub why: String,
    pub reason: String,
}

/// What an observe answers: the event head it was asked to start from, or a scan from a seq.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Pass {
    #[default]
    Head,
    Since,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Snapshot {
    pub pass: Pass,
    pub world_halted: bool,
    pub through_seq: Option<u64>,
    pub named: Vec<String>,
    pub work: Vec<Close>,
    pub asks: Vec<Close>,
    pub epics: Vec<Close>,
    /// The store's cannot-tell on the ask or epic read, when it said so.
    pub cannot_tell: Option<String>,
}

/// Per bead.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    #[default]
    Open,
    CloseRequested,
    Closed,
    Failed,
}

/// `state × event → state` per bead. A second close on a closed id is refused by name.
pub const TRANSITIONS: &[(Phase, &str, Phase)] = &[
    (Phase::Open, "close", Phase::CloseRequested),
    (Phase::CloseRequested, "close:ok", Phase::Closed),
    (Phase::CloseRequested, "close:failed", Phase::Failed),
    (Phase::CloseRequested, "close:lost", Phase::Open),
    (Phase::Failed, "close", Phase::CloseRequested),
];

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Carry {
    pub through_seq: Option<u64>,
    /// An `Open` or `Failed` bead is owed a close: the next scan names it.
    pub beads: BTreeMap<String, Phase>,
    /// Closes held until the skew check answers.
    pub pending: Vec<Close>,
}

/// The input of an observe: `head:<N>` starts the cursor at the head when the world is not
/// halted; `since:<N> [<id>…]` is the store's dry run from `N`, naming the beads owed a close.
pub fn observe_input(carried: Option<u64>, head: u64, owed: &[&str]) -> String {
    match carried {
        None => format!("head:{head}"),
        Some(seq) => owed
            .iter()
            .fold(format!("since:{seq}"), |s, id| format!("{s} {id}")),
    }
}

fn phase_name(p: Phase) -> &'static str {
    match p {
        Phase::Open => "open",
        Phase::CloseRequested => "close_requested",
        Phase::Closed => "closed",
        Phase::Failed => "failed",
    }
}

fn owed(p: Phase) -> bool {
    matches!(p, Phase::Open | Phase::Failed)
}

/// What a turn answers before it becomes a [`Decision`]: the carry and the effects, or why the
/// input is refused (which changes nothing).
type Turn = Result<(Carry, Vec<Effect>), String>;

/// The scan's answer: the cursor moves past it unless the store could not tell, a named bead
/// the store no longer lists is owed nothing, and the fresh closes wait on one skew check.
fn scanned(carry: &Carry, snap: &Snapshot, now_ms: u64) -> Turn {
    let mut next = carry.clone();
    let listed: Vec<&Close> = snap
        .work
        .iter()
        .chain(&snap.asks)
        .chain(&snap.epics)
        .collect();
    if snap.cannot_tell.is_none() {
        next.through_seq = carry.through_seq.max(snap.through_seq);
        next.beads.retain(|id, p| {
            !owed(*p) || !snap.named.contains(id) || listed.iter().any(|c| &c.id == id)
        });
    }
    let fresh: Vec<Close> = listed
        .iter()
        .filter(|c| owed(carry.beads.get(&c.id).copied().unwrap_or_default()))
        .map(|c| (*c).clone())
        .collect();
    if next.beads.len() > CLOSED_KEEP {
        next.beads
            .retain(|id, p| *p != Phase::Closed || listed.iter().any(|c| &c.id == id));
    }
    if fresh.is_empty() {
        return Ok((next, vec![]));
    }
    // The cursor is past these, so a batch still waiting on its skew check is kept.
    next.pending.retain(|c| !fresh.iter().any(|f| f.id == c.id));
    next.pending.extend(fresh);
    Ok((
        next,
        vec![Effect::Request(Request {
            name: SKEW_CHECK.into(),
            key: format!("{NAME}:skew-check:{now_ms}"),
            input: String::new(),
            deadline_ms: SKEW_CHECK_DEADLINE_MS,
        })],
    ))
}

fn observed(carry: &Carry, snap: &Snapshot, now_ms: u64) -> Turn {
    if snap.world_halted {
        return Ok((carry.clone(), vec![]));
    }
    match (snap.pass, carry.through_seq, snap.through_seq) {
        (Pass::Head, None, Some(head)) => Ok((
            Carry {
                through_seq: Some(head),
                ..carry.clone()
            },
            vec![],
        )),
        (Pass::Head, ..) => Ok((carry.clone(), vec![])),
        (Pass::Since, ..) => scanned(carry, snap, now_ms),
    }
}

/// A green skew check asks one close per held bead; a red one closes nothing and leaves the
/// batch owed to the next scan.
fn skew_checked(carry: &Carry, green: bool) -> Turn {
    let mut next = Carry {
        pending: vec![],
        ..carry.clone()
    };
    if !green {
        for c in &carry.pending {
            next.beads.entry(c.id.clone()).or_default();
        }
        return Ok((next, vec![]));
    }
    let mut effects = vec![];
    for c in &carry.pending {
        let p = carry.beads.get(&c.id).copied().unwrap_or_default();
        if !owed(p) {
            return Err(format!(
                "{NAME}: {} is {}; a second close is refused",
                c.id,
                phase_name(p)
            ));
        }
        next.beads.insert(c.id.clone(), Phase::CloseRequested);
        effects.push(Effect::Request(Request {
            name: CLOSE.into(),
            key: format!("content-close/{}", c.id),
            input: serde_json::to_string(c).map_err(|e| e.to_string())?,
            deadline_ms: CLOSE_DEADLINE_MS,
        }));
    }
    Ok((next, effects))
}

fn closed(carry: &Carry, asked: &Asked, outcome: &Outcome) -> Turn {
    let c: Close = serde_json::from_str(&asked.input)
        .map_err(|e| format!("{NAME}: a close's input does not decode: {e}"))?;
    let p = carry.beads.get(&c.id).copied().unwrap_or_default();
    let mut next = carry.clone();
    match outcome {
        Outcome::TimedOut {
            lost_at_restart: true,
        }
        | Outcome::Shadowed => {
            if p == Phase::CloseRequested {
                next.beads.insert(c.id, Phase::Open);
            }
            Ok((next, vec![]))
        }
        _ if p != Phase::CloseRequested => Err(format!(
            "{NAME}: a close outcome for {}, which is {}",
            c.id,
            phase_name(p)
        )),
        Outcome::Succeeded(_) => {
            next.beads.insert(c.id, Phase::Closed);
            Ok((next, vec![]))
        }
        Outcome::Failed(_) | Outcome::TimedOut { .. } => {
            next.beads.insert(c.id, Phase::Failed);
            Ok((next, vec![]))
        }
    }
}

fn answered(carry: &Carry, asked: &Asked, outcome: &Outcome, now_ms: u64) -> Turn {
    match (asked.name.as_str(), outcome) {
        (OBSERVE, Outcome::Succeeded(body)) => {
            let snap: Snapshot = serde_json::from_str(body)
                .map_err(|e| format!("{NAME}: the observe answered {body:?}: {e}"))?;
            observed(carry, &snap, now_ms)
        }
        (OBSERVE, _) => Ok((carry.clone(), vec![])),
        (
            SKEW_CHECK,
            Outcome::TimedOut {
                lost_at_restart: true,
            },
        ) => Ok((
            carry.clone(),
            vec![Effect::Request(Request {
                name: SKEW_CHECK.into(),
                key: format!("{NAME}:skew-check:{now_ms}"),
                input: asked.input.clone(),
                deadline_ms: SKEW_CHECK_DEADLINE_MS,
            })],
        )),
        (SKEW_CHECK, o) => skew_checked(carry, matches!(o, Outcome::Succeeded(_))),
        (CLOSE, o) => closed(carry, asked, o),
        (other, _) => Err(format!("{NAME}: no answer of {other} is expected")),
    }
}

/// The head the store answered: `{"seq": N}`; `None` when it named none.
fn head_of(facts: Result<&decider::Facts, &str>) -> Option<u64> {
    let text = facts.ok()?.read(HEAD).ok()?;
    serde_json::from_str::<serde_json::Value>(text.trim())
        .ok()?
        .get("seq")?
        .as_u64()
}

/// A wake asks for nothing while the head stands at the carried sequence; otherwise it asks the
/// observe, from the head when no sequence is carried and as a scan from it when one is.
fn woke(carry: &Carry, facts: Result<&decider::Facts, &str>) -> Turn {
    let Some(head) = head_of(facts) else {
        return Ok((carry.clone(), vec![]));
    };
    if carry.through_seq == Some(head) {
        return Ok((carry.clone(), vec![]));
    }
    let owed: Vec<&str> = carry
        .beads
        .iter()
        .filter(|(_, p)| owed(**p))
        .map(|(id, _)| id.as_str())
        .collect();
    Ok((
        carry.clone(),
        vec![Effect::Probe(Request {
            name: OBSERVE.into(),
            key: format!("{NAME}:scan"),
            input: observe_input(carry.through_seq, head, &owed),
            deadline_ms: OBSERVE_DEADLINE_MS,
        })],
    ))
}

pub struct Decide {
    asks: Vec<Ask>,
}

impl Default for Decide {
    fn default() -> Self {
        Decide {
            asks: vec![Ask::read(
                HEAD,
                vec![Arg::text("event-seq"), Arg::text("--head")],
            )],
        }
    }
}

/// The least time between two scans, in milliseconds.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Config {
    pub gap_ms: u64,
}

impl Decider for Decide {
    type State = Carry;
    type Config = Config;

    fn min_gap_ms(config: &Config) -> u64 {
        config.gap_ms
    }

    fn configure(values: &Values) -> Result<Config, String> {
        Ok(Config {
            gap_ms: values.positive::<u64>(CADENCE_KEY)? * 1000,
        })
    }

    fn declares(&self) -> &[Ask] {
        &self.asks
    }

    fn decide(&self, input: &Input<'_, Carry, Config>) -> Decision<Carry> {
        let carry = input.carried;
        let turn = match input.event {
            Event::Woke => woke(carry, input.facts),
            Event::Answered { asked, outcome } => answered(carry, asked, outcome, input.now_ms),
            Event::Heard { tag, .. } => Err(format!("{NAME}: {tag} is not heard")),
        };
        let (carry, effects) = turn.unwrap_or_else(|_| (carry.clone(), vec![]));
        Decision {
            effects,
            carry,
            next_wake_ms: None,
        }
    }
}

#[cfg(test)]
mod tests;
