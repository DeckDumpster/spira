//! The MENDING machine: one row per (batch, pass, suite) failure, from the moment a mender is
//! picked for it to its outcome. The deadline is fixed at pickup from evidence the caller
//! supplies, and only the time a compile runs moves it; past it the only transition is `Expire`,
//! which settles the row at the mender's last provisional verdict, or returns it naming nobody
//! when it recorded none.

use std::collections::BTreeMap;

use crate::{Outcome, Refusal, Version};

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, serde::Serialize, serde::Deserialize,
)]
#[serde(try_from = "String")]
pub enum MendingState {
    Waiting,
    Mending,
    Mended,
    Environment,
    Flaky,
    Returned,
    Unsure,
    Unreached,
}

impl MendingState {
    pub fn is_terminal(self) -> bool {
        !matches!(self, MendingState::Waiting | MendingState::Mending)
    }

    pub fn as_str(self) -> &'static str {
        match self {
            MendingState::Waiting => "WAITING",
            MendingState::Mending => "MENDING",
            MendingState::Mended => "MENDED",
            MendingState::Environment => "ENVIRONMENT",
            MendingState::Flaky => "FLAKY",
            MendingState::Returned => "RETURNED",
            MendingState::Unsure => "UNSURE",
            MendingState::Unreached => "UNREACHED",
        }
    }

    #[allow(clippy::should_implement_trait)]
    pub fn from_str(s: &str) -> Option<Self> {
        Some(match s {
            "WAITING" => MendingState::Waiting,
            "MENDING" => MendingState::Mending,
            "MENDED" => MendingState::Mended,
            "ENVIRONMENT" => MendingState::Environment,
            "FLAKY" => MendingState::Flaky,
            "RETURNED" => MendingState::Returned,
            "UNSURE" => MendingState::Unsure,
            "UNREACHED" => MendingState::Unreached,
            _ => return None,
        })
    }
}

/// Stored rows hold the variant names and `mending list` prints `as_str`, so both are read.
impl TryFrom<String> for MendingState {
    type Error = String;

    fn try_from(s: String) -> Result<Self, String> {
        Self::from_str(&s.to_ascii_uppercase())
            .ok_or_else(|| format!("unknown mending state `{s}`"))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct MendingRow {
    pub batch_id: String,
    pub pass: u32,
    pub suite: String,
    pub state: MendingState,
    pub picked_at: Option<i64>,
    pub deadline: Option<i64>,
    pub triage_ended_at: Option<i64>,
    pub diagnosis: Option<String>,
    /// The round members the mender's return sends back; empty for a deadline expiry.
    #[serde(default)]
    pub returned: Vec<String>,
    /// Every path reading and rerun the mender asked for, with its answer, in call order.
    #[serde(default)]
    pub probes: Vec<ProbeRecord>,
    /// Settled by `Expire`: the deadline ended it, not a verdict given in time.
    #[serde(default)]
    pub expired: bool,
    /// The verdict the mender last leaned to; the row settles at it if the deadline comes first.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provisional: Option<Provisional>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub report: Option<MendReport>,
    /// The compile running now, which the deadline does not count.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compile: Option<Compile>,
    /// The whole-crate runs of `work test` that ended green in this mending session.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub checked: Vec<CheckRun>,
    /// The tests the failure is laid to as depending on something outside themselves, each with
    /// whether it passed the test code reviewer.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub test_outside: Vec<TestOutside>,
    /// How many menders of this failure ended without a verdict.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub lost: u32,
    pub version: Version,
}

fn is_zero(n: &u32) -> bool {
    *n == 0
}

/// Whether a test passed the test code reviewer: the newest review naming it decides.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum TestReview {
    Passed,
    SentBack,
    Unreviewed,
}

impl TestReview {
    pub fn is_miss(self) -> bool {
        self == TestReview::Passed
    }
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct TestOutside {
    pub test: String,
    pub review: TestReview,
}

/// A verdict recorded while the mender still works. `Mended` is not one: a mend is its commit.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Provisional {
    Environment,
    Flaky,
    Return { members: Vec<String> },
    Unsure,
}

impl Provisional {
    pub fn name(&self) -> &'static str {
        match self {
            Provisional::Environment => "environment",
            Provisional::Flaky => "flaky",
            Provisional::Return { .. } => "return",
            Provisional::Unsure => "unsure",
        }
    }

    fn state(&self) -> MendingState {
        match self {
            Provisional::Environment => MendingState::Environment,
            Provisional::Flaky => MendingState::Flaky,
            Provisional::Return { .. } => MendingState::Returned,
            Provisional::Unsure => MendingState::Unsure,
        }
    }
}

/// How a failure settled by its deadline at a provisional verdict is worded, in the round's log
/// and the retirement of its mender item.
pub fn settled_at_deadline(kind: &str) -> String {
    format!("settled at its deadline on the mender's provisional {kind}")
}

/// How a mender's own verdict is worded, in the round's log and the incident a red files.
pub fn mender_said(verdict: &str) -> String {
    format!("its mender said {verdict}")
}

/// The process running a mender's `work test`: a pid and its start time, since a pid is reused.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Reporter {
    pub pid: u32,
    pub start: u64,
}

/// Overlapping compiles are one stretch of time: it runs from `since` until no reporter is left,
/// and past `until` it counts again, whatever its reporters say.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Compile {
    pub since: i64,
    pub until: i64,
    pub reporters: Vec<Reporter>,
    /// The reporters whose whole run is a check: each is recorded if it ends green.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub checks: Vec<(Reporter, CheckRun)>,
}

/// A whole-crate `work test` run (unit and integration): the crate directories it covered and the
/// commit of the tree it ran on.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct CheckRun {
    pub crates: Vec<String>,
    pub head: String,
}

/// What is kept and told of a mend that changed a gate, a fence, a test's expectation or code
/// outside every member's diff; the failure it answered is the row's own key.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct MendReport {
    pub reasons: Vec<String>,
    /// `<bead> <from>..<to>` for each member branch the mend moved.
    pub members: Vec<String>,
    pub revert: Vec<String>,
}

impl MendReport {
    /// None when there is no reason to report; `moves` are `(bead, from, to)`.
    pub fn of(reasons: Vec<String>, moves: &[(String, String, String)]) -> Option<Self> {
        (!reasons.is_empty()).then(|| MendReport {
            reasons,
            members: moves
                .iter()
                .map(|(bead, from, to)| format!("{bead} {from}..{to}"))
                .collect(),
            revert: moves
                .iter()
                .map(|(bead, from, to)| {
                    format!("on spira/{bead}: git revert --no-edit {from}..{to}")
                })
                .collect(),
        })
    }
}

/// A rerun a mender asked of the round, left as a file the round's runner picks up.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ProbeRequest {
    pub batch: String,
    pub pass: u32,
    pub suite: String,
    /// The failing tests as `<STATUS> <binary> <test>` lines.
    pub tests: Vec<String>,
    /// The members the run leaves out, stacked dependents included, sorted.
    pub without: Vec<String>,
}

/// The one same-tree rerun a round made of a red whose mender answered `unreached`, kept beside
/// the probe requests where a later mender and the refusal of a second `unreached` read it.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct UnreachedRerun {
    pub suite: String,
    /// The mender's diagnosis: its reading of which members reach the failing tests.
    pub reading: String,
    /// `green`, `red` or `no verdict: <why>`.
    pub answer: String,
    pub first_output: String,
    pub rerun_output: String,
}

impl UnreachedRerun {
    pub fn path(dir: &str, suite: &str) -> String {
        let safe: String = suite
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '-' {
                    c
                } else {
                    '_'
                }
            })
            .collect();
        format!("{}/unreached-{safe}.json", dir.trim_end_matches('/'))
    }

    pub fn to_json(&self) -> String {
        serde_json::to_string(self).unwrap_or_default()
    }

    pub fn from_json(text: &str) -> Result<Self, String> {
        serde_json::from_str(text).map_err(|e| e.to_string())
    }

    /// What a refusal of a second `unreached` says of this rerun.
    pub fn refusal(&self) -> String {
        format!(
            "the round already reran {} once on the same tree for unreachability, and the rerun was {}; answer with another kind",
            self.suite, self.answer
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum ProbeAnswer {
    Green { kept: String },
    Red { failed: Vec<String>, kept: String },
    NoVerdict { why: String, kept: String },
}

impl ProbeAnswer {
    pub fn to_json(&self) -> String {
        serde_json::to_string(self).unwrap_or_default()
    }

    pub fn from_json(text: &str) -> Result<Self, String> {
        serde_json::from_str(text).map_err(|e| e.to_string())
    }

    pub fn label(&self) -> String {
        match self {
            ProbeAnswer::Green { .. } => "green".into(),
            ProbeAnswer::Red { .. } => "red".into(),
            ProbeAnswer::NoVerdict { why, .. } => format!("no verdict: {why}"),
        }
    }

    pub fn kept(&self) -> &str {
        match self {
            ProbeAnswer::Green { kept }
            | ProbeAnswer::Red { kept, .. }
            | ProbeAnswer::NoVerdict { kept, .. } => kept,
        }
    }

    pub fn failed(&self) -> &[String] {
        match self {
            ProbeAnswer::Red { failed, .. } => failed,
            _ => &[],
        }
    }
}

impl ProbeRequest {
    pub fn to_json(&self) -> String {
        serde_json::to_string(self).unwrap_or_default()
    }

    pub fn from_json(text: &str) -> Option<Self> {
        serde_json::from_str(text).ok()
    }

    /// Stable across processes: the file a request waits in is named by what it asks.
    pub fn id(&self) -> String {
        let mut h: u64 = 0xcbf29ce484222325;
        for byte in format!(
            "{}\n{}\n{}\n{}",
            self.pass,
            self.suite,
            self.tests.join("\n"),
            self.without.join(",")
        )
        .bytes()
        {
            h = (h ^ u64::from(byte)).wrapping_mul(0x100000001b3);
        }
        let suite: String = self
            .suite
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
            .collect();
        format!("{}-{}-{h:016x}", self.pass, suite)
    }
}

/// One call a mender made to learn who a failure belongs to, and what it was answered.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ProbeRecord {
    /// `paths`, `attribution` or `rerun`.
    pub call: String,
    /// Who ran it, when the batcher did; empty for a mender's call.
    #[serde(default)]
    pub by: String,
    /// Who made the probe this call took its answer from, when it ran nothing.
    #[serde(default)]
    pub reused_from: String,
    /// The members the call removed, stacked dependents included; empty for `paths`.
    #[serde(default)]
    pub without: Vec<String>,
    #[serde(default)]
    pub tests: Vec<String>,
    /// `green`, `red`, `no verdict: <why>`, or for `paths` the members matched.
    pub answer: String,
    #[serde(default)]
    pub failed: Vec<String>,
    #[serde(default)]
    pub kept: String,
}

impl MendingRow {
    /// Opened by the batch's `Failed` event in the same transaction; no prior row to swap.
    pub fn failed(batch_id: impl Into<String>, pass: u32, suite: impl Into<String>) -> Self {
        MendingRow {
            batch_id: batch_id.into(),
            pass,
            suite: suite.into(),
            state: MendingState::Waiting,
            picked_at: None,
            deadline: None,
            triage_ended_at: None,
            diagnosis: None,
            returned: Vec::new(),
            probes: Vec::new(),
            expired: false,
            provisional: None,
            report: None,
            compile: None,
            checked: Vec::new(),
            test_outside: Vec::new(),
            lost: 0,
            version: 0,
        }
    }

    pub fn key(&self) -> String {
        key(&self.batch_id, self.pass, &self.suite)
    }

    /// The deadline as it stands at `now`: a running compile has moved it by its time so far.
    pub fn deadline_at(&self, now: i64) -> Option<i64> {
        let running = self
            .compile
            .as_ref()
            .map_or(0, |c| now.min(c.until).saturating_sub(c.since).max(0));
        self.deadline.map(|d| d.saturating_add(running))
    }

    /// The deadline running on this row. Only a MENDING row has one.
    pub fn live_deadline(&self, now: i64) -> Option<i64> {
        self.deadline_at(now)
            .filter(|_| self.state == MendingState::Mending)
    }

    /// How a failure that ended without its mender's word was ended, worded for the item filed to
    /// mend it.
    pub fn end_account(&self) -> Option<String> {
        let said = self.diagnosis.as_deref().unwrap_or("").trim();
        if let Some(p) = self.provisional.as_ref().filter(|_| self.expired) {
            let what = settled_at_deadline(p.name());
            return Some(match said {
                "" => what,
                said => format!("{what}: {said}"),
            });
        }
        if self.state == MendingState::Unsure
            && (said.ends_with(MENDER_LOST) || said.ends_with(SILENT_SINCE))
        {
            return Some(said.to_string());
        }
        if self.state != MendingState::Returned {
            return None;
        }
        let with = |what: String, text: &str| match text {
            "" => what,
            text => format!("{what}; partial diagnosis: {text}"),
        };
        Some(if self.expired {
            let at = self
                .deadline
                .map_or("an unrecorded deadline".into(), |d| d.to_string());
            with(format!("mender expired at {at}"), said)
        } else if let Some(partial) = said.strip_suffix(BATCH_CLOSED) {
            with(
                "the batch closed before its mender answered".into(),
                partial.trim(),
            )
        } else {
            with("mender returned the failure".into(), said)
        })
    }

    pub fn overdue(&self, now: i64) -> bool {
        self.live_deadline(now).is_some_and(|d| now >= d)
    }
}

pub fn key(batch_id: &str, pass: u32, suite: &str) -> String {
    format!("{batch_id}#{pass}#{suite}")
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum MendingEventKind {
    /// WAITING -> MENDING: a mender took the failure. The deadline is `at + deadline_s`.
    Pickup {
        at: i64,
        deadline_s: u64,
    },
    /// Stamps when triage ended, once, while MENDING.
    TriageEnded {
        at: i64,
    },
    /// Replaces the diagnosis written so far. Moves no state and no deadline.
    Diagnosis {
        text: String,
    },
    /// While MENDING: the failure is these tests depending on something outside themselves.
    /// Replaces the causes recorded before. Moves no state and no deadline.
    TestOutside {
        tests: Vec<TestOutside>,
    },
    /// While MENDING, before the deadline: the verdict the failure settles at if none comes in
    /// time, with the diagnosis that goes with it. Replaces the one recorded before.
    Provisional {
        verdict: Provisional,
        diagnosis: String,
    },
    Mended {
        at: i64,
    },
    Environment {
        at: i64,
    },
    Flaky {
        at: i64,
    },
    Unsure {
        at: i64,
    },
    /// No round member's change reaches the failing tests: the round reruns them once.
    Unreached {
        at: i64,
    },
    /// UNREACHED -> WAITING: the round's one same-tree rerun was red, so the red is asked again.
    Reopen {
        at: i64,
    },
    /// The mender's own return, carrying its diagnosis and the members it sends back.
    Return {
        at: i64,
        diagnosis: String,
        #[serde(default)]
        members: Vec<String>,
    },
    /// Retired: decoded from history, never applied.
    Await {
        ask: String,
    },
    /// While MENDING: records a path reading or rerun the mender made and its answer.
    Probe {
        record: ProbeRecord,
    },
    /// Retired: decoded from history, never applied.
    Resume {
        at: i64,
        deadline_s: u64,
    },
    /// While MENDING: `by` began compiling, for at most `bound_s`. Refused at or past the deadline.
    CompileStarted {
        at: i64,
        by: Reporter,
        bound_s: u64,
        /// Set when the run is a whole-crate check: its tests are held off the deadline too, and
        /// it is recorded if it ends green.
        #[serde(default)]
        check: Option<CheckRun>,
    },
    /// While MENDING: these reporters' compiles are over, by their own word or because the
    /// process is gone.
    CompileEnded {
        at: i64,
        by: Vec<Reporter>,
        /// The run passed every test it ran; only a check that says so is recorded.
        #[serde(default)]
        green: bool,
    },
    /// The mender's item was let go while the failure was still open. The first time, with an
    /// item that can be claimed again, -> WAITING for one replacement; otherwise -> UNSURE.
    MenderLost {
        at: i64,
        replaceable: bool,
    },
    /// MENDING -> RETURNED once `at` has reached the deadline, with the diagnosis so far.
    Expire {
        at: i64,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct MendingEvent {
    pub expect: MendingState,
    pub version: Version,
    pub kind: MendingEventKind,
    pub actor: String,
}

/// The last line `close-ended` writes on a failure whose batch ended under it.
pub const BATCH_CLOSED: &str = "the batch closed; the failure ended with it";

/// The last line of the diagnosis of a failure settled because no mender answered it.
pub const MENDER_LOST: &str = "its mender ended without a verdict, and no other can be had";

/// Ends the diagnosis of a failure whose mender was started and never wrote a line.
pub const SILENT_SINCE: &str = "silent since";

/// The queue files a failure's mender, so it says on a WAITING row why it filed none.
pub const QUEUE_ACTOR: &str = "queue";

/// Ends the diagnosis of a failure the queue settled because no mender is ever filed for it.
pub const NO_MENDER: &str = "no mender is called for it";

/// Actors that may record an outcome for a failure no mender picked.
pub fn may_settle_unpicked(actor: &str) -> bool {
    matches!(actor, "concierge" | "operator")
}

fn illegal(row: &MendingRow, kind: &MendingEventKind) -> Outcome<MendingRow> {
    Outcome::refuse(
        row.clone(),
        Refusal::IllegalTransition {
            state: row.state.as_str().to_string(),
            event: format!("{kind:?}"),
        },
    )
}

pub fn apply(row: &MendingRow, ev: &MendingEvent) -> Outcome<MendingRow> {
    if ev.version != row.version {
        return Outcome::refuse(
            row.clone(),
            Refusal::StaleVersion {
                given: ev.version,
                current: row.version,
            },
        );
    }
    if ev.expect != row.state {
        return Outcome::refuse(
            row.clone(),
            Refusal::ExpectMismatch {
                expected: ev.expect.as_str().to_string(),
                actual: row.state.as_str().to_string(),
            },
        );
    }
    if let (MendingState::Unreached, MendingEventKind::Reopen { .. }) = (row.state, &ev.kind) {
        let mut new = row.clone();
        new.version += 1;
        new.state = MendingState::Waiting;
        new.picked_at = None;
        new.deadline = None;
        new.triage_ended_at = None;
        new.diagnosis = None;
        new.provisional = None;
        new.compile = None;
        new.checked.clear();
        new.test_outside.clear();
        new.lost = 0;
        return Outcome::applied(new);
    }
    if row.state.is_terminal() {
        return Outcome::refuse(
            row.clone(),
            Refusal::Terminal {
                state: row.state.as_str().to_string(),
            },
        );
    }
    let kind = &ev.kind;
    let mut new = row.clone();
    new.version += 1;
    let past_deadline = |at: i64| row.deadline_at(at).filter(|&d| at >= d);
    let settle = |mut new: MendingRow, state: MendingState, at: i64| match past_deadline(at) {
        Some(deadline) => Outcome::refuse(row.clone(), Refusal::DeadlinePassed { deadline, at }),
        None => {
            new.state = state;
            new.deadline = row.deadline_at(at);
            new.compile = None;
            Outcome::applied(new)
        }
    };
    let triager = may_settle_unpicked(&ev.actor);
    let filer = ev.actor == QUEUE_ACTOR;
    match (row.state, kind) {
        (MendingState::Waiting, MendingEventKind::TriageEnded { at })
            if triager && row.triage_ended_at.is_none() =>
        {
            new.triage_ended_at = Some(*at);
            Outcome::applied(new)
        }
        (MendingState::Waiting, MendingEventKind::Diagnosis { text }) if triager || filer => {
            new.diagnosis = Some(text.clone());
            Outcome::applied(new)
        }
        (MendingState::Waiting, MendingEventKind::Mended { at }) if triager => {
            settle(new, MendingState::Mended, *at)
        }
        (MendingState::Waiting, MendingEventKind::Environment { at }) if triager => {
            settle(new, MendingState::Environment, *at)
        }
        (MendingState::Waiting, MendingEventKind::Flaky { at }) if triager => {
            settle(new, MendingState::Flaky, *at)
        }
        (MendingState::Waiting, MendingEventKind::Unsure { at }) if triager || filer => {
            settle(new, MendingState::Unsure, *at)
        }
        (MendingState::Waiting, MendingEventKind::Unreached { at }) if triager => {
            settle(new, MendingState::Unreached, *at)
        }
        (
            MendingState::Waiting,
            MendingEventKind::Return {
                at,
                diagnosis,
                members,
            },
        ) if triager => {
            new.diagnosis = Some(diagnosis.clone());
            new.returned = members.clone();
            settle(new, MendingState::Returned, *at)
        }
        (MendingState::Waiting, MendingEventKind::Pickup { at, deadline_s }) => {
            new.state = MendingState::Mending;
            new.picked_at = Some(*at);
            new.deadline = Some(at.saturating_add(i64::try_from(*deadline_s).unwrap_or(i64::MAX)));
            Outcome::applied(new)
        }
        (MendingState::Mending, MendingEventKind::TriageEnded { at })
            if row.triage_ended_at.is_none() =>
        {
            match past_deadline(*at) {
                Some(deadline) => {
                    Outcome::refuse(row.clone(), Refusal::DeadlinePassed { deadline, at: *at })
                }
                None => {
                    new.triage_ended_at = Some(*at);
                    Outcome::applied(new)
                }
            }
        }
        (MendingState::Mending, MendingEventKind::Probe { record }) => {
            new.probes.push(record.clone());
            Outcome::applied(new)
        }
        (
            MendingState::Mending,
            MendingEventKind::CompileStarted {
                at,
                by,
                bound_s,
                check,
            },
        ) if !row.compile.iter().any(|c| c.reporters.contains(by)) => {
            match past_deadline(*at) {
                Some(deadline) => {
                    Outcome::refuse(row.clone(), Refusal::DeadlinePassed { deadline, at: *at })
                }
                None => {
                    let bound = i64::try_from(*bound_s).unwrap_or(i64::MAX);
                    let c = new.compile.get_or_insert_with(|| Compile {
                        since: *at,
                        until: *at,
                        reporters: Vec::new(),
                        checks: Vec::new(),
                    });
                    // What the stretch has earned so far is banked, so a lapsed gap stays counted.
                    new.deadline = row.deadline_at(*at);
                    c.since = *at;
                    c.until = c.until.max(at.saturating_add(bound));
                    c.reporters.push(*by);
                    c.checks.extend(check.iter().map(|k| (*by, k.clone())));
                    Outcome::applied(new)
                }
            }
        }
        (MendingState::Mending, MendingEventKind::CompileEnded { at, by, green })
            if row
                .compile
                .iter()
                .any(|c| c.reporters.iter().any(|r| by.contains(r))) =>
        {
            if let Some(c) = &mut new.compile {
                let (ended, running): (Vec<_>, Vec<_>) =
                    c.checks.drain(..).partition(|(r, _)| by.contains(r));
                c.checks = running;
                if *green {
                    new.checked.extend(ended.into_iter().map(|(_, k)| k));
                }
                c.reporters.retain(|r| !by.contains(r));
                if c.reporters.is_empty() {
                    new.deadline = row.deadline_at(*at);
                    new.compile = None;
                }
            }
            Outcome::applied(new)
        }
        (MendingState::Mending, MendingEventKind::Diagnosis { text }) => {
            new.diagnosis = Some(text.clone());
            Outcome::applied(new)
        }
        (MendingState::Mending, MendingEventKind::TestOutside { tests }) if !tests.is_empty() => {
            new.test_outside = tests.clone();
            Outcome::applied(new)
        }
        (MendingState::Mending, MendingEventKind::Provisional { verdict, diagnosis }) => {
            new.provisional = Some(verdict.clone());
            new.diagnosis = Some(diagnosis.clone());
            Outcome::applied(new)
        }
        (MendingState::Mending, MendingEventKind::Mended { at }) => {
            settle(new, MendingState::Mended, *at)
        }
        (MendingState::Mending, MendingEventKind::Environment { at }) => {
            settle(new, MendingState::Environment, *at)
        }
        (MendingState::Mending, MendingEventKind::Flaky { at }) => {
            settle(new, MendingState::Flaky, *at)
        }
        (MendingState::Mending, MendingEventKind::Unsure { at }) => {
            settle(new, MendingState::Unsure, *at)
        }
        (MendingState::Mending, MendingEventKind::Unreached { at }) => {
            settle(new, MendingState::Unreached, *at)
        }
        (
            MendingState::Mending,
            MendingEventKind::Return {
                at,
                diagnosis,
                members,
            },
        ) => {
            new.diagnosis = Some(diagnosis.clone());
            new.returned = members.clone();
            settle(new, MendingState::Returned, *at)
        }
        (
            MendingState::Waiting | MendingState::Mending,
            MendingEventKind::MenderLost { at, replaceable },
        ) if !row.overdue(*at) => {
            new.lost += 1;
            if *replaceable && row.lost == 0 {
                new.state = MendingState::Waiting;
                new.picked_at = None;
                new.deadline = None;
                new.triage_ended_at = None;
                new.compile = None;
            } else {
                new.state = MendingState::Unsure;
                new.diagnosis = Some(match &row.diagnosis {
                    Some(d) => format!("{d}\n{MENDER_LOST}"),
                    None => MENDER_LOST.to_string(),
                });
                new.deadline = row.deadline_at(*at);
                new.compile = None;
            }
            Outcome::applied(new)
        }
        (MendingState::Mending, MendingEventKind::Expire { at }) if row.overdue(*at) => {
            new.state = new
                .provisional
                .as_ref()
                .map_or(MendingState::Returned, Provisional::state);
            if let Some(Provisional::Return { members }) = &new.provisional {
                new.returned = members.clone();
            }
            new.expired = true;
            new.compile = None;
            Outcome::applied(new)
        }
        _ => illegal(row, kind),
    }
}

/// Every state the machine has, in declaration order.
pub const STATES: [MendingState; 8] = [
    MendingState::Waiting,
    MendingState::Mending,
    MendingState::Mended,
    MendingState::Environment,
    MendingState::Flaky,
    MendingState::Returned,
    MendingState::Unsure,
    MendingState::Unreached,
];

/// One legal move of the mending machine: `event` takes a row in `from` to `to`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, serde::Serialize)]
pub struct LegalEdge {
    pub from: MendingState,
    pub event: &'static str,
    pub to: MendingState,
}

fn kind_name(kind: &MendingEventKind) -> &'static str {
    match kind {
        MendingEventKind::Pickup { .. } => "Pickup",
        MendingEventKind::TriageEnded { .. } => "TriageEnded",
        MendingEventKind::Diagnosis { .. } => "Diagnosis",
        MendingEventKind::TestOutside { .. } => "TestOutside",
        MendingEventKind::Provisional { .. } => "Provisional",
        MendingEventKind::Mended { .. } => "Mended",
        MendingEventKind::Environment { .. } => "Environment",
        MendingEventKind::Flaky { .. } => "Flaky",
        MendingEventKind::Unsure { .. } => "Unsure",
        MendingEventKind::Unreached { .. } => "Unreached",
        MendingEventKind::Reopen { .. } => "Reopen",
        MendingEventKind::Return { .. } => "Return",
        MendingEventKind::Await { .. } => "Await",
        MendingEventKind::Probe { .. } => "Probe",
        MendingEventKind::Resume { .. } => "Resume",
        MendingEventKind::CompileStarted { .. } => "CompileStarted",
        MendingEventKind::CompileEnded { .. } => "CompileEnded",
        MendingEventKind::MenderLost { .. } => "MenderLost",
        MendingEventKind::Expire { .. } => "Expire",
    }
}

const PROBE_DEADLINE: i64 = 100;

/// One probe per event variant. Outcomes land before [`PROBE_DEADLINE`] and `Expire` after it.
fn event_probes() -> Vec<MendingEventKind> {
    vec![
        MendingEventKind::Pickup {
            at: 0,
            deadline_s: PROBE_DEADLINE as u64,
        },
        MendingEventKind::TriageEnded { at: 50 },
        MendingEventKind::Diagnosis { text: "d".into() },
        MendingEventKind::TestOutside {
            tests: vec![TestOutside {
                test: "t".into(),
                review: TestReview::Passed,
            }],
        },
        MendingEventKind::Provisional {
            verdict: Provisional::Flaky,
            diagnosis: "d".into(),
        },
        MendingEventKind::Mended { at: 50 },
        MendingEventKind::Environment { at: 50 },
        MendingEventKind::Flaky { at: 50 },
        MendingEventKind::Unsure { at: 50 },
        MendingEventKind::Unreached { at: 50 },
        MendingEventKind::Reopen { at: 50 },
        MendingEventKind::Return {
            at: 50,
            diagnosis: "d".into(),
            members: vec![],
        },
        MendingEventKind::Await {
            ask: "sp-ask".into(),
        },
        MendingEventKind::Probe {
            record: ProbeRecord {
                call: "rerun".into(),
                without: vec![],
                tests: vec![],
                answer: "green".into(),
                failed: vec![],
                kept: String::new(),
                ..Default::default()
            },
        },
        MendingEventKind::Resume {
            at: 50,
            deadline_s: PROBE_DEADLINE as u64,
        },
        MendingEventKind::CompileStarted {
            at: 50,
            by: Reporter { pid: 1, start: 1 },
            bound_s: PROBE_DEADLINE as u64,
            check: None,
        },
        MendingEventKind::CompileEnded {
            at: 50,
            by: vec![Reporter { pid: 1, start: 1 }],
            green: false,
        },
        MendingEventKind::MenderLost {
            at: 50,
            replaceable: true,
        },
        MendingEventKind::Expire {
            at: PROBE_DEADLINE * 2,
        },
    ]
}

/// Every event name the machine has, in probe order.
pub fn event_names() -> Vec<&'static str> {
    event_probes().iter().map(kind_name).collect()
}

/// Every `(state, event, to)` the machine accepts that moves a row to a different state, read by
/// applying each probe to each state through [`apply`], as the actor that may settle an unpicked failure.
pub fn legal_edges() -> Vec<LegalEdge> {
    let mut edges = std::collections::BTreeSet::new();
    for state in STATES {
        let mut row = MendingRow::failed("b-edge", 1, "suite");
        row.state = state;
        row.deadline = Some(PROBE_DEADLINE);
        for kind in event_probes() {
            let ev = MendingEvent {
                expect: state,
                version: row.version,
                kind,
                actor: "concierge".into(),
            };
            let out = apply(&row, &ev);
            if out.applied && out.row.state != state {
                edges.insert(LegalEdge {
                    from: state,
                    event: kind_name(&ev.kind),
                    to: out.row.state,
                });
            }
        }
    }
    edges.into_iter().collect()
}

/// Mends one bead may carry in total; a further failure returns it instead.
pub const MEND_CAP_PER_BEAD: usize = 2;

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct FileChange {
    pub path: String,
    pub added: u32,
    pub deleted: u32,
}

/// Why a person, not a mender, put the mended tip on the branch; the same three facts a resubmit carries.
#[derive(Debug, Clone, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
pub struct HandFix {
    pub reason: String,
    pub evidence: String,
    pub evidence_tip: String,
}

/// The list of paths whose mend is reported, as read at the round's base.
pub const FENCE_LIST: &str = "spira/mend-fences";

pub fn fence_list(text: &str) -> Vec<String> {
    text.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .map(String::from)
        .collect()
}

/// `git diff --numstat --no-renames` output; a binary file counts no lines.
pub fn numstat_changes(text: &str) -> Vec<FileChange> {
    text.lines()
        .filter_map(|l| {
            let mut f = l.splitn(3, '\t');
            let (added, deleted, path) = (f.next()?, f.next()?, f.next()?);
            Some(FileChange {
                path: path.to_string(),
                added: added.parse().unwrap_or(0),
                deleted: deleted.parse().unwrap_or(0),
            })
        })
        .collect()
}

/// What a `mended` claims and the git facts around it, assembled by the caller from the
/// members' branches; `assess` is the only judge of them.
#[derive(Debug, Clone, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
pub struct MendFacts {
    /// Every file the mend changed, across all the mended members.
    pub changes: Vec<FileChange>,
    /// Every file in any member's own diff against the base.
    pub member_files: Vec<String>,
    /// `crate:<dir>` / `suite:<path>` the touched files require green.
    pub required_checks: Vec<String>,
    /// The checks the mender recorded green.
    pub checked: Vec<String>,
    /// Required when the failure no mender picked is settled by hand.
    #[serde(default)]
    pub hand: Option<HandFix>,
}

/// The suite of a member's merge conflict at the cut, `merge:<id>`: a pass-0 row that is the member's.
pub const MERGE_SUITE: &str = "merge:";

pub fn merge_suite(id: &str) -> String {
    format!("{MERGE_SUITE}{id}")
}

pub fn merge_member(suite: &str) -> Option<&str> {
    suite.strip_prefix(MERGE_SUITE)
}

/// Non-blank lines `side` has that `base` lacks and `result` lacks too.
pub fn dropped_lines(base: &str, side: &str, result: &str) -> Vec<String> {
    let known: std::collections::HashSet<&str> = base.lines().collect();
    let kept: std::collections::HashSet<&str> = result.lines().collect();
    let mut seen = std::collections::HashSet::new();
    side.lines()
        .filter(|l| !l.trim().is_empty() && !known.contains(l) && !kept.contains(l))
        .filter(|l| seen.insert(*l))
        .map(String::from)
        .collect()
}

/// One file both sides of a merge changed, as it stood at the merge base, on each side and in
/// the resolution.
pub struct Resolved<'a> {
    pub path: &'a str,
    pub base: &'a str,
    pub member: &'a str,
    pub onto: &'a str,
    pub result: &'a str,
}

/// What a merge resolution is checked against: the repository, however the caller reaches it.
pub trait Sides {
    /// The second parent of `tip`; None when it is not a merge.
    fn merge_parent(&self, tip: &str) -> Option<String>;
    fn fork(&self, a: &str, b: &str) -> Option<String>;
    /// The paths that differ between `from` and `to`.
    fn changed(&self, from: &str, to: &str) -> Result<Vec<String>, String>;
    fn text(&self, rev: &str, path: &str) -> String;
}

/// The other side `tip` merged into `member`, and the commit the two forked at.
fn merge_sides(repo: &dyn Sides, member: &str, tip: &str) -> Result<(String, String), String> {
    let onto = repo.merge_parent(tip).ok_or_else(|| format!("{tip} is not a merge commit: resolve as a merge on the member's tip with the other side as second parent"))?;
    let fork = repo
        .fork(member, &onto)
        .ok_or_else(|| format!("{member} and {onto} share no history: nothing to resolve"))?;
    Ok((onto, fork))
}

/// The refusal of a tip that is not a merge, which the mender answers again. `merges` are the merge
/// commits of `current..tip`, each the commit followed by its parents; `other` is the side to merge.
/// A fact git or the spec cannot give is said, and the tip is refused all the same.
pub fn not_a_merge(
    member: &str,
    current: &str,
    tip: &str,
    other: Result<&str, &str>,
    merges: Result<&[Vec<String>], &str>,
) -> String {
    let below = match (other, merges) {
        (Ok(other), Ok(merges)) => merges
            .iter()
            .find(|m| m.get(2).map(String::as_str) == Some(other))
            .map(|m| {
                format!(
                    ": {} below it merges {other}, but the tip itself does not",
                    m[0]
                )
            })
            .unwrap_or_default(),
        (Err(why), _) => format!(" (cannot read which commit is the other side: {why})"),
        (_, Err(why)) => format!(" (cannot list the merges of {current}..{tip}: {why})"),
    };
    let other = other.unwrap_or("the other side");
    format!("{tip} is not a merge commit{below}; point spira/{member} at a merge commit on {current} with {other} as second parent and answer `mended` again")
}

/// Why the commit `tip` is not taken as the resolution of `member`'s conflict: not a merge of the
/// other side into it, or it drops a line one side added to a file either changed.
pub fn resolution_refusal(repo: &dyn Sides, member: &str, tip: &str) -> Result<(), String> {
    let (onto, fork) = merge_sides(repo, member, tip)?;
    let shared = changed_by_either(repo, member, &onto, &fork)?.0;
    let texts: Vec<[String; 4]> = shared
        .iter()
        .map(|p| {
            [
                repo.text(&fork, p),
                repo.text(member, p),
                repo.text(&onto, p),
                repo.text(tip, p),
            ]
        })
        .collect();
    let files: Vec<Resolved> = shared
        .iter()
        .zip(&texts)
        .map(|(path, [base, member, onto, result])| Resolved {
            path,
            base,
            member,
            onto,
            result,
        })
        .collect();
    match resolution_drops(&files).first() {
        Some(drop) => Err(drop.clone()),
        None => Ok(()),
    }
}

/// Paths either side changed since the fork, with those only the member and only the other side
/// changed.
type Changed = (Vec<String>, Vec<String>, Vec<String>);

fn changed_by_either(
    repo: &dyn Sides,
    member: &str,
    onto: &str,
    fork: &str,
) -> Result<Changed, String> {
    let (ours, theirs) = (repo.changed(fork, member)?, repo.changed(fork, onto)?);
    let only = |a: &[String], b: &[String]| -> Vec<String> {
        a.iter().filter(|p| !b.contains(p)).cloned().collect()
    };
    let (only_ours, only_theirs) = (only(&ours, &theirs), only(&theirs, &ours));
    let mut all = ours;
    all.extend(only_theirs.iter().cloned());
    Ok((all, only_ours, only_theirs))
}

/// What the resolution `tip` of `member`'s conflict changed of its own. In a file both sides
/// changed or neither did: where it differs from both parents, the lines neither side brought
/// and the lines both hold that it lacks; where the parents agree no merge explains a difference,
/// so the file is listed even at 0/0. In a file one side changed, whose copy a merge takes
/// verbatim: every line it differs from that copy by, bar the side's lines refused as dropped.
pub fn resolution_edits(
    repo: &dyn Sides,
    member: &str,
    tip: &str,
) -> Result<Vec<FileChange>, String> {
    let (onto, fork) = merge_sides(repo, member, tip)?;
    let (_, only_member, only_onto) = changed_by_either(repo, member, &onto, &fork)?;
    let from_member = repo.changed(member, tip)?;
    let from_onto = repo.changed(&onto, tip)?;
    let mut paths = from_member.clone();
    paths.extend(
        from_onto
            .iter()
            .filter(|p| !from_member.contains(p))
            .cloned(),
    );
    Ok(paths
        .into_iter()
        .filter_map(|path| {
            let base = repo.text(&fork, &path);
            let result = repo.text(tip, &path);
            let one_side = if only_member.contains(&path) {
                Some(member)
            } else if only_onto.contains(&path) {
                Some(onto.as_str())
            } else {
                None
            };
            if let Some(side) = one_side {
                let kept = repo.text(side, &path);
                if kept == result {
                    return None;
                }
                let (added, deleted) = side_edits(&base, &kept, &result);
                return Some(FileChange {
                    path,
                    added,
                    deleted,
                });
            }
            if !(from_member.contains(&path) && from_onto.contains(&path)) {
                return None;
            }
            let (ours, theirs) = (repo.text(member, &path), repo.text(&onto, &path));
            let (added, deleted) = own_lines(&base, &ours, &theirs, &result);
            (added + deleted > 0 || ours == theirs).then_some(FileChange {
                path,
                added,
                deleted,
            })
        })
        .collect())
}

/// Non-blank lines of a file one side changed, counted by copy: `(added, deleted)` of the
/// resolution against that side's copy. A line the side added that the resolution lacks is a
/// dropped line, refused elsewhere, not a deletion.
fn side_edits(base: &str, side: &str, result: &str) -> (u32, u32) {
    let mut copies: BTreeMap<&str, [u32; 3]> = BTreeMap::new();
    for (i, text) in [base, side, result].into_iter().enumerate() {
        for line in text.lines().filter(|l| !l.trim().is_empty()) {
            copies.entry(line).or_default()[i] += 1;
        }
    }
    copies
        .values()
        .fold((0, 0), |(added, deleted), &[b, s, r]| {
            let refused = b == 0 && r == 0;
            (
                added + r.saturating_sub(s),
                deleted + if refused { 0 } else { s.saturating_sub(r) },
            )
        })
}

/// Non-blank lines counted by copy: `(added, deleted)`. Each side may bring its own copy of a
/// line, so up to both sides' additions over the fork are merged in, not the resolution's.
fn own_lines(base: &str, member: &str, onto: &str, result: &str) -> (u32, u32) {
    let mut copies: BTreeMap<&str, [u32; 4]> = BTreeMap::new();
    for (i, text) in [base, member, onto, result].into_iter().enumerate() {
        for line in text.lines().filter(|l| !l.trim().is_empty()) {
            copies.entry(line).or_default()[i] += 1;
        }
    }
    copies
        .values()
        .fold((0, 0), |(added, deleted), &[b, m, o, r]| {
            let brought = m.max(o).max((m + o).saturating_sub(b));
            (
                added + r.saturating_sub(brought),
                deleted + m.min(o).saturating_sub(r),
            )
        })
}

/// Every line a resolution drops that one side added, each quoted with its file and side.
pub fn resolution_drops(files: &[Resolved]) -> Vec<String> {
    files
        .iter()
        .flat_map(|f| {
            [("the member", f.member), ("the other side", f.onto)]
                .into_iter()
                .flat_map(move |(side, text)| {
                    dropped_lines(f.base, text, f.result)
                        .into_iter()
                        .map(move |l| {
                            format!("{}: the resolution drops a line {side} added: {l}", f.path)
                        })
                })
        })
        .collect()
}

/// A hand mend of an unpicked failure must say why, what was run, and on which of the mended tips.
pub fn hand_fix_refusal(facts: &MendFacts, mended_tips: &[&str]) -> Option<Refusal> {
    let mut reasons = Vec::new();
    match &facts.hand {
        None => reasons.push("a mend of a failure no mender picked needs its provenance: reason, evidence, evidence tip".to_string()),
        Some(h) => {
            if h.reason.trim().is_empty() {
                reasons.push("hand mend: reason is empty".to_string());
            }
            if h.evidence.trim().is_empty() {
                reasons.push("hand mend: evidence is empty".to_string());
            }
            if !mended_tips.contains(&h.evidence_tip.as_str()) {
                reasons.push("hand mend: evidence tip is not one of the mended tips".to_string());
            }
        }
    }
    if reasons.is_empty() {
        None
    } else {
        Some(Refusal::MendRefused { reasons })
    }
}

fn is_fence(path: &str, fences: &[String]) -> bool {
    fences.iter().any(|f| match f.strip_suffix('*') {
        Some(prefix) => path.starts_with(prefix),
        None => path.starts_with(f.as_str()) && (f.ends_with('/') || path == f),
    })
}

fn is_test_path(path: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or(path);
    path.starts_with("tests/")
        || path.contains("/tests/")
        || name.starts_with("test-")
        || name.ends_with("_test.rs")
}

/// The reasons a mend is reported: gate or fence code, a test's expectation changed
/// (an existing test file with lines removed), or a file outside every member's diff.
pub fn escalations(facts: &MendFacts, fences: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    for c in &facts.changes {
        if is_fence(&c.path, fences) {
            out.push(format!("{} is gate or fence code", c.path));
        } else if is_test_path(&c.path) && c.deleted > 0 {
            out.push(format!(
                "{} changes a test's expectation ({} lines removed)",
                c.path, c.deleted
            ));
        }
        if !facts.member_files.contains(&c.path) {
            out.push(format!("{} is outside every member's diff", c.path));
        }
    }
    out
}

/// Checks required but not recorded green; nothing waives these.
pub fn missing_checks(facts: &MendFacts) -> Vec<String> {
    facts
        .required_checks
        .iter()
        .filter(|r| !facts.checked.contains(r))
        .map(|r| format!("no green check recorded for {r}"))
        .collect()
}

/// Takes a mend on its green checks alone; the answer is the reasons it is to be reported.
pub fn assess(facts: &MendFacts, fences: &[String]) -> Result<Vec<String>, Refusal> {
    let reasons = missing_checks(facts);
    if reasons.is_empty() {
        Ok(escalations(facts, fences))
    } else {
        Err(Refusal::MendRefused { reasons })
    }
}

/// Which checks a set of touched files requires. `crate_of` names the crate directory a file
/// belongs to; `suites_of` the suites that reference a non-Rust file.
pub fn required_checks(
    paths: &[String],
    crate_of: impl Fn(&str) -> Option<String>,
    suites_of: impl Fn(&str) -> Vec<String>,
) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for p in paths {
        if let Some(c) = crate_of(p) {
            out.push(format!("crate:{c}"));
        }
        let rust = p.ends_with(".rs") || p.ends_with("Cargo.toml") || p.ends_with("Cargo.lock");
        if !rust {
            out.extend(suites_of(p).into_iter().map(|s| format!("suite:{s}")));
        }
        let name = p.rsplit('/').next().unwrap_or(p);
        if name.starts_with("test-") && name.ends_with(".sh") {
            out.push(format!("suite:{p}"));
        }
    }
    out.sort();
    out.dedup();
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(t1rxtzl)]
    #[test]
    fn legal_edges_are_the_machines_own_moves() {
        let edges = legal_edges();
        let has = |f: MendingState, e: &str, t: MendingState| {
            edges
                .iter()
                .any(|x| x.from == f && x.event == e && x.to == t)
        };
        assert!(has(MendingState::Waiting, "Pickup", MendingState::Mending));
        assert!(has(MendingState::Mending, "Mended", MendingState::Mended));
        assert!(has(MendingState::Mending, "Expire", MendingState::Returned));
        assert!(has(MendingState::Waiting, "Flaky", MendingState::Flaky));
        assert!(has(
            MendingState::Unreached,
            "Reopen",
            MendingState::Waiting
        ));
        assert!(edges
            .iter()
            .all(|e| e.from != e.to && (!e.from.is_terminal() || e.event == "Reopen")));
        assert!(event_names().contains(&"Await"));
    }

    #[test_id(tl3ciq6)]
    #[test]
    fn a_probe_is_kept_on_a_mending_row_in_call_order_and_moves_nothing() {
        let record = |answer: &str| ProbeRecord {
            call: "rerun".into(),
            without: vec!["sp-a".into()],
            tests: vec!["t".into()],
            answer: answer.into(),
            failed: vec![],
            kept: String::new(),
            ..Default::default()
        };
        let r = step(
            &picked(1000),
            MendingEventKind::Probe {
                record: record("red"),
            },
        );
        let r = step(
            &r,
            MendingEventKind::Probe {
                record: record("green"),
            },
        );
        assert_eq!(
            r.probes
                .iter()
                .map(|p| p.answer.as_str())
                .collect::<Vec<_>>(),
            ["red", "green"]
        );
        assert_eq!((r.state, r.deadline), (MendingState::Mending, Some(1300)));
        let waiting = apply(
            &MendingRow::failed("b1", 1, "s"),
            &MendingEvent {
                expect: MendingState::Waiting,
                version: 0,
                kind: MendingEventKind::Probe {
                    record: record("red"),
                },
                actor: "mender".into(),
            },
        );
        assert!(!waiting.applied, "a failure no mender picked has no probes");
    }

    fn picked(at: i64) -> MendingRow {
        let r = MendingRow::failed("b1", 1, "test-x.sh");
        step(
            &r,
            MendingEventKind::Pickup {
                at,
                deadline_s: 300,
            },
        )
    }

    #[test_id(t1nmhwc)]
    #[test]
    fn a_test_outside_cause_is_kept_while_mending_moves_nothing_and_an_empty_one_is_refused() {
        let cause = |review| MendingEventKind::TestOutside {
            tests: vec![TestOutside {
                test: "t1".into(),
                review,
            }],
        };
        let r = step(&picked(1000), cause(TestReview::Passed));
        assert_eq!(r.state, MendingState::Mending);
        assert_eq!(r.deadline, picked(1000).deadline);
        let r = step(&r, cause(TestReview::SentBack));
        assert_eq!(r.test_outside.len(), 1);
        assert_eq!(r.test_outside[0].review, TestReview::SentBack);
        let empty = apply(
            &r,
            &MendingEvent {
                expect: r.state,
                version: r.version,
                kind: MendingEventKind::TestOutside { tests: vec![] },
                actor: "t".into(),
            },
        );
        assert!(!empty.applied);
    }

    fn step(r: &MendingRow, kind: MendingEventKind) -> MendingRow {
        let out = apply(
            r,
            &MendingEvent {
                expect: r.state,
                version: r.version,
                kind: kind.clone(),
                actor: "t".into(),
            },
        );
        assert!(
            out.applied,
            "{kind:?} refused at {:?}: {:?}",
            r.state, out.refusal
        );
        out.row
    }

    fn refusal(r: &MendingRow, kind: MendingEventKind) -> Refusal {
        let out = apply(
            r,
            &MendingEvent {
                expect: r.state,
                version: r.version,
                kind,
                actor: "t".into(),
            },
        );
        assert!(!out.applied);
        assert_eq!(out.row, *r);
        out.refusal.unwrap()
    }

    const HELD_ROW: &str = r#"{"batch_id":"b1","pass":1,"suite":"s","state":"Mending","picked_at":1000,"deadline":1300,"triage_ended_at":null,"diagnosis":null,"awaiting_ask":"a-1","version":2}"#;

    #[test_id(tfjk1m1)]
    #[test]
    fn a_row_and_events_stored_by_the_ask_wait_still_load_with_the_deadline_from_before_it() {
        let events: Vec<MendingEventKind> = serde_json::from_str(
            r#"[{"Pickup":{"at":1000,"deadline_s":300}},{"Await":{"ask":"a-1"}},{"Resume":{"at":5000,"deadline_s":300}}]"#,
        )
        .unwrap();
        assert_eq!(events.len(), 3);
        let row: MendingRow = serde_json::from_str(HELD_ROW).unwrap();
        assert_eq!(
            (row.state, row.deadline),
            (MendingState::Mending, Some(1300))
        );
    }

    #[test_id(tzgnr48)]
    #[test]
    fn nothing_holds_or_moves_a_mending_rows_deadline_not_even_a_stored_ask_wait() {
        let r = picked(1000);
        for kind in [
            MendingEventKind::Await { ask: "a-1".into() },
            MendingEventKind::Resume {
                at: 5000,
                deadline_s: 300,
            },
        ] {
            assert!(matches!(
                refusal(&r, kind),
                Refusal::IllegalTransition { .. }
            ));
        }
        let held: MendingRow = serde_json::from_str(HELD_ROW).unwrap();
        assert!(held.overdue(1300));
        assert_eq!(
            step(&held, MendingEventKind::Expire { at: 1300 }).state,
            MendingState::Returned
        );
    }

    #[test_id(tmx7tb2)]
    #[test]
    fn pickup_stamps_a_deadline_from_the_pickup_not_from_the_failure() {
        let r = picked(1000);
        assert_eq!(
            (r.state, r.picked_at, r.deadline),
            (MendingState::Mending, Some(1000), Some(1300))
        );
        assert_eq!(
            MendingRow::failed("b1", 1, "s").deadline,
            None,
            "a waiting failure has no clock"
        );
    }

    #[test_id(ty48hpe)]
    #[test]
    fn a_mend_after_the_deadline_is_refused_and_only_an_expiry_marks_the_row_expired() {
        let r = picked(1000);
        assert_eq!(
            refusal(&r, MendingEventKind::Mended { at: 1300 }),
            Refusal::DeadlinePassed {
                deadline: 1300,
                at: 1300
            }
        );
        assert_eq!(r.deadline, Some(1300));
        let expired = step(&r, MendingEventKind::Expire { at: 1300 });
        assert!(expired.expired && expired.returned.is_empty());
        assert_eq!(expired.deadline, Some(1300));
        let returned = step(
            &r,
            MendingEventKind::Return {
                at: 1299,
                diagnosis: "d".into(),
                members: vec![],
            },
        );
        assert!(!returned.expired);
    }

    fn provisionally(v: Provisional) -> MendingRow {
        step(
            &picked(1000),
            MendingEventKind::Provisional {
                verdict: v,
                diagnosis: "leaning".into(),
            },
        )
    }

    #[test_id(t11s8kj)]
    #[test]
    fn an_expiry_settles_at_the_last_provisional_verdict_and_none_expires_as_a_bare_return() {
        let at_deadline = |r: &MendingRow| step(r, MendingEventKind::Expire { at: 1300 });
        let flaky = at_deadline(&provisionally(Provisional::Flaky));
        assert_eq!(flaky.state, MendingState::Flaky);
        assert_eq!(flaky.deadline, Some(1300));
        assert_eq!(flaky.diagnosis.as_deref(), Some("leaning"));
        assert!(flaky.expired);
        let ret = at_deadline(&provisionally(Provisional::Return {
            members: vec!["sp-a".into()],
        }));
        assert_eq!(ret.state, MendingState::Returned);
        assert_eq!(ret.returned, ["sp-a"]);
        assert!(ret.expired);
        let later = step(
            &provisionally(Provisional::Flaky),
            MendingEventKind::Provisional {
                verdict: Provisional::Unsure,
                diagnosis: "second thoughts".into(),
            },
        );
        assert_eq!(at_deadline(&later).state, MendingState::Unsure);
        let bare = at_deadline(&picked(1000));
        assert_eq!(bare.state, MendingState::Returned);
        assert!(bare.returned.is_empty() && bare.expired);
    }

    #[test_id(tsvq67y)]
    #[test]
    fn a_settled_failure_is_accounted_as_settled_by_its_deadline_and_a_timely_verdict_is_not() {
        let r = step(
            &provisionally(Provisional::Environment),
            MendingEventKind::Expire { at: 1300 },
        );
        assert_eq!(
            r.end_account().unwrap(),
            "settled at its deadline on the mender's provisional environment: leaning"
        );
        let timely = step(
            &provisionally(Provisional::Environment),
            MendingEventKind::Environment { at: 1100 },
        );
        assert_eq!(timely.end_account(), None);
        let taken = format!("taken at noon, {SILENT_SINCE}");
        let noted = step(
            &picked(1000),
            MendingEventKind::Diagnosis {
                text: taken.clone(),
            },
        );
        let silent = step(&noted, MendingEventKind::Unsure { at: 1100 });
        assert_eq!(silent.end_account(), Some(taken));
    }

    #[test_id(tibwmbw)]
    #[test]
    fn nothing_the_mender_sends_moves_the_deadline() {
        let r = picked(1000);
        let r = step(&r, MendingEventKind::TriageEnded { at: 1050 });
        let r = step(&r, MendingEventKind::Diagnosis { text: "x".into() });
        assert_eq!((r.deadline, r.triage_ended_at), (Some(1300), Some(1050)));
        assert!(
            matches!(
                refusal(&r, MendingEventKind::TriageEnded { at: 1060 }),
                Refusal::IllegalTransition { .. }
            ),
            "triage ends once"
        );
        assert!(matches!(
            refusal(
                &r,
                MendingEventKind::Pickup {
                    at: 1200,
                    deadline_s: 300
                }
            ),
            Refusal::IllegalTransition { .. }
        ));
    }

    #[test_id(tl4uowv)]
    #[test]
    fn an_unreached_outcome_settles_a_row_as_its_own_state_which_reads_back_by_name() {
        let r = step(&picked(1000), MendingEventKind::Unreached { at: 1100 });
        assert_eq!(r.state, MendingState::Unreached);
        assert!(r.state.is_terminal());
        assert_eq!(MendingState::from_str(r.state.as_str()), Some(r.state));
        assert_ne!(r.state, MendingState::Flaky);
        assert_ne!(r.state, MendingState::Returned);
    }

    #[test_id(tmzx3tz)]
    #[test]
    fn an_unreached_row_reopens_to_waiting_with_no_pickup_and_only_from_unreached() {
        let unreached = step(&picked(1000), MendingEventKind::Unreached { at: 1100 });
        let r = step(&unreached, MendingEventKind::Reopen { at: 1200 });
        assert_eq!(r.state, MendingState::Waiting);
        assert_eq!((r.picked_at, r.deadline, r.diagnosis), (None, None, None));
        assert!(matches!(
            refusal(&picked(1000), MendingEventKind::Reopen { at: 1100 }),
            Refusal::IllegalTransition { .. }
        ));
    }

    #[test_id(tncnveq)]
    #[test]
    fn every_outcome_settles_a_row_before_its_deadline() {
        let outcomes = [
            (MendingEventKind::Mended { at: 1299 }, MendingState::Mended),
            (
                MendingEventKind::Environment { at: 1299 },
                MendingState::Environment,
            ),
            (MendingEventKind::Flaky { at: 1299 }, MendingState::Flaky),
            (MendingEventKind::Unsure { at: 1299 }, MendingState::Unsure),
            (
                MendingEventKind::Unreached { at: 1299 },
                MendingState::Unreached,
            ),
            (
                MendingEventKind::Return {
                    at: 1299,
                    diagnosis: "d".into(),
                    members: vec![],
                },
                MendingState::Returned,
            ),
        ];
        for (kind, state) in outcomes {
            assert_eq!(step(&picked(1000), kind).state, state);
        }
        let r = step(
            &picked(1000),
            MendingEventKind::Return {
                at: 1299,
                diagnosis: "d".into(),
                members: vec![],
            },
        );
        assert_eq!(r.diagnosis.as_deref(), Some("d"));
    }

    #[test_id(tzzmbv2)]
    #[test]
    fn an_outcome_at_or_past_the_deadline_is_refused() {
        for kind in [
            MendingEventKind::Mended { at: 1300 },
            MendingEventKind::Environment { at: 1300 },
            MendingEventKind::Flaky { at: 1300 },
            MendingEventKind::Unsure { at: 1300 },
            MendingEventKind::Unreached { at: 1300 },
            MendingEventKind::Return {
                at: 1300,
                diagnosis: "late".into(),
                members: vec![],
            },
            MendingEventKind::TriageEnded { at: 1300 },
        ] {
            assert_eq!(
                refusal(&picked(1000), kind),
                Refusal::DeadlinePassed {
                    deadline: 1300,
                    at: 1300
                }
            );
        }
    }

    const BUILD: Reporter = Reporter { pid: 41, start: 7 };
    const OTHER: Reporter = Reporter { pid: 42, start: 9 };

    fn started(at: i64, by: Reporter) -> MendingEventKind {
        MendingEventKind::CompileStarted {
            at,
            by,
            bound_s: 3600,
            check: None,
        }
    }

    fn ended(at: i64, by: Reporter) -> MendingEventKind {
        MendingEventKind::CompileEnded {
            at,
            by: vec![by],
            green: false,
        }
    }

    #[test_id(t5ne0yh)]
    #[test]
    fn the_time_a_compile_takes_is_not_counted_toward_the_deadline() {
        let r = step(&picked(1000), started(1060, BUILD));
        let r = step(&r, ended(1300, BUILD));
        assert_eq!(
            step(&r, MendingEventKind::Mended { at: 1500 }).state,
            MendingState::Mended
        );
        assert!(matches!(
            refusal(&r, MendingEventKind::Expire { at: 1500 }),
            Refusal::IllegalTransition { .. }
        ));
        assert_eq!(
            refusal(&r, MendingEventKind::Mended { at: 1541 }),
            Refusal::DeadlinePassed {
                deadline: 1540,
                at: 1541
            }
        );
        assert!(step(&r, MendingEventKind::Expire { at: 1541 }).expired);
    }

    #[test_id(t9xolzz)]
    #[test]
    fn a_running_compile_holds_the_deadline_off_and_overlapping_ones_count_once() {
        let r = step(&picked(1000), started(1290, BUILD));
        assert!(!r.overdue(4000));
        assert_eq!(r.deadline_at(1500), Some(1510));
        let r = step(&r, started(1400, OTHER));
        let r = step(&r, ended(1500, BUILD));
        assert_eq!(r.deadline_at(1600), Some(1610), "one is still compiling");
        let r = step(&r, ended(1700, OTHER));
        assert_eq!((r.deadline, r.compile.clone()), (Some(1710), None));
        assert!(matches!(
            refusal(&r, ended(1701, OTHER)),
            Refusal::IllegalTransition { .. }
        ));
    }

    #[test_id(tkkw2o8)]
    #[test]
    fn a_compile_begun_at_or_past_the_deadline_revives_nothing() {
        assert_eq!(
            refusal(&picked(1000), started(1300, BUILD)),
            Refusal::DeadlinePassed {
                deadline: 1300,
                at: 1300
            }
        );
    }

    #[test_id(tczyz5h)]
    #[test]
    fn a_compile_that_never_ends_stops_moving_the_deadline_at_its_bound() {
        let begin = |at, by| MendingEventKind::CompileStarted {
            at,
            by,
            bound_s: 100,
            check: None,
        };
        let r = step(&picked(1000), begin(1010, BUILD));
        assert_eq!(r.deadline_at(9000), Some(1400));
        assert!(r.overdue(1400));
        // A second compile long after the first lapsed does not win back the gap.
        let r = step(&r, begin(1300, OTHER));
        assert_eq!(r.deadline_at(1300), Some(1400));
        assert_eq!(r.deadline_at(9000), Some(1500));
    }

    fn check_started(at: i64, by: Reporter, bound_s: u64) -> MendingEventKind {
        MendingEventKind::CompileStarted {
            at,
            by,
            bound_s,
            check: Some(CheckRun {
                crates: vec!["spira-config".into()],
                head: "abc".into(),
            }),
        }
    }

    fn check_ended(at: i64, by: Reporter, green: bool) -> MendingEventKind {
        MendingEventKind::CompileEnded {
            at,
            by: vec![by],
            green,
        }
    }

    #[test_id(t3cecos)]
    #[test]
    fn the_whole_run_of_a_check_is_not_counted_toward_the_deadline() {
        let r = step(&picked(1000), check_started(1000, BUILD, 3600));
        let r = step(&r, check_ended(1400, BUILD, true));
        assert_eq!((r.deadline, r.compile.clone()), (Some(1700), None));
        assert!(!r.overdue(1699));
        assert!(r.overdue(1700));
    }

    #[test_id(t7lzqy8)]
    #[test]
    fn a_check_that_never_ends_stops_moving_the_deadline_at_its_bound() {
        let r = step(&picked(1000), check_started(1000, BUILD, 500));
        assert_eq!(r.deadline_at(9000), Some(1800));
        assert!(r.overdue(1800));
    }

    #[test_id(tlhuqq6)]
    #[test]
    fn only_a_check_that_ends_green_is_on_record() {
        let run = CheckRun {
            crates: vec!["spira-config".into()],
            head: "abc".into(),
        };
        let red = step(
            &step(&picked(1000), check_started(1000, BUILD, 3600)),
            check_ended(1100, BUILD, false),
        );
        assert!(red.checked.is_empty());
        let green = step(
            &step(&picked(1000), check_started(1000, BUILD, 3600)),
            check_ended(1100, BUILD, true),
        );
        assert_eq!(green.checked, vec![run]);
        let plain = step(
            &step(&picked(1000), started(1000, BUILD)),
            check_ended(1100, BUILD, true),
        );
        assert!(plain.checked.is_empty(), "a compile is no check");
    }

    #[test_id(t142x45)]
    #[test]
    fn an_outcome_given_while_compiling_keeps_the_deadline_it_was_judged_by() {
        let r = step(&picked(1000), started(1100, BUILD));
        let r = step(&r, MendingEventKind::Mended { at: 1400 });
        assert_eq!((r.deadline, r.compile), (Some(1600), None));
    }

    #[test_id(tvv4m41)]
    #[test]
    fn expire_returns_with_the_diagnosis_written_so_far_and_only_when_overdue() {
        let r = step(
            &picked(1000),
            MendingEventKind::Diagnosis {
                text: "half a diagnosis".into(),
            },
        );
        assert!(matches!(
            refusal(&r, MendingEventKind::Expire { at: 1299 }),
            Refusal::IllegalTransition { .. }
        ));
        assert!(!r.overdue(1299) && r.overdue(1300));
        let r = step(&r, MendingEventKind::Expire { at: 1300 });
        assert_eq!(
            (r.state, r.diagnosis.as_deref()),
            (MendingState::Returned, Some("half a diagnosis"))
        );
        assert!(matches!(
            refusal(&r, MendingEventKind::Expire { at: 9999 }),
            Refusal::Terminal { .. }
        ));
    }

    #[test_id(t06fshn)]
    #[test]
    fn a_waiting_row_never_expires_and_has_no_outcome() {
        let r = MendingRow::failed("b1", 1, "s");
        assert!(!r.overdue(i64::MAX));
        for kind in [
            MendingEventKind::Expire { at: i64::MAX },
            MendingEventKind::Mended { at: 1 },
            MendingEventKind::Diagnosis { text: "x".into() },
        ] {
            assert!(matches!(
                refusal(&r, kind),
                Refusal::IllegalTransition { .. }
            ));
        }
    }

    #[test_id(txdl2dp)]
    #[test]
    fn the_queue_notes_why_an_unpicked_failure_has_no_mender_and_settles_it_but_gives_no_verdict() {
        let r = MendingRow::failed("b1", 1, "s");
        let by_queue = |row: &MendingRow, kind| {
            let ev = MendingEvent {
                expect: row.state,
                version: row.version,
                kind,
                actor: QUEUE_ACTOR.into(),
            };
            apply(row, &ev)
        };
        let noted = by_queue(&r, MendingEventKind::Diagnosis { text: "why".into() }).row;
        assert_eq!(
            (noted.state, noted.diagnosis.as_deref()),
            (MendingState::Waiting, Some("why"))
        );
        let settled = by_queue(&noted, MendingEventKind::Unsure { at: 5 }).row;
        assert_eq!(settled.state, MendingState::Unsure);
        assert_eq!(
            by_queue(&r, MendingEventKind::Flaky { at: 5 }).row.state,
            MendingState::Waiting
        );
    }

    #[test_id(tt23ug7)]
    #[test]
    fn the_concierge_and_operator_settle_an_unpicked_failure_and_no_one_else_does() {
        let r = MendingRow::failed("b1", 1, "s");
        for actor in ["concierge", "operator"] {
            for (kind, state) in [
                (
                    MendingEventKind::Environment { at: 5 },
                    MendingState::Environment,
                ),
                (MendingEventKind::Flaky { at: 5 }, MendingState::Flaky),
                (MendingEventKind::Unsure { at: 5 }, MendingState::Unsure),
                (
                    MendingEventKind::Unreached { at: 5 },
                    MendingState::Unreached,
                ),
                (MendingEventKind::Mended { at: 5 }, MendingState::Mended),
                (
                    MendingEventKind::Return {
                        at: 5,
                        diagnosis: "d".into(),
                        members: vec![],
                    },
                    MendingState::Returned,
                ),
            ] {
                let out = apply(
                    &r,
                    &MendingEvent {
                        expect: r.state,
                        version: r.version,
                        kind,
                        actor: actor.into(),
                    },
                );
                assert!(
                    out.applied && out.row.state == state,
                    "{actor} {state:?}: {:?}",
                    out.refusal
                );
            }
        }
        for actor in ["dwarf-x", "unknown", "Concierge"] {
            let kind = MendingEventKind::Environment { at: 5 };
            let out = apply(
                &r,
                &MendingEvent {
                    expect: r.state,
                    version: r.version,
                    kind,
                    actor: actor.into(),
                },
            );
            assert!(
                matches!(out.refusal, Some(Refusal::IllegalTransition { .. })),
                "{actor}"
            );
        }
    }

    #[test_id(tf5iv1f)]
    #[test]
    fn stale_version_and_expect_mismatch_never_mutate() {
        let r = picked(1000);
        let out = apply(
            &r,
            &MendingEvent {
                expect: r.state,
                version: 0,
                kind: MendingEventKind::Expire { at: 5000 },
                actor: "t".into(),
            },
        );
        assert!(matches!(out.refusal, Some(Refusal::StaleVersion { .. })) && out.row == r);
        let out = apply(
            &r,
            &MendingEvent {
                expect: MendingState::Waiting,
                version: r.version,
                kind: MendingEventKind::Expire { at: 5000 },
                actor: "t".into(),
            },
        );
        assert!(matches!(out.refusal, Some(Refusal::ExpectMismatch { .. })) && out.row == r);
    }

    fn ch(path: &str, added: u32, deleted: u32) -> FileChange {
        FileChange {
            path: path.into(),
            added,
            deleted,
        }
    }

    fn facts(changes: Vec<FileChange>) -> MendFacts {
        MendFacts {
            member_files: changes.iter().map(|c| c.path.clone()).collect(),
            changes,
            ..Default::default()
        }
    }

    fn fences() -> Vec<String> {
        vec![
            "gate/".into(),
            "spira/fence-list".into(),
            "spira/inventory*".into(),
        ]
    }

    #[test_id(tmu4hpn)]
    #[test]
    fn a_mend_that_must_be_reported_is_taken_without_an_ask_and_says_why() {
        let outside = MendFacts {
            member_files: vec![],
            ..facts(vec![ch("lib/other.rs", 1, 0)])
        };
        for (f, why) in [
            (
                facts(vec![ch("gate/src/lib.rs", 3, 1)]),
                "gate/src/lib.rs is gate or fence code",
            ),
            (
                facts(vec![ch("queue/tests/it.rs", 2, 2)]),
                "queue/tests/it.rs changes a test's expectation (2 lines removed)",
            ),
            (outside, "lib/other.rs is outside every member's diff"),
        ] {
            assert_eq!(assess(&f, &fences()), Ok(vec![why.to_string()]));
        }
    }

    #[test_id(t1jxsga)]
    #[test]
    fn a_trailing_star_fences_a_prefix_and_a_bare_entry_only_itself() {
        assert!(
            is_fence("spira/inventory-deny", &fences()) && is_fence("spira/fence-list", &fences())
        );
        assert!(!is_fence("spira/fence-list-extra", &fences()) && !is_fence("gates/x", &fences()));
    }

    #[test_id(txngubs)]
    #[test]
    fn a_plain_in_diff_source_edit_needs_no_ask() {
        assert_eq!(
            assess(&facts(vec![ch("queue/src/ops/round.rs", 5, 5)]), &fences()),
            Ok(vec![])
        );
    }

    #[test_id(tkqqcu0)]
    #[test]
    fn a_changed_expectation_and_an_outside_edit_each_need_an_ask() {
        assert_eq!(
            escalations(
                &facts(vec![ch("queue/src/tests/round.rs", 2, 2)]),
                &fences()
            )
            .len(),
            1
        );
        assert!(
            escalations(&facts(vec![ch("spira/test-x.sh", 9, 0)]), &fences()).is_empty(),
            "adding to a test is not changing its expectation"
        );
        let mut f = facts(vec![ch("lib/other.rs", 1, 0)]);
        f.member_files = vec!["lib/mine.rs".into()];
        assert_eq!(
            escalations(&f, &fences()),
            vec!["lib/other.rs is outside every member's diff".to_string()]
        );
    }

    #[test_id(thkx4rh)]
    #[test]
    fn a_tip_without_its_green_checks_is_refused() {
        let mut f = facts(vec![ch("queue/src/lib.rs", 1, 0)]);
        f.required_checks = vec!["crate:queue".into(), "suite:spira/test-a.sh".into()];
        f.checked = vec!["crate:queue".into()];
        let Err(Refusal::MendRefused { reasons }) = assess(&f, &fences()) else {
            panic!("missing check accepted")
        };
        assert_eq!(
            reasons,
            vec!["no green check recorded for suite:spira/test-a.sh".to_string()]
        );
        f.checked.push("suite:spira/test-a.sh".into());
        assert_eq!(assess(&f, &fences()), Ok(vec![]));
    }

    #[test_id(tc14s8r)]
    #[test]
    fn required_checks_name_crates_and_the_suites_that_reference_non_rust_files() {
        let paths = vec![
            "queue/src/a.rs".to_string(),
            "spira/lib.sh".to_string(),
            "spira/test-b.sh".to_string(),
        ];
        let got = required_checks(
            &paths,
            |p| p.split_once("/src/").map(|(c, _)| c.to_string()),
            |p| {
                if p == "spira/lib.sh" {
                    vec!["spira/test-a.sh".into()]
                } else {
                    vec![]
                }
            },
        );
        assert_eq!(
            got,
            vec![
                "crate:queue",
                "suite:spira/test-a.sh",
                "suite:spira/test-b.sh"
            ]
        );
    }

    #[test_id(t2lqvit)]
    #[test]
    fn a_return_stores_the_members_it_sends_back_on_the_row() {
        let ret = |r: &MendingRow| {
            step(
                r,
                MendingEventKind::Return {
                    at: 1100,
                    diagnosis: "d".into(),
                    members: vec!["sp-b".into()],
                },
            )
        };
        assert_eq!(ret(&picked(1000)).returned, vec!["sp-b".to_string()]);
        let mut w = MendingRow::failed("b1", 1, "test-x.sh");
        let out = apply(
            &w,
            &MendingEvent {
                expect: w.state,
                version: w.version,
                kind: MendingEventKind::Return {
                    at: 5,
                    diagnosis: "d".into(),
                    members: vec!["sp-b".into()],
                },
                actor: "concierge".into(),
            },
        );
        w = out.row;
        assert_eq!(w.returned, vec!["sp-b".to_string()]);
    }

    #[test_id(t8c09nb)]
    #[test]
    fn an_expiry_returns_no_members() {
        let r = step(&picked(1000), MendingEventKind::Expire { at: 1300 });
        assert!(r.returned.is_empty());
    }

    #[test_id(tgg2zdt)]
    #[test]
    fn a_return_event_without_members_still_parses() {
        let k: MendingEventKind =
            serde_json::from_str(r#"{"Return":{"at":3,"diagnosis":"d"}}"#).unwrap();
        assert_eq!(
            k,
            MendingEventKind::Return {
                at: 3,
                diagnosis: "d".into(),
                members: vec![]
            }
        );
    }
    #[test_id(tgzfflh)]
    #[test]
    fn a_resolution_that_drops_a_line_a_side_added_is_named_with_its_file_and_side() {
        let keep = [Resolved {
            path: "a.rs",
            base: "x\n",
            member: "x\nm\n",
            onto: "x\no\n",
            result: "x\nm\no\n",
        }];
        assert!(
            resolution_drops(&keep).is_empty(),
            "positive control: a resolution keeping both sides drops nothing"
        );
        let drop = [Resolved {
            path: "a.rs",
            base: "x\n",
            member: "x\nm\n",
            onto: "x\no\n",
            result: "x\no\n",
        }];
        assert_eq!(
            resolution_drops(&drop),
            ["a.rs: the resolution drops a line the member added: m"]
        );
    }

    struct Repo {
        files: Vec<(&'static str, &'static str, &'static str)>,
    }

    impl Sides for Repo {
        fn merge_parent(&self, tip: &str) -> Option<String> {
            (tip == "merge").then(|| "onto".to_string())
        }
        fn fork(&self, _: &str, _: &str) -> Option<String> {
            Some("fork".into())
        }
        fn changed(&self, from: &str, to: &str) -> Result<Vec<String>, String> {
            let paths: std::collections::BTreeSet<&str> =
                self.files.iter().map(|(_, p, _)| *p).collect();
            Ok(paths
                .into_iter()
                .filter(|p| self.text(from, p) != self.text(to, p))
                .map(String::from)
                .collect())
        }
        fn text(&self, rev: &str, path: &str) -> String {
            self.files
                .iter()
                .find(|(r, p, _)| *r == rev && *p == path)
                .map(|(_, _, t)| t.to_string())
                .unwrap_or_default()
        }
    }

    #[test_id(tvehhan)]
    #[test]
    fn a_resolution_is_refused_unless_it_is_a_merge_of_the_other_side_that_keeps_every_added_line()
    {
        let repo = |result| Repo {
            files: vec![
                ("fork", "a.rs", "x\n"),
                ("member", "a.rs", "x\nm\n"),
                ("onto", "a.rs", "x\no\n"),
                ("merge", "a.rs", result),
            ],
        };
        assert_eq!(
            resolution_refusal(&repo("x\nm\no\n"), "member", "merge"),
            Ok(())
        );
        let lossy = resolution_refusal(&repo("x\no\n"), "member", "merge").unwrap_err();
        assert!(
            lossy.contains("drops a line the member added: m"),
            "{lossy}"
        );
        let plain = resolution_refusal(&repo("x\nm\no\n"), "member", "plain").unwrap_err();
        assert!(plain.contains("not a merge commit"), "{plain}");
    }

    fn edits(files: Vec<(&'static str, &'static str, &'static str)>) -> Vec<FileChange> {
        resolution_edits(&Repo { files }, "member", "merge").unwrap()
    }

    fn conflict(
        fork: &'static str,
        member: &'static str,
        onto: &'static str,
        result: &'static str,
    ) -> Vec<(&'static str, &'static str, &'static str)> {
        vec![
            ("fork", "a.rs", fork),
            ("member", "a.rs", member),
            ("onto", "a.rs", onto),
            ("merge", "a.rs", result),
        ]
    }

    #[test_id(tb96qz3)]
    #[test]
    fn a_resolutions_own_edits_are_the_lines_neither_parent_holds_and_the_shared_ones_it_drops() {
        let sides = |result| {
            conflict(
                "keep\n",
                "keep\nmember line\n",
                "keep\nother line\n",
                result,
            )
        };
        assert_eq!(
            edits(sides("keep\nmember line\nother line\nown line\n")),
            [ch("a.rs", 1, 0)]
        );
        assert_eq!(edits(sides("keep\nmember line\nother line\n")), []);
        assert_eq!(
            edits(sides("member line\nother line\n")),
            [ch("a.rs", 0, 1)]
        );

        let mut third = sides("keep\nmember line\nother line\n");
        third.extend([
            ("fork", "c.rs", "one\ntwo\n"),
            ("member", "c.rs", "one\ntwo\n"),
            ("onto", "c.rs", "one\ntwo\n"),
            ("merge", "c.rs", "one\nthree\nfour\n"),
        ]);
        assert_eq!(edits(third), [ch("c.rs", 2, 1)]);
    }

    #[test_id(t9sajjq)]
    #[test]
    fn a_change_no_line_counts_is_listed_when_both_parents_hold_the_same_file() {
        let steps = |result| conflict("a\nb\n", "a\nb\n", "a\nb\n", result);
        assert_eq!(edits(steps("b\na\n")), [ch("a.rs", 0, 0)]);
        assert_eq!(edits(steps("a\nb\n")), []);
    }

    #[test_id(tlpdjku)]
    #[test]
    fn a_repeated_line_counts_by_its_copies_and_a_merged_in_copy_never_does() {
        assert_eq!(
            edits(conflict(
                "}\n",
                "m {\n}\n}\n",
                "o {\n}\n}\n",
                "m {\n}\no {\n}\n}\n"
            )),
            [],
            "each side's closing brace is that side's line"
        );
        assert_eq!(
            edits(conflict(
                "check\ncheck\n",
                "m\ncheck\ncheck\n",
                "check\ncheck\no\n",
                "m\ncheck\no\n"
            )),
            [ch("a.rs", 0, 1)]
        );
        assert_eq!(
            edits(conflict(
                "step\n",
                "step\nm\n",
                "o\nstep\n",
                "o\nstep\nm\nstep\n"
            )),
            [ch("a.rs", 1, 0)]
        );
    }

    #[test_id(ttr5fzs)]
    #[test]
    fn a_resolution_is_refused_for_a_line_one_side_added_to_a_file_only_that_side_changed() {
        for (side, member, onto) in [
            ("the member", "x\nadded\n", "x\n"),
            ("the other side", "x\n", "x\nadded\n"),
        ] {
            let repo = |result| Repo {
                files: vec![
                    ("fork", "f.rs", "x\n"),
                    ("member", "f.rs", member),
                    ("onto", "f.rs", onto),
                    ("merge", "f.rs", result),
                ],
            };
            assert_eq!(
                resolution_refusal(&repo("x\n"), "member", "merge"),
                Err(format!(
                    "f.rs: the resolution drops a line {side} added: added"
                ))
            );
            assert_eq!(
                resolution_refusal(&repo("x\nadded\n"), "member", "merge"),
                Ok(())
            );
        }
    }

    #[test_id(tt9cfjm)]
    #[test]
    fn a_resolutions_edit_to_a_file_only_one_side_changed_is_counted_against_that_sides_copy() {
        let one_sided = |member, onto, result| {
            edits(vec![
                ("fork", "f.rs", "a\nb\n"),
                ("member", "f.rs", member),
                ("onto", "f.rs", onto),
                ("merge", "f.rs", result),
            ])
        };
        assert_eq!(one_sided("a\n", "a\nb\n", "a\nb\n"), [ch("f.rs", 1, 0)]);
        assert_eq!(
            one_sided("a\nb\nc\n", "a\nb\n", "a\nb\n"),
            [ch("f.rs", 0, 0)]
        );
        assert_eq!(one_sided("a\n", "a\nb\n", "a\n"), []);
        assert_eq!(one_sided("a\n", "a\nb\n", "a\nown\n"), [ch("f.rs", 1, 0)]);
        assert_eq!(one_sided("a\nb\n", "a\nb\n", "a\nb\n"), []);
    }
}
