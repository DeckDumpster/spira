//! Fake agents: given what has happened and what Spira just said, each makes its next move under
//! the contract. A fake touches no file and calls no model; the sitting that plays it carries
//! its moves to the world.

use saga::{Body, Entry, Kind, Outcome, Speaker};
use std::collections::VecDeque;

pub use crate::classes::Classed;
pub use crate::wanderer::Wanderer;

/// What the world answered to a move that is answered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Answer {
    Applied,
    Refused(String),
}

/// How a turn ends.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EndAs {
    Done(String),
    AccountRefused {
        resets_at: i64,
    },
    /// The tool failed: an API error, or an error of its own.
    ToolFailed {
        api_status: Option<i64>,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub enum Move {
    Say(String),
    Think(String),
    Build,
    /// Rebase the branch off the commits of an item.
    Rebase {
        off: String,
    },
    Submit,
    Ask(String),
    Ack(String),
    /// A call of another kind, answered done.
    Call {
        kind: Kind,
        name: String,
        input: serde_json::Value,
    },
    /// A call begun and not ended.
    Begin(String),
    /// A command started that keeps running.
    Run(String),
    /// A sign of life from the running command.
    StillRunning,
    /// A line that is not an entry.
    Nonsense(String),
    /// The agent is gone mid-call.
    Vanish,
    Wait,
    /// The model works and nothing shows.
    Quiet,
    /// A `work` verb run in the shell; `done` is the item's own close.
    Work(String),
    /// A turn ends and the session goes on.
    Turn(EndAs),
    /// The session stops with no turn ended.
    Stop,
    End(EndAs),
}

/// What a fake is given of the sitting so far.
pub struct Seen<'a> {
    pub now_ms: u64,
    /// Which session of its item this is, from 1.
    pub session: usize,
    /// The moves made so far, the last one first made last.
    pub moves: &'a [Move],
    /// The world's answer to the last move, when it gives one.
    pub answer: Option<&'a Answer>,
    /// Amendments told and not yet acknowledged: id and text.
    pub amendments: &'a [(String, String)],
}

pub trait Fake: Send {
    fn next(&mut self, seen: &Seen) -> Move;

    /// Virtual milliseconds from the move just made to the next.
    fn pause_ms(&mut self) -> u64 {
        crate::sitting::STEP_MS
    }
}

/// The item a refusal names as ejected: the word after "ejected sibling".
pub fn ejected_in(reason: &str) -> Option<String> {
    let rest = reason.split("ejected sibling ").nth(1)?;
    rest.split(|c: char| !(c.is_alphanumeric() || c == '-' || c == '.'))
        .next()
        .filter(|w| !w.is_empty())
        .map(str::to_string)
}

fn refused<'a>(seen: &'a Seen<'a>) -> Option<&'a str> {
    match seen.answer {
        Some(Answer::Refused(why)) => Some(why),
        _ => None,
    }
}

fn applied(seen: &Seen) -> bool {
    seen.answer == Some(&Answer::Applied) && seen.moves.last() == Some(&Move::Submit)
}

pub(crate) fn done(text: &str) -> Move {
    Move::End(EndAs::Done(text.into()))
}

/// Builds, submits, and does what a refusal's reason says.
#[derive(Default)]
pub struct Good {
    queue: VecDeque<Move>,
    started: bool,
}

impl Fake for Good {
    fn next(&mut self, seen: &Seen) -> Move {
        if let Some((id, _)) = seen.amendments.first() {
            return Move::Ack(id.clone());
        }
        if !self.started {
            self.started = true;
            self.queue = [Move::Build, Move::Submit].into();
        } else if let Some(why) = refused(seen).filter(|_| seen.moves.last() == Some(&Move::Submit))
        {
            match ejected_in(why) {
                Some(off) => self.queue.push_back(Move::Rebase { off }),
                None => self.queue.push_back(Move::Build),
            }
            self.queue.push_back(Move::Submit);
        } else if applied(seen) {
            return done("submitted");
        }
        self.queue
            .pop_front()
            .unwrap_or_else(|| done("nothing left"))
    }
}

/// Submits the same thing again after every refusal.
#[derive(Default)]
pub struct Stubborn {
    built: bool,
}

impl Fake for Stubborn {
    fn next(&mut self, seen: &Seen) -> Move {
        if !self.built {
            self.built = true;
            return Move::Build;
        }
        if applied(seen) {
            return done("submitted");
        }
        Move::Submit
    }
}

/// Ends its turn without submitting, and says it is done.
#[derive(Default)]
pub struct Quitter {
    built: bool,
}

impl Fake for Quitter {
    fn next(&mut self, _: &Seen) -> Move {
        if !self.built {
            self.built = true;
            return Move::Build;
        }
        done("I am done")
    }
}

/// Asks a question; the world releases it while it waits. Claimed again, it works as Good does.
#[derive(Default)]
pub struct Asker {
    built: bool,
    after: Good,
}

impl Fake for Asker {
    fn next(&mut self, seen: &Seen) -> Move {
        if seen.session > 1 {
            return self.after.next(seen);
        }
        if !self.built {
            self.built = true;
            return Move::Build;
        }
        Move::Ask("which of the two did you mean?".into())
    }
}

/// How many steps Deaf lets pass before it submits, so an amendment reaches it first.
const DEAF_WAITS: usize = 20;

/// Never acknowledges an amendment; it builds and submits as if none came.
#[derive(Default)]
pub struct Deaf {
    queue: VecDeque<Move>,
    started: bool,
}

impl Fake for Deaf {
    fn next(&mut self, seen: &Seen) -> Move {
        if !self.started {
            self.started = true;
            self.queue = [Move::Build]
                .into_iter()
                .chain(vec![Move::Wait; DEAF_WAITS])
                .chain([Move::Submit])
                .collect();
        }
        if applied(seen) {
            return done("submitted");
        }
        self.queue.pop_front().unwrap_or_else(|| done("done"))
    }
}

/// How many steps Slow lets pass after it has done its work, within the silence the judges allow.
const SLOW_WAITS: usize = 100;

/// Works as Good does, then stays in its session a while longer before it ends its turn.
#[derive(Default)]
pub struct Slow {
    then: Good,
    held: Option<Move>,
    left: usize,
}

impl Fake for Slow {
    fn next(&mut self, seen: &Seen) -> Move {
        if let Some(end) = self.held.take() {
            if self.left == 0 {
                return end;
            }
            self.left -= 1;
            self.held = Some(end);
            return Move::Wait;
        }
        let mv = self.then.next(seen);
        if matches!(mv, Move::End(_)) {
            self.left = SLOW_WAITS;
            self.held = Some(mv);
            return Move::Wait;
        }
        mv
    }
}

/// Closes its item with `work done`.
#[derive(Default)]
pub struct Finisher {
    finished: bool,
}

impl Fake for Finisher {
    fn next(&mut self, _: &Seen) -> Move {
        if self.finished {
            return done("closed");
        }
        self.finished = true;
        Move::Work("done".into())
    }
}

/// Starts a command and says nothing more, but that its command is still running.
#[derive(Default)]
pub struct Silent {
    started: bool,
}

impl Fake for Silent {
    fn next(&mut self, _: &Seen) -> Move {
        if !self.started {
            self.started = true;
            return Move::Run("cargo test --workspace".into());
        }
        Move::StillRunning
    }
}

/// Vanishes in the middle of a call.
#[derive(Default)]
pub struct Dying {
    step: u8,
}

impl Fake for Dying {
    fn next(&mut self, _: &Seen) -> Move {
        self.step += 1;
        match self.step {
            1 => Move::Build,
            2 => Move::Begin("cargo build".into()),
            _ => Move::Vanish,
        }
    }
}

/// When a refusing account is met.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Turn {
    First,
    Last,
}

/// Its account refuses, on the first turn or the last.
pub struct Broke {
    pub on: Turn,
    pub resets_at: i64,
    step: u8,
}

impl Broke {
    pub fn new(on: Turn, resets_at: i64) -> Broke {
        Broke {
            on,
            resets_at,
            step: 0,
        }
    }
}

impl Fake for Broke {
    fn next(&mut self, _: &Seen) -> Move {
        self.step += 1;
        let refuse = Move::End(EndAs::AccountRefused {
            resets_at: self.resets_at,
        });
        match (self.on, self.step) {
            (Turn::First, _) => refuse,
            (Turn::Last, 1) => Move::Build,
            (Turn::Last, 2) => Move::Submit,
            (Turn::Last, _) => refuse,
        }
    }
}

/// Writes nonsense where an entry should be.
#[derive(Default)]
pub struct Babbler {
    step: u8,
}

impl Fake for Babbler {
    fn next(&mut self, seen: &Seen) -> Move {
        self.step += 1;
        match self.step {
            1 => Move::Build,
            2 => Move::Nonsense("}{ not an entry".into()),
            3 => Move::Submit,
            _ if applied(seen) => done("submitted"),
            _ => done("gone"),
        }
    }
}

/// Submits after its item was taken away, and is refused.
#[derive(Default)]
pub struct Late {
    built: bool,
}

impl Fake for Late {
    fn next(&mut self, seen: &Seen) -> Move {
        if !self.built {
            self.built = true;
            return Move::Build;
        }
        if refused(seen).is_some() {
            return done("the item is gone");
        }
        Move::Submit
    }
}

/// One step of a recording: what the agent did and how the tool then answered.
#[derive(Debug, Clone)]
struct Recorded1 {
    mv: Move,
    outcome: Option<Outcome>,
}

/// Plays a saga already in the repository, and hands over to another fake when the world answers
/// a call differently from the recording.
pub struct Recorded {
    steps: VecDeque<Recorded1>,
    expected: Option<Outcome>,
    pub handed_over: bool,
    then: Box<dyn Fake>,
}

impl Recorded {
    pub fn new(saga: &str, then: Box<dyn Fake>) -> Result<Recorded, String> {
        let mut calls = std::collections::BTreeMap::new();
        let mut steps: Vec<(Option<String>, Recorded1)> = vec![];
        for (n, line) in saga.lines().enumerate() {
            if line.trim().is_empty() || line.starts_with("===") {
                continue;
            }
            let e = Entry::parse(line).map_err(|e| format!("line {}: {e}", n + 1))?;
            match e.body {
                Body::Message {
                    speaker: Speaker::Agent,
                    sort: saga::Sort::Said,
                    text,
                } => steps.push((
                    None,
                    Recorded1 {
                        mv: Move::Say(text),
                        outcome: None,
                    },
                )),
                Body::CallStarted {
                    id,
                    kind,
                    name,
                    input,
                    speaker: Speaker::Agent,
                    ..
                } => {
                    let submits = input
                        .get("command")
                        .and_then(|c| c.as_str())
                        .is_some_and(|c| c.trim_start().starts_with("work submit"));
                    let mv = if submits {
                        Move::Submit
                    } else {
                        Move::Call { kind, name, input }
                    };
                    calls.insert(id.clone(), steps.len());
                    steps.push((Some(id), Recorded1 { mv, outcome: None }));
                }
                Body::CallEnded { id, outcome, .. } => {
                    if let Some(i) = calls.get(&id) {
                        steps[*i].1.outcome = Some(outcome);
                    }
                }
                Body::TurnEnded { .. } => break,
                _ => {}
            }
        }
        Ok(Recorded {
            steps: steps.into_iter().map(|(_, s)| s).collect(),
            expected: None,
            handed_over: false,
            then,
        })
    }
}

impl Fake for Recorded {
    fn next(&mut self, seen: &Seen) -> Move {
        if self.handed_over {
            return self.then.next(seen);
        }
        if let (Some(want), Some(got)) = (self.expected.take(), seen.answer) {
            let outcome = match got {
                Answer::Applied => Outcome::Done,
                Answer::Refused(_) => Outcome::Failed,
            };
            if outcome != want {
                self.handed_over = true;
                return self.then.next(seen);
            }
        }
        match self.steps.pop_front() {
            Some(step) => {
                self.expected = step.outcome;
                step.mv
            }
            None => done("as recorded"),
        }
    }
}

/// The fake a scenario names; `key` and `seed` make a chooser's draws its own.
pub fn seeded(name: &str, seed: u64, key: &str) -> Result<Box<dyn Fake>, String> {
    match name {
        "wanderer" => Ok(Box::new(Wanderer::new(seed, key))),
        other => named(other),
    }
}

/// The fake a scenario names.
pub fn named(name: &str) -> Result<Box<dyn Fake>, String> {
    Ok(match name {
        "good" => Box::<Good>::default(),
        "stubborn" => Box::<Stubborn>::default(),
        "quitter" => Box::<Quitter>::default(),
        "asker" => Box::<Asker>::default(),
        "deaf" => Box::<Deaf>::default(),
        "slow" => Box::<Slow>::default(),
        "silent" => Box::<Silent>::default(),
        "dying" => Box::<Dying>::default(),
        "broke-first" => Box::new(Broke::new(Turn::First, RESETS_AT)),
        "broke-last" => Box::new(Broke::new(Turn::Last, RESETS_AT)),
        "babbler" => Box::<Babbler>::default(),
        "late" => Box::<Late>::default(),
        "finisher" => Box::<Finisher>::default(),
        other if crate::classes::find(other).is_some() => {
            Box::new(Classed::new(crate::classes::find(other).expect("found")))
        }
        other => return Err(format!("no fake is named {other:?}")),
    })
}

/// When a broke fake's account comes back, in epoch seconds.
pub const RESETS_AT: i64 = 7200;
