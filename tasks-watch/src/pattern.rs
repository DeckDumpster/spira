//! The two shapes families D and E are written in (design §3), once, so each task module holds
//! only its contract: its names, its snapshot and carry, and its `decide`.
//!
//! - **P1 / P4 tick → observe → decide → act.** A tick asks one memory-only `Probe` and arms the
//!   next tick (a fixed cadence for P1, the next `OnCalendar` elapse for P4). The probe's answer
//!   is the snapshot; `decide` over it and the carried state returns the writes, and the carry is
//!   emitted only when it changed, so an idle tick journals nothing.
//! - **P2 machine.** The same tick, plus `unit.ran` for a unit the task started; the carry names
//!   the phase and every move is checked against the task's transition table.

use runtime::calendar::Calendar;
use runtime::event::*;
use runtime::units::UnitRan;
use serde::de::DeserializeOwned;
use serde::Serialize;

use task_kernel::answers::{answers_observe, carried};

/// The tick's commands: the observe probe, then the next tick at `next_at`.
pub fn tick(
    ev: &Event,
    observe: &str,
    input: String,
    deadline_ms: u64,
    next_at: u64,
) -> Vec<Command> {
    vec![
        Command::Probe(EffectSpec::probe(observe, input, deadline_ms)),
        Command::Timer {
            at: next_at,
            kind: EventKind::new(&ev.kind.tag, ""),
        },
    ]
}

/// The snapshot `ev` carries when it is the succeeded answer to this stream's `observe` probe.
pub fn answer<S: DeserializeOwned>(view: &Projection, ev: &Event, observe: &str) -> Option<S> {
    if ev.kind.tag != EFFECT_SUCCEEDED || !answers_observe(view, ev, observe) {
        return None;
    }
    serde_json::from_str(&ev.kind.body).ok()
}

/// The run `ev` reports when it is a `unit.ran` for a unit `task` started, with its key.
pub fn unit_ran(ev: &Event, task: &str) -> Option<(String, UnitRan)> {
    let ran = UnitRan::from_event_kind(&ev.kind)?;
    ran.key_for(task).map(|k| (k, ran))
}

/// One `Emit` of `after` under `tag` when it differs from `before`, then `acts` as effects.
pub fn commands<C: Serialize + PartialEq>(
    tag: EventKindTag,
    before: &C,
    after: &C,
    acts: Vec<EffectSpec>,
) -> Vec<Command> {
    let mut out = vec![];
    if before != after {
        out.push(Command::Emit(EventKind::new(
            tag,
            &serde_json::to_string(after).unwrap_or_default(),
        )));
    }
    out.extend(acts.into_iter().map(Command::Effect));
    out
}

/// The P1 answer path: when `ev` answers `observe`, `decide` over the carry under `state` and the
/// snapshot, with the pinned config; a config that did not resolve refuses, naming the key on the
/// wide event, and acts on nothing.
pub fn on_answer<S, C, K>(
    ctx: &Ctx,
    view: &Projection,
    ev: &Event,
    observe: &str,
    state: EventKindTag,
    config: &Result<K, String>,
    decide: impl FnOnce(&C, &S, u64, &K) -> (C, Vec<EffectSpec>),
) -> Vec<Command>
where
    S: DeserializeOwned,
    C: DeserializeOwned + Serialize + Default + PartialEq,
{
    on_answer_due(
        ctx,
        view,
        ev,
        observe,
        state,
        config,
        decide,
        |_, _, _, _| None,
    )
}

/// [`on_answer`], and a `Command::Due` at the time `due` gives from the carry `decide` returned,
/// the snapshot, now and the config.
#[allow(clippy::too_many_arguments)]
pub fn on_answer_due<S, C, K>(
    ctx: &Ctx,
    view: &Projection,
    ev: &Event,
    observe: &str,
    state: EventKindTag,
    config: &Result<K, String>,
    decide: impl FnOnce(&C, &S, u64, &K) -> (C, Vec<EffectSpec>),
    due: impl FnOnce(&C, &S, u64, &K) -> Option<u64>,
) -> Vec<Command>
where
    S: DeserializeOwned,
    C: DeserializeOwned + Serialize + Default + PartialEq,
{
    let Some(snap) = answer::<S>(view, ev, observe) else {
        return vec![];
    };
    let config = match config {
        Ok(c) => c,
        Err(e) => {
            ctx.event().set("config.refused", e.as_str());
            return vec![];
        }
    };
    let carry = carried::<C>(view, &ev.stream, state);
    let (next, acts) = decide(&carry, &snap, ev.at, config);
    let mut out = commands(state, &carry, &next, acts);
    out.extend(due(&next, &snap, ev.at, config).map(|at| Command::Due { at }));
    out
}

/// A calendar spec the module names as a literal; a literal that does not parse is a build bug.
pub fn calendar(spec: &str) -> Calendar {
    Calendar::parse(spec).unwrap_or_else(|e| panic!("calendar literal {spec:?}: {e}"))
}

/// `<UTC ISO> [watch:<tag>] <line>`, a line of a watch row's own log.
pub fn stamped(now_ms: u64, tag: &str, line: &str) -> String {
    format!(
        "{} [watch:{tag}] {line}",
        reconciler_engine::clock::iso_of(now_ms / 1000)
    )
}

/// A P2 transition table: `(from, on, to)` rows, every legal move and nothing else.
pub type Table<P> = &'static [(P, &'static str, P)];

/// `to` when `table` has the row `(from, on, to)`; otherwise a refusal naming the state.
pub fn transition<P: Copy + PartialEq + std::fmt::Debug>(
    table: Table<P>,
    task: &str,
    from: P,
    on: &str,
) -> Result<P, String> {
    table
        .iter()
        .find(|(f, o, _)| *f == from && *o == on)
        .map(|(_, _, to)| *to)
        .ok_or_else(|| format!("{task}: {on} refused in state {from:?}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Clone, Copy, Debug, PartialEq)]
    enum Phase {
        Idle,
        Running,
    }

    const TABLE: Table<Phase> = &[(Phase::Idle, "start", Phase::Running)];

    #[test_id(tmvjc3x)]
    #[test]
    fn a_transition_the_table_lacks_is_refused_naming_the_state() {
        assert_eq!(
            transition(TABLE, "t", Phase::Idle, "start"),
            Ok(Phase::Running)
        );
        let refused = transition(TABLE, "t", Phase::Running, "start").unwrap_err();
        assert!(refused.contains("Running"), "{refused}");
    }

    #[test_id(tk8xgvv)]
    #[test]
    fn an_unchanged_carry_emits_nothing_but_its_acts() {
        let act = EffectSpec::probe("x.observe", String::new(), 1);
        let same = commands("carry", &1u32, &1u32, vec![act.clone()]);
        assert!(matches!(same.as_slice(), [Command::Effect(_)]));
        let moved = commands("carry", &1u32, &2u32, vec![act]);
        assert!(matches!(
            moved.as_slice(),
            [Command::Emit(_), Command::Effect(_)]
        ));
    }
}
