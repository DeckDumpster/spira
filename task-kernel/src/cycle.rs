//! The P1 tick shape and the settings reads a row's cadence and build take.

use runtime::event::*;

use crate::answers::answers_observe;
use crate::Settings;

pub fn setting<S: Settings>(settings: &S, key: &str) -> Result<String, String> {
    settings.task_config().get(key).cloned().ok_or_else(|| {
        format!("{key} is not in the settings (no row of tasks::all() declares it) — refusing")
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
