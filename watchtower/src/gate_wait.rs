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
    /// Each inbox job the worker could have started for longer than the window: bead, repo,
    /// seconds since it was queued; longest wait first.
    pub waiting: Vec<(String, String, i64)>,
    pub last_gate: Option<String>,
    pub host_round_open: bool,
}

/// The epoch second of every timestamped row of the log.
pub fn row_times(gate_log_text: &str) -> Vec<i64> {
    gate_log_text
        .lines()
        .filter_map(|l| l.split_whitespace().next())
        .filter(|ts| is_iso_timestamp(ts))
        .filter_map(crate::log::parse_iso_utc)
        .collect()
}

/// The newest timestamp in `gate.log`, for the alarm body only; it decides nothing.
pub fn last_gate(gate_log_text: &str) -> Option<String> {
    gate_log_text
        .lines()
        .filter_map(|l| l.split_whitespace().next())
        .filter(|ts| is_iso_timestamp(ts))
        .max()
        .map(str::to_string)
}

/// What the gate worker's pass would see, as far as holding a job back goes.
pub struct Hold<'a> {
    pub host_round_open: bool,
    /// When the newest host round ended: a job it held back has been startable only since.
    pub released_at: Option<i64>,
    /// The worker's own rule, asked with whether a job keeps the host.
    pub startable: &'a dyn Fn(bool) -> bool,
}

/// The gate is silent when an inbox job the worker could start has waited so for longer than the
/// window, with no gate claimed (a claimed job exists) and none finished (a `gate.log` row)
/// inside it.
pub fn silence(
    pending: &[(landing_pass::gateq::Where, landing_pass::gateq::Job)],
    gate_log_text: &str,
    hold: &Hold,
    now: i64,
    window_s: i64,
) -> Option<Silence> {
    use landing_pass::gateq::Where;
    if pending.iter().any(|(w, _)| matches!(w, Where::Claimed)) {
        return None;
    }
    if row_times(gate_log_text).iter().any(|t| *t > now - window_s) {
        return None;
    }
    let mut waiting: Vec<(String, String, i64)> = pending
        .iter()
        .filter(|(w, j)| matches!(w, Where::Inbox) && (hold.startable)(j.keeps_host()))
        .filter_map(|(_, j)| {
            let queued = (j.queued / 1_000_000_000) as i64;
            let held_until = if j.keeps_host() {
                None
            } else {
                hold.released_at
            };
            let startable_since = queued.max(held_until.unwrap_or(queued));
            (now - startable_since > window_s)
                .then(|| (j.bead.clone(), j.repo.clone(), now - queued))
        })
        .collect();
    if waiting.is_empty() {
        return None;
    }
    waiting.sort_by(|a, b| b.2.cmp(&a.2).then_with(|| a.0.cmp(&b.0)));
    Some(Silence {
        waiting,
        last_gate: last_gate(gate_log_text),
        host_round_open: hold.host_round_open,
    })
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
