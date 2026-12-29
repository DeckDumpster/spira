//! The clearing of what was held as `alarm/<reference>`: nothing holds a new one. The state file
//! lists the references still held, and a clear forgets one.

use std::path::Path;

use spira_pub::report::Reporter;
use spira_pub::{topics, Ended};

use crate::intake::{self, with_incident_lock};

/// The reference of a state row, the retained value's topic and the file it is kept in.
pub const STATE_FILE: &str = "incident-alarms.tsv";

pub const REMINDER_S: i64 = 86_400;

/// How a condition declared with no detector ended: after a quiet [`REMINDER_S`].
pub const ENDS_WHEN_QUIET: &str = "quiet";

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

/// The files the deleted loop watcher kept under the run directory; the first holds what it last
/// published.
const WATCHER_FILES: [&str; 2] = ["heimdall.state.json", "heimdall.alerts.json"];
const WATCHER_OWNER: &str = "heimdall";

/// Clears what the deleted loop watcher left: its retained alarm topics, its conditions and its
/// files. Its state file stands until all are gone, so a refused step is taken again.
pub fn clear_watcher_remains(
    run: &Path,
    lc: &dyn Fn(&[&str]) -> Result<String, String>,
    out: &dyn Retain,
) -> Result<Vec<String>, String> {
    let state = run.join(WATCHER_FILES[0]);
    let held: serde_json::Value = match std::fs::read_to_string(&state) {
        Ok(text) => serde_json::from_str(&text).map_err(|e| format!("{}: {e}", state.display()))?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(format!("{}: {e}", state.display())),
    };
    let listed = lc(&["condition", "list", "--owner", WATCHER_OWNER])?;
    let listed: serde_json::Value =
        serde_json::from_str(&listed).map_err(|e| format!("condition list: {e}"))?;
    let rows: Vec<&str> = listed["conditions"]
        .as_array()
        .ok_or("condition list: no conditions array")?
        .iter()
        .filter_map(|c| c["key"].as_str())
        .collect();
    let mut keys: std::collections::BTreeSet<&str> = rows.iter().copied().collect();
    if let Some(alarms) = held["alarms"].as_object() {
        keys.extend(alarms.keys().map(String::as_str));
    }
    for key in &keys {
        out.retain(&topic(key), None)
            .map_err(|e| format!("{} not cleared: {e}", topic(key)))?;
    }
    for key in &rows {
        lc(&["condition", "drop", key, "--owner", WATCHER_OWNER])?;
    }
    for file in WATCHER_FILES.iter().rev() {
        match std::fs::remove_file(run.join(file)) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                return Err(format!("{}: {e}", run.join(file).display()))
            }
            _ => {}
        }
    }
    Ok(keys.into_iter().map(str::to_string).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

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

    #[derive(Default)]
    struct Cleared(std::cell::RefCell<Vec<String>>);

    impl Retain for Cleared {
        fn retain(&self, topic: &str, value: Option<&serde_json::Value>) -> Result<(), String> {
            assert!(value.is_none());
            self.0.borrow_mut().push(topic.to_string());
            Ok(())
        }
    }

    #[test_id(twr8clr)]
    #[test]
    fn the_watchers_topics_conditions_and_files_are_cleared_once() {
        let d = testkit::TempDir::new("watcher-remains");
        for (file, body) in [
            ("heimdall.state.json", r#"{"alarms":{"only-published":{}}}"#),
            ("heimdall.alerts.json", "{}"),
        ] {
            std::fs::write(d.path().join(file), body).unwrap();
        }
        let asked = std::cell::RefCell::new(Vec::new());
        let lc = |args: &[&str]| {
            asked.borrow_mut().push(args.join(" "));
            Ok(r#"{"conditions":[{"key":"only-held"}]}"#.to_string())
        };
        let out = Cleared::default();
        clear_watcher_remains(d.path(), &lc, &out).unwrap();
        assert_eq!(*out.0.borrow(), ["alarm/only-held", "alarm/only-published"]);
        assert_eq!(
            *asked.borrow(),
            [
                "condition list --owner heimdall",
                "condition drop only-held --owner heimdall"
            ]
        );
        assert_eq!(std::fs::read_dir(d.path()).unwrap().count(), 0);
        assert!(clear_watcher_remains(d.path(), &lc, &out)
            .unwrap()
            .is_empty());
        assert_eq!(asked.borrow().len(), 2, "nothing left is asked of nobody");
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
