//! The shapes a P1 task is written in: its transition table, its tick-observe-answer cycle, the
//! commands of a decision, and the keys a row pins from the settings it is built with.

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
pub fn pinned(
    settings: &impl Settings,
    keys: &[&str],
) -> Result<BTreeMap<String, String>, String> {
    keys.iter()
        .map(|k| setting(settings, k).map(|v| (k.to_string(), v)))
        .collect()
}

fn setting(settings: &impl Settings, key: &str) -> Result<String, String> {
    settings.task_config().get(key).cloned().ok_or_else(|| {
        format!("{key} is not in the settings (no row of tasks::all() declares it) — refusing")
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

/// [`commands`] with the tag first.
pub fn commands_under<C: Serialize + PartialEq>(
    tag: EventKindTag,
    before: &C,
    after: &C,
    acts: Vec<EffectSpec>,
) -> Vec<Command> {
    commands(before, after, tag, acts)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    struct Pins(BTreeMap<String, String>);

    impl Settings for Pins {
        fn task_config(&self) -> &BTreeMap<String, String> {
            &self.0
        }
        fn run_dir(&self) -> &Path {
            Path::new("run")
        }
        fn repo_map(&self) -> &Path {
            Path::new("map")
        }
        fn wiki(&self) -> &Path {
            Path::new("wiki")
        }
    }

    fn pins(set: &[(&str, &str)]) -> Pins {
        Pins(set.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect())
    }

    #[test_id(texs14a)]
    #[test]
    fn a_cadence_key_is_positive_seconds_read_as_milliseconds() {
        let s = pins(&[("K", "60"), ("Z", "0"), ("W", "soon")]);
        assert_eq!(cadence_ms(&s, "K"), Ok(60_000));
        assert!(cadence_ms(&s, "Z").unwrap_err().contains("positive"));
        assert!(cadence_ms(&s, "W").unwrap_err().contains("\"soon\""));
        assert!(cadence_ms(&s, "absent").unwrap_err().contains("absent"));
    }

    #[test_id(tbh1t2v)]
    #[test]
    fn pinned_names_the_first_key_the_settings_lack() {
        let s = pins(&[("A", "1")]);
        assert_eq!(pinned(&s, &["A"]).unwrap()["A"], "1");
        assert!(pinned(&s, &["A", "B"]).unwrap_err().starts_with("B "));
    }

    #[test_id(t8apeok)]
    #[test]
    fn a_decision_emits_its_carry_only_when_the_carry_changed() {
        let same = commands(&1u8, &1u8, "t", vec![]);
        assert!(same.is_empty());
        let moved = commands(&1u8, &2u8, "t", vec![]);
        assert!(matches!(moved.as_slice(), [Command::Emit(k)] if k.tag == "t" && k.body == "2"));
    }
}
