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

#[cfg(test)]
mod tests {
    use runtime::units::{Exit, UnitFacts, UnitState};

    use super::*;
    use crate::fixture::{event, requested, show, view};

    #[derive(Clone, Copy, Debug, PartialEq)]
    enum Phase {
        Idle,
        Busy,
    }

    #[test_id(txjppp1)]
    #[test]
    fn a_step_the_table_lacks_is_refused_naming_the_task_the_event_and_the_state() {
        let table = [(Phase::Idle, "go", Phase::Busy)];
        assert_eq!(table_step("t", &table, Phase::Idle, "go"), Ok(Phase::Busy));
        assert_eq!(
            table_step("t", &table, Phase::Busy, "go"),
            Err("t: \"go\" is not legal in state Busy".to_string())
        );
        assert!(table_step("t", &table, Phase::Idle, "stop").is_err());
    }

    #[test_id(tswcsnd)]
    #[test]
    fn only_an_exit_of_zero_is_green() {
        assert!(green(Exit::Code(0)));
        assert!(!green(Exit::Code(1)));
        assert!(!green(Exit::Signal(0)));
        assert!(!green(Exit::Unknown));
    }

    #[test_id(ts504y6)]
    #[test]
    fn a_unit_key_names_the_round_the_leg_and_the_run_and_the_owning_task_reads_it_back() {
        let key = unit_key("repo", "round-1", "cut", 2);
        assert!(key.starts_with(&runtime::units::round_stem("repo", "round-1")));
        assert!(key.ends_with(".cut2"));
        assert_ne!(key, unit_key("repo", "round-1", "cut", 3));
        assert_ne!(key, unit_key("repo", "round-2", "cut", 2));
        let handle = UnitHandle::of("task", &key).unwrap();
        let ran = UnitRan {
            handle,
            exit: Exit::Code(0),
            duration_ms: 0,
        };
        assert_eq!(ran.key_for("task"), Some(key));
        assert_eq!(ran.key_for("another"), None);
    }

    const SHAPE: Shape = Shape {
        name: "a",
        stream: "a.stream",
        tick: "a.tick",
        state: "a.state",
        observe: "a.observe",
        observe_deadline_ms: 11,
    };

    fn drive(events: &[Event], ev: &Event) -> Vec<String> {
        let mut all = events.to_vec();
        all.push(ev.clone());
        let p = P2 {
            shape: &SHAPE,
            acts: &[("a.write", 5)],
            emits: &[],
            effects: &["a.write"],
            wakes: &["a.wake"],
        };
        let on = On {
            observed: |c: &u32, body: &str| {
                body.parse::<u32>()
                    .ok()
                    .map(|n| (c + n, vec![Act::new("a.write", "a.write/k")]))
            },
            outcome: |c: &u32, _: &str, ok: bool, _: &str, _: &str| {
                (c + u32::from(ok) * 100, vec![])
            },
            ran: |c: &u32, r: &UnitRan| green(r.exit).then(|| (c + 1000, vec![])),
            legs: |c: &u32| (*c > 0).then(|| "leg".to_string()).into_iter().collect(),
            due: |c: &u32, now: u64| (*c >= 1000).then_some(now + 7),
        };
        show(&handle_p2(&p, &view(&all), ev, on))
    }

    fn carry(n: u32) -> Event {
        event("a.stream", "a.state", &n.to_string(), 1, "state", None)
    }

    fn at(tag: &str, body: &str, at: u64, cause: Option<&str>) -> Event {
        event("a.stream", tag, body, at, "ev", cause)
    }

    fn answer(asked: EffectSpec, tag: &str, body: &str) -> Vec<String> {
        let req = requested("a.stream", "req", &asked);
        drive(&[carry(0), req], &at(tag, body, 60, Some("req")))
    }

    fn observe() -> EffectSpec {
        EffectSpec::probe("a.observe", "", 11)
    }

    #[test_id(taig0c4)]
    #[test]
    fn a_tick_asks_the_observe_probe_with_the_carry_and_reads_each_leg_in_flight() {
        let out = drive(&[carry(3)], &at("a.tick", "", 10, None));
        assert_eq!(out[0], "probe a.observe|a.observe|3|11");
        assert_eq!(out.len(), 2);
        assert!(
            out[1].starts_with("probe unit.facts|unit.facts/"),
            "{out:?}"
        );
        assert_eq!(
            drive(&[], &at("a.tick", "", 10, None)),
            ["probe a.observe|a.observe|0|11"]
        );
    }

    #[test_id(twlui45)]
    #[test]
    fn an_event_on_another_stream_is_none_of_its_business() {
        let ev = event("other", "a.tick", "", 1, "x", None);
        assert!(drive(&[], &ev).is_empty());
    }

    #[test_id(tvawhaw)]
    #[test]
    fn a_hand_off_it_is_woken_by_asks_an_observe_now_without_arming_the_tick() {
        let out = drive(&[carry(4)], &at("a.wake", "", 10, None));
        assert_eq!(out, ["probe a.observe|a.observe|4|11"]);
    }

    #[test_id(teiebfe)]
    #[test]
    fn an_observe_answer_moves_the_carry_and_asks_for_the_acts_the_task_decides() {
        let out = answer(observe(), EFFECT_SUCCEEDED, "5");
        assert_eq!(out, ["emit a.state 5", "effect a.write|a.write/k||5"]);
    }

    #[test_id(tstmwnv)]
    #[test]
    fn an_observe_that_did_not_succeed_or_is_no_snapshot_does_nothing() {
        assert!(answer(observe(), EFFECT_FAILED, "5").is_empty());
        assert!(answer(observe(), EFFECT_TIMED_OUT, "5").is_empty());
        assert!(answer(observe(), EFFECT_SUCCEEDED, "not a number").is_empty());
    }

    #[test_id(th459t3)]
    #[test]
    fn an_effect_outcome_reaches_the_task_only_for_an_effect_it_declares() {
        let write = EffectSpec::keyed("a.write", "k", "i", 5);
        assert_eq!(answer(write, EFFECT_SUCCEEDED, ""), ["emit a.state 100"]);
        let write = EffectSpec::keyed("a.write", "k", "i", 5);
        assert!(answer(write, EFFECT_FAILED, "").is_empty());
        let foreign = EffectSpec::keyed("other", "k", "i", 5);
        assert!(answer(foreign, EFFECT_SUCCEEDED, "").is_empty());
    }

    fn ran_event(exit: Exit) -> Event {
        let ran = UnitRan {
            handle: UnitHandle::of("a", "leg").unwrap(),
            exit,
            duration_ms: 1,
        };
        at(UNIT_RAN, &ran.event_kind().body, 70, None)
    }

    #[test_id(twiilwy)]
    #[test]
    fn the_end_of_a_leg_advances_the_machine_at_once_and_looks_again_now() {
        let out = drive(&[carry(0)], &ran_event(Exit::Code(0)));
        assert_eq!(out, ["emit a.state 1000", "due 77", "due 70"]);
        assert!(drive(&[carry(0)], &ran_event(Exit::Code(1))).is_empty());
    }

    fn facts(state: UnitState, exit: Option<Exit>) -> Vec<String> {
        let handle = UnitHandle::of("a", "leg").unwrap();
        let asked = EffectSpec::keyed(UNIT_FACTS, "k", serde_json::to_string(&handle).unwrap(), 1);
        let body = serde_json::to_string(&UnitFacts {
            state,
            main_pid: None,
            exit,
            since_ms: None,
        })
        .unwrap();
        answer(asked, EFFECT_SUCCEEDED, &body)
    }

    #[test_id(t8enizx)]
    #[test]
    fn a_leg_whose_end_was_lost_still_ends_when_its_unit_facts_show_it_ended() {
        let out = facts(UnitState::Inactive, Some(Exit::Code(0)));
        assert_eq!(out, ["emit a.state 1000", "due 67", "due 60"]);
        assert_eq!(facts(UnitState::Failed, Some(Exit::Code(0))), out);
    }

    #[test_id(tn2xz1u)]
    #[test]
    fn a_unit_still_running_or_with_no_exit_has_not_ended() {
        assert!(facts(UnitState::Active, Some(Exit::Code(0))).is_empty());
        assert!(facts(UnitState::Inactive, None).is_empty());
        assert!(facts(UnitState::Absent, None).is_empty());
    }

    #[test_id(t35m83e)]
    #[test]
    fn a_failed_unit_facts_read_ends_no_leg() {
        let asked = EffectSpec::keyed(UNIT_FACTS, "k", "{}", 1);
        assert!(answer(asked, EFFECT_FAILED, "").is_empty());
    }

    #[test_id(t64s8ua)]
    #[test]
    fn the_task_listens_for_its_tick_the_outcomes_the_unit_ends_and_its_hand_offs() {
        assert_eq!(
            interests("a.tick", &["a.wake"]),
            [
                "a.tick",
                EFFECT_SUCCEEDED,
                EFFECT_FAILED,
                EFFECT_TIMED_OUT,
                UNIT_RAN,
                "a.wake"
            ]
        );
    }

    fn spec_event(name: &str, input: &str, id: &str) -> Event {
        requested("a.stream", id, &EffectSpec::keyed(name, "k", input, 1))
    }

    fn repo_of(input: &str) -> Option<String> {
        input.strip_prefix("repo:").map(str::to_string)
    }

    #[test_id(tlrul17)]
    #[test]
    fn an_effect_asked_and_not_answered_is_in_flight_for_the_repo_its_input_names() {
        let asked = spec_event("a.cut", "repo:x", "r1");
        let done = spec_event("a.land", "repo:x", "r2");
        let answered = event("a.stream", EFFECT_SUCCEEDED, "", 3, "r2a", Some("r2"));
        let v = view(&[asked, done, answered, spec_event("a.cut", "no-repo", "r3")]);
        let flying = flying_by_repo(&v, &StreamKey("a.stream".into()), repo_of);
        assert_eq!(flying.len(), 1);
        assert_eq!(flying["x"], ["a.cut"]);
    }

    fn held(stream: &str, name: &str, input: &str) -> Event {
        let body = serde_json::json!({
            "stream": stream,
            "spec": EffectSpec::keyed(name, "k", input, 1),
        })
        .to_string();
        event(
            HALT_STREAM,
            EFFECT_HELD,
            &body,
            2,
            &format!("held-{name}"),
            None,
        )
    }

    #[test_id(t4ptidc)]
    #[test]
    fn an_effect_a_halt_holds_for_the_stream_is_in_flight_until_the_resume_releases_it() {
        let stream = StreamKey("a.stream".into());
        let before = view(&[
            held("a.stream", "a.held", "repo:x"),
            held("b.stream", "b.held", "repo:x"),
        ]);
        assert_eq!(flying_by_repo(&before, &stream, repo_of)["x"], ["a.held"]);
        let resumed = event(HALT_STREAM, SCHEDULER_RESUMED, "", 9, "res", None);
        let after = view(&[held("a.stream", "a.held", "repo:x"), resumed]);
        assert!(flying_by_repo(&after, &stream, repo_of).is_empty());
    }
}
