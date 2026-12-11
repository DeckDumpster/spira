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

use crate::answers::{answers_observe, carried};
use crate::time::iso8601;

/// The tick's commands: the observe probe, then the next tick at `next_at`.
pub fn tick(
    ev: &Event,
    observe: &str,
    input: String,
    deadline_ms: u64,
    next_at: u64,
) -> Vec<Command> {
    let mut cmds = probe(observe, input, deadline_ms);
    cmds.push(Command::Timer {
        at: next_at,
        kind: EventKind::new(&ev.kind.tag, ""),
    });
    cmds
}

/// The tick of a row with no period: the observe probe and no timer. Its next run comes from a cause or a `Command::Due`.
pub fn probe(observe: &str, input: String, deadline_ms: u64) -> Vec<Command> {
    vec![Command::Probe(EffectSpec::probe(
        observe,
        input,
        deadline_ms,
    ))]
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
    format!("{} [watch:{tag}] {line}", iso8601(now_ms / 1000))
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
    use crate::fixture::{event, requested, show, view};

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

    #[test_id(tdzb3ik)]
    #[test]
    fn a_transition_the_table_has_is_taken_from_the_state_it_names_only() {
        const MANY: Table<Phase> = &[
            (Phase::Idle, "start", Phase::Running),
            (Phase::Running, "stop", Phase::Idle),
        ];
        assert_eq!(
            transition(MANY, "t", Phase::Running, "stop"),
            Ok(Phase::Idle)
        );
        assert_eq!(
            transition(MANY, "t", Phase::Idle, "stop"),
            Err("t: stop refused in state Idle".to_string())
        );
    }

    #[test_id(two83x1)]
    #[test]
    fn a_tick_probes_then_arms_the_next_tick_under_the_tag_it_was_woken_with() {
        let ev = event("s", "t.tick", "boot", 5, "e", None);
        let out = tick(&ev, "t.observe", "in".into(), 9, 700);
        assert_eq!(
            show(&out),
            ["probe t.observe|t.observe|in|9", "timer 700 t.tick "]
        );
        assert_eq!(
            show(&probe("t.observe", "in".into(), 9)),
            ["probe t.observe|t.observe|in|9"]
        );
    }

    fn answered(tag: &str, body: &str, observe: &str) -> (Projection, Event) {
        let asked = requested("s", "req", &EffectSpec::probe(observe, "", 1));
        let ev = event("s", tag, body, 50, "ans", Some("req"));
        (view(&[asked, ev.clone()]), ev)
    }

    #[test_id(tada6pj)]
    #[test]
    fn a_snapshot_is_read_from_the_succeeded_answer_to_this_observe_only() {
        let (v, ev) = answered(EFFECT_SUCCEEDED, "[3]", "t.observe");
        assert_eq!(answer::<Vec<u8>>(&v, &ev, "t.observe"), Some(vec![3]));
        assert_eq!(answer::<Vec<u8>>(&v, &ev, "t.write"), None);
        let (v, ev) = answered(EFFECT_FAILED, "[3]", "t.observe");
        assert_eq!(answer::<Vec<u8>>(&v, &ev, "t.observe"), None);
    }

    #[test_id(t4ifr6p)]
    #[test]
    fn a_unit_ran_is_the_tasks_when_the_unit_was_started_under_its_name() {
        use runtime::units::{Exit, UnitHandle};
        let ran = UnitRan {
            handle: UnitHandle::of("mine", "leg").unwrap(),
            exit: Exit::Code(0),
            duration_ms: 1,
        };
        let ev = event(
            "s",
            runtime::units::UNIT_RAN,
            &ran.event_kind().body,
            1,
            "e",
            None,
        );
        assert_eq!(unit_ran(&ev, "mine").unwrap().0, "leg");
        assert!(unit_ran(&ev, "yours").is_none());
        assert!(unit_ran(&event("s", "t.tick", "", 1, "e", None), "mine").is_none());
    }

    #[allow(clippy::ptr_arg)]
    fn decide(carry: &u32, snap: &u32, _now: u64, k: &String) -> (u32, Vec<EffectSpec>) {
        (
            carry + snap,
            vec![EffectSpec::keyed("t.write", "k", k.clone(), 4)],
        )
    }

    fn answer_path(config: Result<String, String>, carried: Option<u32>) -> Vec<String> {
        let asked = requested("s", "req", &EffectSpec::probe("t.observe", "", 1));
        let ev = event("s", EFFECT_SUCCEEDED, "5", 50, "ans", Some("req"));
        let mut events = vec![];
        if let Some(n) = carried {
            events.push(event("s", "t.state", &n.to_string(), 1, "state", None));
        }
        events.extend([asked, ev.clone()]);
        let all = view(&events);
        let ctx = Ctx::new(50, 1);
        show(&on_answer_due(
            &ctx,
            &all,
            &ev,
            "t.observe",
            "t.state",
            &config,
            decide,
            |c, _, now, _| Some(now + u64::from(*c)),
        ))
    }

    #[test_id(tbt0sfz)]
    #[test]
    fn an_answer_moves_the_carry_acts_under_the_config_and_arms_the_due_time() {
        assert_eq!(
            answer_path(Ok("cfg".into()), Some(2)),
            ["emit t.state 7", "effect t.write|k|cfg|4", "due 57"]
        );
        assert_eq!(answer_path(Ok("cfg".into()), None)[0], "emit t.state 5");
    }

    #[test_id(tkthjic)]
    #[test]
    fn a_config_that_did_not_resolve_refuses_the_answer_and_acts_on_nothing() {
        assert!(answer_path(Err("K is missing".into()), Some(2)).is_empty());
    }

    #[test_id(tr97ygj)]
    #[test]
    fn an_answer_that_is_not_this_tasks_snapshot_decides_nothing() {
        let (v, ev) = answered(EFFECT_FAILED, "5", "t.observe");
        let out = on_answer(
            &Ctx::new(1, 1),
            &v,
            &ev,
            "t.observe",
            "t.state",
            &Ok("c".to_string()),
            decide,
        );
        assert!(out.is_empty());
    }

    #[test_id(tbina55)]
    #[test]
    fn a_calendar_literal_parses_and_one_that_does_not_is_a_build_bug() {
        assert_eq!(calendar("*-*-* 04:20:00").next_after(0), 15_600_000);
        assert!(std::panic::catch_unwind(|| calendar("never")).is_err());
    }

    #[test_id(t0ba6gp)]
    #[test]
    fn a_watch_line_is_stamped_with_the_utc_time_and_the_row_tag() {
        assert_eq!(
            stamped(1_709_164_800_999, "t", "hello"),
            "2024-02-29T00:00:00Z [watch:t] hello"
        );
    }
}
