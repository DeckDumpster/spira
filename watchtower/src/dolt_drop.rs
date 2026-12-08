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

#[cfg(test)]
mod tests {
    use super::*;

    /// 2026-10-04T13:17:00-07:00, two minutes after the fixtures' burst.
    const NOW: i64 = 1_791_145_020;
    const HELD: &str = "incident:dolt-client-drop-burst\t1\t1\tburst\n";

    fn line(m: &str) -> String {
        format!("time=\"2026-10-04T{m}:04-07:00\" level=warning msg=\"x\" error=\"connection was closed\"\n")
    }

    #[test_id(tksc5xh)]
    #[test]
    fn buckets_and_peak() {
        let mut t = String::new();
        for _ in 0..3 {
            t.push_str(&line("13:15"));
        }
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
        let _env = testkit::env(&[
            ("SPIRA_TOML", Some(toml.to_str().unwrap())),
            ("SPIRA_HOME", home.to_str()),
            ("SPIRA_RELEASE", release.to_str()),
        ]);
        incident::recorder::start();
        std::fs::write(
            d.join("incident-alarms.tsv"),
            "incident:dolt-client-drop-burst\t1\t1\tburst\n",
        )
        .unwrap();
        let check = |log: &str| run(NOW, &d.join(log), &d, "db", "spira", 5, 30);
        check("absent.log");
        assert!(incident::recorder::calls().is_empty());
        std::fs::write(d.join("dolt.log"), "all well\n").unwrap();
        check("dolt.log");
        assert_eq!(
            incident::recorder::calls(),
            [incident::recorder::Call::Cleared(
                "incident:dolt-client-drop-burst".into()
            )]
        );
    }

    #[test_id(tvd13s6)]
    #[test]
    fn a_log_with_no_burst_logs_nothing_and_a_burst_is_named() {
        let d = testkit::TempDir::new("wt-dolt-lines");
        incident::recorder::start();
        crate::log::capture::start();
        let check = |text: String| {
            std::fs::write(d.join("dolt.log"), text).unwrap();
            run(NOW, &d.join("dolt.log"), &d, "db", "spira", 5, 3);
            crate::log::capture::take()
        };
        assert_eq!(check("all well\n".into()), Vec::<String>::new());
        assert_eq!(check(line("13:15").repeat(2)), Vec::<String>::new());
        assert_eq!(
            check(line("13:15").repeat(3)),
            ["watchtower: dolt-drop-check filed incident (peak 3/min)"]
        );
    }

    #[test_id(tfsc8dk)]
    #[test]
    fn a_burst_is_raised_though_the_named_incident_sh_does_not_exist() {
        let d = testkit::TempDir::new("wt-dolt-no-incident-sh");
        let missing = d.join("no-such-incident.sh");
        let _env = testkit::env(&[("SPIRA_INCIDENT_SH", missing.to_str())]);
        std::fs::write(d.join("dolt.log"), line("13:15").repeat(3)).unwrap();
        incident::recorder::start();

        run(NOW, &d.join("dolt.log"), &d, "db", "spira", 5, 3);

        assert!(
            incident::recorder::raised_text().starts_with("incident:dolt-client-drop-burst|2|"),
            "{:?}",
            incident::recorder::calls()
        );
    }

    /// A directory holding a burst of three drops at 13:15, and the intake and log recorders.
    fn burst(tag: &str) -> testkit::TempDir {
        let d = testkit::TempDir::new(tag);
        std::fs::write(d.join("dolt.log"), line("13:15").repeat(3)).unwrap();
        incident::recorder::start();
        crate::log::capture::start();
        d
    }

    fn pass(d: &Path, now: i64) -> Vec<String> {
        run(now, &d.join("dolt.log"), d, "db", "spira", 5, 3);
        crate::log::capture::take()
    }

    fn raises() -> usize {
        incident::recorder::calls()
            .iter()
            .filter(|c| matches!(c, incident::recorder::Call::Raised(_)))
            .count()
    }

    /// What the intake keeps once it has taken the alarm.
    fn intake_holds_it(d: &Path) {
        let state = ::incident::alarm::decide("", "incident:dolt-client-drop-burst", NOW).1;
        std::fs::write(d.join("incident-alarms.tsv"), state).unwrap();
    }

    const FILED: &str = "watchtower: dolt-drop-check filed incident (peak 3/min)";

    #[test_id(t7892bk)]
    #[test]
    fn a_burst_older_than_the_window_is_not_raised_and_its_alarm_clears() {
        let d = burst("wt-dolt-old");
        std::fs::write(d.join("incident-alarms.tsv"), HELD).unwrap();
        assert_eq!(pass(&d, NOW + 600), Vec::<String>::new());
        assert_eq!(
            incident::recorder::calls(),
            [incident::recorder::Call::Cleared(
                "incident:dolt-client-drop-burst".into()
            )]
        );
    }

    #[test_id(tlscn7e)]
    #[test]
    fn a_standing_burst_is_raised_and_logged_once() {
        let d = burst("wt-dolt-standing");
        assert_eq!(pass(&d, NOW), [FILED]);
        intake_holds_it(&d);
        assert_eq!(pass(&d, NOW + 60), Vec::<String>::new());
        assert_eq!(raises(), 1);
    }

    #[test_id(t4opjbs)]
    #[test]
    fn a_burst_stands_through_a_dip_and_a_new_peak_and_is_raised_again_only_after_it_ends() {
        let d = burst("wt-dolt-identity");
        assert_eq!(pass(&d, NOW), [FILED]);
        intake_holds_it(&d);
        let log = line("13:15").repeat(3) + &line("13:16") + &line("13:17").repeat(4);
        std::fs::write(d.join("dolt.log"), log).unwrap();
        assert_eq!(pass(&d, NOW + 60), Vec::<String>::new());
        assert_eq!(pass(&d, NOW + 240), Vec::<String>::new());
        assert_eq!(raises(), 1);

        assert_eq!(pass(&d, NOW + 600), Vec::<String>::new());
        assert_eq!(
            incident::recorder::calls().last(),
            Some(&incident::recorder::Call::Cleared(
                "incident:dolt-client-drop-burst".into()
            ))
        );
        std::fs::remove_file(d.join("incident-alarms.tsv")).unwrap();
        std::fs::write(d.join("dolt.log"), line("13:28").repeat(3)).unwrap();
        assert_eq!(pass(&d, NOW + 720), [FILED]);
    }

    #[test_id(txvbe6e)]
    #[test]
    fn a_raise_that_fails_logs_no_filing_and_is_tried_again() {
        let d = burst("wt-dolt-suspended");
        let ctrl = d.join("ctrl.json");
        let mut data = Default::default();
        spira_ctrl::suspend(&mut data, "dolt-client-drop", "why", "who", "when", "by");
        spira_ctrl::write_atomic(&ctrl, &data).unwrap();
        let toml =
            spira_config::process::fixture_toml(&d, &[("SPIRA_CTRL", ctrl.to_str().unwrap())]);
        let home = spira_config::process::spira_home();
        let release = spira_config::process::fixture_release(&d, true);
        let _env = testkit::env(&[
            ("SPIRA_TOML", toml.to_str()),
            ("SPIRA_HOME", home.to_str()),
            ("SPIRA_RELEASE", release.to_str()),
        ]);
        spira_config::process::with_fresh(|| {
            assert!(!pass(&d, NOW).iter().any(|l| l.contains("filed incident")));
            std::fs::remove_file(&ctrl).unwrap();
            assert_eq!(pass(&d, NOW), [FILED]);
        })
        .unwrap();
    }

    #[test_id(tbb9iw8)]
    #[test]
    fn a_burst_is_raised_and_the_reason_logged_when_the_activation_record_is_unreadable() {
        let d = burst("wt-dolt-unreadable");
        std::fs::create_dir_all(d.join("release/activation-spans")).unwrap();
        let said = pass(&d, NOW);
        assert!(
            said[0].contains("record is unreadable") && said[0].contains("activation-spans"),
            "{said:?}"
        );
        assert_eq!(said[1..], [FILED]);
    }

    /// A release's wait on its restarts, begun at 13:14 and ended at `end` when dropped.
    fn activation(d: &Path, end: i64) -> release::waiting::Held {
        let state = d.join("release");
        std::fs::create_dir_all(&state).unwrap();
        let at = std::cell::Cell::new((NOW - 180) as u64);
        release::waiting::begin_with(
            &state,
            "sha",
            &["dolt-beads.service".into()],
            Box::new(move || at.replace(end as u64)),
        )
        .unwrap()
    }

    #[test_id(toz7faq)]
    #[test]
    fn a_burst_inside_an_activation_under_way_is_not_raised() {
        let d = burst("wt-dolt-activating");
        let _held = activation(&d, NOW);
        assert_eq!(pass(&d, NOW), Vec::<String>::new());
        assert_eq!(raises(), 0);
    }

    #[test_id(thvwghq)]
    #[test]
    fn a_burst_inside_a_finished_activation_is_not_raised() {
        let d = burst("wt-dolt-activated");
        drop(activation(&d, NOW - 90));
        assert_eq!(pass(&d, NOW), Vec::<String>::new());
        assert_eq!(raises(), 0);
    }

    #[test_id(tmw8v4u)]
    #[test]
    fn a_burst_outside_every_activation_is_raised() {
        let d = burst("wt-dolt-after");
        drop(activation(&d, NOW - 150));
        assert_eq!(pass(&d, NOW), [FILED]);
    }
}
