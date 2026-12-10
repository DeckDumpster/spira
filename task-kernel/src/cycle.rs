//! The P1 tick shape and the settings reads a row's cadence and build take.

use runtime::event::*;

use crate::answers::answers_observe;
use crate::Settings;

pub fn setting<S: Settings>(settings: &S, key: &str) -> Result<String, String> {
    settings.task_config().get(key).cloned().ok_or_else(|| {
        format!("{key} is not in the settings (no row of a composed group declares it) — refusing")
    })
}

/// A cadence key in seconds, as milliseconds, read from `settings`. A value that is not a
/// positive integer refuses, naming the key.
pub fn cadence_ms<S: Settings>(settings: &S, key: &str) -> Result<u64, String> {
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
pub fn cadence<S: Settings>(settings: &S, key: &str) -> u64 {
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

    fn tick(at: u64) -> Event {
        event("t.stream", "t.tick", "", at, "tick", None)
    }

    fn answer_to(observe: &str, tag: &str, body: &str) -> (Projection, Event) {
        let asked = requested("t.stream", "req", &EffectSpec::probe(observe, "", 9));
        let ev = event("t.stream", tag, body, 50, "ans", Some("req"));
        (view(&[asked, ev.clone()]), ev)
    }

    fn said(body: &str) -> Vec<Command> {
        vec![Command::Due {
            at: body.len() as u64,
        }]
    }

    #[test_id(ti5t2wr)]
    #[test]
    fn a_tick_probes_with_the_input_and_arms_the_next_tick_one_period_on() {
        let ev = tick(1_000);
        let out = CYCLE.handle(
            500,
            &view(std::slice::from_ref(&ev)),
            &ev,
            || "in".into(),
            said,
        );
        assert_eq!(
            show(&out),
            ["probe t.observe|t.observe|in|9", "timer 1500 t.tick "]
        );
    }

    #[test_id(t8gv0zi)]
    #[test]
    fn a_task_with_no_period_probes_on_a_tick_and_arms_no_timer() {
        let ev = tick(1_000);
        let out = CYCLE.on_cause(&view(std::slice::from_ref(&ev)), &ev, || "in".into(), said);
        assert_eq!(show(&out), ["probe t.observe|t.observe|in|9"]);
    }

    #[test_id(t75zbbl)]
    #[test]
    fn an_event_on_another_stream_is_ignored() {
        let ev = event("other", "t.tick", "", 1, "x", None);
        assert!(CYCLE
            .handle(
                5,
                &view(std::slice::from_ref(&ev)),
                &ev,
                || "in".into(),
                said
            )
            .is_empty());
    }

    #[test_id(tdcen85)]
    #[test]
    fn the_observe_answer_is_handed_to_the_task_and_nothing_else_is() {
        let (v, ev) = answer_to("t.observe", EFFECT_SUCCEEDED, "abc");
        assert_eq!(
            show(&CYCLE.on_cause(&v, &ev, || "in".into(), said)),
            ["due 3"]
        );
        let (v, ev) = answer_to("t.observe", EFFECT_FAILED, "abc");
        assert!(CYCLE.on_cause(&v, &ev, || "in".into(), said).is_empty());
        let (v, ev) = answer_to("t.write", EFFECT_SUCCEEDED, "abc");
        assert!(CYCLE.on_cause(&v, &ev, || "in".into(), said).is_empty());
    }

    #[test_id(t786xxy)]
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
        let out = CYCLE.handle_due(5, &v, &ev, || "in".into(), |_| vec![], |_| Some(1));
        assert!(out.is_empty());
    }

    #[test_id(t582s5c)]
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

    #[test_id(tigssy3)]
    #[test]
    fn a_build_that_failed_refuses_naming_the_task() {
        assert_eq!(refuse("t", Ok::<_, String>(4)), 4);
        let caught = std::panic::catch_unwind(|| refuse::<u8>("task-x", Err("why".into())));
        let panic = caught.unwrap_err();
        assert_eq!(panic.downcast_ref::<String>().unwrap(), "task-x: why");
    }
}
