//! `ratelim_keys` — the account's two rate-limit windows, each the highest reading of its
//! latest window across the last `rate_limit_event` of the newest dwarf traces, plus an ETA
//! extrapolated from the collector's own history CSV: the 5-hour one over its last hour, the
//! 7-day one over its last 24 h or since that window last reset, if later. The history is held
//! in memory and each pass reads only the bytes appended since the one before. Ported from the
//! `python3 /dev/fd/3` heredoc in `spira/cockpit.sh` (DESIGN.md "Design" — native
//! `serde_json` in place of the embedded interpreter).

use super::{push, Kv};
use crate::io;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;
use serde_json::Value;
use std::collections::{HashMap, VecDeque};
use std::os::unix::fs::MetadataExt;
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};

const TAIL: u64 = 131072;
const KEYS: &[&str] = &[
    "SP_RATELIM_5H", "SP_RATELIM_7D", "SP_RATELIM_5H_PCT", "SP_RATELIM_7D_PCT",
    "SP_RATELIM_5H_MIN", "SP_RATELIM_7D_MIN", "SP_RATELIM_5H_ETA", "SP_RATELIM_7D_ETA",
    "SP_RATELIM_AGE",
];

fn all_question_marks() -> Kv {
    KEYS.iter().map(|k| (k.to_string(), "?".to_string())).collect()
}

struct Window {
    util: Option<f64>,
    reset: Option<i64>,
}

fn win_vals(w: &Value, now: i64) -> Window {
    let u = w.get("utilization").and_then(|v| if v.is_boolean() { None } else { v.as_f64() });
    let r = w.get("resetsAt").and_then(|v| if v.is_boolean() { None } else { v.as_f64() });
    match (u, r) {
        (Some(u), Some(r)) if (0.0..=1.0).contains(&u) && (r as i64) > now => Window { util: Some(u), reset: Some(r as i64) },
        _ => Window { util: None, reset: None },
    }
}

/// A trace written to last may hold an old event, and events carry no time. Utilization only
/// rises inside a window, so the current reading is the highest one of the latest window.
/// Also returns the mtime of its trace: the first offered among equals.
fn current<'a>(readings: impl Iterator<Item = (&'a Value, i64)>, now: i64) -> (Window, Option<i64>) {
    let mut best = (Window { util: None, reset: None }, None);
    for (raw, mtime) in readings {
        let w = win_vals(raw, now);
        if w.util.is_some() && (w.reset, w.util) > (best.0.reset, best.0.util) {
            best = (w, Some(mtime));
        }
    }
    best
}

fn tail_file(path: &Path, max: u64) -> Option<String> {
    let mut f = std::fs::File::open(path).ok()?;
    let len = f.metadata().ok()?.len();
    let start = len.saturating_sub(max);
    f.seek(SeekFrom::Start(start)).ok()?;
    let mut buf = Vec::new();
    f.read_to_end(&mut buf).ok()?;
    Some(String::from_utf8_lossy(&buf).into_owned())
}

const HOUR: i64 = 3600;
const DAY: i64 = 86_400;
/// Readings are whole percents; half a point keeps float error from hiding a step.
const HALF_POINT: f64 = 0.005;

/// `(ts, ratelim_5h, ratelim_7d)`.
type Reading = (i64, Option<f64>, Option<f64>);

struct Columns {
    width: usize,
    ts: usize,
    five: Option<usize>,
    seven: Option<usize>,
}

impl Columns {
    fn parse(header: &str) -> Option<Self> {
        let names: Vec<&str> = header.split(',').collect();
        let at = |name: &str| names.iter().position(|c| *c == name);
        Some(Columns { width: names.len(), ts: at("ts")?, five: at("ratelim_5h"), seven: at("ratelim_7d") })
    }

    fn reading(&self, line: &str) -> Option<Reading> {
        let parts: Vec<&str> = line.split(',').collect();
        // Two rows torn into one would otherwise yield a value that looks like a reset.
        if parts.len() != self.width {
            return None;
        }
        let value = |col: Option<usize>| col.and_then(|i| parts[i].parse::<f64>().ok());
        Some((parts[self.ts].parse().ok()?, value(self.five), value(self.seven)))
    }
}

#[derive(Default)]
struct History {
    file: (u64, u64),
    offset: u64,
    columns: Option<Columns>,
    rows: VecDeque<Reading>,
}

impl History {
    /// Takes in the whole lines appended since the last call; a replaced or shortened file is
    /// read again from its start.
    fn refresh(&mut self, path: &Path) -> std::io::Result<()> {
        let mut f = std::fs::File::open(path)?;
        let meta = f.metadata()?;
        let file = (meta.dev(), meta.ino());
        if file != self.file || meta.len() < self.offset {
            *self = History { file, ..History::default() };
        }
        f.seek(SeekFrom::Start(self.offset))?;
        let mut buf = Vec::new();
        f.read_to_end(&mut buf)?;
        let Some(end) = buf.iter().rposition(|b| *b == b'\n') else { return Ok(()) };
        let text = String::from_utf8_lossy(&buf[..end]);
        let mut lines = text.lines();
        if self.offset == 0 {
            self.columns = lines.next().and_then(Columns::parse);
        }
        if let Some(columns) = &self.columns {
            self.rows.extend(lines.filter_map(|l| columns.reading(l)));
        }
        self.offset += end as u64 + 1;
        Ok(())
    }

    fn drop_before(&mut self, cutoff: i64) {
        while self.rows.front().is_some_and(|r| r.0 < cutoff) {
            self.rows.pop_front();
        }
    }
}

/// Runs `read` over the last day of `path`'s readings; none if it cannot be read.
fn with_history<T>(path: &Path, now: i64, read: impl FnOnce(&VecDeque<Reading>) -> T) -> T {
    static HELD: OnceLock<Mutex<HashMap<PathBuf, History>>> = OnceLock::new();
    let mut held = HELD.get_or_init(Default::default).lock().unwrap_or_else(|p| p.into_inner());
    let history = held.entry(path.to_path_buf()).or_default();
    if history.refresh(path).is_err() {
        *history = History::default();
    }
    // The newest row is kept however old it is, so a quiet day does not empty the history.
    if let Some(newest) = history.rows.back().map(|r| r.0) {
        history.drop_before(newest.min(now) - DAY);
    }
    read(&history.rows)
}

/// One window's `(ts, value)` readings, oldest first: the `length` seconds ending at the newest
/// row, none once that row is older than `length`. The history gains a row only on change, so a
/// window ending at `now` would shed rows, and move the estimate, on an idle box.
fn window(rows: &VecDeque<Reading>, length: i64, now: i64, value: impl Fn(&Reading) -> Option<f64>) -> Vec<(i64, f64)> {
    let Some(newest) = rows.iter().map(|r| r.0).max().filter(|n| *n >= now - length) else { return Vec::new() };
    let mut out: Vec<(i64, f64)> = rows.iter().filter(|r| r.0 >= newest - length).filter_map(|r| Some((r.0, value(r)?))).collect();
    out.sort_by_key(|r| r.0);
    out
}

/// Seconds until `util` reaches 1.0 at the slope from the first reading to the last: `?` for
/// under ten minutes or a move under `min_move`, `-` if the window resets first.
fn extrapolate(readings: &[(i64, f64)], min_move: f64, util: f64, reset: Option<i64>, now: i64) -> String {
    let (Some(first), Some(last)) = (readings.first(), readings.last()) else { return "?".to_string() };
    let span = last.0 - first.0;
    let mv = last.1 - first.1;
    if span < 600 || mv < min_move {
        return "?".to_string();
    }
    let eta_secs = ((1.0 - util) / (mv / span as f64)) as i64;
    if reset.is_some_and(|r| (r - now).max(0) < eta_secs) {
        return "-".to_string();
    }
    eta_secs.to_string()
}

/// The 5-hour estimate: the last hour, and a move of two points.
fn eta_5h(rows: &VecDeque<Reading>, util: Option<f64>, reset: Option<i64>, now: i64) -> String {
    match util {
        None => "?".to_string(),
        Some(u) if u >= 1.0 => "0".to_string(),
        Some(u) => extrapolate(&window(rows, HOUR, now, |r| r.1), 0.02 - HALF_POINT, u, reset, now),
    }
}

/// The 7-day estimate: the last 24 h, or from the latest reading lower than the one before it
/// (the window reset), so a reset is never read as negative burn. Any one-point step counts.
fn eta_7d(rows: &VecDeque<Reading>, util: Option<f64>, reset: Option<i64>, now: i64) -> String {
    match util {
        None => "?".to_string(),
        Some(u) if u >= 1.0 => "0".to_string(),
        Some(u) => {
            let day = window(rows, DAY, now, |r| r.2);
            let start = day.windows(2).rposition(|w| w[1].1 < w[0].1).map_or(0, |i| i + 1);
            extrapolate(&day[start..], HALF_POINT, u, reset, now)
        }
    }
}

pub fn ratelim_keys() -> Kv {
    ratelim_in(&io::run_dir(), io::now())
}

fn ratelim_in(run: &Path, now: i64) -> Kv {
    let mut logs: Vec<(std::path::PathBuf, i64)> = match std::fs::read_dir(run) {
        Ok(rd) => rd
            .flatten()
            .filter_map(|e| {
                let p = e.path();
                if p.extension().and_then(|x| x.to_str()) != Some("log") {
                    return None;
                }
                let mtime = std::fs::metadata(&p).ok()?.modified().ok()?.duration_since(std::time::UNIX_EPOCH).ok()?.as_secs() as i64;
                Some((p, mtime))
            })
            .collect(),
        Err(_) => return all_question_marks(),
    };
    logs.sort_by_key(|e| std::cmp::Reverse(e.1));

    // Each trace's last event; newest file first.
    let mut events: Vec<(Option<Value>, Option<Value>, i64)> = Vec::new();

    for (path, mtime) in logs.iter().take(30) {
        let Some(chunk) = tail_file(path, TAIL) else { continue };
        let mut last: Option<(Option<Value>, Option<Value>)> = None;
        for line in chunk.lines() {
            if !line.contains("\"rate_limit_event\"") {
                continue;
            }
            let Ok(d) = serde_json::from_str::<Value>(line) else { continue };
            if d.get("type").and_then(Value::as_str) != Some("rate_limit_event") {
                continue;
            }
            let uw = d.get("rate_limit_info").and_then(|r| r.get("unifiedWindows"));
            let Some(uw) = uw else { continue };
            let fh = uw.get("five_hour").cloned();
            let sd = uw.get("seven_day").cloned();
            if fh.is_some() || sd.is_some() {
                last = Some((fh, sd));
            }
        }
        if let Some((fh, sd)) = last {
            events.push((fh, sd, *mtime));
        }
    }

    let Some(&(_, _, newest)) = events.first() else {
        return all_question_marks();
    };

    let (w5, from5) = current(events.iter().filter_map(|e| Some((e.0.as_ref()?, e.2))), now);
    let (w7, from7) = current(events.iter().filter_map(|e| Some((e.1.as_ref()?, e.2))), now);
    let read_at = from7.or(from5).unwrap_or(newest);

    let time = |epoch: Option<i64>| epoch.map(|e| e.to_string()).unwrap_or_else(|| "?".to_string());

    let (eta_5h, eta_7d) = with_history(&run.join("cockpit-history.csv"), now, |rows| {
        (eta_5h(rows, w5.util, w5.reset, now), eta_7d(rows, w7.util, w7.reset, now))
    });

    let fmt_util = |u: Option<f64>| u.map(|v| format!("{v:.3}")).unwrap_or_else(|| "?".to_string());
    let fmt_pct = |u: Option<f64>| u.map(|v| (v * 100.0).round().to_string()).unwrap_or_else(|| "?".to_string());

    let mut out = Kv::new();
    push(&mut out, "SP_RATELIM_5H", fmt_util(w5.util));
    push(&mut out, "SP_RATELIM_7D", fmt_util(w7.util));
    push(&mut out, "SP_RATELIM_5H_PCT", fmt_pct(w5.util));
    push(&mut out, "SP_RATELIM_7D_PCT", fmt_pct(w7.util));
    push(&mut out, "SP_RATELIM_5H_MIN", time(w5.reset));
    push(&mut out, "SP_RATELIM_7D_MIN", time(w7.reset));
    push(&mut out, "SP_RATELIM_5H_ETA", eta_5h);
    push(&mut out, "SP_RATELIM_7D_ETA", eta_7d);
    push(&mut out, "SP_RATELIM_AGE", read_at.to_string());
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn get<'a>(k: &'a Kv, key: &str) -> &'a str {
        k.iter().find(|(n, _)| n == key).map_or("<absent>", |(_, v)| v.as_str())
    }

    // covers: UC-cockpit-observability-16
    #[test_id(txtkmov)]
    #[test]
    fn ratelim_reads_the_newest_rate_limit_event_and_is_unknown_without_a_trace() {
        let run = testkit::TempDir::new("ratelim-trace");
        let run = run.path();
        std::fs::write(
            run.join("a.log"),
            concat!(
                r#"{"type":"rate_limit_event","rate_limit_info":{"unifiedWindows":{"five_hour":{"utilization":0.10,"resetsAt":9999999999},"seven_day":{"utilization":0.11,"resetsAt":9999999999}}}}"#, "\n",
                r#"{"type":"rate_limit_event","rate_limit_info":{"unifiedWindows":{"five_hour":{"utilization":0.27,"resetsAt":9999999999},"seven_day":{"utilization":0.21,"resetsAt":9999999999}}}}"#, "\n",
            ),
        )
        .unwrap();
        let k = ratelim_in(run, 1_000);
        assert_eq!((get(&k, "SP_RATELIM_5H_PCT"), get(&k, "SP_RATELIM_7D_PCT")), ("27", "21"));
        assert_ne!(get(&k, "SP_RATELIM_5H_MIN"), "?");
        assert_ne!(get(&k, "SP_RATELIM_AGE"), "?");

        let empty = testkit::TempDir::new("ratelim-empty");
        let k = ratelim_in(empty.path(), 1_000);
        for key in ["SP_RATELIM_5H", "SP_RATELIM_7D", "SP_RATELIM_5H_PCT"] {
            assert_eq!(get(&k, key), "?", "{key}");
        }
    }

    const NOW: i64 = 1_800_000_000;
    const DAY: i64 = 86_400;
    const HEADER: &str = "ts,tok_win,tok_dwarf_win,tok_sess_win,tok_dwarf_turns,tok_sess_turns,ctx_now,ratelim_5h,ratelim_7d\n";

    fn row(ts: i64, five: &str, seven: &str) -> String {
        format!("{ts},1,1,1,1,1,?,{five},{seven}\n")
    }

    /// Rows at 5 s spacing over `from..to`.
    fn series(from: i64, to: i64, five: &str, seven: &str) -> String {
        (from..to).step_by(5).map(|ts| row(ts, five, seven)).collect()
    }

    fn trace(run: &Path, five: (f64, i64), seven: (f64, i64)) {
        let line = serde_json::json!({"type": "rate_limit_event", "rate_limit_info": {"unifiedWindows": {
            "five_hour": {"utilization": five.0, "resetsAt": five.1},
            "seven_day": {"utilization": seven.0, "resetsAt": seven.1},
        }}});
        std::fs::write(run.join("a.log"), format!("{line}\n")).unwrap();
    }

    fn history(run: &Path, body: &str) {
        std::fs::write(run.join("cockpit-history.csv"), format!("{HEADER}{body}")).unwrap();
    }

    fn append(run: &Path, text: &str) {
        use std::io::Write;
        let mut f = std::fs::OpenOptions::new().append(true).open(run.join("cockpit-history.csv")).unwrap();
        f.write_all(text.as_bytes()).unwrap();
    }

    fn eta_7d_at(run: &Path, now: i64) -> String {
        get(&ratelim_in(run, now), "SP_RATELIM_7D_ETA").to_string()
    }

    fn assert_eta(got: &str, util: f64, moved: f64, span: i64) {
        let want = (1.0 - util) / (moved / span as f64);
        let secs: i64 = got.parse().unwrap_or_else(|_| panic!("ETA {got:?}, want about {want:.0}"));
        assert!(secs > 0 && (secs as f64 - want).abs() <= 1.0, "ETA {secs}, want about {want:.0}");
    }

    /// The history gains a row only on change, so a quiet hour holds at most one: no ETA is
    /// extrapolated from it. The windows end at the newest row, so rows do not age out of an
    /// idle history, and the whole estimate goes only when the newest row itself does.
    #[test_id(tq84iv6)]
    #[test]
    fn an_eta_needs_two_changed_rows_in_the_hour_and_does_not_move_with_the_clock() {
        let run = testkit::TempDir::new("ratelim-eta");
        let run = run.path();
        trace(run, (0.5, NOW + 30 * DAY), (0.16, NOW + 30 * DAY));
        let eta = |now: i64| get(&ratelim_in(run, now), "SP_RATELIM_5H_ETA").to_string();
        history(run, &row(NOW - 3000, "0.4", "?"));
        assert_eq!(eta(NOW), "?", "one row is no slope");
        append(run, &row(NOW - 2000, "0.5", "?"));
        let want = "5000".to_string();
        assert_eq!((eta(NOW - 1995), eta(NOW), eta(NOW + 1500)), (want.clone(), want.clone(), want));
        assert_eq!(eta(NOW + 1601), "?", "the newest row is over an hour old");
    }


    // covers: UC-cockpit-observability-16
    #[test_id(t7gpwth)]
    #[test]
    fn weekly_eta_has_a_value_after_one_whole_point_step_in_six_hours() {
        let tmp = testkit::TempDir::new("ratelim-onestep");
        let run = tmp.path();
        let start = NOW - 6 * 3600;
        history(run, &(series(start, NOW - 3 * 3600, "?", "0.150") + &series(NOW - 3 * 3600, NOW, "?", "0.160")));
        trace(run, (0.1, NOW + 3600), (0.16, NOW + 30 * DAY));
        assert_eta(&eta_7d_at(run, NOW), 0.16, 0.01, NOW - 5 - start);
        trace(run, (0.1, NOW + 3600), (0.16, NOW + 6 * DAY));
        assert_eq!(eta_7d_at(run, NOW), "-", "a window that resets first is never filled");
    }

    // covers: UC-cockpit-observability-16
    #[test_id(thworg1)]
    #[test]
    fn weekly_eta_counts_two_points_taken_two_hours_apart() {
        let tmp = testkit::TempDir::new("ratelim-twopoints");
        let run = tmp.path();
        let start = NOW - 7200;
        history(
            run,
            &(series(start, NOW - 4800, "?", "0.130") + &series(NOW - 4800, NOW - 2400, "?", "0.140") + &series(NOW - 2400, NOW, "?", "0.150")),
        );
        trace(run, (0.1, NOW + 3600), (0.15, NOW + 6 * DAY));
        assert_eta(&eta_7d_at(run, NOW), 0.15, 0.02, NOW - 5 - start);
    }

    // covers: UC-cockpit-observability-16
    #[test_id(ttmeqii)]
    #[test]
    fn weekly_eta_starts_at_the_last_reset_instead_of_reading_negative_burn() {
        let tmp = testkit::TempDir::new("ratelim-reset");
        let run = tmp.path();
        let reset_at = NOW - 4 * 3600;
        history(
            run,
            &(series(NOW - 14 * 3600, reset_at, "?", "0.400") + &series(reset_at, NOW - 2 * 3600, "?", "0.020") + &series(NOW - 2 * 3600, NOW, "?", "0.030")),
        );
        trace(run, (0.1, NOW + 3600), (0.03, NOW + 30 * DAY));
        assert_eta(&eta_7d_at(run, NOW), 0.03, 0.01, NOW - 5 - reset_at);
    }

    // covers: UC-cockpit-observability-16
    #[test_id(tihf9r7)]
    #[test]
    fn history_is_read_once_then_by_appended_whole_lines_and_again_after_a_cut() {
        let tmp = testkit::TempDir::new("ratelim-incremental");
        let run = tmp.path();
        let start = NOW - 6 * 3600;
        let first = series(start, NOW - 3 * 3600, "?", "0.150") + &series(NOW - 3 * 3600, NOW, "?", "0.160");
        history(run, &first);
        trace(run, (0.1, NOW + DAY), (0.17, NOW + 90 * DAY));
        eta_7d_at(run, NOW);

        // Same length, same inode: bytes already read must not be read again.
        let hist = run.join("cockpit-history.csv");
        {
            use std::io::Write;
            let mut f = std::fs::OpenOptions::new().write(true).open(&hist).unwrap();
            f.write_all(format!("{HEADER}{}", first.replace("0.150", "0.100")).as_bytes()).unwrap();
        }
        let later = NOW + 2 * 3600;
        append(run, &(series(NOW, NOW + 1800, "?", "0.160") + &series(NOW + 1800, later, "?", "0.170")));
        let half = row(later, "?", "0.180");
        append(run, &half[..half.len() - 3]);
        assert_eta(&eta_7d_at(run, later), 0.17, 0.02, later - 5 - start);

        append(run, &half[half.len() - 3..]);
        assert_eta(&eta_7d_at(run, later), 0.17, 0.03, later - start);

        let cut = NOW + 3600;
        history(run, &(series(cut, cut + 1800, "?", "0.160") + &series(cut + 1800, later, "?", "0.170")));
        assert_eta(&eta_7d_at(run, later), 0.17, 0.01, later - 5 - cut);
    }

    // covers: UC-cockpit-observability-16
    #[test_id(tlnj2m2)]
    #[test]
    fn a_replaced_history_file_is_read_from_its_start() {
        let tmp = testkit::TempDir::new("ratelim-replaced");
        let run = tmp.path();
        history(run, &(series(NOW - 3600, NOW - 1800, "?", "0.150") + &series(NOW - 1800, NOW, "?", "0.160")));
        trace(run, (0.1, NOW + 3600), (0.16, NOW + 90 * DAY));
        eta_7d_at(run, NOW);
        let hist = run.join("cockpit-history.csv");
        std::fs::rename(&hist, run.join("cockpit-history.csv.1")).unwrap();
        history(run, &series(NOW - 7200, NOW, "?", "0.160"));
        assert_eq!(eta_7d_at(run, NOW), "?");
    }

    // covers: UC-cockpit-observability-16
    #[test_id(tlbpfr8)]
    #[test]
    fn a_torn_row_is_skipped_rather_than_read_as_a_reset() {
        let tmp = testkit::TempDir::new("ratelim-torn");
        let run = tmp.path();
        let start = NOW - 7200;
        let torn = row(NOW - 1800, "?", "0.160").trim_end().to_string() + &row(NOW - 1795, "?", "0.160");
        history(run, &(series(start, NOW - 3600, "?", "0.150") + &series(NOW - 3600, NOW - 1800, "?", "0.160") + &torn + &series(NOW - 1790, NOW, "?", "0.160")));
        trace(run, (0.1, NOW + 3600), (0.16, NOW + 90 * DAY));
        assert_eta(&eta_7d_at(run, NOW), 0.16, 0.01, NOW - 5 - start);
    }

    // covers: UC-cockpit-observability-16
    #[test_id(tmig31l)]
    #[test]
    fn weekly_eta_is_unknown_without_a_step_dash_past_the_reset_and_zero_when_full() {
        let flat = testkit::TempDir::new("ratelim-flat");
        history(flat.path(), &series(NOW - DAY, NOW, "?", "0.160"));
        trace(flat.path(), (0.1, NOW + 3600), (0.16, NOW + 6 * DAY));
        assert_eq!(eta_7d_at(flat.path(), NOW), "?", "flat");

        let none = testkit::TempDir::new("ratelim-nohistory");
        trace(none.path(), (0.1, NOW + 3600), (0.16, NOW + 6 * DAY));
        assert_eq!(eta_7d_at(none.path(), NOW), "?", "no history file");

        let step = testkit::TempDir::new("ratelim-dash");
        history(step.path(), &(series(NOW - 1800, NOW - 900, "?", "0.150") + &series(NOW - 900, NOW, "?", "0.160")));
        trace(step.path(), (0.1, NOW + 3600), (0.16, NOW + 600));
        assert_eq!(eta_7d_at(step.path(), NOW), "-", "resets first");
        trace(step.path(), (0.1, NOW + 3600), (1.0, NOW + 6 * DAY));
        assert_eq!(eta_7d_at(step.path(), NOW), "0", "full");
    }

    // covers: UC-cockpit-observability-16
    #[test_id(tqfvk8y)]
    #[test]
    fn five_hour_eta_keeps_its_one_hour_rule_and_sees_a_two_point_move() {
        let eta_5h = |name: &str, body: String| {
            let tmp = testkit::TempDir::new(name);
            history(tmp.path(), &body);
            trace(tmp.path(), (0.15, NOW + 30 * DAY), (0.16, NOW + 6 * DAY));
            get(&ratelim_in(tmp.path(), NOW), "SP_RATELIM_5H_ETA").to_string()
        };
        let within = series(NOW - 3600, NOW - 1800, "0.130", "?") + &series(NOW - 1800, NOW, "0.150", "?");
        assert_eta(&eta_5h("ratelim-5h-within", within), 0.15, 0.02, 3595);
        let over = series(NOW - 5400, NOW - 3900, "0.130", "?")
            + &series(NOW - 3900, NOW - 1800, "0.140", "?")
            + &series(NOW - 1800, NOW, "0.150", "?");
        assert_eq!(eta_5h("ratelim-5h-over", over), "?");
    }

    // covers: UC-cockpit-observability-16
    #[test_id(tff491f)]
    #[test]
    fn weekly_eta_looks_back_exactly_one_day() {
        let tmp = testkit::TempDir::new("ratelim-day");
        let run = tmp.path();
        trace(run, (0.1, NOW + 3600), (0.16, NOW + 365 * DAY));
        let old = |value: &str| series(NOW - 30 * 3600, NOW - 25 * 3600, "?", value);

        history(run, &(old("0.150") + &series(NOW - 25 * 3600, NOW, "?", "0.160")));
        assert_eq!(eta_7d_at(run, NOW), "?", "the only step is over a day old");

        let newer = testkit::TempDir::new("ratelim-day-newer");
        let run = newer.path();
        trace(run, (0.1, NOW + 3600), (0.16, NOW + 365 * DAY));
        history(run, &(old("0.140") + &series(NOW - 25 * 3600, NOW - 7200, "?", "0.150") + &series(NOW - 7200, NOW, "?", "0.160")));
        assert_eta(&eta_7d_at(run, NOW), 0.16, 0.01, DAY);
    }

    // covers: UC-cockpit-observability-16
    #[test_id(tkdcpvp)]
    #[test]
    fn weekly_eta_is_unknown_for_a_step_seen_over_under_ten_minutes() {
        let tmp = testkit::TempDir::new("ratelim-short");
        let run = tmp.path();
        history(run, &(series(NOW - 500, NOW - 250, "?", "0.150") + &series(NOW - 250, NOW, "?", "0.160")));
        trace(run, (0.1, NOW + 3600), (0.16, NOW + 90 * DAY));
        assert_eq!(eta_7d_at(run, NOW), "?");
    }

    // covers: UC-cockpit-observability-16
    #[test_id(tlyf01n)]
    #[test]
    fn each_window_is_the_highest_reading_of_its_latest_window_across_the_traces() {
        let write = |run: &Path, name: &str, mtime: i64, windows: Value| {
            let line = serde_json::json!({"type": "rate_limit_event", "rate_limit_info": {"unifiedWindows": windows}});
            let path = run.join(name);
            std::fs::write(&path, format!("{line}\n")).unwrap();
            let at = std::time::UNIX_EPOCH + std::time::Duration::from_secs(mtime as u64);
            std::fs::File::options().write(true).open(path).unwrap().set_modified(at).unwrap();
        };
        let window = |util: f64, reset: i64| serde_json::json!({"utilization": util, "resetsAt": reset});
        let probe = |old: Value, new: Value| {
            let tmp = testkit::TempDir::new("ratelim-traces");
            write(tmp.path(), "old.log", NOW - 900, old);
            write(tmp.path(), "new.log", NOW - 60, new);
            ratelim_in(tmp.path(), NOW)
        };
        let later = NOW + 6 * DAY;

        let k = probe(
            serde_json::json!({"seven_day": window(0.08, later)}),
            serde_json::json!({"seven_day": window(0.07, later)}),
        );
        assert_eq!(get(&k, "SP_RATELIM_7D"), "0.080", "a stale trace written to last must not win");
        assert_eq!(get(&k, "SP_RATELIM_AGE"), (NOW - 900).to_string(), "the age is the chosen reading's trace's");

        let k = probe(
            serde_json::json!({"five_hour": window(0.30, NOW + 3600)}),
            serde_json::json!({"seven_day": window(0.07, later)}),
        );
        assert_eq!(get(&k, "SP_RATELIM_5H"), "0.300", "a window one trace lacks is read from another");

        let k = probe(
            serde_json::json!({"seven_day": window(0.01, later)}),
            serde_json::json!({"seven_day": window(0.27, NOW - 1)}),
        );
        assert_eq!(get(&k, "SP_RATELIM_7D"), "0.010", "an expired window is skipped");

        let same = serde_json::json!({"seven_day": window(0.08, later)});
        let k = probe(same.clone(), same);
        assert_eq!(get(&k, "SP_RATELIM_AGE"), (NOW - 60).to_string(), "among equal readings the newest trace dates it");

        let k = probe(
            serde_json::json!({"five_hour": window(0.30, NOW + 3600)}),
            serde_json::json!({"five_hour": window(0.40, NOW - 1)}),
        );
        assert_eq!(get(&k, "SP_RATELIM_AGE"), (NOW - 900).to_string(), "with no seven-day reading the five-hour one dates it");
    }

    #[test_id(t4pqp0k)]
    #[test]
    fn win_vals_rejects_bool_and_out_of_range() {
        let w = win_vals(&serde_json::json!({"utilization": true, "resetsAt": 100}), 50);
        assert!(w.util.is_none());
        let w = win_vals(&serde_json::json!({"utilization": 1.5, "resetsAt": 100}), 50);
        assert!(w.util.is_none());
        let w = win_vals(&serde_json::json!({"utilization": 0.42, "resetsAt": 100}), 50);
        assert_eq!(w.util, Some(0.42));
        assert_eq!(w.reset, Some(100));
    }

    #[test_id(tixmj0t)]
    #[test]
    fn win_vals_rejects_a_window_that_already_reset() {
        let w = win_vals(&serde_json::json!({"utilization": 0.96, "resetsAt": 100}), 100);
        assert!(w.util.is_none() && w.reset.is_none());
        let w = win_vals(&serde_json::json!({"utilization": 0.96, "resetsAt": 100}), 500);
        assert!(w.util.is_none());
    }
}
