//! A unit the scheduler started, as data: the name it runs under, the state and exit the manager
//! reports, and the tails of what it wrote.

pub mod fleet;
pub mod refusal;

use serde::{Deserialize, Serialize};

pub const UNIT_RAN: &str = "unit.ran";
pub const UNIT_STOP: &str = "unit.stop";
pub const UNIT_FACTS: &str = "unit.facts";
/// How many dwarf units are live: answered as [`LiveDwarves`].
pub const UNIT_LIVE_DWARVES: &str = "unit.live_dwarves";
/// Which of the rounds asked about have a live leg or pass scope: asked as [`RoundsAsk`], answered as [`RoundsLive`].
pub const UNIT_LIVE_ROUNDS: &str = "unit.live_rounds";

/// Reserved for units a task starts; installed units never carry it, so a parse of one is `None`.
pub const PREFIX: &str = "spira-run-";
pub const SUFFIX: &str = ".service";
/// systemd refuses a longer unit name.
pub const NAME_MAX: usize = 255;
/// The most of a stream a `unit.ran` carries.
pub const TAIL_MAX: usize = 4096;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EventKind {
    pub tag: String,
    pub body: String,
}

impl EventKind {
    pub fn new(tag: &str, body: &str) -> Self {
        EventKind {
            tag: tag.into(),
            body: body.into(),
        }
    }
}

/// A unit name the naming rule refuses.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NameRefused(pub String);

impl std::fmt::Display for NameRefused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for NameRefused {}

impl NameRefused {
    /// A refused name is always a deterministic refusal, never a fault that may clear.
    pub fn is_refused(&self) -> bool {
        true
    }
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct UnitHandle {
    pub name: String,
}

impl UnitHandle {
    /// An installed unit, addressed by its own name.
    pub fn named(name: &str) -> Self {
        UnitHandle { name: name.into() }
    }

    pub fn of(task: &str, key: &str) -> Result<Self, NameRefused> {
        Ok(UnitHandle {
            name: unit_name(task, key)?,
        })
    }

    /// `(task, key)` when the unit was started under the naming rule.
    pub fn owner(&self) -> Option<(String, String)> {
        parse_unit_name(&self.name)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum UnitState {
    Activating,
    Active,
    Deactivating,
    Inactive,
    Failed,
    /// The backend knows no such unit.
    #[default]
    Absent,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Exit {
    Code(i32),
    Signal(i32),
    Unknown,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnitFacts {
    pub state: UnitState,
    pub main_pid: Option<u32>,
    /// The last run's exit, once one has ended.
    pub exit: Option<Exit>,
    /// When the unit entered `state`, on the backend's clock.
    pub since_ms: Option<u64>,
}

impl UnitFacts {
    pub fn absent() -> Self {
        UnitFacts {
            state: UnitState::Absent,
            main_pid: None,
            exit: None,
            since_ms: None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnitRan {
    pub handle: UnitHandle,
    pub exit: Exit,
    pub duration_ms: u64,
}

impl UnitRan {
    pub fn event_kind(&self) -> EventKind {
        EventKind::new(UNIT_RAN, &serde_json::to_string(self).unwrap_or_default())
    }

    pub fn from_event_kind(k: &EventKind) -> Option<UnitRan> {
        (k.tag == UNIT_RAN)
            .then(|| serde_json::from_str(&k.body).ok())
            .flatten()
    }

    /// The key of this run when `task` started it.
    pub fn key_for(&self, task: &str) -> Option<String> {
        self.handle
            .owner()
            .filter(|(t, _)| t == task)
            .map(|(_, k)| k)
    }
}

#[derive(Serialize)]
struct RanBody<'a> {
    #[serde(flatten)]
    ran: &'a UnitRan,
    #[serde(flatten)]
    out: &'a RanOutput,
}

impl UnitRan {
    /// The `unit.ran` event with `out`'s tails beside the run; without tails it is
    /// [`UnitRan::event_kind`] exactly, and [`UnitRan::from_event_kind`] reads either.
    pub fn event_kind_with(&self, out: &RanOutput) -> EventKind {
        if out.is_empty() {
            return self.event_kind();
        }
        EventKind::new(
            UNIT_RAN,
            &serde_json::to_string(&RanBody { ran: self, out }).unwrap_or_default(),
        )
    }
}

/// Everything a backend can say about one unit: the [`UnitFacts`] summary plus the manager's own
/// words for it. `None` is "this backend cannot answer", never a guess. A struct of its own, not
/// new fields on `UnitFacts`, so every crate that builds a `UnitFacts` literal keeps compiling.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnitDetail {
    pub name: String,
    pub state: UnitState,
    pub exit: Option<Exit>,
    pub since_ms: Option<u64>,
    /// `LoadState`: loaded, not-found, masked, ...
    pub load_state: Option<String>,
    /// `UnitFileState` (is-enabled): enabled, disabled, static, transient, ...
    pub unit_file_state: Option<String>,
    /// `ActiveState`, verbatim.
    pub active_state: Option<String>,
    /// `SubState`: running, exited, dead, failed, ...
    pub sub_state: Option<String>,
    /// The type's `Result`: success, exit-code, signal, timeout, ...
    pub result: Option<String>,
    pub main_pid: Option<u32>,
    /// `NRestarts`: automatic restarts only, as systemd counts them.
    pub n_restarts: Option<u32>,
    /// `InvocationID` as 32 lowercase hex digits.
    pub invocation_id: Option<String>,
    /// `ExecMainStartTimestamp`, wall-clock milliseconds.
    pub exec_main_start_ms: Option<u64>,
    /// `ControlGroup`: the unit's cgroup path under the hierarchy root, while it has one.
    pub control_group: Option<String>,
    /// `Environment=`, one `NAME=value` per entry.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub environment: Vec<String>,
}

impl UnitDetail {
    pub fn absent(name: &str) -> Self {
        UnitDetail {
            name: name.into(),
            ..UnitDetail::default()
        }
    }

    /// The summary alone; every fact the summary does not hold is unanswered.
    pub fn from_facts(name: &str, f: &UnitFacts) -> Self {
        UnitDetail {
            name: name.into(),
            state: f.state,
            exit: f.exit,
            since_ms: f.since_ms,
            main_pid: f.main_pid,
            ..UnitDetail::default()
        }
    }

    pub fn facts(&self) -> UnitFacts {
        UnitFacts {
            state: self.state,
            main_pid: self.main_pid,
            exit: self.exit,
            since_ms: self.since_ms,
        }
    }
}

/// What a run wrote, its last [`TAIL_MAX`] bytes per stream; `None` for a run nobody captured.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RanOutput {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stdout_tail: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stderr_tail: Option<String>,
}

impl RanOutput {
    pub fn captured(stdout: &[u8], stderr: &[u8]) -> Self {
        RanOutput {
            stdout_tail: Some(tail(stdout)),
            stderr_tail: Some(tail(stderr)),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.stdout_tail.is_none() && self.stderr_tail.is_none()
    }

    /// The tails a `unit.ran` event carries, if any.
    pub fn from_event_kind(k: &EventKind) -> Option<RanOutput> {
        (k.tag == UNIT_RAN)
            .then(|| serde_json::from_str(&k.body).ok())
            .flatten()
    }
}

/// The last [`TAIL_MAX`] bytes of `b` as text: lossy, starting on a character boundary, and never
/// longer than the bound even after replacement characters.
pub fn tail(b: &[u8]) -> String {
    let mut from = b.len().saturating_sub(TAIL_MAX);
    while from < b.len() && b[from] & 0xC0 == 0x80 {
        from += 1;
    }
    let s = String::from_utf8_lossy(&b[from..]);
    let mut cut = s.len().saturating_sub(TAIL_MAX);
    while !s.is_char_boundary(cut) {
        cut += 1;
    }
    s[cut..].to_string()
}

fn keep(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'.' || b == b':'
}

pub fn escape(s: &str) -> String {
    s.bytes()
        .map(|b| {
            if keep(b) {
                (b as char).to_string()
            } else {
                format!("_{b:02x}")
            }
        })
        .collect()
}

pub fn unescape(s: &str) -> Option<String> {
    let b = s.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'_' => {
                let hex = std::str::from_utf8(b.get(i + 1..i + 3)?).ok()?;
                let byte = u8::from_str_radix(hex, 16).ok()?;
                if keep(byte) || hex.bytes().any(|h| h.is_ascii_uppercase()) {
                    return None;
                }
                out.push(byte);
                i += 3;
            }
            c if keep(c) => {
                out.push(c);
                i += 1;
            }
            _ => return None,
        }
    }
    String::from_utf8(out).ok()
}

/// `spira-run-<task>-<key>.service`, each part escaped so `-` appears only as the separator.
pub fn unit_name(task: &str, key: &str) -> Result<String, NameRefused> {
    if task.is_empty() || key.is_empty() {
        return Err(NameRefused(format!(
            "a unit needs a task and a key (task {task:?}, key {key:?})"
        )));
    }
    let name = format!("{PREFIX}{}-{}{SUFFIX}", escape(task), escape(key));
    if name.len() > NAME_MAX {
        return Err(NameRefused(format!(
            "unit name for task {task:?} is {} bytes, over systemd's {NAME_MAX}",
            name.len()
        )));
    }
    Ok(name)
}

/// The inverse of [`unit_name`]; `None` for any name it could not have produced.
pub fn parse_unit_name(name: &str) -> Option<(String, String)> {
    let body = name.strip_prefix(PREFIX)?.strip_suffix(SUFFIX)?;
    let (task, key) = body.split_once('-')?;
    let (task, key) = (unescape(task)?, unescape(key)?);
    (!task.is_empty() && !key.is_empty()).then_some((task, key))
}

/// A short stable digest of `s` (FNV-1a), so a unit name stays under systemd's bound.
pub fn digest(s: &str) -> String {
    let h = s.bytes().fold(0xcbf2_9ce4_8422_2325_u64, |h, b| {
        (h ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01b3)
    });
    format!("{h:016x}")
}

pub fn repo_stem_prefix(repo: &str) -> String {
    format!("{repo}.")
}

/// The answer to [`UNIT_LIVE_DWARVES`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LiveDwarves {
    pub live: usize,
}

/// A round of a repository, as [`UNIT_LIVE_ROUNDS`] is asked about it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoundAsk {
    pub repo: String,
    pub batch: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoundsAsk {
    pub rounds: Vec<RoundAsk>,
}

/// One round's answer: `live` is true when a leg or scope is running, and also when the units
/// could not be read, which `unread` then says.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoundLive {
    pub batch: String,
    pub live: bool,
    #[serde(default)]
    pub unread: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoundsLive {
    pub rounds: Vec<RoundLive>,
}

/// The leading part of a round leg's unit key: `<repo>.<digest of the round>`. Every unit and
/// scope a round's legs run in carries it, so abandoning the round can find them by name.
pub fn round_stem(repo: &str, round: &str) -> String {
    format!("{}{}", repo_stem_prefix(repo), &digest(round)[..12])
}
