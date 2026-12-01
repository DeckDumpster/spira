//! `ratelim_keys` — the account's two rate-limit windows, each the last reading seen in the
//! dwarf traces: the highest of its latest window, held with the time it was seen until a newer
//! one or its reset, and kept across restarts in `cockpit.ratelim.json`. Each pass reads only
//! the bytes appended to the traces since the one before. Plus an ETA extrapolated from the collector's own history CSV: the 5-hour one over its last hour, the
//! 7-day one over its last 24 h or since that window last reset, if later. The history is held
//! in memory and each pass reads only the bytes appended since the one before. Ported from the
//! `python3 /dev/fd/3` heredoc in `spira/cockpit.sh` (DESIGN.md "Design" — native
//! `serde_json` in place of the embedded interpreter).

use super::follow::FileState;
use super::windowed::Windowed;
use super::{push, Kv};
use crate::io;
use ports::state::{replace_if_changed, Unchanged};
use serde_json::Value;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;
use std::collections::{HashMap, HashSet, VecDeque};
use std::fs::Metadata;
use std::os::unix::fs::MetadataExt;
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};

const STATE: &str = "cockpit.ratelim.json";
const KEYS: &[&str] = &[
    "SP_RATELIM_5H", "SP_RATELIM_7D", "SP_RATELIM_5H_PCT", "SP_RATELIM_7D_PCT",
    "SP_RATELIM_5H_MIN", "SP_RATELIM_7D_MIN", "SP_RATELIM_5H_ETA", "SP_RATELIM_7D_ETA",
    "SP_RATELIM_AGE", "SP_RATELIM_ETA_AT",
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

#[derive(Clone, Copy)]
struct Held {
    util: f64,
    reset: i64,
    observed_at: i64,
}

impl Held {
    fn to_json(self) -> Value {
        serde_json::json!({"util": self.util, "resets_at": self.reset, "observed_at": self.observed_at})
    }

    fn from_json(v: &Value) -> Option<Held> {
        Some(Held { util: v.get("util")?.as_f64()?, reset: v.get("resets_at")?.as_i64()?, observed_at: v.get("observed_at")?.as_i64()? })
    }
}

/// A trace written to last may hold an old event, and events carry no time. Utilization only
/// rises inside a window, so the current reading is the highest one of the latest window.
/// Answers whether `raw` was a reading at all.
fn offer(held: &mut Option<Held>, raw: &Value, observed_at: i64, now: i64) -> bool {
    let Window { util: Some(util), reset: Some(reset) } = win_vals(raw, now) else { return false };
    match held {
        Some(h) if (reset, util) < (h.reset, h.util) => {}
        Some(h) if (reset, util) == (h.reset, h.util) => h.observed_at = h.observed_at.max(observed_at),
        _ => *held = Some(Held { util, reset, observed_at }),
    }
    true
}

/// The `(five_hour, seven_day)` windows of one trace line that is a `rate_limit_event`.
fn event_windows(line: &[u8]) -> Option<(Option<Value>, Option<Value>)> {
    const MARK: &[u8] = b"\"rate_limit_event\"";
    if !line.windows(MARK.len()).any(|w| w == MARK) {
        return None;
    }
    let d: Value = serde_json::from_slice(line.trim_ascii()).ok()?;
    if d.get("type").and_then(Value::as_str) != Some("rate_limit_event") {
        return None;
    }
    let uw = d.get("rate_limit_info")?.get("unifiedWindows")?;
    Some((uw.get("five_hour").cloned(), uw.get("seven_day").cloned()))
}

/// The traces as followed so far, and the reading held for each window.
#[derive(Default)]
struct Follower {
    run: PathBuf,
    five: Option<Held>,
    seven: Option<Held>,
    files: HashMap<PathBuf, FileState>,
    last_pass: Option<i64>,
    /// The two ETAs over the readings and history they were extrapolated from.
    eta: Windowed<EtaInput>,
    /// The state file's content, less its write time, as last read or written.
    saved: Option<Value>,
    /// A reading was taken that the state file does not hold yet.
    unsaved: bool,
    /// Bytes read from traces over this follower's life; what a test counts.
    bytes_read: u64,
}

impl Follower {
    /// Resumes from the state file; an absent or unreadable one is a cold start.
    fn load(run: &Path) -> Follower {
        let cold = || Follower { run: run.to_path_buf(), ..Follower::default() };
        let Some(mut body) = std::fs::read(run.join(STATE)).ok().and_then(|b| serde_json::from_slice::<Value>(&b).ok()) else { return cold() };
        let Some(saved_at) = body.as_object_mut().and_then(|o| o.remove("saved_at")).and_then(|v| v.as_i64()) else { return cold() };
        let Some(entries) = body.get("files").and_then(Value::as_object) else { return cold() };
        let files = entries
            .iter()
            .filter_map(|(name, v)| {
                let n = |i: usize| v.get(i).and_then(Value::as_u64);
                Some((run.join(name), FileState { dev: n(0)?, ino: n(1)?, offset: n(2)? }))
            })
            .collect();
        Follower {
            five: body.get("five_hour").and_then(Held::from_json),
            seven: body.get("seven_day").and_then(Held::from_json),
            files,
            last_pass: Some(saved_at),
            saved: Some(body),
            ..cold()
        }
    }

    /// One pass: read what grew, drop what is gone or has reset, and write the state if a followed
    /// log yielded a rate-limit line. Offsets saved with no such line would only spare a restart
    /// rereading lines that hold none.
    fn pass(&mut self, prefix: &str, now: i64) {
        if let Some(mut logs) = traces(&self.run, prefix) {
            let mut yielded = false;
            let present: HashSet<&PathBuf> = logs.iter().map(|(p, _)| p).collect();
            self.files.retain(|p, _| present.contains(p));
            match self.last_pass {
                None => {
                    logs.sort_by_key(|(_, m)| std::cmp::Reverse(m.mtime()));
                    let mut found = false;
                    for (path, meta) in &logs {
                        if found {
                            self.files.insert(path.clone(), FileState::at(meta, meta.len()));
                        } else {
                            found = self.read_new(path, meta, now);
                        }
                    }
                    yielded = found;
                }
                Some(last) => {
                    for (path, meta) in &logs {
                        if meta.mtime() < last {
                            self.files.entry(path.clone()).or_insert_with(|| FileState::at(meta, meta.len()));
                        } else {
                            yielded |= self.read_new(path, meta, now);
                        }
                    }
                }
            }
            self.last_pass = Some(now);
            self.unsaved |= yielded;
            if self.unsaved {
                self.save(&logs, now);
            }
        }
        for held in [&mut self.five, &mut self.seven] {
            held.take_if(|h| h.reset <= now);
        }
    }

    /// Takes in what was appended to one trace. Answers whether it held a reading.
    fn read_new(&mut self, path: &Path, meta: &Metadata, now: i64) -> bool {
        let state = self.files.entry(path.to_path_buf()).or_insert_with(|| FileState::at(meta, 0));
        let mut found = false;
        state.read_appended(path, meta, &mut self.bytes_read, |line| {
            let Some((five, seven)) = event_windows(line) else { return };
            for (held, raw) in [(&mut self.five, five), (&mut self.seven, seven)] {
                if let Some(raw) = raw {
                    found |= offer(held, &raw, meta.mtime(), now);
                }
            }
        });
        found
    }

    /// Follow entries are written only for traces modified in the last day, which bounds the file.
    fn save(&mut self, logs: &[(PathBuf, Metadata)], now: i64) {
        let files: serde_json::Map<String, Value> = logs
            .iter()
            .filter(|(_, m)| m.mtime() >= now - DAY)
            .filter_map(|(p, _)| {
                let s = self.files.get(p)?;
                Some((p.file_name()?.to_str()?.to_string(), serde_json::json!([s.dev, s.ino, s.offset])))
            })
            .collect();
        let body = serde_json::json!({"five_hour": self.five.map(Held::to_json), "seven_day": self.seven.map(Held::to_json), "files": files});
        if self.saved.as_ref() == Some(&body) {
            self.unsaved = false;
            return;
        }
        let mut stamped = body.clone();
        stamped["saved_at"] = now.into();
        // A write that fails is retried by the next pass; the readings stay held in memory.
        if replace_if_changed(&self.run.join(STATE), &stamped.to_string(), Unchanged::Leave).is_ok() {
            self.saved = Some(body);
            self.unsaved = false;
        }
    }
}

/// The names, besides `<id prefix>-*.log` (a dwarf's trace of its bead), of the run-dir logs
/// that carry an agent's stream and so its rate-limit events: a sweep dwarf's and the
/// archivist's. No other log in the run dir is looked at.
const FOLLOWED_SESSIONS: [&str; 2] = ["sweep-", "archivist-"];

fn is_followed(name: &str, prefix: &str) -> bool {
    let Some(stem) = name.strip_suffix(".log") else { return false };
    stem.strip_prefix(prefix).is_some_and(|rest| rest.starts_with('-')) || FOLLOWED_SESSIONS.iter().any(|s| stem.starts_with(s))
}

/// The followed logs in `run`; none when the directory cannot be listed.
fn traces(run: &Path, prefix: &str) -> Option<Vec<(PathBuf, Metadata)>> {
    let entries = std::fs::read_dir(run).ok()?;
    Some(
        entries
            .flatten()
            .filter(|e| e.file_name().to_str().is_some_and(|n| is_followed(n, prefix)))
            .map(|e| e.path())
            .filter_map(|p| std::fs::metadata(&p).ok().filter(Metadata::is_file).map(|m| (p, m)))
            .collect(),
    )
}

fn id_prefix() -> String {
    spira_config::process::cfg("SPIRA_ID_PREFIX").unwrap_or_default()
}

/// The paths of the logs this probe follows in `run`, in name order.
pub(super) fn followed_logs(run: &Path) -> Vec<PathBuf> {
    let mut logs: Vec<PathBuf> = traces(run, &id_prefix()).unwrap_or_default().into_iter().map(|(p, _)| p).collect();
    logs.sort();
    logs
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

/// What an ETA is extrapolated from: each window's `(utilization, reset)`, and the history
/// file with how far into it has been read.
#[derive(PartialEq)]
struct EtaInput {
    windows: [Option<(f64, i64)>; 2],
    history: ((u64, u64), u64),
}

/// Runs `read` over the last day of `path`'s readings, and the file and offset they were read
/// to; none if it cannot be read.
fn with_history<T>(path: &Path, now: i64, read: impl FnOnce(&VecDeque<Reading>, ((u64, u64), u64)) -> T) -> T {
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
    read(&history.rows, (history.file, history.offset))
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

static FOLLOWER: Mutex<Option<Follower>> = Mutex::new(None);

pub fn ratelim_keys() -> Kv {
    ratelim_in(&FOLLOWER, &io::run_dir(), &id_prefix(), io::now())
}

fn ratelim_in(held: &Mutex<Option<Follower>>, run: &Path, prefix: &str, now: i64) -> Kv {
    let mut held = held.lock().unwrap_or_else(|p| p.into_inner());
    if held.as_ref().is_some_and(|f| f.run != run) {
        *held = None;
    }
    let follower = held.get_or_insert_with(|| Follower::load(run));
    follower.pass(prefix, now);
    let (five, seven) = (follower.five, follower.seven);
    let Some(read_at) = seven.or(five).map(|h| h.observed_at) else {
        return all_question_marks();
    };

    let time = |epoch: Option<i64>| epoch.map(|e| e.to_string()).unwrap_or_else(|| "?".to_string());
    let (util5, reset5) = (five.map(|h| h.util), five.map(|h| h.reset));
    let (util7, reset7) = (seven.map(|h| h.util), seven.map(|h| h.reset));

    let etas = with_history(&run.join("cockpit-history.csv"), now, |rows, history| {
        let input = EtaInput { windows: [five, seven].map(|h| h.map(|h| (h.util, h.reset))), history };
        follower.eta.answer(input, |was, is| was != is, "SP_RATELIM_ETA_AT", now, || {
            let mut kv = Kv::new();
            push(&mut kv, "SP_RATELIM_5H_ETA", eta_5h(rows, util5, reset5, now));
            push(&mut kv, "SP_RATELIM_7D_ETA", eta_7d(rows, util7, reset7, now));
            kv
        })
    });

    let fmt_util = |u: Option<f64>| u.map(|v| format!("{v:.3}")).unwrap_or_else(|| "?".to_string());
    let fmt_pct = |u: Option<f64>| u.map(|v| (v * 100.0).round().to_string()).unwrap_or_else(|| "?".to_string());

    let mut out = Kv::new();
    push(&mut out, "SP_RATELIM_5H", fmt_util(util5));
    push(&mut out, "SP_RATELIM_7D", fmt_util(util7));
    push(&mut out, "SP_RATELIM_5H_PCT", fmt_pct(util5));
    push(&mut out, "SP_RATELIM_7D_PCT", fmt_pct(util7));
    push(&mut out, "SP_RATELIM_5H_MIN", time(reset5));
    push(&mut out, "SP_RATELIM_7D_MIN", time(reset7));
    out.extend(etas);
    push(&mut out, "SP_RATELIM_AGE", read_at.to_string());
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pass_in(held: &Mutex<Option<Follower>>, run: &Path, now: i64) -> Kv {
        ratelim_in(held, run, "sp", now)
    }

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
            run.join("sp-a.log"),
            concat!(
                r#"{"type":"rate_limit_event","rate_limit_info":{"unifiedWindows":{"five_hour":{"utilization":0.10,"resetsAt":9999999999},"seven_day":{"utilization":0.11,"resetsAt":9999999999}}}}"#, "\n",
                r#"{"type":"rate_limit_event","rate_limit_info":{"unifiedWindows":{"five_hour":{"utilization":0.27,"resetsAt":9999999999},"seven_day":{"utilization":0.21,"resetsAt":9999999999}}}}"#, "\n",
            ),
        )
        .unwrap();
        let k = probe(run, 1_000);
        assert_eq!((get(&k, "SP_RATELIM_5H_PCT"), get(&k, "SP_RATELIM_7D_PCT")), ("27", "21"));
        assert_ne!(get(&k, "SP_RATELIM_5H_MIN"), "?");
        assert_ne!(get(&k, "SP_RATELIM_AGE"), "?");

        let empty = testkit::TempDir::new("ratelim-empty");
        let k = probe(empty.path(), 1_000);
        for key in ["SP_RATELIM_5H", "SP_RATELIM_7D", "SP_RATELIM_5H_PCT"] {
            assert_eq!(get(&k, key), "?", "{key}");
        }
    }

    /// One read of the traces as they stand, with nothing held from an earlier one.
    fn probe(run: &Path, now: i64) -> Kv {
        let _ = std::fs::remove_file(run.join(STATE));
        pass_in(&Mutex::new(None), run, now)
    }

    const NOW: i64 = 1_800_000_000;
    const DAY: i64 = 86_400;
    const HEADER: &str = "ts,tok_win,tok_dwarf_win,tok_sess_win,tok_dwarf_turns,tok_sess_turns,ratelim_5h,ratelim_7d\n";

    fn row(ts: i64, five: &str, seven: &str) -> String {
        format!("{ts},1,1,1,1,1,{five},{seven}\n")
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
        std::fs::write(run.join("sp-a.log"), format!("{line}\n")).unwrap();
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
        get(&probe(run, now), "SP_RATELIM_7D_ETA").to_string()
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
        let eta = |now: i64| get(&probe(run, now), "SP_RATELIM_5H_ETA").to_string();
        history(run, &row(NOW - 3000, "0.4", "?"));
        assert_eq!(eta(NOW), "?", "one row is no slope");
        append(run, &row(NOW - 2000, "0.5", "?"));
        let want = "5000".to_string();
        assert_eq!((eta(NOW - 1995), eta(NOW), eta(NOW + 1500)), (want.clone(), want.clone(), want));
        assert_eq!(eta(NOW + 1601), "?", "the newest row is over an hour old");
    }


    // covers: UC-cockpit-observability-16
    #[test_id(t6jnvib)]
    #[test]
    fn a_running_follower_keeps_its_etas_until_a_reading_or_the_history_moves() {
        let run = testkit::TempDir::new("ratelim-held-eta");
        let run = run.path();
        trace(run, (0.5, NOW + 30 * DAY), (0.16, NOW + 30 * DAY));
        history(run, &(row(NOW - 3000, "0.4", "?") + &row(NOW - 2000, "0.5", "?")));
        let held = Mutex::new(None);
        let eta = |now: i64| {
            let k = pass_in(&held, run, now);
            (get(&k, "SP_RATELIM_5H_ETA").to_string(), get(&k, "SP_RATELIM_ETA_AT").to_string())
        };
        let first = ("5000".to_string(), NOW.to_string());
        assert_eq!(eta(NOW), first);
        assert_eq!(eta(NOW + DAY), first, "the newest row ageing out is not an input moving");

        append(run, &row(NOW + DAY, "0.5", "?"));
        assert_eq!(eta(NOW + DAY + 5), ("?".to_string(), (NOW + DAY + 5).to_string()));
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
            get(&probe(tmp.path(), NOW), "SP_RATELIM_5H_ETA").to_string()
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
            let held = Mutex::new(None);
            write(tmp.path(), "sp-old.log", NOW - 900, old);
            pass_in(&held, tmp.path(), NOW - 600);
            write(tmp.path(), "sp-new.log", NOW - 60, new);
            pass_in(&held, tmp.path(), NOW)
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

    /// A seven-day-only event, the shape an account with no five-hour window reports.
    fn weekly(util: f64, reset: i64) -> String {
        let line = serde_json::json!({"type": "rate_limit_event", "rate_limit_info": {"unifiedWindows": {
            "seven_day": {"utilization": util, "resetsAt": reset},
        }}});
        format!("{line}\n")
    }

    fn set_mtime(path: &Path, at: i64) {
        let at = std::time::UNIX_EPOCH + std::time::Duration::from_secs(at as u64);
        std::fs::File::options().write(true).open(path).unwrap().set_modified(at).unwrap();
    }

    /// Appends `text` to the trace `name`, creating it, and dates the write `at`.
    fn grow(run: &Path, name: &str, at: i64, text: &str) {
        use std::io::Write;
        let path = run.join(name);
        std::fs::OpenOptions::new().create(true).append(true).open(&path).unwrap().write_all(text.as_bytes()).unwrap();
        set_mtime(&path, at);
    }

    /// More than the 128 KiB a tail read would see.
    fn chatter() -> String {
        format!("{{\"type\":\"assistant\",\"text\":\"{}\"}}\n", "x".repeat(980)).repeat(200)
    }

    fn reading(k: &Kv) -> (&str, &str) {
        (get(k, "SP_RATELIM_7D"), get(k, "SP_RATELIM_AGE"))
    }

    // covers: UC-cockpit-observability-16
    #[test_id(tpd9bqc)]
    #[test]
    fn a_reading_is_held_with_its_age_once_its_event_is_far_from_the_end_of_the_trace() {
        let tmp = testkit::TempDir::new("ratelim-held");
        let run = tmp.path();
        let held = Mutex::new(None);
        grow(run, "sp-a.log", NOW - 10, &weekly(0.16, NOW + DAY));
        let first = (NOW - 10).to_string();
        assert_eq!(reading(&pass_in(&held, run, NOW)), ("0.160", first.as_str()));

        grow(run, "sp-a.log", NOW + 590, &chatter());
        assert_eq!(reading(&pass_in(&held, run, NOW + 600)), ("0.160", first.as_str()));
    }

    // covers: UC-cockpit-observability-16
    #[test_id(t470bqh)]
    #[test]
    fn a_higher_or_later_window_event_in_a_new_trace_replaces_the_held_reading() {
        let tmp = testkit::TempDir::new("ratelim-newer");
        let run = tmp.path();
        let held = Mutex::new(None);
        grow(run, "sp-a.log", NOW - 10, &(weekly(0.16, NOW + DAY) + &chatter()));
        assert_eq!(get(&pass_in(&held, run, NOW), "SP_RATELIM_7D"), "0.160");

        grow(run, "sp-b.log", NOW + 50, &weekly(0.17, NOW + DAY));
        assert_eq!(reading(&pass_in(&held, run, NOW + 60)), ("0.170", (NOW + 50).to_string().as_str()));

        grow(run, "sp-c.log", NOW + 110, &weekly(0.01, NOW + 8 * DAY));
        assert_eq!(reading(&pass_in(&held, run, NOW + 120)), ("0.010", (NOW + 110).to_string().as_str()));

        grow(run, "sp-a.log", NOW + 170, &weekly(0.30, NOW + DAY));
        assert_eq!(reading(&pass_in(&held, run, NOW + 180)), ("0.010", (NOW + 110).to_string().as_str()), "an earlier window never returns");

        grow(run, "sp-a.log", NOW + 230, &weekly(0.01, NOW + 8 * DAY));
        assert_eq!(reading(&pass_in(&held, run, NOW + 240)), ("0.010", (NOW + 230).to_string().as_str()), "a confirmed value does not age");
    }

    // covers: UC-cockpit-observability-16
    #[test_id(tt80yby)]
    #[test]
    fn a_held_reading_is_unknown_once_its_window_has_reset() {
        let tmp = testkit::TempDir::new("ratelim-expired");
        let run = tmp.path();
        let held = Mutex::new(None);
        grow(run, "sp-a.log", NOW - 10, &weekly(0.16, NOW + 600));
        assert_eq!(get(&pass_in(&held, run, NOW), "SP_RATELIM_7D"), "0.160");
        grow(run, "sp-a.log", NOW + 90, &chatter());
        assert_eq!(get(&pass_in(&held, run, NOW + 599), "SP_RATELIM_7D"), "0.160", "held until the reset");
        for holder in [&held, &Mutex::new(None)] {
            let k = pass_in(holder, run, NOW + 600);
            assert_eq!((get(&k, "SP_RATELIM_7D"), get(&k, "SP_RATELIM_7D_MIN")), ("?", "?"));
        }
    }

    // covers: UC-cockpit-observability-16
    #[test_id(tahiwoj)]
    #[test]
    fn a_held_reading_survives_a_restart_and_without_the_state_file_is_read_again() {
        let tmp = testkit::TempDir::new("ratelim-restart");
        let run = tmp.path();
        grow(run, "sp-a.log", NOW - 10, &weekly(0.16, NOW + DAY));
        grow(run, "sp-quiet.log", NOW - 20, &chatter());
        pass_in(&Mutex::new(None), run, NOW);
        let observed = (NOW - 10).to_string();

        grow(run, "sp-a.log", NOW + 500, "{}\n");
        let restarted = Mutex::new(None);
        assert_eq!(reading(&pass_in(&restarted, run, NOW + 600)), ("0.160", observed.as_str()));
        assert_eq!(restarted.lock().unwrap().as_ref().unwrap().bytes_read, 3, "the restart resumes at the saved offsets");

        std::fs::remove_file(run.join(STATE)).unwrap();
        let dated_by_the_trace = (NOW + 500).to_string();
        assert_eq!(reading(&pass_in(&Mutex::new(None), run, NOW + 700)), ("0.160", dated_by_the_trace.as_str()));
    }

    // covers: UC-cockpit-observability-16
    #[test_id(tpliucg)]
    #[test]
    fn a_pass_reads_only_what_was_appended_to_the_traces() {
        let tmp = testkit::TempDir::new("ratelim-appended");
        let run = tmp.path();
        let held: Mutex<Option<Follower>> = Mutex::new(None);
        let bytes = || held.lock().unwrap().as_ref().unwrap().bytes_read;
        let older = chatter();
        let newest = weekly(0.16, NOW + DAY) + &chatter();
        grow(run, "sp-older.log", NOW - 20, &older);
        grow(run, "sp-newest.log", NOW - 10, &newest);
        pass_in(&held, run, NOW);
        assert_eq!(bytes(), newest.len() as u64, "a cold start stops at the first trace that yields a reading");

        let written = std::fs::metadata(run.join(STATE)).unwrap().ino();
        pass_in(&held, run, NOW + 90);
        assert_eq!(bytes(), newest.len() as u64, "nothing grew, nothing read");
        assert_eq!(std::fs::metadata(run.join(STATE)).unwrap().ino(), written, "nothing changed, nothing written");

        grow(run, "sp-older.log", NOW + 100, "123456789\n");
        pass_in(&held, run, NOW + 180);
        assert_eq!(bytes(), newest.len() as u64 + 10);
    }

    // covers: UC-cockpit-observability-16
    #[test_id(txc1vpz)]
    #[test]
    fn an_event_caught_half_written_is_read_once_its_line_is_whole() {
        let tmp = testkit::TempDir::new("ratelim-half");
        let run = tmp.path();
        let held = Mutex::new(None);
        let event = weekly(0.16, NOW + DAY);
        let (head, tail) = event.split_at(event.len() / 2);
        grow(run, "sp-a.log", NOW - 10, head);
        assert_eq!(get(&pass_in(&held, run, NOW), "SP_RATELIM_7D"), "?");
        grow(run, "sp-a.log", NOW + 50, tail);
        assert_eq!(get(&pass_in(&held, run, NOW + 90), "SP_RATELIM_7D"), "0.160");
    }

    // covers: UC-cockpit-observability-16
    #[test_id(t2kxyox)]
    #[test]
    fn a_replaced_or_shortened_trace_is_read_again_from_its_start() {
        let tmp = testkit::TempDir::new("ratelim-rewritten");
        let run = tmp.path();
        let held = Mutex::new(None);
        grow(run, "sp-a.log", NOW - 10, &(weekly(0.16, NOW + DAY) + "{}\n"));
        pass_in(&held, run, NOW);

        grow(run, "next", NOW + 50, &(weekly(0.17, NOW + DAY) + &chatter()));
        std::fs::rename(run.join("next"), run.join("sp-a.log")).unwrap();
        assert_eq!(get(&pass_in(&held, run, NOW + 90), "SP_RATELIM_7D"), "0.170", "replaced");

        std::fs::write(run.join("sp-a.log"), weekly(0.18, NOW + DAY)).unwrap();
        set_mtime(&run.join("sp-a.log"), NOW + 140);
        assert_eq!(get(&pass_in(&held, run, NOW + 180), "SP_RATELIM_7D"), "0.180", "shortened");
    }

    // covers: UC-cockpit-observability-16
    #[test_id(tw6nua9)]
    #[test]
    fn an_event_with_only_a_weekly_window_leaves_the_five_hour_keys_unknown() {
        let tmp = testkit::TempDir::new("ratelim-weekly-only");
        let run = tmp.path();
        grow(run, "sp-a.log", NOW - 10, &weekly(0.17, NOW + DAY));
        let k = probe(run, NOW);
        assert_eq!(get(&k, "SP_RATELIM_7D"), "0.170");
        for key in ["SP_RATELIM_5H", "SP_RATELIM_5H_PCT", "SP_RATELIM_5H_MIN", "SP_RATELIM_5H_ETA"] {
            assert_eq!(get(&k, key), "?", "{key}");
        }
    }

    // covers: UC-cockpit-observability-16
    #[test_id(t0lpym7)]
    #[test]
    fn the_state_file_follows_only_traces_that_exist_and_changed_in_the_last_day() {
        let tmp = testkit::TempDir::new("ratelim-bounded");
        let run = tmp.path();
        let held = Mutex::new(None);
        grow(run, "sp-stale.log", NOW - DAY - 10, "{}\n");
        grow(run, "sp-gone.log", NOW - 20, "{}\n");
        grow(run, "sp-live.log", NOW - 30, &weekly(0.16, NOW + DAY));
        pass_in(&held, run, NOW);
        std::fs::remove_file(run.join("sp-gone.log")).unwrap();
        grow(run, "sp-live.log", NOW + 80, &weekly(0.17, NOW + DAY));
        pass_in(&held, run, NOW + 90);
        let state: Value = serde_json::from_slice(&std::fs::read(run.join(STATE)).unwrap()).unwrap();
        assert_eq!(state["files"].as_object().unwrap().keys().collect::<Vec<_>>(), ["sp-live.log"]);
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

    #[test_id(th161im)]
    #[test]
    fn only_the_logs_that_carry_an_agents_stream_are_followed() {
        for name in ["sp-abc.log", "sp-abc.2.1.log", "sweep-ops-12.log", "archivist-9b7a.log"] {
            assert!(is_followed(name, "sp"), "{name}");
        }
        for name in ["lc-latency.log", "dwarf-ledger.log", "reap.log", "sync.log", "spx-abc.log", "sp-abc.jsonl"] {
            assert!(!is_followed(name, "sp"), "{name}");
        }
    }

    #[test_id(tuip1zs)]
    #[test]
    fn an_unrelated_logs_append_is_not_read_and_writes_nothing_and_a_followed_logs_reading_writes_once() {
        let tmp = testkit::TempDir::new("ratelim-unrelated");
        let run = tmp.path();
        let held: Mutex<Option<Follower>> = Mutex::new(None);
        grow(run, "sp-a.log", NOW - 10, &weekly(0.16, NOW + DAY));
        grow(run, "lc-latency.log", NOW - 10, "{}\n");
        pass_in(&held, run, NOW);
        let bytes = || held.lock().unwrap().as_ref().unwrap().bytes_read;
        let stamp = || std::fs::metadata(run.join(STATE)).map(|m| (m.ino(), m.len(), m.mtime(), m.mtime_nsec())).unwrap();
        let (read, written) = (bytes(), stamp());

        grow(run, "lc-latency.log", NOW + 50, &weekly(0.99, NOW + DAY));
        grow(run, "sp-a.log", NOW + 55, "{}\n");
        assert_eq!(get(&pass_in(&held, run, NOW + 60), "SP_RATELIM_7D"), "0.160", "an unrelated log's line is no reading");
        assert_eq!(bytes(), read + 3, "only the followed log's three bytes are read");
        assert_eq!(stamp(), written, "no rate-limit line, no write");

        grow(run, "sp-a.log", NOW + 110, &weekly(0.17, NOW + DAY));
        pass_in(&held, run, NOW + 120);
        let rewritten = stamp();
        assert_ne!(rewritten, written);
        pass_in(&held, run, NOW + 180);
        assert_eq!(stamp(), rewritten, "written once");
    }

    #[test_id(t8zlzer)]
    #[test]
    fn a_state_write_that_failed_is_made_again_by_the_next_pass_with_no_new_reading() {
        let tmp = testkit::TempDir::new("ratelim-failed-save");
        let run = tmp.path();
        let held: Mutex<Option<Follower>> = Mutex::new(None);
        std::fs::create_dir(run.join(STATE)).unwrap();
        grow(run, "sp-a.log", NOW - 10, &weekly(0.16, NOW + DAY));
        pass_in(&held, run, NOW);
        std::fs::remove_dir(run.join(STATE)).unwrap();
        pass_in(&held, run, NOW + 60);
        assert!(std::fs::read_to_string(run.join(STATE)).unwrap().contains("seven_day"));
    }
}
