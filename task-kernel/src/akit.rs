//! The P2 handler body family-A tasks share, with its unit legs.

use runtime::event::*;
use runtime::units::{UnitFacts, UnitHandle, UnitRan, UnitState, UNIT_FACTS, UNIT_RAN};

use crate::answers::answered_spec;
pub use crate::shape::*;
use serde::Serialize;
use std::collections::BTreeMap;

/// A leg's `unit.ran` exit is green when it exited 0.
pub fn green(exit: runtime::units::Exit) -> bool {
    exit == runtime::units::Exit::Code(0)
}

/// The unit key of a leg: repo, round, what, run. Parsed back from `unit.ran` by `key_for`.
pub fn unit_key(repo: &str, round: &str, what: &str, run: u32) -> String {
    format!("{}.{what}{run}", runtime::units::round_stem(repo, round))
}

/// The row of `table` for `(state, event)`, or a refusal naming the state.
pub fn table_step<S: Copy + PartialEq + std::fmt::Debug, T: Copy + PartialEq + std::fmt::Debug>(
    task: &str,
    table: &[(S, T, S)],
    state: S,
    event: T,
) -> Result<S, String> {
    table
        .iter()
        .find(|(s, t, _)| *s == state && *t == event)
        .map(|(_, _, to)| *to)
        .ok_or_else(|| format!("{task}: {event:?} is not legal in state {state:?}"))
}

/// The fixed names a family-A P2 task's handler is driven by.
pub struct P2<'a> {
    pub shape: &'a Shape,
    pub acts: &'a [(&'a str, u64)],
    pub emits: &'a [EventKindTag],
    pub effects: &'a [&'a str],
    /// Hand-offs from other tasks that ask for an observe now, without re-arming the tick.
    pub wakes: &'a [EventKindTag],
}

/// What a family-A P2 task's handler does with each kind of event it hears.
pub struct On<O, U, R, L, D> {
    /// The observe answer.
    pub observed: O,
    /// The outcome of one of its effects.
    pub outcome: U,
    /// A `unit.ran` delivered on its own stream (the source routes each run to the task its unit
    /// name parses to): the leg's end advances the machine at once, not at the next observe.
    pub ran: R,
    /// The unit keys of the legs the carry has in flight: each is read through `unit.facts` on a
    /// tick, so a leg whose `unit.ran` was lost still ends.
    pub legs: L,
    /// The first time (ms) after `now` the carry after a step needs a look at, if any clock in it is still running.
    pub due: D,
}

/// How long a `unit.facts` read may take.
const FACTS_DEADLINE_MS: u64 = 10_000;

fn facts_probe(task: &str, key: &str) -> Option<Command> {
    let handle = UnitHandle::of(task, key).ok()?;
    Some(Command::Probe(EffectSpec::keyed(
        UNIT_FACTS,
        format!("{UNIT_FACTS}/{}", handle.name),
        serde_json::to_string(&handle).ok()?,
        FACTS_DEADLINE_MS,
    )))
}

/// The run `facts` reports for the unit a probe read, when that unit has ended.
fn ran_from_facts(input: &str, body: &str) -> Option<UnitRan> {
    let handle: UnitHandle = serde_json::from_str(input).ok()?;
    let facts: UnitFacts = serde_json::from_str(body).ok()?;
    let ended = matches!(facts.state, UnitState::Inactive | UnitState::Failed);
    Some(UnitRan {
        handle,
        exit: facts.exit.filter(|_| ended)?,
        duration_ms: 0,
    })
}

/// The shared handler body of the family-A P2 tasks: the tick's probe, the observe answer, each
/// outcome of one of `effects`, and the end of each of its own unit legs.
pub fn handle_p2<C, O, U, R, L, D>(
    p: &P2,
    view: &Projection,
    ev: &Event,
    on: On<O, U, R, L, D>,
) -> Vec<Command>
where
    C: Serialize + serde::de::DeserializeOwned + Default + PartialEq,
    O: FnOnce(&C, &str) -> Option<(C, Vec<Act>)>,
    U: FnOnce(&C, &str, bool, &str, &str) -> (C, Vec<Act>),
    R: FnOnce(&C, &UnitRan) -> Option<(C, Vec<Act>)>,
    L: FnOnce(&C) -> Vec<String>,
    D: Fn(&C, u64) -> Option<u64>,
{
    let (shape, acts, emits, effects) = (p.shape, p.acts, p.emits, p.effects);
    let On {
        observed,
        outcome,
        ran,
        legs,
        due,
    } = on;
    let stepped = |carry: &C, next: &C, out: Vec<Act>| {
        let mut cmds = commands(shape, acts, emits, carry, next, out);
        cmds.extend(due(next, ev.at).map(|at| Command::Due { at }));
        cmds
    };
    let stepped_and_looked_again = |carry: &C, next: &C, out: Vec<Act>| {
        let mut cmds = stepped(carry, next, out);
        cmds.push(Command::Due { at: ev.at });
        cmds
    };
    if ev.stream.0 != shape.stream {
        return vec![];
    }
    let carry: C = carry(shape, view);
    if ev.kind.tag == shape.tick {
        let mut out = on_tick(shape, serde_json::to_string(&carry).unwrap_or_default());
        out.extend(
            legs(&carry)
                .iter()
                .filter_map(|key| facts_probe(shape.name, key)),
        );
        return out;
    }
    if p.wakes.contains(&ev.kind.tag.as_str()) {
        return vec![Command::Probe(EffectSpec::probe(
            shape.observe,
            serde_json::to_string(&carry).unwrap_or_default(),
            shape.observe_deadline_ms,
        ))];
    }
    if let Some(r) = UnitRan::from_event_kind(&ev.kind) {
        let Some((next, out)) = ran(&carry, &r) else {
            return vec![];
        };
        return stepped_and_looked_again(&carry, &next, out);
    }
    let Some(spec) = answered_spec(view, ev) else {
        return vec![];
    };
    if spec.name == UNIT_FACTS {
        if ev.kind.tag != EFFECT_SUCCEEDED {
            return vec![];
        }
        let Some((next, out)) =
            ran_from_facts(&spec.input, &ev.kind.body).and_then(|r| ran(&carry, &r))
        else {
            return vec![];
        };
        return stepped_and_looked_again(&carry, &next, out);
    }
    let (next, out) = if spec.name == shape.observe {
        if ev.kind.tag != EFFECT_SUCCEEDED {
            eprintln!(
                "{}: observe did not succeed ({}): {}",
                shape.name, ev.kind.tag, ev.kind.body
            );
            return vec![];
        }
        match observed(&carry, &ev.kind.body) {
            Some(d) => d,
            None => {
                eprintln!(
                    "{}: observe answered something that is not a snapshot",
                    shape.name
                );
                return vec![];
            }
        }
    } else if effects.contains(&spec.name.as_str()) {
        outcome(
            &carry,
            &spec.name,
            ev.kind.tag == EFFECT_SUCCEEDED,
            &ev.kind.body,
            &spec.input,
        )
    } else {
        return vec![];
    };
    stepped(&carry, &next, out)
}

/// The tags every family-A P2 task listens for: its tick, its effects' outcomes, its own
/// units' ends, and the hand-offs that wake it.
pub fn interests(tick: EventKindTag, wakes: &[EventKindTag]) -> Vec<EventKindTag> {
    [
        tick,
        EFFECT_SUCCEEDED,
        EFFECT_FAILED,
        EFFECT_TIMED_OUT,
        UNIT_RAN,
    ]
    .into_iter()
    .chain(wakes.iter().copied())
    .collect()
}

/// The names of the effects the stream has requested and not had answered, or that a halt holds
/// for it and has not released, by the repo `repo_of` reads from each one's input.
pub fn flying_by_repo(
    view: &Projection,
    stream: &runtime::event::StreamKey,
    repo_of: impl Fn(&str) -> Option<String>,
) -> BTreeMap<String, Vec<String>> {
    let events = view.events(stream);
    let answered: std::collections::BTreeSet<&runtime::event::EventId> = events
        .iter()
        .filter(|e| {
            [EFFECT_SUCCEEDED, EFFECT_FAILED, EFFECT_TIMED_OUT].contains(&e.kind.tag.as_str())
        })
        .filter_map(|e| e.cause.as_ref())
        .collect();
    let body = |e: &Event| serde_json::from_str::<serde_json::Value>(&e.kind.body).ok();
    let requested = events
        .iter()
        .filter(|e| e.kind.tag == EFFECT_REQUESTED && !answered.contains(&e.id))
        .filter_map(body);
    // The resume releases everything held before it, including a release the engine refuses.
    let since_resume = view
        .events(&runtime::event::StreamKey(HALT_STREAM.into()))
        .rsplit(|e| e.kind.tag == SCHEDULER_RESUMED)
        .next()
        .unwrap_or_default();
    let held = since_resume
        .iter()
        .filter(|e| e.kind.tag == EFFECT_HELD)
        .filter_map(body)
        .filter(|b| b["stream"] == stream.0.as_str());
    let mut flying: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for b in requested.chain(held) {
        let (Some(name), Some(input)) = (b["spec"]["name"].as_str(), b["spec"]["input"].as_str())
        else {
            continue;
        };
        if let Some(repo) = repo_of(input) {
            flying.entry(repo).or_default().push(name.to_string());
        }
    }
    flying
}
