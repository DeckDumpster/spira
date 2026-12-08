//! What is stuck, and for how long (UC-26, sp-fhzib). Reads `gate.log`'s `waited=Ns` rows
//! inside a trailing window and reports the longest. The window is a DURATION, never a row
//! count, and no row inside it renders `?`, not `0` — "no gate has waited recently" and
//! "no gate has RUN recently" are opposite facts (law-absence-needs-a-positive-control).
//!
//! The cutoff is a STRING comparison: `gate.log` rows carry `date -u +%Y-%m-%dT%H:%M:%SZ`, and
//! fixed-width ISO-8601 UTC timestamps sort lexicographically in chronological order, so no
//! date parsing is needed here either.

use crate::log::fmt_iso;

pub struct GateWait {
    pub oldest_wait: Option<i64>,
    pub oldest_branch: String,
}

fn is_iso_timestamp(s: &str) -> bool {
    // `^[0-9]{4}-[0-9]{2}-[0-9]{2}T[0-9:]+Z$`
    let b = s.as_bytes();
    if b.len() < 11 {
        return false;
    }
    let digit = |i: usize| b.get(i).map(|c| c.is_ascii_digit()).unwrap_or(false);
    (0..4).all(digit)
        && b[4] == b'-'
        && (5..7).all(digit)
        && b[7] == b'-'
        && (8..10).all(digit)
        && b[10] == b'T'
        && s.ends_with('Z')
        && s[11..s.len() - 1]
            .bytes()
            .all(|c| c.is_ascii_digit() || c == b':')
}

fn waited_seconds(line: &str) -> Option<i64> {
    let idx = line.find("waited=")?;
    let rest = &line[idx + "waited=".len()..];
    let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
    if digits.is_empty() {
        None
    } else {
        digits.parse().ok()
    }
}

pub fn compute(gate_log_text: &str, now: i64, window_s: i64) -> GateWait {
    let since = fmt_iso(now - window_s);
    let mut best: Option<(i64, String)> = None;
    for line in gate_log_text.lines() {
        let mut fields = line.split_whitespace();
        let Some(ts) = fields.next() else { continue };
        if ts < since.as_str() || !is_iso_timestamp(ts) {
            continue;
        }
        let Some(w) = waited_seconds(line) else {
            continue;
        };
        let branch = line.split_whitespace().nth(2).unwrap_or("").to_string();
        match &best {
            Some((bw, _)) if *bw >= w => {}
            _ => best = Some((w, branch)),
        }
    }
    match best {
        Some((w, b)) => GateWait {
            oldest_wait: Some(w),
            oldest_branch: b,
        },
        None => GateWait {
            oldest_wait: None,
            oldest_branch: String::new(),
        },
    }
}

pub struct Silence {
    /// Each unclaimed inbox job past the window: bead, repo, seconds waited; longest wait first.
    pub waiting: Vec<(String, String, i64)>,
    pub last_gate: Option<String>,
}

/// The newest timestamp in `gate.log`, for the alarm body only; it decides nothing.
/// The epoch second of every timestamped row of the log.
pub fn row_times(gate_log_text: &str) -> Vec<i64> {
    gate_log_text
        .lines()
        .filter_map(|l| l.split_whitespace().next())
        .filter(|ts| is_iso_timestamp(ts))
        .filter_map(crate::log::parse_iso_utc)
        .collect()
}

pub fn last_gate(gate_log_text: &str) -> Option<String> {
    gate_log_text
        .lines()
        .filter_map(|l| l.split_whitespace().next())
        .filter(|ts| is_iso_timestamp(ts))
        .max()
        .map(str::to_string)
}

/// A job has sat in the gate queue's inbox, unclaimed, for longer than the window. A claimed
/// job is being gated, and an item with no job was taken by a round or is not queued yet.
pub fn silence(
    pending: &[(landing_pass::gateq::Where, landing_pass::gateq::Job)],
    last_gate: Option<String>,
    now: i64,
    window_s: i64,
) -> Option<Silence> {
    let mut waiting: Vec<(String, String, i64)> = pending
        .iter()
        .filter(|(w, _)| matches!(w, landing_pass::gateq::Where::Inbox))
        .map(|(_, j)| {
            (
                j.bead.clone(),
                j.repo.clone(),
                now - (j.queued / 1_000_000_000) as i64,
            )
        })
        .filter(|(_, _, waited)| *waited > window_s)
        .collect();
    if waiting.is_empty() {
        return None;
    }
    waiting.sort_by(|a, b| b.2.cmp(&a.2).then_with(|| a.0.cmp(&b.0)));
    Some(Silence { waiting, last_gate })
}

/// The gates in the window that carry a test clock, sorted.
fn test_clocks(gate_log_text: &str, now: i64, window_s: i64) -> Vec<i64> {
    let since = fmt_iso(now - window_s);
    let mut clocks: Vec<i64> = gate_log_text
        .lines()
        .filter(|l| {
            l.split_whitespace()
                .next()
                .is_some_and(|ts| ts >= since.as_str() && is_iso_timestamp(ts))
        })
        .filter_map(|l| field_seconds(l, " test_clock="))
        .collect();
    clocks.sort_unstable();
    clocks
}

/// Whether the window holds enough gates for [`slow`] to judge: with fewer, its `None` says
/// nothing.
pub fn judged(gate_log_text: &str, now: i64, window_s: i64, min_rows: usize) -> bool {
    test_clocks(gate_log_text, now, window_s).len() >= min_rows.max(1)
}

pub struct Slow {
    pub p90: i64,
    pub rows: usize,
}

fn field_seconds(line: &str, key: &str) -> Option<i64> {
    let rest = &line[line.find(key)? + key.len()..];
    let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
    digits.parse().ok()
}

/// The tests' clock (`test_clock=`, the seconds charged to SPIRA_GATE_DEADLINE) at the 90th
/// percentile (nearest rank) over the window, when it reaches `deadline_s` across at least
/// `min_rows` rows. Build time is not charged to that clock and raises nothing; a row with no
/// `test_clock=` predates the field and is not a measurement.
pub fn slow(
    gate_log_text: &str,
    now: i64,
    window_s: i64,
    deadline_s: i64,
    min_rows: usize,
) -> Option<Slow> {
    let clocks = test_clocks(gate_log_text, now, window_s);
    judge(&clocks, deadline_s, min_rows)
}

fn judge(clocks: &[i64], deadline_s: i64, min_rows: usize) -> Option<Slow> {
    if clocks.len() < min_rows.max(1) {
        return None;
    }
    let rank = (clocks.len() * 9).div_ceil(10);
    let p90 = clocks[rank - 1];
    (p90 >= deadline_s).then_some(Slow {
        p90,
        rows: clocks.len(),
    })
}

/// The first time, with no new row, that rows leaving the window change whether [`slow`] judges
/// the gates slow; `None` when no departure does. A row leaving that moves nothing across the
/// deadline is no reason to look again.
pub fn slow_flips_at(
    gate_log_text: &str,
    now: i64,
    window_s: i64,
    deadline_s: i64,
    min_rows: usize,
) -> Option<i64> {
    let since = fmt_iso(now - window_s);
    let mut rows: Vec<(i64, i64)> = gate_log_text
        .lines()
        .filter(|l| {
            l.split_whitespace()
                .next()
                .is_some_and(|ts| ts >= since.as_str() && is_iso_timestamp(ts))
        })
        .filter_map(|l| {
            Some((
                crate::log::parse_iso_utc(l.split_whitespace().next()?)?,
                field_seconds(l, " test_clock=")?,
            ))
        })
        .collect();
    rows.sort_unstable();
    let slow_with = |rest: &[(i64, i64)]| {
        let mut clocks: Vec<i64> = rest.iter().map(|(_, c)| *c).collect();
        clocks.sort_unstable();
        judge(&clocks, deadline_s, min_rows).is_some()
    };
    let now_slow = slow_with(&rows);
    let mut gone = 0;
    while gone < rows.len() {
        let at = rows[gone].0;
        while gone < rows.len() && rows[gone].0 == at {
            gone += 1;
        }
        if slow_with(&rows[gone..]) != now_slow {
            return Some(at + window_s + 1);
        }
        if !now_slow && rows.len() - gone < min_rows.max(1) {
            return None;
        }
    }
    None
}

/// The p90 (nearest rank) of the seconds a gate spent outside the tests' clock:
/// `ran=` less `waited=` less `test_clock=`. Shown on the panel; it raises no alarm.
pub fn build_p90(gate_log_text: &str, now: i64, window_s: i64) -> Option<i64> {
    let since = fmt_iso(now - window_s);
    let mut v: Vec<i64> = gate_log_text
        .lines()
        .filter(|l| {
            l.split_whitespace()
                .next()
                .is_some_and(|ts| ts >= since.as_str() && is_iso_timestamp(ts))
        })
        .filter_map(|l| {
            let clock = field_seconds(l, " test_clock=")?;
            Some(
                (field_seconds(l, " ran=")? - field_seconds(l, " waited=").unwrap_or(0) - clock)
                    .max(0),
            )
        })
        .collect();
    v.sort_unstable();
    (!v.is_empty()).then(|| v[(v.len() * 9).div_ceil(10) - 1])
}

pub fn disp(oldest_wait: Option<i64>) -> String {
    match oldest_wait {
        Some(w) => format!("{w}s"),
        None => "?".to_string(),
    }
}

pub fn window_label(window_s: i64) -> String {
    if window_s >= 3600 {
        format!("last {}h", window_s / 3600)
    } else {
        format!("last {}m", window_s / 60)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: i64 = 1_700_100_000;

    #[test_id(t9a6t6e)]
    #[test]
    fn slow_reads_the_p90_test_clock_against_the_deadline_and_not_the_wall() {
        let t = fmt_iso(NOW - 10);
        let row = |ran: i64, clock: i64| {
            format!("{t} spira sp-a waited=0s ran={ran}s rc=0 pass test_clock={clock}s\n")
        };
        let built_long: String = (0..10).map(|_| row(400, 60)).collect();
        assert!(
            slow(&built_long, NOW, 86400, 300, 10).is_none(),
            "a long build is not slow tests"
        );
        let at_deadline: String = (0..10).map(|_| row(400, 300)).collect();
        assert_eq!(
            slow(&at_deadline, NOW, 86400, 300, 10).map(|s| (s.p90, s.rows)),
            Some((300, 10))
        );
        let one_outlier: String = (0..9)
            .map(|_| row(100, 10))
            .chain([row(900, 300)])
            .collect();
        assert!(
            slow(&one_outlier, NOW, 86400, 300, 10).is_none(),
            "a lone slow gate is the tail"
        );
        assert!(
            slow(&at_deadline, NOW, 86400, 300, 11).is_none(),
            "too few rows to call a distribution"
        );
        let old_rows: String = (0..10)
            .map(|_| format!("{t} spira sp-a waited=0s ran=900s rc=0 pass\n"))
            .collect();
        assert!(
            slow(&old_rows, NOW, 86400, 300, 1).is_none(),
            "rows without test_clock measure nothing"
        );
    }

    #[test_id(ttk8vdg)]
    #[test]
    fn build_p90_is_the_wall_outside_the_wait_and_the_test_clock() {
        let t = fmt_iso(NOW - 10);
        let row = |ran: i64, waited: i64, clock: i64| {
            format!("{t} spira sp-a waited={waited}s ran={ran}s rc=0 pass test_clock={clock}s\n")
        };
        let log: String = (0..10).map(|_| row(400, 40, 60)).collect();
        assert_eq!(build_p90(&log, NOW, 86400), Some(300));
        assert_eq!(
            build_p90("", NOW, 86400),
            None,
            "no rows is unknown, not zero"
        );
    }

    // covers: UC-ops-detection-remediation-26
    #[test_id(trq8idc)]
    #[test]
    fn picks_the_longest_wait_inside_the_window() {
        let t1 = fmt_iso(NOW - 100);
        let t2 = fmt_iso(NOW - 50);
        let log = format!("{t1} gate sp-a waited=30s ok\n{t2} gate sp-b waited=90s ok\n");
        let gw = compute(&log, NOW, 21600);
        assert_eq!(gw.oldest_wait, Some(90));
        assert_eq!(gw.oldest_branch, "sp-b");
    }

    // covers: UC-ops-detection-remediation-26
    #[test_id(ti9vuba)]
    #[test]
    fn rows_outside_the_window_are_excluded() {
        let old = fmt_iso(NOW - 100_000);
        let log = format!("{old} gate sp-old waited=999s ok\n");
        let gw = compute(&log, NOW, 21600);
        assert_eq!(gw.oldest_wait, None);
    }

    // covers: UC-ops-detection-remediation-26
    #[test_id(tbel1kl)]
    #[test]
    fn no_rows_in_window_renders_unknown_not_zero() {
        let gw = compute("", NOW, 21600);
        assert_eq!(gw.oldest_wait, None);
        assert_eq!(disp(gw.oldest_wait), "?");
    }

    #[test_id(terr06o)]
    #[test]
    fn window_label_switches_from_minutes_to_hours() {
        assert_eq!(window_label(1800), "last 30m");
        assert_eq!(window_label(21600), "last 6h");
    }

    #[test_id(tah5b12)]
    #[test]
    fn a_line_with_no_waited_field_is_ignored() {
        let t1 = fmt_iso(NOW - 10);
        let log = format!("{t1} gate sp-a no-wait-field-here\n");
        let gw = compute(&log, NOW, 21600);
        assert_eq!(gw.oldest_wait, None);
    }

    use landing_pass::gateq::{Job, Where};

    fn job(bead: &str, queued_s_ago: i64) -> Job {
        let mut j = Job::new("spira", &format!("spira/{bead}"), bead, "abc123", false);
        j.queued = (NOW - queued_s_ago) as u128 * 1_000_000_000;
        j
    }

    #[test_id(tvgeqkb)]
    #[test]
    fn a_claimed_gate_and_a_fresh_submission_are_not_silence_whatever_gate_log_says() {
        let stale = last_gate(&format!(
            "{} gate sp-a waited=1s ok\n",
            fmt_iso(NOW - 10_800)
        ));
        assert!(stale.is_some());
        let pending = [(Where::Claimed, job("sp-uniiwg", 360))];
        assert!(silence(&pending, stale, NOW, 3600).is_none());
    }

    #[test_id(tcgks0v)]
    #[test]
    fn an_inbox_job_past_the_window_is_silence_naming_bead_and_wait() {
        let pending = [
            (Where::Inbox, job("sp-old", 3601)),
            (Where::Inbox, job("sp-edge", 3599)),
            (Where::Claimed, job("sp-claimed", 10_800)),
        ];
        let s = silence(&pending, Some("2026-12-02T00:13:42Z".into()), NOW, 3600).expect("silence");
        assert_eq!(
            s.waiting,
            vec![("sp-old".to_string(), "spira".to_string(), 3601)]
        );
        assert_eq!(s.last_gate.as_deref(), Some("2026-12-02T00:13:42Z"));
        assert!(silence(&pending[1..], None, NOW, 3600).is_none());
    }

    #[test_id(tx6l07h)]
    #[test]
    fn last_gate_is_the_newest_timestamp_and_absent_for_an_empty_log() {
        assert_eq!(
            last_gate("2026-12-01T01:00:00Z a\n2026-12-02T01:00:00Z b\nnoise\n").as_deref(),
            Some("2026-12-02T01:00:00Z")
        );
        assert_eq!(last_gate(""), None);
    }

    #[test_id(tpnizjn)]
    #[test]
    fn the_gate_log_rows_are_read_as_epoch_seconds_and_a_line_with_no_timestamp_is_not_one() {
        let text = "2023-11-14T22:13:20Z spira sp-a waited=0s\nnot a row\n";
        assert_eq!(row_times(text), vec![1_700_000_000]);
    }

    #[test_id(t2ynyh4)]
    #[test]
    fn a_row_leaving_the_window_arms_a_look_only_when_it_flips_the_slow_verdict() {
        let day = 86400;
        let log = |rows: &[(i64, i64)]| {
            rows.iter()
                .map(|(ago, clock)| {
                    format!(
                        "{} spira sp-a waited=0s ran=1s rc=0 pass test_clock={clock}s\n",
                        fmt_iso(NOW - ago)
                    )
                })
                .collect::<String>()
        };
        let fast: Vec<(i64, i64)> = (0..30).map(|i| (day - 100 - i * 60, 10)).collect();
        assert_eq!(slow_flips_at(&log(&fast), NOW, day, 300, 20), None, "thirty fast gates leaving one a minute flip nothing until too few remain to judge, and an unjudged window is not slow");
        let mut slow_tail = fast.clone();
        slow_tail.extend((0..4).map(|i| (day - 100 - 40 * 60 - i * 60, 400)));
        let flips = slow_flips_at(&log(&slow_tail), NOW, day, 300, 20);
        assert!(
            flips.is_some_and(|t| t > NOW),
            "positive control: slow rows leaving let a fast majority judge fast: {flips:?}"
        );
    }
}
