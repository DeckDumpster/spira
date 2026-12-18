//! Effect doubles: the runner a simulated host answers effects with. A name with no double is
//! refused with the production runner's own text, so the handler sees what it would see live.

use std::collections::BTreeMap;
use std::sync::Mutex;

use std::sync::Arc;

use runtime::host::EffectRunner;
use runtime::ports::{Clock, VirtualClock};
use runtime::EffectSpec;

use crate::weather::{Failure, Weather};

/// How long after the asker gave up a late answer arrives.
pub const LATE_MS: u64 = 45_000;

pub type Double = Box<dyn Fn(&str) -> Result<String, String> + Send + Sync>;

#[derive(Default)]
pub struct Doubles {
    by_name: BTreeMap<String, Double>,
    asked: Mutex<Vec<String>>,
    weather: Option<(Arc<Weather>, VirtualClock)>,
    late: Mutex<Vec<(u64, String, String)>>,
}

impl Doubles {
    pub fn double(
        mut self,
        name: &str,
        f: impl Fn(&str) -> Result<String, String> + Send + Sync + 'static,
    ) -> Self {
        self.by_name.insert(name.into(), Box::new(f));
        self
    }

    /// Answers under `weather`, read on `clock`: an ask may be refused, unanswered, answered
    /// after the work was done and lost, or answered late. Unit effects are never asked of it.
    pub fn under(mut self, weather: Arc<Weather>, clock: VirtualClock) -> Self {
        self.weather = Some((weather, clock));
        self
    }

    /// The answers that come after their asker gave up and went on, due by `now`: effect key and answer.
    pub fn take_late(&self, now: u64) -> Vec<(String, String)> {
        let mut held = self.late.lock().unwrap_or_else(|e| e.into_inner());
        let (due, later): (Vec<_>, Vec<_>) = held.drain(..).partition(|(at, ..)| *at <= now);
        *held = later;
        due.into_iter()
            .map(|(_, key, answer)| (key, answer))
            .collect()
    }

    fn answer(&self, spec: &EffectSpec) -> Result<String, String> {
        match self.by_name.get(&spec.name) {
            Some(f) => f(&spec.input),
            None => Err(format!("no runner for effect {}", spec.name)),
        }
    }

    /// Every effect name this runner has a double for, sorted.
    pub fn names(&self) -> Vec<String> {
        self.by_name.keys().cloned().collect()
    }

    /// Every effect name asked for, in the order it was run.
    pub fn asked(&self) -> Vec<String> {
        self.asked.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
}

impl EffectRunner for Doubles {
    fn run(&self, key: &str, spec: &EffectSpec) -> Result<String, String> {
        self.asked
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(spec.name.clone());
        let Some((weather, clock)) = self
            .weather
            .as_ref()
            .filter(|_| !spec.name.starts_with("unit."))
        else {
            return self.answer(spec);
        };
        let name = &spec.name;
        match weather.effect(name, clock.now_ms()) {
            Some(Failure::Refused) => Err(format!(
                "{name}: refused: the service is not accepting requests"
            )),
            Some(Failure::NoAnswer) => Err(format!("{name}: timed out waiting for an answer")),
            Some(Failure::AnswerLost) => {
                self.answer(spec)?;
                Err(format!("{name}: connection reset before the answer"))
            }
            Some(Failure::LateAnswer) => {
                let answer = self.answer(spec)?;
                let due = clock.now_ms() + LATE_MS;
                self.late
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .push((due, key.into(), answer));
                Err(format!("{name}: deadline exceeded"))
            }
            _ => self.answer(spec),
        }
    }
}

/// The quiet world: every effect in `effects` succeeds with an empty object, any other is
/// refused. An act does nothing; an observe whose snapshot needs fields reads as no answer, so
/// the task stays idle. A scenario that needs a world replaces the doubles it cares about.
pub fn quiet_world<'a>(effects: impl IntoIterator<Item = &'a str>) -> Doubles {
    effects.into_iter().fold(Doubles::default(), |d, name| {
        d.double(name, |_| Ok("{}".to_string()))
    })
}
