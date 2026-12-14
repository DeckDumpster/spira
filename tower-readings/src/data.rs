//! The sweep's readings, as the source program publishes them. A reading a fact does not carry is
//! left at its default, which says nothing: only a positive reading raises or clears anything.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

pub use watchtower_dues::Due;

/// The `SP_*` and `YIELD_*` key-value map of the sweep. An absent or empty key reads `?`, never `0`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Env(BTreeMap<String, String>);

impl Env {
    pub fn from_pairs(pairs: impl IntoIterator<Item = (String, String)>) -> Env {
        Env(pairs.into_iter().collect())
    }

    pub fn set(&mut self, key: impl Into<String>, value: impl Into<String>) {
        self.0.insert(key.into(), value.into());
    }

    pub fn g(&self, key: &str) -> &str {
        match self.0.get(key) {
            Some(v) if !v.is_empty() => v,
            _ => "?",
        }
    }

    pub fn raw(&self, key: &str) -> Option<&str> {
        self.0.get(key).map(String::as_str)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Halt {
    pub since: String,
    pub why: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Drain {
    #[default]
    NotDraining,
    Draining {
        since: String,
        mins: Option<i64>,
    },
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThrottleState {
    pub since: Option<String>,
    pub depth: Option<String>,
    pub drain: Option<String>,
    pub override_off: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GateWait {
    pub oldest_wait: Option<i64>,
    pub oldest_branch: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Silence {
    /// Each inbox job the worker could have started for longer than the window: bead, repo,
    /// seconds since it was queued; longest wait first.
    pub waiting: Vec<(String, String, i64)>,
    pub last_gate: Option<String>,
    pub host_round_open: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Slow {
    pub p90: i64,
    pub rows: usize,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiskMem {
    pub disk_breach: bool,
    pub disk_disp: String,
    pub mem_breach: bool,
    pub mem_disp: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Sample {
    pub periods: i64,
    pub throttled: i64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Count {
    Known(u32),
    #[default]
    Unknown,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Lapsed {
    pub count: Count,
    pub section: String,
}

/// The thresholds the source read, which the escalations judge the readings against.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Limits {
    pub unsent_warn_h: i64,
    pub closed_stranded_warn_h: i64,
    pub drain_warn_mins: i64,
    pub gate_silence_window_s: i64,
    pub gate_deadline_s: i64,
    pub idle_while_ready_n: usize,
    pub failed_units_warn_mins: i64,
    /// The checkout whose unadopted branches the alarm names.
    pub spira_run: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SweepData {
    pub now: i64,
    pub env: Env,
    pub halt: Option<Halt>,
    pub drain: Drain,
    pub throttle: ThrottleState,
    pub since_land_disp: String,
    pub last_land_id: Option<String>,
    pub gate_wait: GateWait,
    pub gate_win_label: String,
    /// `gate.log` was read and the queue listed: only then does an empty `gate_silence` say the gate is heard from.
    pub gate_read: bool,
    /// `gate.log` held enough rows to judge: only then does an empty `gate_slow` say it is not slow.
    pub gate_slow_judged: bool,
    /// The dwarf ledger was read: only then does a rune missing from `idle_while_ready` say it is not idle.
    pub idle_read: bool,
    pub gate_silence: Option<Silence>,
    pub gate_slow: Option<Slow>,
    pub gate_build_p90: Option<i64>,
    pub nv_worst: i64,
    pub nv_worst_key: Option<String>,
    pub nv_win_label: String,
    pub unsent_inflight_disp: String,
    pub yield_win_label: String,
    pub yield_note: String,
    pub tmp_pct: String,
    pub disk: DiskMem,
    pub dwarves_live_disp: String,
    pub cpu_throttle_breach: bool,
    pub cpu_throttle_disp: String,
    pub cpu_throttle_samples: BTreeMap<String, Sample>,
    /// `None` when the failed-unit list could not be read.
    pub failed_units: Option<Vec<String>>,
    pub failed_invocations: BTreeMap<String, String>,
    pub failed_unit_names: String,
    pub failed_units_warn_mins: i64,
    pub czar_block: String,
    pub lapsed: Lapsed,
    pub lapsed_now: String,
    pub guard_block: String,
    pub snap_age_disp: String,
    pub snap_age_disp_raw: String,
    pub snap_age: Option<i64>,
    pub lapsed_count_disp: String,
    pub ask_label: String,
    /// The file the throttle override is set in, which the report tells the reader.
    pub config_file: String,
    /// (rune, ready, last idle reason)
    pub idle_while_ready: Vec<(String, u32, String)>,
    pub release_status: Option<String>,
    pub slow_probes: Vec<String>,
    /// Epoch seconds at which a reading next crosses its threshold with no write.
    pub due_at: Vec<Due>,
    /// The references the intake holds an alarm for, from its state file.
    pub held: Vec<String>,
    /// The held references that ended with no detector to say so: a quiet one past the reminder
    /// interval, a failed unit's whose later run succeeded.
    pub ended: Vec<String>,
    pub limits: Limits,
    /// The beads the lifecycle record has IN_DELIVERY; `None` when it did not answer.
    pub in_delivery: Option<Vec<String>>,
}

impl SweepData {
    pub fn halted(&self) -> bool {
        self.halt.is_some()
    }

    pub fn draining(&self) -> bool {
        matches!(self.drain, Drain::Draining { .. })
    }
}

/// What the prompt request is handed: the report's text and the lapse marker it advances.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Prompt {
    pub text: String,
    pub lapsed_now: Option<String>,
}
