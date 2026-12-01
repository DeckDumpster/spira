//! `--dolt-drop-check` — per-minute rate of Dolt "client connection went away" /
//! "connection was closed" warnings in the dolt log. One incident when any of the last
//! `window` minute-buckets seen in the log tail reaches `threshold` warnings. Lines carry
//! `time="YYYY-MM-DDTHH:MM:SS..."`; the first 16 chars of that value are the minute bucket.

use crate::incident::{self, Finding};
use crate::log::log;
use std::collections::BTreeMap;
use std::path::Path;

pub fn per_minute(text: &str) -> BTreeMap<String, usize> {
    let mut by = BTreeMap::new();
    for l in text.lines() {
        if !(l.contains("client connection went away") || l.contains("connection was closed")) {
            continue;
        }
        let Some(i) = l.find("time=\"") else { continue };
        let Some(m) = l.get(i + 6..i + 22) else { continue };
        *by.entry(m.to_string()).or_insert(0) += 1;
    }
    by
}

/// Peak (minute, count) among the newest `window` minute buckets.
pub fn peak(by: &BTreeMap<String, usize>, window: usize) -> Option<(String, usize)> {
    by.iter().rev().take(window).max_by_key(|(_, c)| **c).map(|(m, c)| (m.clone(), *c))
}

pub fn run(log_path: &Path, run_dir: &Path, db: &str, home_repo: &str, window: usize, threshold: usize) {
    let ended = || incident::clear_ended(run_dir, |r| r == "incident:dolt-client-drop-burst");
    let Ok(bytes) = std::fs::read(log_path) else {
        log("watchtower: dolt-drop-check — no dolt log");
        return;
    };
    let start = bytes.len().saturating_sub(4 << 20);
    let text = String::from_utf8_lossy(&bytes[start..]).into_owned();
    let Some((minute, n)) = peak(&per_minute(&text), window) else {
        ended();
        return;
    };
    if n < threshold {
        ended();
        return;
    }
    let body = format!("Dolt is dropping client connections.\n\npeak: {n} warnings/min at {minute}\nthreshold: {threshold}/min over the last {window} minute(s) logged\n\nSee sop-dolt-client-drop-bursts; correlate with load.\n");
    let f = Finding::new(db, home_repo, "DOLT CLIENT-DROP BURST", &body)
        .priority(2)
        .reference("incident:dolt-client-drop-burst".to_string())
        .cause("dolt-client-drop");
    incident::alarm(&f);
    log(&format!("watchtower: dolt-drop-check filed incident (peak {n}/min)"));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(m: &str) -> String {
        format!("time=\"2026-10-04T{m}:04-07:00\" level=warning msg=\"x\" error=\"connection was closed\"\n")
    }

    #[test_id(tksc5xh)]
    #[test]
    fn buckets_and_peak() {
        let mut t = String::new();
        for _ in 0..3 { t.push_str(&line("13:15")); }
        t.push_str(&line("13:16"));
        t.push_str("time=\"2026-10-04T13:16:04-07:00\" level=info msg=\"ok\"\n");
        let by = per_minute(&t);
        assert_eq!(by["2026-10-04T13:15"], 3);
        assert_eq!(by["2026-10-04T13:16"], 1);
        assert_eq!(peak(&by, 5), Some(("2026-10-04T13:15".to_string(), 3)));
        assert_eq!(peak(&by, 1), Some(("2026-10-04T13:16".to_string(), 1)));
    }

    #[test_id(t8caekq)]
    #[test]
    fn a_quiet_log_clears_the_burst_alarm_and_a_missing_one_does_not() {
        let d = testkit::TempDir::new("wt-dolt-clear");
        let toml = spira_config::process::fixture_toml(&d, &[]);
        let home = spira_config::process::spira_home();
        let release = spira_config::process::fixture_release(&d, true);
        let _env = testkit::env(&[("SPIRA_TOML", Some(toml.to_str().unwrap())), ("SPIRA_HOME", home.to_str()), ("SPIRA_RELEASE", release.to_str())]);
        incident::recorder::start();
        std::fs::write(d.join("incident-alarms.tsv"), "incident:dolt-client-drop-burst\t1\t1\tburst\n").unwrap();
        let check = |log: &str| run(&d.join(log), &d, "db", "spira", 5, 30);
        check("absent.log");
        assert!(incident::recorder::calls().is_empty());
        std::fs::write(d.join("dolt.log"), "all well\n").unwrap();
        check("dolt.log");
        assert_eq!(incident::recorder::calls(), [incident::recorder::Call::Cleared("incident:dolt-client-drop-burst".into())]);
    }

    #[test_id(tvd13s6)]
    #[test]
    fn a_log_with_no_burst_logs_nothing_and_a_burst_is_named() {
        let d = testkit::TempDir::new("wt-dolt-lines");
        incident::recorder::start();
        crate::log::capture::start();
        let check = |text: String| {
            std::fs::write(d.join("dolt.log"), text).unwrap();
            run(&d.join("dolt.log"), &d, "db", "spira", 5, 3);
            crate::log::capture::take()
        };
        assert_eq!(check("all well\n".into()), Vec::<String>::new());
        assert_eq!(check(line("13:15").repeat(2)), Vec::<String>::new());
        assert_eq!(check(line("13:15").repeat(3)), ["watchtower: dolt-drop-check filed incident (peak 3/min)"]);
    }

    #[test_id(tfsc8dk)]
    #[test]
    fn a_burst_is_raised_though_the_named_incident_sh_does_not_exist() {
        let d = testkit::TempDir::new("wt-dolt-no-incident-sh");
        let missing = d.join("no-such-incident.sh");
        let _env = testkit::env(&[("SPIRA_INCIDENT_SH", missing.to_str())]);
        std::fs::write(d.join("dolt.log"), line("13:15").repeat(3)).unwrap();
        incident::recorder::start();

        run(&d.join("dolt.log"), &d, "db", "spira", 5, 3);

        assert!(incident::recorder::raised_text().starts_with("incident:dolt-client-drop-burst|2|"), "{:?}", incident::recorder::calls());
    }
}
