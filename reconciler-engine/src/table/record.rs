//! What the engine keeps per gap, and the port it keeps it through. The record is the only
//! thing stored: unstepped gaps are recomputed every pass.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};

/// The reconciler's own prefix in the control store; one key per row beneath it.
pub const RECORD_PREFIX: &str = "reconciler/rows/";
pub const BACKOFF_CAP_MS: u64 = 24 * 3600 * 1000;
/// What a record keeps of a gap's history; the oldest entries go first, so the evidence handed on is the latest.
pub const MEASUREMENTS_KEPT: usize = 100;
pub const STEPS_KEPT: usize = 50;

/// The judgement a step awaits: the gap it expected and by when.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Awaiting {
    pub step: String,
    pub expected_gap: f64,
    pub taken_ms: u64,
    pub by_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Measurement {
    pub at_ms: u64,
    pub gap: f64,
}

/// What a judgement read: the gap measured then, and whether it was the shrinkage expected.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Judged {
    pub at_ms: u64,
    pub measured_gap: f64,
    pub effective: bool,
}

/// One step taken, and its judgement once there is one.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct StepTaken {
    pub label: String,
    pub taken_ms: u64,
    pub gap_before: f64,
    pub expected_gap: f64,
    pub judged: Option<Judged>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Record {
    pub first_seen_ms: u64,
    pub awaiting: Option<Awaiting>,
    pub ineffectual: u32,
    pub backoff_ms: u64,
    /// No step before this time; zero when none is held back.
    pub next_step_ms: u64,
    /// When the gap was handed on as an incident; no step is taken while it is set.
    #[serde(default)]
    pub handed_off_ms: Option<u64>,
    #[serde(default)]
    pub measurements: Vec<Measurement>,
    #[serde(default)]
    pub steps: Vec<StepTaken>,
    /// Measurements trimmed off the front of `measurements`, so the evidence says what it omits.
    #[serde(default)]
    pub measurements_dropped: u64,
}

impl Record {
    pub fn seen(now_ms: u64) -> Record {
        Record {
            first_seen_ms: now_ms,
            awaiting: None,
            ineffectual: 0,
            backoff_ms: 0,
            next_step_ms: 0,
            handed_off_ms: None,
            measurements: Vec::new(),
            steps: Vec::new(),
            measurements_dropped: 0,
        }
    }
}

/// The control store as the engine uses it. A put or delete that fails leaves the in-memory
/// record in force and is retried by the next pass that reaches the row.
pub trait RecordStore: Send {
    fn load(&self) -> Vec<(String, Record)>;
    fn put(&mut self, row: &str, record: &Record) -> Result<(), String>;
    fn delete(&mut self, row: &str) -> Result<(), String>;
}

/// A store that lives in memory and is shared by its clones, so a test can restart an engine on the same records.
#[derive(Clone, Default)]
pub struct MemRecords {
    rows: Arc<Mutex<BTreeMap<String, String>>>,
    writes: Arc<Mutex<u64>>,
}

impl MemRecords {
    pub fn writes(&self) -> u64 {
        *self.writes.lock().unwrap()
    }

    pub fn keys(&self) -> Vec<String> {
        self.rows.lock().unwrap().keys().cloned().collect()
    }
}

impl RecordStore for MemRecords {
    fn load(&self) -> Vec<(String, Record)> {
        self.rows
            .lock()
            .unwrap()
            .iter()
            .filter_map(|(k, v)| {
                Some((
                    k.strip_prefix(RECORD_PREFIX)?.to_string(),
                    serde_json::from_str(v).ok()?,
                ))
            })
            .collect()
    }

    fn put(&mut self, row: &str, record: &Record) -> Result<(), String> {
        let body = serde_json::to_string(record).map_err(|e| e.to_string())?;
        self.rows
            .lock()
            .unwrap()
            .insert(format!("{RECORD_PREFIX}{row}"), body);
        *self.writes.lock().unwrap() += 1;
        Ok(())
    }

    fn delete(&mut self, row: &str) -> Result<(), String> {
        if self
            .rows
            .lock()
            .unwrap()
            .remove(&format!("{RECORD_PREFIX}{row}"))
            .is_some()
        {
            *self.writes.lock().unwrap() += 1;
        }
        Ok(())
    }
}
