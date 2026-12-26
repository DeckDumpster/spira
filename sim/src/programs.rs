//! The double of the source programs the scheduler hosts: it answers the same messages at the same
//! boundary (`runtime::programs::Programs`), from a script, with no process and no socket.

use std::collections::{BTreeMap, VecDeque};
use std::path::Path;
use std::sync::Mutex;

use runtime::programs::{declared, Declaration, Message, Programs, Published, Reply};

/// What the program does with the next message.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Step {
    /// Answers with this body.
    Answer(String),
    /// Exits with this status, which fails the message it was sent.
    Exit(String),
    /// Does not answer yet: the message waits, and virtual time with it, until [`ProgramDouble::release`].
    Withhold,
}

#[derive(Default)]
struct State {
    script: VecDeque<Step>,
    asked: Vec<Message>,
    started: u32,
    running: bool,
    /// The facts answered from no script and no declared default.
    undeclared: Vec<String>,
    /// What it says unasked, by the virtual time it says it.
    publishing: VecDeque<(u64, Published)>,
}

/// One program, by name, answering from a script; an empty script answers the fact's default, or
/// `fallback` when it has none.
pub struct ProgramDouble {
    name: String,
    fallback: String,
    defaults: BTreeMap<String, String>,
    effects: Vec<String>,
    /// A resident program is running from the start, and once it has exited answers nothing until
    /// [`ProgramDouble::restart`].
    resident: bool,
    state: Mutex<State>,
}

impl ProgramDouble {
    pub fn new(name: &str, fallback: &str) -> Self {
        ProgramDouble {
            name: name.into(),
            fallback: fallback.into(),
            defaults: BTreeMap::new(),
            effects: vec![],
            resident: false,
            state: Mutex::default(),
        }
    }

    /// The double of the program `declaration` ships: each of its facts and effects answers its default answer.
    pub fn declared(declaration: &Declaration) -> Self {
        let mut double = ProgramDouble::new(&declaration.program, "");
        double.defaults = declaration.default_answers.clone();
        double.effects = declaration.effects.clone();
        if declaration.resident.is_some() {
            double.resident = true;
            *double.state() = State {
                running: true,
                started: 1,
                ..State::default()
            };
        }
        double
    }

    /// Answers the next message with `step`.
    pub fn push(&self, step: Step) {
        self.state().script.push_back(step);
    }

    /// Says `event` unasked at virtual time `at_ms`.
    pub fn publishing(self, at_ms: u64, event: Published) -> Self {
        self.publish(at_ms, event);
        self
    }

    /// [`ProgramDouble::publishing`] on a double already shared.
    pub fn publish(&self, at_ms: u64, event: Published) {
        let mut state = self.state();
        let at = state
            .publishing
            .iter()
            .take_while(|(t, _)| *t <= at_ms)
            .count();
        state.publishing.insert(at, (at_ms, event));
    }

    /// Starts a resident program that has exited.
    pub fn restart(&self) {
        let mut state = self.state();
        if !state.running {
            state.running = true;
            state.started += 1;
        }
    }

    pub fn then(self, step: Step) -> Self {
        self.state().script.push_back(step);
        self
    }

    /// Lets the withheld message be answered by the step after the [`Step::Withhold`].
    pub fn release(&self) {
        let mut state = self.state();
        if state.script.front() == Some(&Step::Withhold) {
            state.script.pop_front();
        }
    }

    /// Every message it has been sent, in order.
    pub fn asked(&self) -> Vec<Message> {
        self.state().asked.clone()
    }

    /// The facts it answered with no declared default, each once, in order.
    pub fn undeclared(&self) -> Vec<String> {
        let mut seen = vec![];
        for fact in self.state().undeclared.iter() {
            if !seen.contains(fact) {
                seen.push(fact.clone());
            }
        }
        seen
    }

    /// How many times it has been started.
    pub fn started(&self) -> u32 {
        self.state().started
    }

    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }
}

impl Programs for ProgramDouble {
    fn names(&self) -> Vec<String> {
        vec![self.name.clone()]
    }

    fn ask(&self, message: &Message) -> Reply {
        let mut state = self.state();
        if state.script.front() == Some(&Step::Withhold) {
            return Reply::Withheld;
        }
        if self.resident && !state.running {
            return Reply::Failed(format!("{} is not running", self.name));
        }
        if !state.running {
            state.running = true;
            state.started += 1;
        }
        state.asked.push(message.clone());
        match state.script.pop_front() {
            Some(Step::Exit(status)) => {
                state.running = false;
                Reply::Failed(format!("{} exited: {status}", self.name))
            }
            Some(Step::Answer(body)) => Reply::Answered(body),
            Some(Step::Withhold) | None => {
                Reply::Answered(match self.defaults.get(&message.fact) {
                    Some(declared) => declared.clone(),
                    None => {
                        state.undeclared.push(message.fact.clone());
                        self.fallback.clone()
                    }
                })
            }
        }
    }

    fn published_at(&self) -> Option<u64> {
        let state = self.state();
        state
            .running
            .then(|| state.publishing.front().map(|(at, _)| *at))
            .flatten()
    }

    fn take_published(&self, now_ms: u64) -> Vec<(u64, Published)> {
        let mut state = self.state();
        if !state.running {
            return vec![];
        }
        let due = state
            .publishing
            .iter()
            .take_while(|(at, _)| *at <= now_ms)
            .count();
        state.publishing.drain(..due).collect()
    }
}

/// The doubles of every program a tree ships, by name: the host's [`Programs`] with no process.
pub struct ShippedPrograms(BTreeMap<String, ProgramDouble>);

impl ProgramDouble {
    fn runs(&self, name: &str) -> bool {
        self.effects.iter().any(|e| e == name)
    }
}

impl ShippedPrograms {
    /// The programs whose declarations sit in the directories under `root`.
    pub fn of(root: &Path) -> Result<Self, String> {
        Ok(ShippedPrograms(
            declared(root)?
                .iter()
                .map(|d| (d.program.clone(), ProgramDouble::declared(d)))
                .collect(),
        ))
    }

    /// The programs of the nearest directory at or above `start` that ships any.
    pub fn above(start: &Path) -> Result<Self, String> {
        for dir in start.ancestors().take(4).filter(|d| d.is_dir()) {
            let found = Self::of(dir)?;
            if !found.0.is_empty() {
                return Ok(found);
            }
        }
        Err(format!(
            "no program declaration at or above {}",
            start.display()
        ))
    }

    /// Every request answered with no declared default, as (program, fact), each once.
    pub fn undeclared(&self) -> Vec<(String, String)> {
        self.0
            .iter()
            .flat_map(|(name, p)| p.undeclared().into_iter().map(move |f| (name.clone(), f)))
            .collect()
    }

    pub fn program(&self, name: &str) -> Option<&ProgramDouble> {
        self.0.get(name)
    }

    /// These programs, running none of `answered`: a world that answers those effects with
    /// doubles of its own keeps them.
    pub fn without(mut self, answered: &[&str]) -> Self {
        for program in self.0.values_mut() {
            program.effects.retain(|e| !answered.contains(&e.as_str()));
        }
        self
    }
}

impl Programs for ShippedPrograms {
    fn names(&self) -> Vec<String> {
        self.0.keys().cloned().collect()
    }

    fn runs(&self, program: &str, name: &str) -> bool {
        self.0.get(program).is_some_and(|p| p.runs(name))
    }

    fn ask(&self, message: &Message) -> Reply {
        match self.0.get(&message.program) {
            Some(program) => program.ask(message),
            None => Reply::Failed(format!("no program {} is hosted", message.program)),
        }
    }

    fn published_at(&self) -> Option<u64> {
        self.0.values().filter_map(Programs::published_at).min()
    }

    fn take_published(&self, now_ms: u64) -> Vec<(u64, Published)> {
        let mut due: Vec<_> = self
            .0
            .values()
            .flat_map(|p| p.take_published(now_ms))
            .collect();
        due.sort_by_key(|(at, _)| *at);
        due
    }
}

#[cfg(test)]
mod tests {
    use runtime::event::EffectSpec;
    use runtime::programs::{effect_name, route};

    use super::*;

    fn fixture() -> testkit::TempDir {
        let root = testkit::TempDir::new("shipped-programs");
        let dir = root.path().join("source-fixture");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("program.json"),
            r#"{"program":"fixture-source","facts":["fixture.fact"],"default_answers":{"fixture.fact":"scripted"}}"#,
        )
        .unwrap();
        root
    }

    #[test_id(thzqdug)]
    #[test]
    fn a_program_known_only_by_a_declaration_directory_answers_what_a_decider_asks_it_by_name() {
        let root = fixture();
        let programs = ShippedPrograms::of(root.path()).unwrap();
        assert_eq!(programs.names(), ["fixture-source"]);
        let spec = EffectSpec {
            name: effect_name("fixture-source", "fixture.fact"),
            input: String::new(),
            deadline_ms: 1_000,
            key: String::new(),
        };
        let message = route(&programs, &spec, 5).expect("the declaration names the program");
        assert_eq!(programs.ask(&message), Reply::Answered("scripted".into()));
        assert_eq!(
            programs.program("fixture-source").unwrap().asked(),
            [message]
        );
    }

    #[test_id(tfx5q9v)]
    #[test]
    fn a_program_that_declares_an_effect_answers_it_by_the_effects_own_name_and_keeps_its_deadline()
    {
        let root = testkit::TempDir::new("worker-double");
        let dir = root.path().join("worker-fixture");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("program.json"),
            r#"{"program":"fixture-worker","effects":["task.act"],"default_answers":{"task.act":"done"}}"#,
        )
        .unwrap();
        let programs = ShippedPrograms::of(root.path()).unwrap();
        let spec = EffectSpec {
            name: "task.act".into(),
            input: "in".into(),
            deadline_ms: 300_000,
            key: String::new(),
        };
        let message = route(&programs, &spec, 5).expect("the program declares the effect");
        assert_eq!(
            (message.fact.as_str(), message.deadline_ms),
            ("task.act", 300_000)
        );
        assert_eq!(programs.ask(&message), Reply::Answered("done".into()));
        let other = EffectSpec {
            name: "task.other".into(),
            ..spec.clone()
        };
        assert!(route(&programs, &other, 5).is_none());
        let kept = ShippedPrograms::of(root.path())
            .unwrap()
            .without(&["task.act"]);
        assert!(route(&kept, &spec, 5).is_none());
    }

    #[test_id(ti8fxqm)]
    #[test]
    fn a_search_climbs_to_the_tree_that_ships_programs_and_a_message_for_one_it_does_not_ship_fails_naming_it(
    ) {
        let root = fixture();
        let programs = ShippedPrograms::above(&root.path().join("source-fixture")).unwrap();
        let message = Message {
            program: "absent".into(),
            fact: "f".into(),
            input: String::new(),
            now_ms: 0,
            deadline_ms: 1,
        };
        assert!(matches!(programs.ask(&message), Reply::Failed(why) if why.contains("absent")));
    }

    #[test_id(tom9vzt)]
    #[test]
    fn a_search_stops_at_the_nearest_tree_that_ships_programs_and_errs_where_none_does() {
        let root = fixture();
        let inner = root.path().join("deep");
        std::fs::create_dir_all(inner.join("source-inner")).unwrap();
        std::fs::write(
            inner.join("source-inner/program.json"),
            r#"{"program":"inner-source","facts":[]}"#,
        )
        .unwrap();
        let nearest = ShippedPrograms::above(&inner.join("source-inner")).unwrap();
        assert_eq!(nearest.names(), ["inner-source"]);
        let bare = testkit::TempDir::new("no-programs");
        // Deep enough that the search ends inside what this test made.
        let start = bare.path().join("a/b/c");
        std::fs::create_dir_all(&start).unwrap();
        let why = ShippedPrograms::above(&start).err().unwrap();
        assert!(why.contains("no program declaration"), "{why}");
    }

    #[test_id(t2ldk8s)]
    #[test]
    fn a_request_with_no_declared_default_is_recorded_and_a_declared_one_is_not() {
        let root = testkit::TempDir::new("undeclared-answers");
        let dir = root.path().join("worker-fixture");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("program.json"),
            r#"{"program":"fixture-worker","effects":["task.act","task.bare"],"default_answers":{"task.act":"done"}}"#,
        )
        .unwrap();
        let programs = ShippedPrograms::of(root.path()).unwrap();
        let ask = |name: &str| {
            let spec = EffectSpec {
                name: name.into(),
                input: String::new(),
                deadline_ms: 1_000,
                key: String::new(),
            };
            programs.ask(&route(&programs, &spec, 5).expect("a declared effect"))
        };
        assert_eq!(ask("task.act"), Reply::Answered("done".into()));
        assert!(programs.undeclared().is_empty());
        assert_eq!(ask("task.bare"), Reply::Answered(String::new()));
        assert_eq!(
            programs.undeclared(),
            [("fixture-worker".to_string(), "task.bare".to_string())]
        );
    }
}
