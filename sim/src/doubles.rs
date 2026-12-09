//! Effect doubles: the runner a simulated host answers effects with. A name with no double is
//! refused with the production runner's own text, so the handler sees what it would see live.

use std::collections::BTreeMap;
use std::sync::Mutex;

use runtime::host::EffectRunner;
use runtime::EffectSpec;

pub type Double = Box<dyn Fn(&str) -> Result<String, String> + Send + Sync>;

#[derive(Default)]
pub struct Doubles {
    by_name: BTreeMap<String, Double>,
    asked: Mutex<Vec<String>>,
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
        match self.by_name.get(&spec.name) {
            Some(f) => f(&spec.input),
            None => Err(format!("no runner for effect {}", spec.name)),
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

#[cfg(test)]
mod tests {
    use super::*;

    fn ask(d: &Doubles, name: &str) -> Result<String, String> {
        d.run(
            "k",
            &EffectSpec {
                name: name.into(),
                input: String::new(),
                deadline_ms: 0,
                key: "k".into(),
            },
        )
    }

    #[test_id(t621o06)]
    #[test]
    fn quiet_world_answers_an_empty_object_for_a_declared_effect_and_refuses_any_other() {
        let d = quiet_world(["fixture.never.listed.before"]);
        assert_eq!(ask(&d, "fixture.never.listed.before"), Ok("{}".into()));
        assert_eq!(
            ask(&d, "in.no.row"),
            Err("no runner for effect in.no.row".into())
        );
    }
}
