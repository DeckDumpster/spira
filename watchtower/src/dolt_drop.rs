//! `--dolt-drop-check` — per-minute rate of Dolt "client connection went away" /
//! "connection was closed" warnings in the dolt log. One incident per burst: a minute among
//! the last `window` minutes of the clock reaching `threshold` warnings. A warning stamped
//! while the release record shows an activation under way is the restart's, and not counted.
//! Lines carry `time="YYYY-MM-DDTHH:MM:SS±HH:MM"`; the first 16 chars of that value are the
//! minute bucket.

use crate::incident::{self, Finding};
use crate::log::{log, parse_iso_utc};
use std::collections::BTreeMap;
use std::path::Path;

/// Holds the latest minute of the burst already raised, so a later pass knows it again.
const RAISED: &str = "dolt-drop.burst";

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

/// The epoch second a log line is stamped with.
fn stamped_at(line: &str) -> Option<i64> {
    let value = line.split_once("time=\"")?.1.split('"').next()?;
    let local = parse_iso_utc(value.get(..19)?)?;
    let zone = value.get(19..)?;
    if zone == "Z" {
        return Some(local);
    }
    let (hours, mins) = zone.get(1..)?.split_once(':')?;
    let offset = hours.parse::<i64>().ok()? * 3600 + mins.parse::<i64>().ok()? * 60;
    match zone.get(..1)? {
        "+" => Some(local - offset),
        "-" => Some(local + offset),
        _ => None,
    }
}

fn counted(text: &str, keep: impl Fn(i64) -> bool) -> BTreeMap<String, usize> {
    let kept: Vec<&str> = text.lines().filter(|l| stamped_at(l).is_some_and(&keep)).collect();
    per_minute(&kept.join("\n"))
}

fn minute_secs(minute: &str) -> Option<i64> {
    parse_iso_utc(&format!("{minute}:00"))
}

pub fn run(now: i64, log_path: &Path, run_dir: &Path, db: &str, home_repo: &str, window: usize, threshold: usize) {
    let raised = run_dir.join(RAISED);
    let ended = || {
        let _ = std::fs::remove_file(&raised);
        incident::clear_ended(run_dir, |r| r == "incident:dolt-client-drop-burst");
    };
    let Ok(bytes) = std::fs::read(log_path) else {
        log("watchtower: dolt-drop-check — no dolt log");
        return;
    };
    let start = bytes.len().saturating_sub(4 << 20);
    let text = String::from_utf8_lossy(&bytes[start..]).into_owned();
    let since = now - window as i64 * 60;
    let recent = |t: i64| t > since && t <= now;
    // `window` minutes of the clock touch at most one more minute bucket than that.
    let loud = |by: &BTreeMap<String, usize>| peak(by, window + 1).is_some_and(|(_, n)| n >= threshold);
    let mut by = counted(&text, recent);
    if loud(&by) {
        match release::machine::activation_spans(&run_dir.join("release")) {
            Ok(spans) => by = counted(&text, |t| recent(t) && !spans.iter().any(|&(from, to)| t >= from as i64 && to.is_none_or(|to| t <= to as i64))),
            Err(e) => log(&format!("watchtower: dolt-drop-check — the release record is unreadable, so no activation is known: {e}")),
        }
    }
    let Some((minute, n)) = peak(&by, window + 1).filter(|&(_, n)| n >= threshold) else {
        ended();
        return;
    };
    let hot: Vec<(&String, i64)> = by.iter().filter(|(_, &c)| c >= threshold).filter_map(|(m, _)| Some((m, minute_secs(m)?))).collect();
    let Some(&(latest, _)) = hot.last() else { return };
    // Minutes that run on from the raised ones are the same burst, though its peak has left.
    let mut reached = std::fs::read_to_string(&raised).ok().and_then(|m| minute_secs(m.trim()));
    let anew = hot.iter().any(|&(_, at)| match reached {
        Some(end) if at <= end + 60 => {
            reached = Some(end.max(at));
            false
        }
        _ => true,
    });
    if anew {
        let body = format!("Dolt is dropping client connections.\n\npeak: {n} warnings/min at {minute}\nthreshold: {threshold}/min over the last {window} minute(s)\n\nSee sop-dolt-client-drop-bursts; correlate with load.\n");
        let f = Finding::new(db, home_repo, "DOLT CLIENT-DROP BURST", &body)
            .priority(2)
            .reference("incident:dolt-client-drop-burst".to_string())
            .cause("dolt-client-drop");
        if !incident::alarm(&f) {
            return;
        }
        log(&format!("watchtower: dolt-drop-check filed incident (peak {n}/min)"));
    }
    if let Err(e) = std::fs::write(&raised, latest) {
        log(&format!("watchtower: dolt-drop-check cannot record the burst at {}: {e}", raised.display()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use release::machine::ReleaseState;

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
        let check = |log: &str| run(NOW, &d.join(log), &d, "db", "spira", 5, 30);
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
            run(NOW, &d.join("dolt.log"), &d, "db", "spira", 5, 3);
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

        run(NOW, &d.join("dolt.log"), &d, "db", "spira", 5, 3);

        assert!(incident::recorder::raised_text().starts_with("incident:dolt-client-drop-burst|2|"), "{:?}", incident::recorder::calls());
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
        incident::recorder::calls().iter().filter(|c| matches!(c, incident::recorder::Call::Raised(_))).count()
    }

    const FILED: &str = "watchtower: dolt-drop-check filed incident (peak 3/min)";

    #[test_id(t7892bk)]
    #[test]
    fn a_burst_older_than_the_window_is_not_raised_and_its_alarm_clears() {
        let d = burst("wt-dolt-old");
        std::fs::write(d.join("incident-alarms.tsv"), HELD).unwrap();
        assert_eq!(pass(&d, NOW + 600), Vec::<String>::new());
        assert_eq!(incident::recorder::calls(), [incident::recorder::Call::Cleared("incident:dolt-client-drop-burst".into())]);
    }

    #[test_id(tlscn7e)]
    #[test]
    fn a_standing_burst_is_raised_and_logged_once() {
        let d = burst("wt-dolt-standing");
        assert_eq!(pass(&d, NOW), [FILED]);
        assert_eq!(pass(&d, NOW + 60), Vec::<String>::new());
        assert_eq!(raises(), 1);
    }

    #[test_id(tflszsx)]
    #[test]
    fn a_burst_that_goes_on_stays_one_and_a_later_one_is_raised_anew() {
        let d = burst("wt-dolt-identity");
        assert_eq!(pass(&d, NOW), [FILED]);
        let mut log = line("13:15").repeat(3) + &line("13:16").repeat(3);
        std::fs::write(d.join("dolt.log"), &log).unwrap();
        assert_eq!(pass(&d, NOW), Vec::<String>::new());
        // 13:15 has left the window; 13:16 is the same burst's tail.
        assert_eq!(pass(&d, NOW + 200), Vec::<String>::new());
        log += &line("13:19").repeat(3);
        std::fs::write(d.join("dolt.log"), &log).unwrap();
        assert_eq!(pass(&d, NOW + 200), [FILED]);
        assert_eq!(raises(), 2);
    }

    const SHA: &str = "0123456789abcdef0123456789abcdef01234567";

    /// The release record of an activation started at 13:14, ended as `end` says.
    fn activation(d: &Path, end: Option<(ReleaseState, i64)>) -> std::path::PathBuf {
        let state = d.join("release");
        let mut r = release::machine::Release::new(SHA);
        for to in [ReleaseState::Cut, ReleaseState::Accepted, ReleaseState::Published] {
            r.record(to, "fixture", (NOW - 180) as u64).unwrap();
        }
        if let Some((to, at)) = end {
            r.record(to, "fixture", at as u64).unwrap();
        }
        release::machine::save(&state, &r).unwrap();
        state
    }

    #[test_id(toz7faq)]
    #[test]
    fn a_burst_inside_an_activation_under_way_is_not_raised() {
        let d = burst("wt-dolt-activating");
        let state = activation(&d, None);
        let _held = release::waiting::begin(&state, SHA, &["dolt-beads.service".into()]).unwrap();
        assert_eq!(pass(&d, NOW), Vec::<String>::new());
        assert_eq!(raises(), 0);
    }

    #[test_id(thvwghq)]
    #[test]
    fn a_burst_inside_a_finished_activation_is_not_raised() {
        let d = burst("wt-dolt-activated");
        activation(&d, Some((ReleaseState::Activated, NOW - 90)));
        assert_eq!(pass(&d, NOW), Vec::<String>::new());
        assert_eq!(raises(), 0);
    }

    #[test_id(tmw8v4u)]
    #[test]
    fn a_burst_outside_every_activation_is_raised() {
        let d = burst("wt-dolt-after");
        activation(&d, Some((ReleaseState::Activated, NOW - 150)));
        assert_eq!(pass(&d, NOW), [FILED]);
    }

    #[test_id(ty5nivw)]
    #[test]
    fn a_record_left_published_by_an_activation_no_longer_running_hides_nothing() {
        let d = burst("wt-dolt-abandoned");
        activation(&d, None);
        assert_eq!(pass(&d, NOW), [FILED]);
    }
}
