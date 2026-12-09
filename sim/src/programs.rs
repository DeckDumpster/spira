//! The double of the source programs the scheduler hosts: it answers the same messages at the same
//! boundary (`runtime::programs::Programs`), from a script, with no process and no socket.

use std::collections::VecDeque;
use std::sync::Mutex;

use runtime::programs::{Message, Programs, Reply};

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
}

/// One program, by name, answering from a script; an empty script answers `fallback`.
pub struct ProgramDouble {
    name: String,
    fallback: String,
    state: Mutex<State>,
}

impl ProgramDouble {
    pub fn new(name: &str, fallback: &str) -> Self {
        ProgramDouble {
            name: name.into(),
            fallback: fallback.into(),
            state: Mutex::default(),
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
            Some(Step::Withhold) | None => Reply::Answered(self.fallback.clone()),
        }
    }
}
