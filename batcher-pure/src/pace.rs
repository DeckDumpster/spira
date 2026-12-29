//! The per-repo pacing a round scheduler owes its operator, as decisions: hold on a red, back off on a
//! harness fault, page an orphaned open round.

pub const PACE_OWNER: &str = "batcher";

pub const STOP_AFTER: u32 = 2;
pub const NO_VM_STOP_AFTER: u32 = 3;
pub const REFUSAL_WINDOW_SECS: u64 = 1800;
pub const REFUSAL_STOP_AFTER: u32 = 2;
pub const PAUSE_LIFTS_MAX: u32 = 1;

#[derive(Default, Clone, PartialEq, Debug)]
pub struct State {
    pub infra: u32,
    pub no_vm: u32,
    pub paged_open: String,
    pub orphan: String,
    pub orphan_since: u64,
    pub redriven: String,
    pub pause_lifts: u32,
}

/// Why a cut failed, decided where the failure is produced; the pacing reads the kind and never
/// the message.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum CutKind {
    /// The harness produced no verdict (VM lost, over cap, certify environment fault).
    Infra,
    /// Any other failure: fails the pass, never pauses or backs off.
    Other,
}

#[derive(Clone, PartialEq, Debug)]
pub struct CutError {
    pub kind: CutKind,
    pub msg: String,
}

impl CutError {
    pub fn new(kind: CutKind, msg: impl Into<String>) -> CutError {
        CutError {
            kind,
            msg: msg.into(),
        }
    }
}

impl std::fmt::Display for CutError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.msg)
    }
}

impl From<String> for CutError {
    fn from(msg: String) -> CutError {
        CutError::new(CutKind::Other, msg)
    }
}

impl From<&str> for CutError {
    fn from(msg: &str) -> CutError {
        CutError::new(CutKind::Other, msg)
    }
}

#[derive(PartialEq, Debug)]
pub enum Outcome {
    Quiet,
    Red,
    Infra,
    /// The round's red was not judged: it is abandoned uncharged and the pace is unchanged.
    AttributionFaulted,
    /// A green round's landing was refused: the round stays open and a person is told.
    LandRefused,
    NoVm,
    OpenFailed,
}

#[derive(PartialEq, Debug)]
pub enum Hold {
    Paused,
    CutHeld,
    Stopped,
}

#[derive(Default, PartialEq, Debug)]
pub struct Effects {
    pub pause: bool,
    pub stop: bool,
}

/// The cut's result and the repo's local verdict (`verdict`, `at`) as written during the pass.
/// A cut that admitted nothing is `Quiet` whatever its wording: only a round that ran and did
/// not land is red.
pub fn classify(
    result: &Result<(), CutError>,
    verdict: Option<(&str, u64)>,
    pass_start: u64,
) -> Outcome {
    match result.as_ref().err().map(|e| e.kind) {
        Some(CutKind::Infra) => Outcome::Infra,
        Some(CutKind::Other) => Outcome::Quiet,
        None if matches!(verdict, Some(("red", at)) if at >= pass_start) => Outcome::Red,
        None => Outcome::Quiet,
    }
}

/// Whether a pause that has stood `held_for` seconds is the owner's to lift: past its bound, and
/// not already lifted once without a green cut in between.
pub fn pause_expired(st: &State, held_for: u64, lift_after: u64) -> bool {
    held_for >= lift_after && st.pause_lifts < PAUSE_LIFTS_MAX
}

pub fn hold(paused: bool, stopped: bool, cut_held: bool) -> Option<Hold> {
    if stopped {
        Some(Hold::Stopped)
    } else if cut_held {
        Some(Hold::CutHeld)
    } else if paused {
        Some(Hold::Paused)
    } else {
        None
    }
}

pub fn advance(st: &State, outcome: &Outcome) -> (State, Effects) {
    let mut next = st.clone();
    let mut fx = Effects::default();
    match outcome {
        Outcome::Quiet => {
            next.infra = 0;
            next.no_vm = 0;
            next.pause_lifts = 0;
        }
        Outcome::Red => {
            next.infra = 0;
            next.no_vm = 0;
            fx.pause = true;
        }
        Outcome::AttributionFaulted | Outcome::LandRefused | Outcome::OpenFailed => {}
        Outcome::NoVm => {
            next.no_vm += 1;
            fx.stop = next.no_vm >= NO_VM_STOP_AFTER;
        }
        Outcome::Infra => {
            next.infra += 1;
            fx.stop = next.infra >= STOP_AFTER;
        }
    }
    (next, fx)
}

/// What an open round with no driver is owed this pass.
#[derive(PartialEq, Debug)]
pub enum Orphan {
    /// Seen undriven for less than the configured wait.
    Wait,
    /// Undriven long enough, and its worktree still stands at its head: certify can drive it.
    Redrive,
    /// Cannot be driven by certify, or was re-driven once and is undriven again: a person decides.
    Incident(String),
}

/// Tracks how long `open_id` has gone undriven and decides what it is owed. `fit` is `Err(why)`
/// when certify would refuse the round at once, so a re-drive would change nothing.
pub fn orphan_step(
    st: &State,
    open_id: &str,
    now: u64,
    wait: u64,
    fit: Result<(), String>,
) -> (State, Orphan) {
    let mut next = st.clone();
    if next.orphan != open_id {
        next.orphan = open_id.to_string();
        next.orphan_since = now;
    }
    let since = next.orphan_since;
    let verdict = if now.saturating_sub(since) < wait {
        Orphan::Wait
    } else if let Err(why) = fit {
        Orphan::Incident(format!("it cannot be re-driven: {why}"))
    } else if next.redriven == open_id {
        Orphan::Incident("it was re-driven once and has no driver again".to_string())
    } else {
        next.redriven = open_id.to_string();
        next.orphan_since = now;
        Orphan::Redrive
    };
    (next, verdict)
}

/// The open round's own ways out, run by the rounds loop; each is a seam so the loop is testable.
pub struct Orphans<'a> {
    pub fit: &'a dyn Fn(&str) -> Result<(), String>,
    pub redrive: &'a dyn Fn(&str) -> Result<(), String>,
    pub incident: &'a dyn Fn(&str, &str) -> Result<String, String>,
    pub opened: &'a dyn Fn(&str) -> bool,
    /// Why the open round's own progress shows its pass stopped, when it does.
    pub stalled: &'a dyn Fn(&str) -> Option<String>,
    /// Abandons the round and clears its progress; true when the round is gone.
    pub abandon: &'a dyn Fn(&str, &str) -> bool,
}

/// One override of the refusal to cut an unjudged round again.
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Recut {
    /// The round to cut again.
    pub batch: String,
    /// Its members at their tips: the cut takes these and no others.
    #[serde(default)]
    pub members: Vec<(String, String)>,
    pub by: String,
    /// What changed since.
    pub reason: String,
    pub at: u64,
}

pub fn one_line(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[derive(Default, Clone, PartialEq, Debug)]
pub struct Refusals {
    pub key: String,
    pub at: u64,
    pub count: u32,
}

/// A refusal's text with the per-round tokens (batch id, object ids) removed, so the same
/// refusal on a fresh round compares equal.
pub fn refusal_key(msg: &str, batch: &str) -> String {
    msg.split_whitespace()
        .filter(|t| {
            !(t.len() >= 40 && t.chars().all(|c| c.is_ascii_hexdigit())) && !t.contains(batch)
        })
        .collect::<Vec<_>>()
        .join(" ")
}

pub fn note_refusal(prev: &Refusals, key: &str, now: u64) -> Refusals {
    let repeat = prev.key == key && now.saturating_sub(prev.at) <= REFUSAL_WINDOW_SECS;
    Refusals {
        key: key.to_string(),
        at: now,
        count: if repeat { prev.count + 1 } else { 1 },
    }
}
