//! The row contract: six parts, one trait. [`Parts`] is the same contract assembled from closures
//! where a part may be absent, so registration can refuse a row for the part it lacks.

use std::fmt;

use serde_json::Value;

use super::record::Awaiting;

/// What a row sees of its resource. An unreadable actual value is never a zero gap.
#[derive(Clone, Debug, PartialEq)]
pub enum Observation {
    Known(Value),
    /// Not looked at: the pass may not act, or has nothing to read under.
    Unknown(String),
    /// Looked at and not answered; one that stands past grace is handed on.
    Unreadable(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Judgement {
    Effective,
    Ineffectual,
}

/// What a step did: its name, the gap it expects to leave and how long until that can be judged.
#[derive(Clone, Debug, PartialEq)]
pub struct Stepped {
    pub label: String,
    pub expected_gap: f64,
    pub horizon_ms: u64,
}

/// What wakes a row: store key prefixes, files, units and forge kinds it reads. A row whose
/// resource nothing announces a change of says so with `backstop`, and runs on the backstop alone.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Reads {
    pub prefixes: Vec<String>,
    pub files: Vec<String>,
    pub units: Vec<String>,
    pub forge: Vec<String>,
    pub backstop: bool,
}

impl Reads {
    pub fn backstop_only() -> Reads {
        Reads {
            backstop: true,
            ..Reads::default()
        }
    }

    pub fn is_empty(&self) -> bool {
        self.prefixes.is_empty()
            && self.files.is_empty()
            && self.units.is_empty()
            && self.forge.is_empty()
    }
}

pub trait Row: Send {
    fn name(&self) -> &str;
    /// What the resource should be; `None` when it cannot be read.
    fn desired(&self) -> Option<Value>;
    fn observe(&self) -> Observation;
    /// Zero when satisfied; larger is further off. Anything negative or not finite reads as unknown.
    fn gap(&self, desired: &Value, observed: &Value) -> f64;
    /// The resource the step acts on; no two rows may name the same one.
    fn resource(&self) -> String;
    /// The owner's own verb, idempotent, sized by `gap`.
    fn step(&mut self, gap: f64) -> Stepped;
    /// False for a row whose owner declares no step: its gap is handed on once it has stood past grace.
    fn declares_step(&self) -> bool {
        true
    }
    /// Whether the gap read now is the shrinkage `awaiting` expected.
    fn judge(&self, awaiting: &Awaiting, gap_now: f64) -> Judgement;
    fn reads(&self) -> Reads;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Part {
    Desired,
    Observe,
    Gap,
    Step,
    Judge,
    Reads,
}

impl fmt::Display for Part {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Part::Desired => "desired",
            Part::Observe => "observe",
            Part::Gap => "gap",
            Part::Step => "step",
            Part::Judge => "judge",
            Part::Reads => "reads",
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RegisterError {
    MissingPart { row: String, part: Part },
    DuplicateName { row: String },
    SameResource { resource: String, rows: [String; 2] },
}

impl fmt::Display for RegisterError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            RegisterError::MissingPart { row, part } => write!(f, "row {row} has no {part} part"),
            RegisterError::DuplicateName { row } => {
                write!(f, "a row named {row} is already registered")
            }
            RegisterError::SameResource { resource, rows } => {
                write!(f, "rows {} and {} both step {resource}", rows[0], rows[1])
            }
        }
    }
}

impl std::error::Error for RegisterError {}

/// A trait row's parts that cannot be absent in the type but can be empty.
pub(super) fn validate(row: &dyn Row) -> Result<(), RegisterError> {
    let missing = |part| RegisterError::MissingPart {
        row: row.name().to_string(),
        part,
    };
    if row.resource().trim().is_empty() {
        return Err(missing(Part::Step));
    }
    let reads = row.reads();
    if reads.is_empty() && !reads.backstop {
        return Err(missing(Part::Reads));
    }
    Ok(())
}

type DesiredFn = Box<dyn Fn() -> Option<Value> + Send>;
type ObserveFn = Box<dyn Fn() -> Observation + Send>;
type GapFn = Box<dyn Fn(&Value, &Value) -> f64 + Send>;
type StepFn = Box<dyn FnMut(f64) -> Stepped + Send>;
type JudgeFn = Box<dyn Fn(&Awaiting, f64) -> Judgement + Send>;

/// A row assembled part by part.
pub struct Parts {
    name: String,
    desired: Option<DesiredFn>,
    observe: Option<ObserveFn>,
    gap: Option<GapFn>,
    step: Option<(String, Option<StepFn>)>,
    judge: Option<JudgeFn>,
    reads: Option<Reads>,
}

impl Parts {
    pub fn named(name: &str) -> Parts {
        Parts {
            name: name.to_string(),
            desired: None,
            observe: None,
            gap: None,
            step: None,
            judge: None,
            reads: None,
        }
    }

    pub fn desired(mut self, f: impl Fn() -> Option<Value> + Send + 'static) -> Parts {
        self.desired = Some(Box::new(f));
        self
    }

    pub fn observe(mut self, f: impl Fn() -> Observation + Send + 'static) -> Parts {
        self.observe = Some(Box::new(f));
        self
    }

    pub fn gap(mut self, f: impl Fn(&Value, &Value) -> f64 + Send + 'static) -> Parts {
        self.gap = Some(Box::new(f));
        self
    }

    pub fn step(mut self, resource: &str, f: impl FnMut(f64) -> Stepped + Send + 'static) -> Parts {
        self.step = Some((resource.to_string(), Some(Box::new(f))));
        self
    }

    /// The owner declares no step for `resource`: the engine hands its gap on once it has stood past grace.
    pub fn no_step(mut self, resource: &str) -> Parts {
        self.step = Some((resource.to_string(), None));
        self
    }

    pub fn judge(mut self, f: impl Fn(&Awaiting, f64) -> Judgement + Send + 'static) -> Parts {
        self.judge = Some(Box::new(f));
        self
    }

    pub fn reads(mut self, reads: Reads) -> Parts {
        self.reads = Some(reads);
        self
    }

    pub fn build(self) -> Result<Box<dyn Row>, RegisterError> {
        let absent = [
            (self.desired.is_none(), Part::Desired),
            (self.observe.is_none(), Part::Observe),
            (self.gap.is_none(), Part::Gap),
            (self.step.is_none(), Part::Step),
            (self.judge.is_none(), Part::Judge),
            (self.reads.is_none(), Part::Reads),
        ]
        .into_iter()
        .find_map(|(absent, part)| absent.then_some(part));
        if let Some(part) = absent {
            return Err(RegisterError::MissingPart {
                row: self.name,
                part,
            });
        }
        let (
            Some(desired),
            Some(observe),
            Some(gap),
            Some((resource, step)),
            Some(judge),
            Some(reads),
        ) = (
            self.desired,
            self.observe,
            self.gap,
            self.step,
            self.judge,
            self.reads,
        )
        else {
            unreachable!("every part was present")
        };
        Ok(Box::new(Built {
            name: self.name,
            desired,
            observe,
            gap,
            resource,
            step,
            judge,
            reads,
        }))
    }
}

struct Built {
    name: String,
    desired: DesiredFn,
    observe: ObserveFn,
    gap: GapFn,
    resource: String,
    step: Option<StepFn>,
    judge: JudgeFn,
    reads: Reads,
}

impl Row for Built {
    fn name(&self) -> &str {
        &self.name
    }
    fn desired(&self) -> Option<Value> {
        (self.desired)()
    }
    fn observe(&self) -> Observation {
        (self.observe)()
    }
    fn gap(&self, desired: &Value, observed: &Value) -> f64 {
        (self.gap)(desired, observed)
    }
    fn resource(&self) -> String {
        self.resource.clone()
    }
    fn declares_step(&self) -> bool {
        self.step.is_some()
    }
    fn step(&mut self, gap: f64) -> Stepped {
        match self.step.as_mut() {
            Some(step) => step(gap),
            None => unreachable!("the engine takes no step for a row that declares none"),
        }
    }
    fn judge(&self, awaiting: &Awaiting, gap_now: f64) -> Judgement {
        (self.judge)(awaiting, gap_now)
    }
    fn reads(&self) -> Reads {
        self.reads.clone()
    }
}
