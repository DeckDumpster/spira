//! `incident alarm` — a detector's condition as one retained value on `alarm/<reference>` until
//! the detector clears it, never a bead.
//! The state file holds, per reference, when it was last raised, when it was first raised and the
//! title it was first raised with; a condition seen again is silent until the reminder interval
//! passes.

use std::path::Path;

use serde_json::json;
use spira_pub::report::{Reporter, FLUSH};
use spira_pub::{Class, PubError};

use crate::intake::now_epoch;

pub const REMINDER_S: i64 = 86_400;

#[derive(Debug, Clone, PartialEq, Eq)]
struct Row {
    reference: String,
    noted: i64,
    since: i64,
    /// Frozen with `since`: a title carries ages, and the retained value must not move with them.
    text: String,
}

/// A row of two columns predates `since` and the title; a malformed one is dropped.
fn rows(state: &str) -> Vec<Row> {
    state
        .lines()
        .filter_map(|l| {
            let mut columns = l.split('\t');
            let reference = columns.next()?.to_string();
            let noted = columns.next()?.parse().ok()?;
            let since = columns.next().map_or(Some(noted), |s| s.parse().ok())?;
            Some(Row { reference, noted, since, text: columns.next().unwrap_or_default().to_string() })
        })
        .collect()
}

fn render(rows: &[Row]) -> String {
    rows.iter().map(|r| format!("{}\t{}\t{}\t{}\n", r.reference, r.noted, r.since, r.text)).collect()
}

/// The references the state holds an alarm for.
pub fn references(state: &str) -> Vec<String> {
    rows(state).into_iter().map(|r| r.reference).collect()
}

/// The state after seeing `reference` at `now`, and whether to write a note. Unrelated rows
/// are kept.
pub fn decide(state: &str, reference: &str, now: i64) -> (bool, String) {
    let mut rows = rows(state);
    let due = match rows.iter_mut().find(|r| r.reference == reference) {
        Some(r) if now - r.noted < REMINDER_S => false,
        Some(r) => {
            r.noted = now;
            true
        }
        None => {
            rows.push(Row { reference: reference.to_string(), noted: now, since: now, text: String::new() });
            true
        }
    };
    (due, render(&rows))
}

pub fn topic(reference: &str) -> String {
    format!("alarm/{}", spira_pub::segment(reference))
}

/// Raises `reference` on its topic. A due one is remembered only once the broker has taken it,
/// so the detector's next call tries again; one not due is published again, so a broker that
/// missed it is told. `Ok(false)` is a condition not due; `Err` a due one that was not published.
/// The caller holds the incident lock.
pub fn note(reporter: &Reporter, state_path: &Path, reference: &str, title: &str) -> Result<bool, String> {
    let state = std::fs::read_to_string(state_path).unwrap_or_default();
    let (due, next) = decide(&state, reference, now_epoch());
    let mut next = rows(&next);
    let Some(row) = next.iter_mut().find(|r| r.reference == reference) else { return Ok(due) };
    let untitled = row.text.is_empty();
    if untitled {
        row.text = flat(title);
    }
    let value = json!({ "text": row.text, "since": row.since, "at": row.since });
    if let Err(e) = publish(reporter, &topic(reference), Some(&value)) {
        let why = format!("{} not published: {e}", topic(reference));
        if due {
            return Err(why);
        }
        // The condition is already remembered as delivered once.
        eprintln!("incident: {why}");
    }
    if due || untitled {
        std::fs::write(state_path, render(&next)).map_err(|e| format!("{}: {e}", state_path.display()))?;
    }
    Ok(due)
}

/// The condition ended: clears `alarm/<reference>` and forgets it, so its return is noted at
/// once. A clear the broker did not take leaves the entry, for the detector to try again. The
/// caller holds the incident lock.
pub fn clear(reporter: &Reporter, state_path: &Path, reference: &str) -> Result<(), String> {
    publish(reporter, &topic(reference), None).map_err(|e| format!("{} not cleared: {e}", topic(reference)))?;
    let state = match std::fs::read_to_string(state_path) {
        Ok(state) => state,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(format!("{}: {e}", state_path.display())),
    };
    let mut kept = rows(&state);
    kept.retain(|r| r.reference != reference);
    std::fs::write(state_path, render(&kept)).map_err(|e| format!("{}: {e}", state_path.display()))
}

/// `value` retained on `topic`, or the topic's value forgotten.
fn publish(reporter: &Reporter, topic: &str, value: Option<&serde_json::Value>) -> Result<(), PubError> {
    let publisher = reporter.bus.publisher(&reporter.name)?;
    match value {
        Some(value) => publisher.publish(Class::State, topic, value)?,
        None => publisher.clear(topic)?,
    }
    publisher.flush(FLUSH)
}

fn flat(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The alarm as one line.
pub fn line(title: &str, reference: &str) -> String {
    format!("ALARM {} [{}]", flat(title), flat(reference))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(te7cza3)]
    #[test]
    fn a_new_condition_notes_once_and_a_repeat_is_silent() {
        let (a, s) = decide("", "incident:x", 1000);
        assert!(a);
        let (b, _) = decide(&s, "incident:x", 1000 + 60);
        assert!(!b);
    }

    #[test_id(tnl54uz)]
    #[test]
    fn a_persisting_condition_reminds_once_per_interval() {
        let (_, s) = decide("", "incident:x", 1000);
        let (due, s) = decide(&s, "incident:x", 1000 + REMINDER_S);
        assert!(due);
        let (again, _) = decide(&s, "incident:x", 1000 + REMINDER_S + 1);
        assert!(!again);
    }

    #[test_id(ts0usbq)]
    #[test]
    fn another_condition_is_not_silenced_by_the_first() {
        let (_, s) = decide("", "incident:x", 1000);
        let (due, s) = decide(&s, "incident:y", 1001);
        assert!(due);
        assert!(s.contains("incident:x\t1000") && s.contains("incident:y\t1001"));
    }

    #[test_id(tr4pe04)]
    #[test]
    fn a_line_is_one_line() {
        assert_eq!(line("A\nB  C", "r"), "ALARM A B C [r]");
    }
}
