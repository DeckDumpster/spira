//! The flow shared by the task groups: the transition table, the settings a row pins at boot,
//! the P1 tick ([`Cycle`]) and the commands of one decision.

use std::collections::BTreeMap;

use runtime::event::*;
use serde::de::DeserializeOwned;
use serde::Serialize;

use crate::answers::answers_observe;
use crate::Settings;

/// One legal edge of a task's state machine: in `from`, on `on`, the task moves to `to` and asks
/// for `effects`. A task's `TRANSITIONS` is the whole table; any (state, on) pair not in it is
/// refused naming the state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Transition<S: 'static> {
    pub from: S,
    pub on: &'static str,
    pub to: S,
    pub effects: &'static [&'static str],
}

/// Every key in `keys`, each read from the `Settings` the row is built with (`task_config`, as
/// `Settings::from_lookup` read it), never the process's own config door. The first key the
/// settings do not hold refuses, naming it; there is no default.
pub fn pinned(settings: &impl Settings, keys: &[&str]) -> Result<BTreeMap<String, String>, String> {
    keys.iter()
        .map(|k| setting(settings, k).map(|v| (k.to_string(), v)))
        .collect()
}

fn setting(settings: &impl Settings, key: &str) -> Result<String, String> {
    settings.task_config().get(key).cloned().ok_or_else(|| {
        format!("{key} is not in the settings (no row of a composed group declares it) — refusing")
    })
}

/// A cadence key in seconds, as milliseconds, read from `settings`. A value that is not a
/// positive integer refuses, naming the key.
pub fn cadence_ms(settings: &impl Settings, key: &str) -> Result<u64, String> {
    let raw = setting(settings, key)?;
    match raw.trim().parse::<u64>().map_err(|_| {
        format!("{key} must be a positive number of seconds, got {raw:?} — refusing")
    })? {
        0 => Err(format!(
            "{key} must be a positive number of seconds — refusing"
        )),
        s => Ok(s * 1000),
    }
}

/// [`cadence_ms`] for a row's `cadence_ms`, which cannot return an error: `check-config` has
/// already refused an unresolvable key at boot, so reaching the panic is a boot refusal.
pub fn cadence(settings: &impl Settings, key: &str) -> u64 {
    cadence_ms(settings, key).unwrap_or_else(|e| panic!("{e}"))
}

/// A row's `build`, which cannot return an error: the refusal is raised at boot, naming the task.
pub fn refuse<T>(task: &str, built: Result<T, String>) -> T {
    built.unwrap_or_else(|e| panic!("{task}: {e}"))
}

/// What a P1 task's tick probes: on `tick` on `stream`, one memory-only `observe` probe with
/// `deadline_ms`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Cycle {
    pub stream: &'static str,
    pub tick: EventKindTag,
    pub observe: &'static str,
    pub deadline_ms: u64,
}

impl Cycle {
    /// The P1 tick: on `tick`, the observe probe with `input` and the next tick `every_ms` on;
    /// on the probe's answer, `answer(body)`. Anything on another stream, and any other outcome,
    /// is ignored.
    pub fn handle(
        &self,
        every_ms: u64,
        view: &Projection,
        ev: &Event,
        input: impl FnOnce() -> String,
        answer: impl FnOnce(&str) -> Vec<Command>,
    ) -> Vec<Command> {
        self.handle_due(every_ms, view, ev, input, answer, |_| None)
    }

    /// [`Cycle::handle`], and a `Command::Due` at the time `due` gives from the probe's answer.
    pub fn handle_due(
        &self,
        every_ms: u64,
        view: &Projection,
        ev: &Event,
        input: impl FnOnce() -> String,
        answer: impl FnOnce(&str) -> Vec<Command>,
        due: impl FnOnce(&str) -> Option<u64>,
    ) -> Vec<Command> {
        let mut out = self.on_cause(view, ev, input, answer);
        if ev.stream.0 == self.stream && ev.kind.tag == self.tick {
            out.push(Command::Timer {
                at: ev.at + every_ms,
                kind: EventKind::new(self.tick, ""),
            });
        }
        if ev.stream.0 == self.stream
            && ev.kind.tag == EFFECT_SUCCEEDED
            && answers_observe(view, ev, self.observe)
        {
            out.extend(due(&ev.kind.body).map(|at| Command::Due { at }));
        }
        out
    }

    /// The tick of a task with no period: on `tick`, the observe probe with `input` and no timer;
    /// on the probe's answer, `answer(body)`. The next run comes from a wake or a `Command::Due`.
    pub fn on_cause(
        &self,
        view: &Projection,
        ev: &Event,
        input: impl FnOnce() -> String,
        answer: impl FnOnce(&str) -> Vec<Command>,
    ) -> Vec<Command> {
        if ev.stream.0 != self.stream {
            return vec![];
        }
        if ev.kind.tag == self.tick {
            return vec![Command::Probe(EffectSpec::probe(
                self.observe,
                input(),
                self.deadline_ms,
            ))];
        }
        if ev.kind.tag != EFFECT_SUCCEEDED || !answers_observe(view, ev, self.observe) {
            return vec![];
        }
        answer(&ev.kind.body)
    }
}

/// The commands for one decision: an Emit of the carry under `tag` only when it changed, then
/// each act as a journaled effect.
pub fn commands<C: Serialize + PartialEq>(
    before: &C,
    after: &C,
    tag: EventKindTag,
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

/// The snapshot `ev` carries when it is the succeeded answer to this stream's `observe` probe.
pub fn answer<S: DeserializeOwned>(view: &Projection, ev: &Event, observe: &str) -> Option<S> {
    if ev.kind.tag != EFFECT_SUCCEEDED || !answers_observe(view, ev, observe) {
        return None;
    }
    serde_json::from_str(&ev.kind.body).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fixture::{event, requested, show, view, Pins};

    const CYCLE: Cycle = Cycle {
        stream: "t.stream",
        tick: "t.tick",
        observe: "t.observe",
        deadline_ms: 9,
    };

    fn answer_to(observe: &str, tag: &str, body: &str) -> (Projection, Event) {
        let asked = requested("t.stream", "req", &EffectSpec::probe(observe, "", 9));
        let ev = event("t.stream", tag, body, 50, "ans", Some("req"));
        (view(&[asked, ev.clone()]), ev)
    }

    #[test_id(twg7eaa)]
    #[test]
    fn a_cadence_is_positive_seconds_in_milliseconds_and_anything_else_refuses_naming_the_key() {
        assert_eq!(cadence_ms(&Pins::of(&[("K", " 3 ")]), "K"), Ok(3_000));
        for bad in ["0", "-1", "soon", ""] {
            let why = cadence_ms(&Pins::of(&[("K", bad)]), "K").unwrap_err();
            assert!(
                why.contains("K must be a positive number"),
                "{bad:?}: {why}"
            );
        }
        assert!(cadence_ms(&Pins::of(&[]), "K")
            .unwrap_err()
            .contains("K is not in the settings"));
        assert_eq!(cadence(&Pins::of(&[("K", "2")]), "K"), 2_000);
    }

    #[test_id(t68vxy9)]
    #[test]
    fn pinned_refuses_on_the_first_key_the_settings_lack() {
        let s = Pins::of(&[("A", "1")]);
        assert_eq!(pinned(&s, &["A"]).unwrap()["A"], "1");
        assert!(pinned(&s, &["A", "B", "C"])
            .unwrap_err()
            .contains("B is not in the settings"));
    }

    #[test_id(twzb48z)]
    #[test]
    fn a_build_that_failed_refuses_naming_the_task() {
        assert_eq!(refuse("t", Ok::<_, String>(4)), 4);
        let panic =
            std::panic::catch_unwind(|| refuse::<u8>("task-x", Err("why".into()))).unwrap_err();
        assert_eq!(panic.downcast_ref::<String>().unwrap(), "task-x: why");
    }

    #[test_id(t8wpaos)]
    #[test]
    fn a_tick_probes_with_the_input_and_arms_the_next_tick_one_period_on() {
        let ev = event("t.stream", "t.tick", "", 1_000, "tick", None);
        let out = CYCLE.handle(
            500,
            &view(std::slice::from_ref(&ev)),
            &ev,
            || "in".into(),
            |_| vec![],
        );
        assert_eq!(
            show(&out),
            ["probe t.observe|t.observe|in|9", "timer 1500 t.tick "]
        );
        let out = CYCLE.on_cause(
            &view(std::slice::from_ref(&ev)),
            &ev,
            || "in".into(),
            |_| vec![],
        );
        assert_eq!(show(&out), ["probe t.observe|t.observe|in|9"]);
    }

    #[test_id(twp4v3c)]
    #[test]
    fn only_the_succeeded_observe_answer_on_this_stream_reaches_the_task() {
        let seen = |v: &Projection, ev: &Event| {
            CYCLE.on_cause(
                v,
                ev,
                || "in".into(),
                |b| vec![Command::Due { at: b.len() as u64 }],
            )
        };
        let (v, ev) = answer_to("t.observe", EFFECT_SUCCEEDED, "abc");
        assert_eq!(show(&seen(&v, &ev)), ["due 3"]);
        let (v, ev) = answer_to("t.observe", EFFECT_FAILED, "abc");
        assert!(seen(&v, &ev).is_empty());
        let (v, ev) = answer_to("t.write", EFFECT_SUCCEEDED, "abc");
        assert!(seen(&v, &ev).is_empty());
        let elsewhere = event("other", "t.tick", "", 1, "x", None);
        assert!(seen(&view(std::slice::from_ref(&elsewhere)), &elsewhere).is_empty());
    }

    #[test_id(tpdshau)]
    #[test]
    fn the_observe_answer_arms_the_due_time_the_task_reads_from_it() {
        let (v, ev) = answer_to("t.observe", EFFECT_SUCCEEDED, "abc");
        let out = CYCLE.handle_due(
            5,
            &v,
            &ev,
            || "in".into(),
            |_| vec![],
            |b| Some(b.len() as u64 * 100),
        );
        assert_eq!(show(&out), ["due 300"]);
        let (v, ev) = answer_to("t.write", EFFECT_SUCCEEDED, "abc");
        assert!(CYCLE
            .handle_due(5, &v, &ev, || "in".into(), |_| vec![], |_| Some(1))
            .is_empty());
    }

    #[test_id(tsatjmb)]
    #[test]
    fn a_snapshot_is_read_only_from_the_succeeded_answer_to_the_observe_probe() {
        let (v, ev) = answer_to("t.observe", EFFECT_SUCCEEDED, "[1,2]");
        assert_eq!(answer::<Vec<u8>>(&v, &ev, "t.observe"), Some(vec![1, 2]));
        assert_eq!(answer::<String>(&v, &ev, "t.observe"), None);
        assert_eq!(answer::<Vec<u8>>(&v, &ev, "t.other"), None);
        let (v, ev) = answer_to("t.observe", EFFECT_FAILED, "[1,2]");
        assert_eq!(answer::<Vec<u8>>(&v, &ev, "t.observe"), None);
    }

    #[test_id(t78hq92)]
    #[test]
    fn a_decision_emits_its_carry_only_when_it_changed() {
        assert!(commands(&1, &1, "t.state", vec![]).is_empty());
        let out = commands(&1, &2, "t.state", vec![EffectSpec::keyed("w", "k", "i", 1)]);
        assert_eq!(show(&out), ["emit t.state 2", "effect w|k|i|1"]);
    }

    #[test_id(tv7xyiw)]
    #[test]
    fn an_unchanged_carry_still_asks_for_its_effects() {
        let out = commands(&1, &1, "t.state", vec![EffectSpec::keyed("w", "k", "i", 1)]);
        assert_eq!(show(&out), ["effect w|k|i|1"]);
    }
}
