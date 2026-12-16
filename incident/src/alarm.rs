//! A condition as one retained value on `alarm/<reference>` until it ends, never a bead: what
//! `incident alarm` raises and what every event of the home incident lane is held as.
//! The state file holds, per reference, when it was last noted and first raised, the title it was
//! first raised with, how many times it recurred, whether it paged, and how it ends.

use std::path::Path;

use serde_json::json;
use spira_pub::report::Reporter;
use spira_pub::{topics, Ended};

use crate::intake::{self, note_of, now_epoch, record_attempt, with_incident_lock};
use crate::ports::{Clock, Mailer};
use crate::run::iso_now_public;

pub const REMINDER_S: i64 = 86_400;

/// How a condition declared with no detector is held: it ends after a quiet [`REMINDER_S`].
pub const ENDS_WHEN_QUIET: &str = "quiet";

/// The reference of a state row, the retained value's topic and the file it is kept in.
pub const STATE_FILE: &str = "incident-alarms.tsv";

#[derive(Debug, Clone, PartialEq, Eq)]
struct Row {
    reference: String,
    noted: i64,
    since: i64,
    /// Frozen with `since`: a title carries ages, and the retained value must not move with them.
    text: String,
    count: u32,
    seen: i64,
    paged: bool,
    /// The detector that ends it, [`ENDS_WHEN_QUIET`], or blank for a detector that clears it itself.
    ends: String,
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
            let text = columns.next().unwrap_or_default().to_string();
            Some(Row {
                reference,
                noted,
                since,
                text,
                count: columns.next().and_then(|s| s.parse().ok()).unwrap_or(0),
                seen: columns.next().and_then(|s| s.parse().ok()).unwrap_or(noted),
                paged: columns.next() == Some("1"),
                ends: columns.next().unwrap_or_default().to_string(),
            })
        })
        .collect()
}

fn render(rows: &[Row]) -> String {
    rows.iter()
        .map(|r| {
            format!(
                "{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\n",
                r.reference,
                r.noted,
                r.since,
                r.text,
                r.count,
                r.seen,
                u8::from(r.paged),
                r.ends
            )
        })
        .collect()
}

/// The references the state holds an alarm for.
pub fn references(state: &str) -> Vec<String> {
    rows(state).into_iter().map(|r| r.reference).collect()
}

/// A held alarm as whoever ends it reads it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Standing {
    pub reference: String,
    pub since: i64,
    /// When it was last raised.
    pub seen: i64,
    pub ends: String,
}

pub fn standing(state: &str) -> Vec<Standing> {
    rows(state)
        .into_iter()
        .map(|r| Standing {
            reference: r.reference,
            since: r.since,
            seen: r.seen,
            ends: r.ends,
        })
        .collect()
}

/// The state after seeing `reference` at `now`, and whether to write a note. A reference already
/// held counts one recurrence. Unrelated rows are kept.
pub fn decide(state: &str, reference: &str, now: i64) -> (bool, String) {
    let mut rows = rows(state);
    let due = match rows.iter_mut().find(|r| r.reference == reference) {
        Some(r) => {
            r.count = r.count.saturating_add(1);
            r.seen = now;
            let due = now - r.noted >= REMINDER_S;
            if due {
                r.noted = now;
            }
            due
        }
        None => {
            rows.push(Row {
                reference: reference.to_string(),
                noted: now,
                since: now,
                text: String::new(),
                count: 0,
                seen: now,
                paged: false,
                ends: String::new(),
            });
            true
        }
    };
    (due, render(&rows))
}

fn publisher(reporter: &Reporter) -> Result<spira_pub::Publisher, spira_pub::PubError> {
    reporter.publisher_ended(Ended::Clears, topics::ALARMS)
}

/// Where an alarm's one retained value is put; `None` forgets it.
pub trait Retain {
    fn retain(&self, topic: &str, value: Option<&serde_json::Value>) -> Result<(), String>;
}

impl Retain for Reporter {
    fn retain(&self, topic: &str, value: Option<&serde_json::Value>) -> Result<(), String> {
        publisher(self)
            .and_then(|p| spira_pub::report::retain_on(&p, topic, value))
            .map_err(|e| e.to_string())
    }
}

pub fn topic(reference: &str) -> String {
    format!("alarm/{}", spira_pub::segment(reference))
}

/// The held row after one raise.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tally {
    /// Newly noted, or the reminder interval passed.
    pub due: bool,
    pub count: u32,
    pub since: i64,
    pub paged: bool,
    pub title: String,
}

/// Raises `reference` on its topic. A due one is remembered only once the broker has taken it,
/// so the raiser tries again; one not due is published again, so a broker that missed it is told.
/// `ends` replaces how the row ends when the raiser declares it. The caller holds the incident lock.
pub fn hold(
    out: &dyn Retain,
    state_path: &Path,
    reference: &str,
    title: &str,
    ends: Option<&str>,
    now: i64,
) -> Result<Tally, String> {
    let reference = &flat(reference);
    let state = std::fs::read_to_string(state_path).unwrap_or_default();
    let (due, next) = decide(&state, reference, now);
    let mut next = rows(&next);
    let row = next
        .iter_mut()
        .find(|r| &r.reference == reference)
        .ok_or_else(|| format!("{reference} has no state row"))?;
    if row.text.is_empty() {
        row.text = flat(title);
    }
    if let Some(ends) = ends {
        row.ends = ends.to_string();
    }
    let tally = Tally {
        due,
        count: row.count,
        since: row.since,
        paged: row.paged,
        title: row.text.clone(),
    };
    let value = json!({ "text": row.text, "since": row.since, "at": row.since });
    if let Err(e) = out.retain(&topic(reference), Some(&value)) {
        let why = format!("{} not published: {e}", topic(reference));
        if due {
            return Err(why);
        }
        // The condition is already remembered as delivered once.
        eprintln!("incident: {why}");
    }
    write(state_path, &next)?;
    Ok(tally)
}

/// [`hold`] for a condition with no declared end; `Ok(false)` is one not due.
pub fn note(
    out: &dyn Retain,
    state_path: &Path,
    reference: &str,
    title: &str,
) -> Result<bool, String> {
    hold(out, state_path, reference, title, None, now_epoch()).map(|t| t.due)
}

/// What the Fenrir page of a held alarm is made of.
pub struct Paging<'a> {
    pub fenrir_at: u32,
    pub exempt: bool,
    pub cause: &'a str,
    pub provenance: &'a str,
    pub payload: &'a [u8],
}

/// Sends the operator's one page once `tally`'s count reaches the threshold, and remembers it
/// only when it was sent. The caller holds the incident lock.
pub fn page(
    mailer: &dyn Mailer,
    state_path: &Path,
    reference: &str,
    tally: &Tally,
    paging: &Paging,
    now: i64,
) -> Result<bool, String> {
    let n = tally.count;
    if tally.paged || paging.exempt || n == 0 || n < paging.fenrir_at {
        return Ok(false);
    }
    let reference = &flat(reference);
    let age = Some(now - tally.since)
        .filter(|secs| *secs > 0)
        .map(|secs| format!(" over {}h {}m", secs / 3600, (secs % 3600) / 60))
        .unwrap_or_default();
    let title = &tally.title;
    let subject = format!(
        "\"{title}\" ({}, {reference}) — recurred {n} times{age} with no fix holding. Mute it, or keep paging?",
        paging.cause
    );
    let filed_by = if crate::decide::provenance_names_unit(paging.provenance) {
        format!("Filed by {}\n", paging.provenance)
    } else {
        String::new()
    };
    let default = "mute this alert and leave the condition held until it ends; keep paging only if you want a decision on it";
    let evidence: Vec<u8> = paging.payload.iter().take(2000).copied().collect();
    let body = format!(
        "{reference} is \"{title}\". It has recurred {n} times{age} and is held as one alarm, so this is the only page. Its current vital signs are below — if they show nothing you must act on, muting is the right answer.\n{filed_by}Last run: recurrence {n} at {}\n\n{}",
        iso_now_public(now),
        String::from_utf8_lossy(&evidence)
    );
    if !mailer.send_operator_question(&subject, default, &body) {
        return Ok(false);
    }
    let mut kept = read(state_path)?;
    for r in kept.iter_mut().filter(|r| &r.reference == reference) {
        r.paged = true;
    }
    write(state_path, &kept)?;
    Ok(true)
}

fn read(state_path: &Path) -> Result<Vec<Row>, String> {
    match std::fs::read_to_string(state_path) {
        Ok(state) => Ok(rows(&state)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(format!("{}: {e}", state_path.display())),
    }
}

fn write(state_path: &Path, rows: &[Row]) -> Result<(), String> {
    std::fs::write(state_path, render(rows)).map_err(|e| format!("{}: {e}", state_path.display()))
}

/// The condition ended: clears `alarm/<reference>` and forgets it, so its return is noted at
/// once. A clear the broker did not take leaves the entry, for the detector to try again. The
/// caller holds the incident lock.
pub fn clear(out: &dyn Retain, state_path: &Path, reference: &str) -> Result<(), String> {
    let reference = &flat(reference);
    out.retain(&topic(reference), None)
        .map_err(|e| format!("{} not cleared: {e}", topic(reference)))?;
    if !state_path.exists() {
        return Ok(());
    }
    let mut kept = read(state_path)?;
    kept.retain(|r| &r.reference != reference);
    write(state_path, &kept)
}

/// Clears every held alarm under `prefix` last raised no later than `until`: a later one is a
/// newer condition. Answers the references cleared.
pub fn clear_superseded(
    out: &dyn Retain,
    state_path: &Path,
    prefix: &str,
    until: i64,
) -> Result<Vec<String>, String> {
    let over: Vec<String> = read(state_path)?
        .into_iter()
        .filter(|r| r.reference.starts_with(prefix) && r.seen <= until)
        .map(|r| r.reference)
        .collect();
    for reference in &over {
        clear(out, state_path, reference)?;
    }
    Ok(over)
}

/// The shipped list, under the harness home, of references whose detectors are gone.
pub const RETIRED_FILE: &str = "retired-alarms";

/// Whether `reference` is on `list`: one exact reference a line, or a prefix ended by `*`.
/// Blank lines and `#` comments are skipped. A bare `*` retires nothing: it would clear every alarm.
fn retired(list: &str, reference: &str) -> bool {
    list.lines().map(str::trim).any(|entry| {
        !entry.starts_with('#')
            && match entry.strip_suffix('*') {
                Some(prefix) => !prefix.is_empty() && reference.starts_with(prefix),
                None => entry == reference,
            }
    })
}

/// [`clear`]s every held alarm on `list`, under the incident lock. One the broker does not take
/// keeps its row for the next call, and the others are still cleared. Answers those cleared.
pub fn clear_retired_held(
    env: &intake::Env,
    reporter: &Reporter,
    list: &str,
) -> Result<Vec<String>, String> {
    let state_path = env.spira_run_path(STATE_FILE);
    with_incident_lock(&env.lock_path, env.lock_wait_s, || {
        let mut cleared = Vec::new();
        let mut refused = Vec::new();
        for row in read(&state_path)? {
            if !retired(list, &row.reference) {
                continue;
            }
            match clear(reporter, &state_path, &row.reference) {
                Ok(()) => cleared.push(row.reference),
                Err(e) => refused.push(e),
            }
        }
        if refused.is_empty() {
            Ok(cleared)
        } else {
            Err(refused.join("; "))
        }
    })
    .unwrap_or_else(|| Err("another intake held the lock".into()))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Raised {
    Noted,
    Deduped,
}

/// `incident alarm <title>`: holds the condition under the incident lock, pages at the Fenrir
/// threshold, and records the attempt when one was due. It files nothing.
pub fn raise(
    env: &intake::Env,
    out: &dyn Retain,
    mailer: &dyn Mailer,
    clock: &dyn Clock,
    title: &str,
    body: &[u8],
) -> Result<Raised, String> {
    let reference = env
        .repo_override_ref()
        .unwrap_or_else(|| format!("incident:{title}"));
    let state_path = env.spira_run_path(STATE_FILE);
    let provenance = env.provenance();
    let now = clock.now();
    let held = with_incident_lock(&env.lock_path, env.lock_wait_s, || {
        let tally = hold(out, &state_path, &reference, title, None, now)?;
        let paging = Paging {
            fenrir_at: env.fenrir_at,
            exempt: env.fenrir_exempt,
            cause: &env.cause,
            provenance: &provenance,
            payload: body,
        };
        if let Err(e) = page(mailer, &state_path, &reference, &tally, &paging, now) {
            eprintln!("incident: {reference}: the page was not recorded: {e}");
        }
        Ok::<_, String>(tally.due)
    });
    let outcome = match &held {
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
    if !held.ok_or("another intake held the lock")?? {
        return Ok(Raised::Deduped);
    }
    Ok(Raised::Noted)
}

/// `incident alarm --clear <reference>`: [`clear`] under the incident lock.
pub fn clear_held(env: &intake::Env, reporter: &Reporter, reference: &str) -> Result<(), String> {
    let state_path = env.spira_run_path(STATE_FILE);
    with_incident_lock(&env.lock_path, env.lock_wait_s, || {
        clear(reporter, &state_path, reference)
    })
    .unwrap_or_else(|| Err("another intake held the lock".into()))
}

/// [`clear_superseded`] under the incident lock.
pub fn clear_superseded_held(
    env: &intake::Env,
    reporter: &Reporter,
    prefix: &str,
    until: i64,
) -> Result<Vec<String>, String> {
    let state_path = env.spira_run_path(STATE_FILE);
    with_incident_lock(&env.lock_path, env.lock_wait_s, || {
        clear_superseded(reporter, &state_path, prefix, until)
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

    #[test_id(tvb6l06)]
    #[test]
    fn the_retired_list_matches_a_whole_reference_or_a_starred_prefix_and_never_everything() {
        let list = "# incident:comment*\n\n  incident:a \nincident:family:*\n*\n";
        for (reference, on) in [
            ("incident:a", true),
            ("incident:ab", false),
            ("incident:family:x", true),
            ("incident:family", false),
            ("incident:comment", false),
            ("incident:other", false),
        ] {
            assert_eq!(retired(list, reference), on, "{reference}");
        }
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
