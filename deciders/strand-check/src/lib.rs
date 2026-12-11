//! STRAND CHECK: work that exists and is not moving. `source-strand` classifies every partition into
//! strand rows; this decides, row by row, whether to run the mechanical fix, escalate once past
//! `SPIRA_STRAND_GRACE`, or leave it, and carries each episode's marks and the unrostered alarms.

use std::collections::{BTreeMap, BTreeSet};

use decider::{
    Ask, Decider, Decision, Effect, Event, Input, Outcome, Request, Root, Values, Watch,
};
use serde::{Deserialize, Serialize};

pub const NAME: &str = "strand-check";
pub const PROGRAM: &str = "source-strand";
/// The fact `source-strand` publishes: the live classification.
pub const CLASSIFIED: &str = "classified";
/// Escalates one row: a diagnosis or the operator alert, answered with [`Raised`].
pub const ESCALATE: &str = "strand.escalate";
/// Raises, says again or clears an unrostered episode's retained alarm.
pub const ALARM: &str = "strand.alarm";
/// Closes the diagnosis cases of episodes that ended before they were escalated.
pub const ENDED: &str = "strand.ended";
/// Records the standing episodes where `strand condition` and `strand report` read them.
pub const RECORD: &str = "strand.record";
/// The partition of READY beads no rostered persona can claim: escalated without the grace, and
/// held as a retained alarm rather than mailed.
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
    /// When the first diagnosis a stranded row waits on lapses, epoch seconds.
    #[serde(default)]
    pub diagnosis_lapse_s: Option<i64>,
    /// When the first capacity pause that starves a partition ends, epoch seconds.
    #[serde(default)]
    pub pause_end_s: Option<i64>,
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
    /// The unrostered episodes whose alarm may be on the broker, each with its line: listed before
    /// it is first raised and unlisted once its clear is taken.
    #[serde(default)]
    pub alarms: BTreeMap<String, String>,
    /// The episodes an escalation is out for, so a turn before its answer does not raise it again.
    #[serde(default)]
    pub raising: BTreeSet<String>,
}

/// [`ESCALATE`]'s input.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Escalation {
    pub part: String,
    pub kind: String,
    pub id: String,
    /// The subject the escalation is raised under.
    pub title: String,
    pub detail: String,
    pub action: String,
    pub first: i64,
}

/// [`ESCALATE`]'s answer: escalated, or withheld for now and why.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Raised {
    Escalated { said: String },
    Withheld { why: String },
}

/// [`ALARM`]'s input.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Alarm {
    Hold {
        key: String,
        line: String,
        since: i64,
    },
    Clear {
        key: String,
    },
}

/// [`ENDED`]'s input: (episode key, first seen) of each episode that ended unescalated.
pub type Ended = Vec<(String, i64)>;

/// What a row's turn does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Step {
    Skip,
    Act,
    Escalate {
        detail: String,
    },
    /// An escalated unrostered episode that stands: its retained alarm is said again.
    Hold {
        detail: String,
    },
}

pub fn step(r: &Strand, e: &Episode, now_s: i64, grace_s: i64) -> Step {
    if r.disp == Disposition::Info {
        return Step::Skip;
    }
    if r.disp == Disposition::Act && e.acted == 0 {
        return Step::Act;
    }
    if e.escalated != 0 {
        return if r.part == UNROSTERED {
            Step::Hold {
                detail: r.detail.clone(),
            }
        } else {
            Step::Skip
        };
    }
    if r.disp == Disposition::Act {
        return Step::Escalate {
            detail: format!("{} (the mechanical fix ran and did not clear it)", r.detail),
        };
    }
    if now_s - e.first < grace_s && r.part != UNROSTERED {
        return Step::Skip;
    }
    Step::Escalate {
        detail: r.detail.clone(),
    }
}

pub fn title_for(part: &str, kind: &str, id: &str) -> String {
    if !id.is_empty() && id != "-" {
        format!("Spira: {id} is stranded ({kind})")
    } else if !part.is_empty() && part != "-" {
        format!("Spira: the [{part}] queue is stranded ({kind})")
    } else {
        format!("Spira: the plan is stranded ({kind})")
    }
}

pub fn alarm_line(part: &str, kind: &str, id: &str, detail: &str, action: &str) -> String {
    format!(
        "[strand] {}: {detail} — {action}",
        title_for(part, kind, id)
    )
    .replace('\n', " ")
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

/// What the episodes that left owe: their diagnosis cases closed, their alarms cleared, and a
/// standing alarm said again when no row was read to say it from.
fn leaving(c: &Classified, was: &State, episodes: &Episodes, now_ms: u64) -> Vec<Effect> {
    let mut effects = vec![];
    let ended: Ended = was
        .episodes
        .iter()
        .filter(|(k, e)| e.escalated == 0 && !episodes.contains_key(*k) && !is_unrostered(k))
        .map(|(k, e)| (k.clone(), e.first))
        .collect();
    if !ended.is_empty() {
        effects.push(request(ENDED, "cases", &ended, now_ms));
    }
    for (k, line) in &was.alarms {
        let act = match episodes.get(k) {
            None => Alarm::Clear { key: k.clone() },
            Some(_) if c.unrostered_judged => continue,
            Some(e) => Alarm::Hold {
                key: k.clone(),
                line: line.clone(),
                since: e.first,
            },
        };
        effects.push(request(ALARM, k, &act, now_ms));
    }
    effects
}

/// One row's step, applied to the next carry; its request, if it makes one.
fn take(r: &Strand, next: &mut State, now_ms: u64, grace_s: i64) -> Option<Effect> {
    let now_s = (now_ms / 1000) as i64;
    let k = r.key();
    let e = next.episodes[&k];
    match step(r, &e, now_s, grace_s) {
        Step::Skip => None,
        Step::Act => {
            if let Some(e) = next.episodes.get_mut(&k) {
                e.acted = now_s;
            }
            (r.kind == STALE_BLOCKED).then(|| {
                Effect::Request(Request::store_call(
                    &format!("strand.recompute:{k}:{now_ms}"),
                    &["content", "recompute-blocked"],
                    ACT_DEADLINE_MS,
                ))
            })
        }
        Step::Hold { detail } | Step::Escalate { detail } if r.part == UNROSTERED => {
            let line = alarm_line(&r.part, &r.kind, &r.id, &detail, &r.action);
            next.alarms.insert(k.clone(), line.clone());
            if e.escalated == 0 && !next.raising.insert(k.clone()) {
                return None;
            }
            let hold = Alarm::Hold {
                key: k.clone(),
                line,
                since: e.first,
            };
            Some(request(ALARM, &k, &hold, now_ms))
        }
        Step::Hold { .. } => None,
        Step::Escalate { detail } => {
            if !next.raising.insert(k.clone()) {
                return None;
            }
            let escalation = Escalation {
                part: r.part.clone(),
                kind: r.kind.clone(),
                id: r.id.clone(),
                title: title_for(&r.part, &r.kind, &r.id),
                detail,
                action: r.action.clone(),
                first: e.first,
            };
            Some(request(ESCALATE, &k, &escalation, now_ms))
        }
    }
}

/// One read of the classification: the episodes aged and pruned to what stands, the fix, the
/// escalations and alarms owed, and when to read again.
pub fn pass(c: &Classified, was: &State, now_ms: u64, grace_s: i64) -> Decision<State> {
    let episodes = age(c, &was.episodes, (now_ms / 1000) as i64);
    let mut effects = leaving(c, was, &episodes, now_ms);
    let mut next = State {
        raising: was
            .raising
            .iter()
            .filter(|k| episodes.contains_key(*k))
            .cloned()
            .collect(),
        alarms: was.alarms.clone(),
        episodes,
    };
    for r in &c.strands {
        effects.extend(take(r, &mut next, now_ms, grace_s));
    }
    let owed = c.strands.iter().any(|r| r.disp != Disposition::Info)
        || next.alarms.keys().any(|k| !next.episodes.contains_key(k));
    let secs = |s: i64| s.max(0) as u64 * 1000;
    let mut wake = vec![];
    if owed {
        wake.extend(c.diagnosis_lapse_s.map(secs));
        wake.extend(c.pause_end_s.map(secs));
    }
    wake.extend(c.snooze_end_s.map(secs));
    wake.extend(
        c.strands
            .iter()
            .filter(|r| r.disp == Disposition::Escalate && r.part != UNROSTERED)
            .filter_map(|r| next.episodes.get(&r.key()))
            .filter(|e| e.escalated == 0)
            .map(|e| secs(e.first + grace_s)),
    );
    recorded(was, &next, &mut effects, now_ms);
    Decision {
        effects,
        next_wake_ms: wake.into_iter().filter(|t| *t > now_ms).min(),
        carry: next,
    }
}

/// The standing episodes are recorded whenever they change.
fn recorded(was: &State, next: &State, effects: &mut Vec<Effect>, now_ms: u64) {
    if was.episodes != next.episodes {
        effects.push(request(RECORD, "episodes", &next.episodes, now_ms));
    }
}

/// The episode an escalation or a raised alarm was answered for, and whether the answer escalated it.
fn raised(name: &str, input: &str, outcome: &Outcome) -> Option<(String, bool)> {
    let succeeded = match outcome {
        Outcome::Succeeded(body) => Some(body),
        _ => None,
    };
    match name {
        ESCALATE => {
            let esc: Escalation = serde_json::from_str(input).ok()?;
            let took = succeeded
                .and_then(|b| serde_json::from_str::<Raised>(b).ok())
                .is_some_and(|r| matches!(r, Raised::Escalated { .. }));
            Some((key(&esc.part, &esc.kind, &esc.id), took))
        }
        ALARM => match serde_json::from_str::<Alarm>(input).ok()? {
            Alarm::Hold { key, .. } => Some((key, succeeded.is_some())),
            Alarm::Clear { .. } => None,
        },
        _ => None,
    }
}

/// Whether the answer to an escalation or an alarm says the ask must be made again.
fn failed(name: &str, input: &str, outcome: &Outcome) -> bool {
    match raised(name, input, outcome) {
        Some((_, took)) => !took,
        None => name == ALARM && !matches!(outcome, Outcome::Succeeded(_)),
    }
}

/// The carry after the answer to an escalation or an alarm.
pub fn answered(was: &State, name: &str, input: &str, outcome: &Outcome, now_ms: u64) -> State {
    let mut next = was.clone();
    if let Some((k, took)) = raised(name, input, outcome) {
        next.raising.remove(&k);
        match next.episodes.get_mut(&k) {
            Some(e) if took && e.escalated == 0 => e.escalated = (now_ms / 1000) as i64,
            _ => {}
        }
    }
    let cleared = (name == ALARM && matches!(outcome, Outcome::Succeeded(_)))
        .then(|| serde_json::from_str::<Alarm>(input).ok())
        .flatten();
    if let Some(Alarm::Clear { key }) = cleared {
        if !next.episodes.contains_key(&key) {
            next.alarms.remove(&key);
        }
    }
    next
}

pub struct Config {
    pub grace_s: i64,
}

#[derive(Clone, Debug, Default)]
pub struct Decide;

impl Decider for Decide {
    type State = State;
    type Config = Config;

    const WATCHES: &'static [Watch] = &[Watch::File(Root::Run, "hold-diagnosis")];
    const TOPICS: &'static [&'static str] = &["ref/@land"];

    fn min_gap_ms(_: &Config) -> u64 {
        EVERY_MS
    }

    fn configure(values: &Values) -> Result<Config, String> {
        Ok(Config {
            grace_s: values.positive("SPIRA_STRAND_GRACE")?,
        })
    }

    fn declares(&self) -> &[Ask] {
        &[Ask::Published { fact: CLASSIFIED }]
    }

    fn decide(&self, input: &Input<'_, State, Config>) -> Decision<State> {
        let quiet = |carry: State, wake: Option<u64>| Decision {
            effects: vec![],
            carry,
            next_wake_ms: wake,
        };
        let retry = Some(input.now_ms + EVERY_MS);
        let classified = input
            .facts
            .ok()
            .map(|f| f.published::<Classified>(CLASSIFIED));
        match (input.event, classified) {
            (Event::Woke, Some(Ok(c))) => {
                pass(&c, input.carried, input.now_ms, input.config.grace_s)
            }
            (Event::Woke, _) => quiet(input.carried.clone(), retry),
            (Event::Answered { .. }, _) if input.facts.is_err() => {
                quiet(input.carried.clone(), retry)
            }
            (Event::Answered { asked, outcome }, _) => {
                let next = answered(
                    input.carried,
                    &asked.name,
                    &asked.input,
                    outcome,
                    input.now_ms,
                );
                let mut effects = vec![];
                recorded(input.carried, &next, &mut effects, input.now_ms);
                Decision {
                    effects,
                    carry: next,
                    next_wake_ms: failed(&asked.name, &asked.input, outcome).then_some(input.now_ms + EVERY_MS),
                }
            }
            (Event::Heard { .. }, _) => quiet(input.carried.clone(), None),
        }
    }
}

#[cfg(test)]
mod tests;
