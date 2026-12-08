//! The engine's one way out for a gap its steps do not close: an incident through the intake,
//! raised once per row. The body is evidence: the measurements, each step and each judgement.

use std::fmt::Write as _;
use std::sync::{Arc, Mutex};

use super::record::Record;

/// The incident intake as the engine uses it. A reference raised again is a recurrence, not a new incident.
pub trait Incidents: Send {
    fn raise(&mut self, reference: &str, title: &str, body: &str) -> Result<(), String>;
}

pub fn reference_of(row: &str) -> String {
    format!("reconciler:{row}")
}

pub struct Handoff<'a> {
    pub row: &'a str,
    pub resource: &'a str,
    pub declares_step: bool,
    pub gap_now: f64,
    pub now_ms: u64,
    pub ineffectual_limit: u32,
    pub grace_ms: u64,
}

pub fn title(row: &str, declares_step: bool) -> String {
    if declares_step {
        format!("reconciler row {row}: its steps do not close the gap")
    } else {
        format!("reconciler row {row}: a gap with no declared step has stood past grace")
    }
}

pub fn unreadable_title(row: &str) -> String {
    format!("reconciler row {row}: its reading has gone unanswered past grace")
}

pub fn unreadable_body(row: &str, resource: &str, since_ms: u64, now_ms: u64, why: &str) -> String {
    format!("row: {row}\nunit: {resource}\nunreadable since: {since_ms}ms\nraised: {now_ms}ms\nlast answer: {why}\n")
}

pub fn body(h: &Handoff, record: &Record) -> String {
    let mut out = String::new();
    let _ = writeln!(
        out,
        "row: {}\nunit: {}\nfirst seen: {}ms\nraised: {}ms\ngap now: {}",
        h.row, h.resource, record.first_seen_ms, h.now_ms, h.gap_now
    );
    if h.declares_step {
        let _ = writeln!(
            out,
            "handed on after {} ineffectual steps (limit {})",
            record.ineffectual, h.ineffectual_limit
        );
    } else {
        let _ = writeln!(
            out,
            "the row declares no step; the gap stood past grace of {}ms",
            h.grace_ms
        );
    }
    let _ = writeln!(out, "\nmeasurements:");
    if record.measurements_dropped > 0 {
        let _ = writeln!(
            out,
            "  ({} earlier measurements omitted)",
            record.measurements_dropped
        );
    }
    for m in &record.measurements {
        let _ = writeln!(out, "  {}ms gap {}", m.at_ms, m.gap);
    }
    let _ = writeln!(out, "\nsteps:");
    for (n, s) in record.steps.iter().enumerate() {
        let _ = write!(
            out,
            "  {}. {}ms {}: gap {} expecting {}",
            n + 1,
            s.taken_ms,
            s.label,
            s.gap_before,
            s.expected_gap
        );
        match &s.judged {
            Some(j) => {
                let _ = writeln!(
                    out,
                    "; judged at {}ms: measured {}, {}",
                    j.at_ms,
                    j.measured_gap,
                    if j.effective {
                        "effective"
                    } else {
                        "ineffectual"
                    }
                );
            }
            None => {
                let _ = writeln!(out, "; not yet judged");
            }
        }
    }
    out
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Raised {
    pub reference: String,
    pub title: String,
    pub body: String,
}

/// An intake that lives in memory and is shared by its clones.
#[derive(Clone, Default)]
pub struct MemIncidents {
    raised: Arc<Mutex<Vec<Raised>>>,
    failing: Arc<Mutex<bool>>,
}

impl MemIncidents {
    pub fn raised(&self) -> Vec<Raised> {
        self.raised.lock().unwrap().clone()
    }

    /// While set, every raise is refused, as an intake that cannot reach its store refuses.
    pub fn fail(&self, failing: bool) {
        *self.failing.lock().unwrap() = failing;
    }
}

impl Incidents for MemIncidents {
    fn raise(&mut self, reference: &str, title: &str, body: &str) -> Result<(), String> {
        if *self.failing.lock().unwrap() {
            return Err("intake unreachable".into());
        }
        self.raised.lock().unwrap().push(Raised {
            reference: reference.into(),
            title: title.into(),
            body: body.into(),
        });
        Ok(())
    }
}
