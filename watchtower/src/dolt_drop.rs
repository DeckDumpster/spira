//! `--dolt-drop-check` — per-minute rate of Dolt "client connection went away" /
//! "connection was closed" warnings in the dolt log. A burst stands while a minute among
//! the last `window` minutes of the clock reaching `threshold` warnings. A warning stamped
//! while the release component records an activation restarting units is the restart's, and not
//! counted.
//! Lines carry `time="YYYY-MM-DDTHH:MM:SS±HH:MM"`; the first 16 chars of that value are the
//! minute bucket.

use crate::incident::{self, AlarmOutcome, Finding};
use crate::log::log;
use std::collections::BTreeMap;
use std::path::Path;

/// The minute bucket of a client-drop warning.
fn minute_of(line: &str) -> Option<&str> {
    if !(line.contains("client connection went away") || line.contains("connection was closed")) {
        return None;
    }
    let i = line.find("time=\"")?;
    line.get(i + 6..i + 22)
}

pub fn per_minute(text: &str) -> BTreeMap<String, usize> {
    let mut by = BTreeMap::new();
    for m in text.lines().filter_map(minute_of) {
        *by.entry(m.to_string()).or_insert(0) += 1;
    }
    by
}

/// Peak (minute, count) among the newest `window` minute buckets.
pub fn peak(by: &BTreeMap<String, usize>, window: usize) -> Option<(String, usize)> {
    by.iter()
        .rev()
        .take(window)
        .max_by_key(|(_, c)| **c)
        .map(|(m, c)| (m.clone(), *c))
}

/// The epoch second a log line is stamped with.
fn stamped_at(line: &str) -> Option<i64> {
    strand::timefmt::parse_rfc3339(line.split_once("time=\"")?.1.split('"').next()?)
}

fn counted(text: &str, keep: impl Fn(i64) -> bool) -> BTreeMap<String, usize> {
    let kept: Vec<&str> = text
        .lines()
        .filter(|l| stamped_at(l).is_some_and(&keep))
        .collect();
    per_minute(&kept.join("\n"))
}

pub fn run(
    now: i64,
    log_path: &Path,
    run_dir: &Path,
    db: &str,
    home_repo: &str,
    window: usize,
    threshold: usize,
) {
    let ended = || incident::clear_ended(run_dir, |r| r == "incident:dolt-client-drop-burst");
    let Ok(bytes) = std::fs::read(log_path) else {
        log("watchtower: dolt-drop-check — no dolt log");
        return;
    };
    let start = bytes.len().saturating_sub(4 << 20);
    let text = String::from_utf8_lossy(&bytes[start..]).into_owned();
    let since = now - window as i64 * 60;
    let recent = |t: i64| t > since && t <= now;
    // `window` minutes of the clock touch at most one more minute bucket than that.
    let loud =
        |by: &BTreeMap<String, usize>| peak(by, window + 1).is_some_and(|(_, n)| n >= threshold);
    let mut by = counted(&text, recent);
    if loud(&by) {
        match release::waiting::spans(&run_dir.join("release")) {
            Ok(spans) => by = counted(&text, |t| recent(t) && !spans.iter().any(|&(from, to)| t >= from as i64 && to.is_none_or(|to| t <= to as i64))),
            Err(e) => log(&format!("watchtower: dolt-drop-check — the release record is unreadable, so no activation is known: {e}")),
        }
    }
    let Some((minute, n)) = peak(&by, window + 1).filter(|&(_, n)| n >= threshold) else {
        ended();
        return;
    };
    let body = format!("Dolt is dropping client connections.\n\npeak: {n} warnings/min at {minute}\nthreshold: {threshold}/min over the last {window} minute(s)\n\nSee sop-dolt-client-drop-bursts; correlate with load.\n");
    let f = Finding::new(db, home_repo, "DOLT CLIENT-DROP BURST", &body)
        .priority(2)
        .reference("incident:dolt-client-drop-burst".to_string())
        .cause("dolt-client-drop");
    // The intake holds the alarm until `ended` clears it, so a burst that stands is noted once.
    if incident::alarm_if_due(run_dir, now, &f) == AlarmOutcome::Noted {
        log(&format!(
            "watchtower: dolt-drop-check filed incident (peak {n}/min)"
        ));
    }
}
