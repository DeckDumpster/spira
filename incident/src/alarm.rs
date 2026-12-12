//! `incident alarm` — a detector's condition as one retained value on `alarm/<reference>` until
//! the detector clears it, never a bead.
//! The state file holds, per reference, when it was last raised, when it was first raised and the
//! title it was first raised with; a condition seen again is silent until the reminder interval
//! passes.

use std::path::Path;

use serde_json::json;
use spira_pub::report::Reporter;
use spira_pub::{topics, Ended};

use crate::intake::{self, note_of, now_epoch, own_alarm, record_attempt, with_incident_lock};
use crate::ports::{Bd, Clock, Mailer};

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
            Some(Row {
                reference,
                noted,
                since,
                text: columns.next().unwrap_or_default().to_string(),
            })
        })
        .collect()
}

fn render(rows: &[Row]) -> String {
    rows.iter()
        .map(|r| format!("{}\t{}\t{}\t{}\n", r.reference, r.noted, r.since, r.text))
        .collect()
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
            rows.push(Row {
                reference: reference.to_string(),
                noted: now,
                since: now,
                text: String::new(),
            });
            true
        }
    };
    (due, render(&rows))
}

fn publisher(reporter: &Reporter) -> Result<spira_pub::Publisher, spira_pub::PubError> {
    reporter.publisher_ended(Ended::Clears, topics::ALARMS)
}

fn retain(
    reporter: &Reporter,
    topic: &str,
    value: Option<&serde_json::Value>,
) -> Result<(), spira_pub::PubError> {
    publisher(reporter).and_then(|p| spira_pub::report::retain_on(&p, topic, value))
}

pub fn topic(reference: &str) -> String {
    format!("alarm/{}", spira_pub::segment(reference))
}

/// Raises `reference` on its topic. A due one is remembered only once the broker has taken it,
/// so the detector's next call tries again; one not due is published again, so a broker that
/// missed it is told. `Ok(false)` is a condition not due; `Err` a due one that was not published.
/// The caller holds the incident lock.
pub fn note(
    reporter: &Reporter,
    state_path: &Path,
    reference: &str,
    title: &str,
) -> Result<bool, String> {
    let state = std::fs::read_to_string(state_path).unwrap_or_default();
    let (due, next) = decide(&state, reference, now_epoch());
    let mut next = rows(&next);
    let Some(row) = next.iter_mut().find(|r| r.reference == reference) else {
        return Ok(due);
    };
    let untitled = row.text.is_empty();
    if untitled {
        row.text = flat(title);
    }
    let value = json!({ "text": row.text, "since": row.since, "at": row.since });
    if let Err(e) = retain(reporter, &topic(reference), Some(&value)) {
        let why = format!("{} not published: {e}", topic(reference));
        if due {
            return Err(why);
        }
        // The condition is already remembered as delivered once.
        eprintln!("incident: {why}");
    }
    if due || untitled {
        std::fs::write(state_path, render(&next))
            .map_err(|e| format!("{}: {e}", state_path.display()))?;
    }
    Ok(due)
}

/// The condition ended: clears `alarm/<reference>` and forgets it, so its return is noted at
/// once. A clear the broker did not take leaves the entry, for the detector to try again. The
/// caller holds the incident lock.
pub fn clear(reporter: &Reporter, state_path: &Path, reference: &str) -> Result<(), String> {
    retain(reporter, &topic(reference), None)
        .map_err(|e| format!("{} not cleared: {e}", topic(reference)))?;
    let state = match std::fs::read_to_string(state_path) {
        Ok(state) => state,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(format!("{}: {e}", state_path.display())),
    };
    let mut kept = rows(&state);
    kept.retain(|r| r.reference != reference);
    std::fs::write(state_path, render(&kept)).map_err(|e| format!("{}: {e}", state_path.display()))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Raised {
    Noted,
    Deduped,
}

/// `incident alarm <title>`: [`note`]s the condition under the incident lock, records the
/// attempt when one was due, and files the incident that owns a newly noted one.
#[allow(clippy::too_many_arguments)]
pub fn raise(
    env: &intake::Env,
    reporter: &Reporter,
    bd: Option<&dyn Bd>,
    mailer: &dyn Mailer,
    clock: &dyn Clock,
    title: &str,
    body: &[u8],
) -> Result<Raised, String> {
    let reference = env
        .repo_override_ref()
        .unwrap_or_else(|| format!("incident:{title}"));
    let state_path = env.spira_run_path("incident-alarms.tsv");
    let noted = with_incident_lock(&env.lock_path, env.lock_wait_s, || {
        note(reporter, &state_path, &reference, title)
    });
    let outcome = match &noted {
        Some(Ok(false)) => None,
        Some(Ok(true)) => Some(tsd::alarm::Outcome::Delivered {
            id: topic(&reference),
        }),
        Some(Err(_)) => Some(tsd::alarm::Outcome::Failed {
            reason: format!("{} was not published", topic(&reference)),
        }),
        None => Some(tsd::alarm::Outcome::Failed {
            reason: "another intake held the lock".into(),
        }),
    };
    if let Some(outcome) = outcome {
        let message = matches!(outcome, tsd::alarm::Outcome::Failed { .. })
            .then(|| note_of(title, line(title, &reference).as_bytes()));
        record_attempt(env, "incident-alarm", "alarm", &reference, outcome, message);
    }
    if !noted.ok_or("another intake held the lock")?? {
        return Ok(Raised::Deduped);
    }
    if let (Some(bd), Some(_)) = (bd, env.db.as_deref()) {
        own_alarm(env, bd, mailer, clock, title, &reference, body);
    }
    Ok(Raised::Noted)
}

/// `incident alarm --clear <reference>`: [`clear`] under the incident lock.
pub fn clear_held(env: &intake::Env, reporter: &Reporter, reference: &str) -> Result<(), String> {
    let state_path = env.spira_run_path("incident-alarms.tsv");
    with_incident_lock(&env.lock_path, env.lock_wait_s, || {
        clear(reporter, &state_path, reference)
    })
    .unwrap_or_else(|| Err("another intake held the lock".into()))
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

#[cfg(test)]
mod declared {
    use super::*;

    #[test_id(tia5c6j)]
    #[test]
    fn incident_declares_alarms_cleared() {
        let reporter = Reporter {
            bus: spira_pub::report::Bus::At(std::path::PathBuf::new()),
            name: "incident".into(),
        };
        let publisher = publisher(&reporter).unwrap();
        assert_eq!(
            publisher.up_record()["ended"],
            serde_json::json!({"alarm/#": "clears"}),
        );
    }
}
