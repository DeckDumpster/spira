//! Effect doubles: the runner a simulated host answers effects with. A name with no double is
//! refused with the production runner's own text, so the handler sees what it would see live.

use std::collections::BTreeMap;
use std::sync::Mutex;

use std::sync::Arc;

use runtime::host::EffectRunner;
use runtime::ports::{Clock, VirtualClock};
use runtime::EffectSpec;

use crate::weather::{Failure, Weather};

pub type Double = Box<dyn Fn(&str) -> Result<String, String> + Send + Sync>;

#[derive(Default)]
pub struct Doubles {
    by_name: BTreeMap<String, Double>,
    asked: Mutex<Vec<String>>,
    weather: Option<(Arc<Weather>, VirtualClock)>,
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
    fn run(&self, _key: &str, spec: &EffectSpec) -> Result<String, String> {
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
                weather.leave_stale(name, self.answer(spec)?);
                Err(format!("{name}: deadline exceeded"))
            }
            _ => {
                let fresh = self.answer(spec);
                match weather.take_stale(name) {
                    Some(stale) if fresh.is_ok() => Ok(stale),
                    _ => fresh,
                }
            }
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
