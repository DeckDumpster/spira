//! The reconciler's one engine: a table of rows, each of six parts, run on the events its row
//! reads and on a backstop period. The engine owns when a row runs, the step budget, the gate a
//! step waits behind until it is judged, the backoff and the record; a row owns what its
//! resource wants, how to see it, how big the gap is, its one idempotent verb and how to judge it.

use std::collections::BTreeSet;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use spira_otel::metrics::MetricsSink;

use runtime::ports::Clock;

use handoff::Handoff;

mod config;
mod handoff;
pub mod metrics;
mod record;
mod row;

pub use config::{EngineConfig, BACKSTOP_KEY, GRACE_KEY, HANDOFF_KEY, STEP_BUDGET_KEY};
pub use handoff::{reference_of, Incidents, MemIncidents, Raised};
pub use record::{
    Awaiting, Judged, Measurement, MemRecords, Record, RecordStore, StepTaken, BACKOFF_CAP_MS,
    MEASUREMENTS_KEPT, RECORD_PREFIX, STEPS_KEPT,
};
pub use row::{Judgement, Observation, Part, Parts, Reads, RegisterError, Row, Stepped};

/// What woke the engine. Every wake but `Backstop` reaches only the rows that read it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Wake {
    Store(String),
    File(String),
    Unit(String),
    Forge(String),
    Backstop,
    /// Time alone: reaches the rows whose own judgement or backoff has come due, and no other.
    Due,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct PassReport {
    pub ran: Vec<String>,
    pub stepped: Vec<String>,
    pub satisfied: Vec<String>,
    pub unknown: Vec<String>,
    pub judged: Vec<(String, Judgement)>,
    pub deferred: Vec<String>,
    pub handed_off: Vec<String>,
    /// Rows whose gap stands handed on: still measured, no longer stepped.
    pub standing: Vec<String>,
    pub handoff_errors: Vec<String>,
    pub store_errors: Vec<String>,
    /// Each ran row that has a gap, with its size.
    pub gaps: Vec<(String, f64)>,
    /// Rows whose gap was first seen by this pass.
    pub new_gaps: Vec<String>,
    /// Rows a backstop pass found a gap in that no event had woken.
    pub found_by_timer: Vec<String>,
    pub store_calls: u64,
    pub bytes_written: u64,
    pub program_starts: u64,
}

struct Entry {
    row: Box<dyn Row>,
    record: Option<Record>,
    unsaved: bool,
    /// Since when the reading has gone unanswered, and whether that was handed on.
    unreadable: Option<(u64, bool)>,
}

pub struct Engine {
    cfg: EngineConfig,
    clock: Arc<dyn Clock>,
    store: Box<dyn RecordStore>,
    rows: Vec<Entry>,
    next_backstop_ms: u64,
    incidents: Box<dyn Incidents>,
    metrics: Option<MetricsSink>,
    program_starts: Arc<AtomicU64>,
}

impl Engine {
    pub fn new(
        cfg: EngineConfig,
        clock: Arc<dyn Clock>,
        store: Box<dyn RecordStore>,
        incidents: Box<dyn Incidents>,
    ) -> Engine {
        let next_backstop_ms = clock.now_ms() + cfg.backstop_ms;
        Engine {
            cfg,
            clock,
            store,
            rows: Vec::new(),
            next_backstop_ms,
            incidents,
            metrics: None,
            program_starts: Arc::default(),
        }
    }

    /// Pushes each pass's measures to `sink` at its end; the engine reads none of them back.
    pub fn with_metrics(mut self, sink: MetricsSink) -> Engine {
        self.metrics = Some(sink);
        self
    }

    /// A step that starts a program adds one here, so the pass that took it can report the cost.
    pub fn program_starts(&self) -> Arc<AtomicU64> {
        self.program_starts.clone()
    }

    pub fn register(&mut self, row: Box<dyn Row>) -> Result<(), RegisterError> {
        row::validate(row.as_ref())?;
        if let Some(other) = self.rows.iter().find(|e| e.row.name() == row.name()) {
            return Err(RegisterError::DuplicateName {
                row: other.row.name().to_string(),
            });
        }
        if let Some(other) = self
            .rows
            .iter()
            .find(|e| e.row.resource() == row.resource())
        {
            return Err(RegisterError::SameResource {
                resource: row.resource(),
                rows: [other.row.name().to_string(), row.name().to_string()],
            });
        }
        let record = self
            .store
            .load()
            .into_iter()
            .find(|(n, _)| n == row.name())
            .map(|(_, r)| r);
        self.rows.push(Entry {
            row,
            record,
            unsaved: false,
            unreadable: None,
        });
        Ok(())
    }

    pub fn register_parts(&mut self, parts: Parts) -> Result<(), RegisterError> {
        let row = parts.build()?;
        self.register(row)
    }

    /// The ports the engine acts through. Neither mails nor alarms: a gap it cannot close leaves as an incident.
    pub fn effects() -> &'static [&'static str] {
        &["record-store", "incident-intake"]
    }

    pub fn record_of(&self, row: &str) -> Option<&Record> {
        self.rows
            .iter()
            .find(|e| e.row.name() == row)
            .and_then(|e| e.record.as_ref())
    }

    /// The first moment time alone makes something due: the backstop, a judgement, or the end of a backoff.
    pub fn next_due_ms(&self) -> u64 {
        self.next_row_due_ms()
            .map_or(self.next_backstop_ms, |due| due.min(self.next_backstop_ms))
    }

    /// The first judgement or end of a backoff among the rows' records; the backstop is not one.
    pub fn next_row_due_ms(&self) -> Option<u64> {
        self.rows
            .iter()
            .filter_map(|e| e.record.as_ref().and_then(due_ms))
            .min()
    }

    /// Runs the backstop if its time has come.
    pub fn tick(&mut self) -> Option<PassReport> {
        (self.clock.now_ms() >= self.next_backstop_ms).then(|| self.wake(&Wake::Backstop))
    }

    pub fn wake(&mut self, wake: &Wake) -> PassReport {
        let now = self.clock.now_ms();
        if *wake == Wake::Backstop {
            self.next_backstop_ms = now + self.cfg.backstop_ms;
        }
        let reached = |entry: &Entry| match wake {
            Wake::Due => entry
                .record
                .as_ref()
                .and_then(due_ms)
                .is_some_and(|due| due <= now),
            _ => wake_reaches(wake, &entry.row.reads()),
        };
        let selected: Vec<usize> = (0..self.rows.len())
            .filter(|&i| reached(&self.rows[i]))
            .collect();
        let starts_before = self.program_starts.load(Ordering::Relaxed);
        let mut report = self.pass(&selected, now);
        report.program_starts = self
            .program_starts
            .load(Ordering::Relaxed)
            .saturating_sub(starts_before);
        if *wake == Wake::Backstop {
            report.found_by_timer = report.new_gaps.clone();
        }
        if let Some(sink) = &self.metrics {
            metrics::push(sink, &report, *wake == Wake::Backstop, |name| {
                self.record_of(name).is_some_and(|r| r.next_step_ms > now)
            });
        }
        report
    }

    fn pass(&mut self, selected: &[usize], now: u64) -> PassReport {
        let mut report = PassReport::default();
        let mut candidates: Vec<(usize, f64, u64)> = Vec::new();
        for &i in selected {
            report.ran.push(self.rows[i].row.name().to_string());
            if let Some((gap, first_seen)) = self.look(i, now, &mut report) {
                candidates.push((i, gap, first_seen));
            }
        }
        candidates.sort_by(|a, b| b.1.total_cmp(&a.1).then(a.2.cmp(&b.2)).then(a.0.cmp(&b.0)));
        for (n, (i, gap, _)) in candidates.into_iter().enumerate() {
            let name = self.rows[i].row.name().to_string();
            if n >= self.cfg.step_budget {
                report.deferred.push(name);
                continue;
            }
            let stepped = self.rows[i].row.step(gap);
            let entry = &mut self.rows[i];
            let record = entry.record.get_or_insert_with(|| Record::seen(now));
            record.steps.push(StepTaken {
                label: stepped.label.clone(),
                taken_ms: now,
                gap_before: gap,
                expected_gap: stepped.expected_gap,
                judged: None,
            });
            let _ = trim(&mut record.steps, STEPS_KEPT);
            record.awaiting = Some(Awaiting {
                step: stepped.label,
                expected_gap: stepped.expected_gap,
                taken_ms: now,
                by_ms: now + stepped.horizon_ms,
            });
            if record.backoff_ms == 0 {
                record.backoff_ms = stepped.horizon_ms.max(1);
            }
            entry.unsaved = true;
            report.stepped.push(name);
        }
        for &i in selected {
            self.persist(i, &mut report);
        }
        report
    }

    /// Reads one row's gap, judging what it awaited if the time has come. `Some` when the row
    /// has a gap it may step now.
    fn look(&mut self, i: usize, now: u64, report: &mut PassReport) -> Option<(f64, u64)> {
        let entry = &mut self.rows[i];
        let name = entry.row.name().to_string();
        let desired = entry.row.desired();
        let observed = entry.row.observe();
        if let Observation::Unreadable(why) = &observed {
            let (since, raised) = entry.unreadable.get_or_insert((now, false));
            if !*raised && now.saturating_sub(*since) >= self.cfg.grace_ms {
                match self.incidents.raise(
                    &reference_of(&name),
                    &handoff::unreadable_title(&name),
                    &handoff::unreadable_body(&name, &entry.row.resource(), *since, now, why),
                ) {
                    Ok(()) => {
                        *raised = true;
                        report.handed_off.push(name.clone());
                    }
                    Err(e) => report.handoff_errors.push(format!("{name}: {e}")),
                }
            }
        }
        let gap = match (desired, observed) {
            (Some(d), Observation::Known(o)) => {
                entry.unreadable = None;
                Some(entry.row.gap(&d, &o)).filter(|g| g.is_finite() && *g >= 0.0)
            }
            _ => None,
        };
        let Some(gap) = gap else {
            report.unknown.push(name);
            return None;
        };
        if gap == 0.0 {
            if entry.record.take().is_some() {
                report.store_calls += 1;
                if let Err(e) = self.store.delete(&name) {
                    report.store_errors.push(format!("{name}: {e}"));
                }
                entry.unsaved = false;
            }
            report.satisfied.push(name);
            return None;
        }
        report.gaps.push((name.clone(), gap));
        let record = entry.record.get_or_insert_with(|| {
            entry.unsaved = true;
            report.new_gaps.push(name.clone());
            Record::seen(now)
        });
        if record.handed_off_ms.is_none() {
            record.measurements.push(Measurement { at_ms: now, gap });
            record.measurements_dropped += trim(&mut record.measurements, MEASUREMENTS_KEPT) as u64;
            entry.unsaved = true;
        }
        if record.awaiting.as_ref().is_some_and(|a| now < a.by_ms) {
            report.deferred.push(name);
            return None;
        }
        if let Some(awaiting) = record.awaiting.take() {
            let verdict = entry.row.judge(&awaiting, gap);
            if let Some(step) = record.steps.last_mut().filter(|s| s.judged.is_none()) {
                step.judged = Some(Judged {
                    at_ms: now,
                    measured_gap: gap,
                    effective: verdict == Judgement::Effective,
                });
            }
            match verdict {
                Judgement::Effective => {
                    record.ineffectual = 0;
                    record.backoff_ms = (awaiting.by_ms - awaiting.taken_ms).max(1);
                    record.next_step_ms = 0;
                }
                Judgement::Ineffectual => {
                    record.ineffectual += 1;
                    record.backoff_ms = record.backoff_ms.saturating_mul(2).min(BACKOFF_CAP_MS);
                    record.next_step_ms = now.saturating_add(record.backoff_ms);
                }
            }
            entry.unsaved = true;
            report.judged.push((name.clone(), verdict));
        }
        if record.handed_off_ms.is_none() {
            let declares_step = entry.row.declares_step();
            let stood_past_grace = now.saturating_sub(record.first_seen_ms) >= self.cfg.grace_ms;
            if record.ineffectual >= self.cfg.handoff || (!declares_step && stood_past_grace) {
                let h = Handoff {
                    row: &name,
                    resource: &entry.row.resource(),
                    declares_step,
                    gap_now: gap,
                    now_ms: now,
                    ineffectual_limit: self.cfg.handoff,
                    grace_ms: self.cfg.grace_ms,
                };
                match self.incidents.raise(
                    &reference_of(&name),
                    &handoff::title(&name, declares_step),
                    &handoff::body(&h, record),
                ) {
                    Ok(()) => {
                        record.handed_off_ms = Some(now);
                        entry.unsaved = true;
                        report.handed_off.push(name.clone());
                    }
                    Err(e) => report.handoff_errors.push(format!("{name}: {e}")),
                }
            }
        }
        if record.handed_off_ms.is_some() {
            report.standing.push(name);
            return None;
        }
        if record.ineffectual >= self.cfg.handoff
            || !entry.row.declares_step()
            || now < record.next_step_ms
        {
            report.deferred.push(name);
            return None;
        }
        Some((gap, record.first_seen_ms))
    }

    fn persist(&mut self, i: usize, report: &mut PassReport) {
        let entry = &mut self.rows[i];
        if !entry.unsaved {
            return;
        }
        let (name, Some(record)) = (entry.row.name().to_string(), entry.record.as_ref()) else {
            return;
        };
        report.store_calls += 1;
        report.bytes_written += serde_json::to_string(record).map_or(0, |b| b.len() as u64);
        match self.store.put(&name, record) {
            Ok(()) => entry.unsaved = false,
            Err(e) => report.store_errors.push(format!("{name}: {e}")),
        }
    }

    pub fn row_names(&self) -> BTreeSet<String> {
        self.rows.iter().map(|e| e.row.name().to_string()).collect()
    }
}

/// When a record's judgement or backoff ends; none for a gap handed on.
fn due_ms(record: &Record) -> Option<u64> {
    if record.handed_off_ms.is_some() {
        return None;
    }
    match &record.awaiting {
        Some(a) => Some(a.by_ms),
        None => (record.next_step_ms > 0).then_some(record.next_step_ms),
    }
}

fn trim<T>(items: &mut Vec<T>, kept: usize) -> usize {
    let over = items.len().saturating_sub(kept);
    items.drain(..over);
    over
}

fn wake_reaches(wake: &Wake, reads: &Reads) -> bool {
    match wake {
        Wake::Backstop => true,
        Wake::Due => false,
        Wake::Store(key) => reads.prefixes.iter().any(|p| key.starts_with(p.as_str())),
        Wake::File(path) => reads
            .files
            .iter()
            .any(|f| path == f || path.starts_with(&format!("{}/", f.trim_end_matches('/')))),
        Wake::Unit(unit) => reads.units.contains(unit),
        Wake::Forge(kind) => reads.forge.contains(kind),
    }
}

#[cfg(test)]
mod tests;
