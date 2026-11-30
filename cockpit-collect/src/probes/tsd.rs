//! `tsd_keys` — the ops pane's flow headlines, read in-process through `tsd::query` (`where`, `rework`), and
//! the tests headline from the `test.result` events.
//! A query that fails, prints nothing parseable or names no known fields is `?`, never `0`.

use super::windowed::{file_stamp, FileStamp};
use super::{push, Kv};
use crate::io;
use serde_json::Value;
use spira_otel::query::QueryError;
use spira_otel::testresult::Summary;
use spira_otel::vlogs::Logs;
use std::cell::RefCell;
use std::collections::hash_map::DefaultHasher;
use std::collections::{HashMap, VecDeque};
use std::hash::{Hash, Hasher};
use tsd::query::{ts_of, Failure, LiveStage, Source, StageRow, STAGE};

pub fn tsd_keys() -> Kv {
    let logs = spira_config::process::cfg("SPIRA_VICTORIALOGS_URL").ok();
    match io::try_run_dir() {
        Ok(root) => tsd_keys_in(&root, spira_config::process::cfg("SPIRA_METRICS_ENDPOINT").ok().as_deref(), logs.as_deref(), io::now()),
        Err(_) => {
            let now = io::now().max(0) as u64;
            flow_keys(None, now, test_summary(logs.as_deref(), now))
        }
    }
}

/// The flow headlines from the run directory's family files and the metrics store at `endpoint`,
/// read in-process the way `tsd-read` reads them; the tests headline from the log store at `logs`.
fn tsd_keys_in(root: &std::path::Path, endpoint: Option<&str>, logs: Option<&str>, now: i64) -> Kv {
    let reader = tsd::store::Reader::new(endpoint).ok();
    let src = Source { reader: reader.as_ref(), root };
    let now = now.max(0) as u64;
    let tests = test_summary(logs, now);
    let pushed = file_stamp(&tsd::query::stage_checkpoint(root));
    STAGE_CACHE.with_borrow_mut(|caches| {
        let cache = caches.entry(endpoint.unwrap_or_default().to_string()).or_default();
        flow_keys(cache.refresh(now, pushed, |from| fetch_stage(&src, now, from)), now, tests)
    })
}

fn flow_keys(stage: Option<&Aggregates>, now: u64, tests: Option<Tests>) -> Kv {
    let mut out = tsd_keys_with(
        |q| {
            stage.map(|a| match q {
                "where" => tsd::query::wip_at(&a.live, now),
                _ => a.rework.clone(),
            })
        },
        tests,
        now,
    );
    push(&mut out, "SP_TSD_FLOW_AT", stage.map(|a| a.computed_at.to_string()).unwrap_or_else(unread));
    out
}

thread_local! {
    static STAGE_CACHE: RefCell<HashMap<String, StageRows>> = RefCell::default();
}

/// How far behind the newest row held a slice reaches: the lag at which the exporter's check
/// fails (`tsd_lifecycle_export::LAG_LIMIT_SECS`). Rows carry their event time, so one pushed
/// later than that after a newer row is not read until the next full read.
const LATE_ROW_SECS: u64 = 600;

/// How long a row's fingerprint is kept past the newest, which must cover [`LATE_ROW_SECS`].
const LOOKBACK_SECS: u64 = 3600;

/// The applied bead moves of the query window, kept between refreshes. A window with no row of
/// any kind means the next refresh reads the whole of it.
#[derive(Default)]
struct StageRows {
    /// Oldest first, so ageing out looks only at the front.
    rows: VecDeque<StageRow>,
    /// Fingerprint and `ts` of each row, used or not, that a later slice can bring again.
    recent: HashMap<u64, u64>,
    aggregates: Aggregates,
    /// `ts` of the newest row fetched, used or not: the window is empty once it falls below it.
    newest: Option<u64>,
    /// The pusher's checkpoint as of the last read that answered.
    pushed: Option<FileStamp>,
    #[cfg_attr(not(test), allow(dead_code))]
    converted: u64,
    #[cfg_attr(not(test), allow(dead_code))]
    recomputes: u64,
}

/// What the headlines need from the held rows; `where`'s dwell is left to the time of rendering.
#[derive(Default)]
struct Aggregates {
    live: Vec<LiveStage>,
    rework: Value,
    computed_at: u64,
}

impl StageRows {
    /// The window's aggregates at `now`; `fetch(from)` reads the store from `from` on, from the
    /// newest row held (less [`LATE_ROW_SECS`]). While `pushed`, the pusher's checkpoint, is
    /// where the last read found it, the store is asked nothing. A failed read or an empty window
    /// is `None`; a failed read also drops what was held.
    fn refresh(&mut self, now: u64, pushed: FileStamp, fetch: impl Fn(u64) -> Result<Vec<Value>, Failure>) -> Option<&Aggregates> {
        let floor = tsd::query::since(now, QUERY_HOURS);
        let unmoved = pushed.is_some() && self.pushed == Some(pushed);
        // A row that only aged out leaves the aggregates standing: the clock alone moves nothing.
        while self.rows.front().is_some_and(|r| r.ts < floor) {
            self.rows.pop_front();
        }
        if !unmoved {
            let full = self.newest.is_none_or(|ts| ts < floor);
            if full {
                self.drop_held();
            }
            let from = self.newest.filter(|_| !full).map_or(floor, |ts| ts.saturating_sub(LATE_ROW_SECS).max(floor + 1));
            let Ok(fresh) = fetch(from) else {
                self.drop_held();
                return None;
            };
            let mut changed = full;
            // Fingerprints are kept back from the newest row, where the next slice starts.
            let horizon = fresh.iter().filter_map(ts_of).max().max(self.newest).unwrap_or(now).saturating_sub(LOOKBACK_SECS);
            for row in &fresh {
                changed |= self.admit(row, full, horizon);
            }
            self.recent.retain(|_, ts| *ts >= horizon);
            if changed {
                self.aggregates = Aggregates { live: tsd::query::live_stages(&self.rows), rework: tsd::query::rework_of_typed(&self.rows), computed_at: now };
                self.recomputes += 1;
            }
            self.pushed = Some(pushed);
        }
        self.newest.is_some_and(|ts| ts >= floor).then_some(&self.aggregates)
    }

    /// Takes one fetched row, converting it only if no earlier fetch brought it; true when the
    /// held rows grew. A full read starts from nothing, so none of its rows can be a repeat.
    fn admit(&mut self, row: &Value, full: bool, horizon: u64) -> bool {
        let print = (!full).then(|| fingerprint(row));
        if print.is_some_and(|p| self.recent.contains_key(&p)) {
            return false;
        }
        self.converted += 1;
        let stage = StageRow::from_value(row);
        let ts = stage.as_ref().map(|s| s.ts).or_else(|| ts_of(row));
        self.newest = self.newest.max(ts);
        if let Some(ts) = ts.filter(|ts| *ts >= horizon) {
            self.recent.insert(print.unwrap_or_else(|| fingerprint(row)), ts);
        }
        let Some(stage) = stage else { return false };
        let at = self.rows.partition_point(|held| held.ts <= stage.ts);
        self.rows.insert(at, stage);
        true
    }

    fn drop_held(&mut self) {
        self.rows.clear();
        self.recent.clear();
        self.aggregates = Aggregates::default();
        self.newest = None;
        self.pushed = None;
    }
}

/// A hash of the whole row that looks no key up and does not depend on the order of the fields.
fn fingerprint(row: &Value) -> u64 {
    let Value::Object(fields) = row else { return 0 };
    fields.iter().fold(0, |sum: u64, (key, value)| {
        let mut h = DefaultHasher::new();
        key.hash(&mut h);
        match value {
            Value::String(s) => s.hash(&mut h),
            other => {
                std::mem::discriminant(other).hash(&mut h);
                other.to_string().hash(&mut h);
            }
        }
        sum.wrapping_add(h.finish())
    })
}

/// The whole window must hold a row; a trailing slice may hold none.
fn fetch_stage(src: &Source, now: u64, from: u64) -> Result<Vec<Value>, Failure> {
    if from == tsd::query::since(now, QUERY_HOURS) {
        return src.rows(STAGE, from);
    }
    let failed = |message: String| Failure { code: 1, message };
    let reader = src.reader.ok_or_else(|| failed(QueryError::NotConfigured.to_string()))?;
    reader.rows_or_empty(STAGE, from).map_err(|e| failed(e.to_string()))
}

thread_local! {
    static TESTS_CACHE: RefCell<HashMap<String, HeldTests>> = RefCell::default();
}

/// How long a held summary stands unconfirmed: the longest a record that became searchable
/// late, stamped before the last check, stays uncounted.
const TESTS_REREAD_SECS: u64 = 3600;

struct HeldTests {
    summary: Summary,
    /// Where the window of the last 72 hour read started.
    floor: u64,
    checked_at: u64,
}

/// A summary and the time of the 72 hour read it came from.
type Tests = (Summary, u64);

const TESTS_WINDOW_SECS: u64 = TESTS_WINDOW_HOURS * 3600;

/// The held summary while no result has arrived since it was last confirmed, else a new 72 hour
/// read. "Arrived" goes by event time, so every [`TESTS_REREAD_SECS`] the held window, stretched
/// to now, is counted too: it loses nothing to age, so a difference is a record that came late.
/// The entry leaves the cache first, so a failed read of any kind holds nothing.
fn test_summary(logs: Option<&str>, now: u64) -> Option<Tests> {
    let url = logs?;
    let store = Logs::new(url).ok()?;
    TESTS_CACHE.with_borrow_mut(|cache| {
        if let Some(mut held) = cache.remove(url) {
            if let Some(age) = now.checked_sub(held.checked_at) {
                if !store.has_test_result(age.max(1)).ok()? {
                    let due = age >= TESTS_REREAD_SECS;
                    if !due || store.test_summary(now.saturating_sub(held.floor)).ok()? == held.summary {
                        if due {
                            held.checked_at = now;
                        }
                        let answer = (held.summary.clone(), held.floor + TESTS_WINDOW_SECS);
                        cache.insert(url.to_string(), held);
                        return Some(answer);
                    }
                }
            }
        }
        let summary = store.test_summary(TESTS_WINDOW_SECS).ok()?;
        let floor = now.saturating_sub(TESTS_WINDOW_SECS);
        cache.insert(url.to_string(), HeldTests { summary: summary.clone(), floor, checked_at: now });
        Some((summary, now))
    })
}

/// `now` is the time `run`'s dwells were measured at.
fn tsd_keys_with(run: impl Fn(&str) -> Option<Value>, tests: Option<Tests>, now: u64) -> Kv {
    let mut out = Kv::new();
    push(&mut out, "SP_TSD_WHERE", rows(run("where")).and_then(|r| where_line(&r, now)).unwrap_or_else(unread));
    push(&mut out, "SP_TSD_REWORK", rows(run("rework")).and_then(|r| rework_line(&r)).unwrap_or_else(unread));
    push(&mut out, "SP_TSD_TESTS", tests.as_ref().and_then(|(s, _)| tests_line(s)).unwrap_or_else(unread));
    push(&mut out, "SP_TSD_TESTS_AT", tests.map(|(_, at)| at.to_string()).unwrap_or_else(unread));
    out
}

const TESTS_WINDOW_HOURS: u64 = 72;
const QUERY_HOURS: u64 = 720;

fn thousands(n: u64) -> String {
    let d = n.to_string();
    let mut out = String::new();
    for (i, c) in d.chars().enumerate() {
        if i > 0 && (d.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// `10,914 tests  4 red  slowest a.sh::x 4.2s`. No events at all is unread, not zero tests.
fn tests_line(s: &Summary) -> Option<String> {
    if s.tests == 0 {
        return None;
    }
    let mut line = format!("{} tests  {} red", thousands(s.tests), s.red);
    if let Some((test, ms)) = &s.slowest {
        line.push_str(&format!("  slowest {test} {:.1}s", *ms as f64 / 1000.0));
    }
    Some(line)
}

fn unread() -> String {
    "?".to_string()
}

fn rows(rendered: Option<Value>) -> Option<Vec<Value>> {
    match rendered? {
        Value::Array(a) => Some(a),
        _ => None,
    }
}

/// `STATE n (@t)` per live stage, `t` the time the median dwell counts from.
fn where_line(rows: &[Value], now: u64) -> Option<String> {
    let mut parts = Vec::new();
    for r in rows {
        let state = r.get("state")?.as_str()?;
        let wip = r.get("wip")?.as_i64()?;
        let dwell = r.get("dwell_p50_s")?.as_i64()?;
        parts.push(format!("{state} {wip} (@{})", now as i64 - dwell));
    }
    Some(if parts.is_empty() { "nothing in flight".to_string() } else { parts.join(" \u{b7} ") })
}

fn rework_line(rows: &[Value]) -> Option<String> {
    let total = rows.iter().find(|r| r.get("reason").and_then(Value::as_str) == Some("*"))?;
    let reopens = total.get("reopens")?.as_i64()?;
    let landed = total.get("landed")?.as_i64()?;
    let mut line = format!("{reopens} reopened / {landed} landed");
    let top: Vec<String> = rows
        .iter()
        .filter(|r| r.get("reason").and_then(Value::as_str) != Some("*"))
        .take(3)
        .filter_map(|r| Some(format!("{} {}", r.get("reason")?.as_str()?, r.get("reopens")?.as_i64()?)))
        .collect();
    if !top.is_empty() {
        line.push_str(&format!("  {}", top.join(", ")));
    }
    Some(line)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use spira_otel::vlogs::fake::{FakeLogs, Script};

    fn get<'a>(kv: &'a Kv, k: &str) -> &'a str {
        &kv.iter().find(|(key, _)| key == k).unwrap().1
    }

    /// `where` as the pane shows it at `now` (`cockpit_ops::health::ages`).
    fn shown(where_: &str, now: i64) -> String {
        let mut parts = where_.split("(@");
        let mut out = parts.next().unwrap().to_string();
        for part in parts {
            let (at, rest) = part.split_once(')').unwrap();
            let secs = now - at.parse::<i64>().unwrap();
            let dwell = if secs >= 3600 { format!("{}h", secs / 3600) } else { format!("{}m", secs / 60) };
            out.push_str(&format!("({dwell}){rest}"));
        }
        out
    }

    #[test_id(tr0wdw8)]
    #[test]
    fn known_rows_render_the_headlines() {
        let kv = tsd_keys_with(|q| {
            Some(match q {
                "where" => json!([{"state":"WORKING","wip":3,"dwell_p50_s":720,"dwell_max_s":900},{"state":"REWORK","wip":1,"dwell_p50_s":7300,"dwell_max_s":7300}]),
                _ => json!([{"reason":"*","reopens":3,"landed":9},{"reason":"gate-red","reopens":2,"landed":9},{"reason":"ejected","reopens":1,"landed":9}]),
            })
        }, None, 1_800_000_000);
        assert_eq!(shown(get(&kv, "SP_TSD_WHERE"), 1_800_000_000), "WORKING 3 (12m) \u{b7} REWORK 1 (2h)");
        assert_eq!(get(&kv, "SP_TSD_REWORK"), "3 reopened / 9 landed  gate-red 2, ejected 1");
    }

    fn scripted(counts: &str, slowest: &str) -> FakeLogs {
        let fake = FakeLogs::start();
        fake.answer("count_uniq", Script { status: 200, body: counts.into(), hang: false });
        fake.answer("max(duration_ms)", Script { status: 200, body: slowest.into(), hang: false });
        fake
    }

    fn tests_row(url: Option<&str>) -> String {
        tests_row_at(url, NOW)
    }

    fn tests_row_at(url: Option<&str>, now: i64) -> String {
        let root = testkit::TempDir::new("cockpit-collect-tsd-tests");
        get(&tsd_keys_in(root.path(), None, url, now), "SP_TSD_TESTS").to_string()
    }

    const COUNTS: &str = "{\"tests\":\"10914\",\"red\":\"4\"}\n";
    const SLOWEST: &str = "{\"test_id\":\"a.sh::x\",\"ms\":\"4250\"}\n";

    /// The queries of two passes `gap` seconds apart, split at the first pass's last one.
    fn second_pass(fake: &FakeLogs, gap: i64) -> Vec<String> {
        let url = fake.url();
        let first = tests_row_at(Some(&url), NOW);
        assert_eq!(first, "10,914 tests  4 red  slowest a.sh::x 4.2s");
        let sent = fake.queries().len();
        assert_eq!(tests_row_at(Some(&url), NOW + gap), first);
        fake.queries().split_off(sent)
    }

    fn full_queries(queries: &[String]) -> (usize, usize) {
        let with = |part: &str| queries.iter().filter(|q| q.contains(part)).count();
        (with("count_uniq"), with("max(duration_ms)"))
    }

    #[test_id(tps79hq)]
    #[test]
    fn a_pass_with_no_new_test_result_reuses_the_held_summary() {
        let fake = scripted(COUNTS, SLOWEST);
        let second = second_pass(&fake, 60);
        assert_eq!(full_queries(&second), (0, 0), "{second:?}");
        assert_eq!(second, ["_time:60s _msg:\"test.result\" | limit 1"]);
    }

    #[test_id(tomm82u)]
    #[test]
    fn a_new_test_result_makes_the_next_pass_read_the_summary_again() {
        let fake = scripted(COUNTS, SLOWEST);
        fake.answer("| limit 1", Script { status: 200, body: "{\"_msg\":\"test.result\"}\n".into(), hang: false });
        let second = second_pass(&fake, 60);
        assert_eq!(full_queries(&second), (1, 1), "{second:?}");
    }

    #[test_id(tzu180p)]
    #[test]
    fn a_summary_an_hour_unconfirmed_is_checked_over_the_held_window_extended_to_now() {
        let fake = scripted(COUNTS, SLOWEST);
        let second = second_pass(&fake, 3601);
        assert_eq!(full_queries(&second), (1, 1), "{second:?}");
        assert_eq!(second.len(), 3, "{second:?}");
        assert_eq!(second[0], "_time:3601s _msg:\"test.result\" | limit 1");
        assert!(second[1..].iter().all(|q| q.starts_with("_time:262801s ")), "{second:?}");
    }

    #[test_id(trdc047)]
    #[test]
    fn reused_passes_do_not_postpone_the_hourly_check() {
        let fake = scripted(COUNTS, SLOWEST);
        let url = fake.url();
        for now in [NOW, NOW + 1800, NOW + 3599] {
            tests_row_at(Some(&url), now);
        }
        assert_eq!(full_queries(&fake.queries()), (1, 1));
        assert!(fake.queries().last().unwrap().starts_with("_time:3599s "), "since the full read, not the last pass");
        tests_row_at(Some(&url), NOW + 3600);
        assert_eq!(full_queries(&fake.queries()), (2, 2));
        let sent = fake.queries().len();
        tests_row_at(Some(&url), NOW + 3660);
        assert_eq!(fake.queries().split_off(sent), ["_time:60s _msg:\"test.result\" | limit 1"], "since the check");
        tests_row_at(Some(&url), NOW + 7200);
        assert_eq!(full_queries(&fake.queries()), (3, 3));
        assert!(fake.queries().last().unwrap().starts_with("_time:266400s "), "from the floor of the full read");
    }

    fn tests_keys_at(url: &str, now: i64) -> (String, String) {
        let root = testkit::TempDir::new("cockpit-collect-tsd-tests-at");
        let kv = tsd_keys_in(root.path(), None, Some(url), now);
        (get(&kv, "SP_TSD_TESTS").to_string(), kv.iter().find(|(k, _)| k == "SP_TSD_TESTS_AT").map_or_else(String::new, |(_, v)| v.clone()))
    }

    const FEWER: &str = "{\"tests\":\"10000\",\"red\":\"3\"}\n";
    /// The counts query of the held window extended an hour and a second.
    const WIDENED: &str = "_time:262801s _msg:\"test.result\" test_id:* | stats count_uniq";

    #[test_id(tzavtsk)]
    #[test]
    fn a_test_that_only_left_the_72_hour_window_does_not_move_the_headline() {
        let fake = scripted(COUNTS, SLOWEST);
        let url = fake.url();
        let first = tests_keys_at(&url, NOW);
        fake.reanswer("count_uniq", Script { status: 200, body: FEWER.into(), hang: false });
        fake.reanswer(WIDENED, Script { status: 200, body: COUNTS.into(), hang: false });
        let sent = fake.queries().len();
        assert_eq!(tests_keys_at(&url, NOW + 3601), first);
        assert_eq!(first.1, NOW.to_string(), "stamped when the 72 h read was made");
        let queries = fake.queries().split_off(sent);
        assert!(queries.last().unwrap().starts_with("_time:262801s "), "{queries:?}");
        assert!(!queries.iter().any(|q| q.starts_with("_time:259200s ")), "{queries:?}");
    }

    #[test_id(tkfsb05)]
    #[test]
    fn a_late_record_found_by_the_hourly_check_moves_the_headline_through_a_72_hour_read() {
        let fake = scripted(COUNTS, SLOWEST);
        let url = fake.url();
        tests_keys_at(&url, NOW);
        fake.reanswer("count_uniq", Script { status: 200, body: FEWER.into(), hang: false });
        let sent = fake.queries().len();
        let (line, at) = tests_keys_at(&url, NOW + 3601);
        assert_eq!(line, "10,000 tests  3 red  slowest a.sh::x 4.2s");
        assert_eq!(at, (NOW + 3601).to_string());
        let queries = fake.queries().split_off(sent);
        let windows: Vec<&str> = queries.iter().filter(|q| q.contains("count_uniq")).map(|q| q.split_once(' ').unwrap().0).collect();
        assert_eq!(windows, ["_time:262801s", "_time:259200s"], "{queries:?}");
    }

    #[test_id(tzvjxzi)]
    #[test]
    fn a_refused_hourly_check_is_a_question_mark_and_drops_the_held_summary() {
        let fake = scripted(COUNTS, SLOWEST);
        let url = fake.url();
        tests_keys_at(&url, NOW);
        fake.reanswer(WIDENED, Script { status: 500, body: "down".into(), hang: false });
        assert_eq!(tests_keys_at(&url, NOW + 3601), ("?".to_string(), "?".to_string()));
        let sent = fake.queries().len();
        assert_ne!(tests_row_at(Some(&url), NOW + 3660), "?");
        let third = fake.queries().split_off(sent);
        assert_eq!((full_queries(&third), third.len()), ((1, 1), 2), "{third:?}");
    }

    #[test_id(twv1x1o)]
    #[test]
    fn a_refused_existence_read_is_a_question_mark_and_drops_the_held_summary() {
        let fake = scripted(COUNTS, SLOWEST);
        fake.answer("| limit 1", Script { status: 500, body: "down".into(), hang: false });
        let url = fake.url();
        assert_ne!(tests_row_at(Some(&url), NOW), "?");
        assert_eq!(tests_row_at(Some(&url), NOW + 60), "?");
        let sent = fake.queries().len();
        assert_ne!(tests_row_at(Some(&url), NOW + 120), "?");
        let third = fake.queries().split_off(sent);
        assert_eq!((full_queries(&third), third.len()), ((1, 1), 2), "{third:?}");
    }

    #[test_id(t4ayxr7)]
    #[test]
    fn a_refused_full_read_is_a_question_mark_and_drops_the_held_summary() {
        let fake = scripted(COUNTS, SLOWEST);
        fake.answer("| limit 1", Script { status: 200, body: "{\"_msg\":\"test.result\"}\n".into(), hang: false });
        let url = fake.url();
        assert_ne!(tests_row_at(Some(&url), NOW), "?");
        fake.reanswer("count_uniq", Script { status: 500, body: "down".into(), hang: false });
        assert_eq!(tests_row_at(Some(&url), NOW + 60), "?");
        fake.reanswer("count_uniq", Script { status: 200, body: COUNTS.into(), hang: false });
        let sent = fake.queries().len();
        assert_ne!(tests_row_at(Some(&url), NOW + 120), "?");
        let third = fake.queries().split_off(sent);
        assert_eq!((full_queries(&third), third.len()), ((1, 1), 2), "{third:?}");
    }

    #[test_id(t22qdz0)]
    #[test]
    fn the_tests_headline_is_built_from_the_test_result_events_of_the_last_72_hours() {
        let fake = scripted("{\"tests\":\"10914\",\"red\":\"4\"}\n", "{\"test_id\":\"a.sh::x\",\"ms\":\"4250\"}\n");
        assert_eq!(tests_row(Some(&fake.url())), "10,914 tests  4 red  slowest a.sh::x 4.2s");
        let queries = fake.queries();
        assert!(!queries.is_empty() && queries.iter().all(|q| q.starts_with("_time:259200s _msg:\"test.result\" ")), "{queries:?}");
    }

    #[test_id(tuom063)]
    #[test]
    fn the_tests_headline_is_a_question_mark_when_the_events_cannot_be_read() {
        assert_eq!(tests_row(None), "?", "no address");
        let down = FakeLogs::start();
        down.answer(spira_otel::testresult::EVENT, Script { status: 500, body: "down".into(), hang: false });
        assert_eq!(tests_row(Some(&down.url())), "?", "a refused read");
        let none = scripted("{\"tests\":\"0\",\"red\":\"0\"}\n", "");
        assert_eq!(tests_row(Some(&none.url())), "?", "no events is not a green zero");
    }

    #[test_id(tcbhzrw)]
    #[test]
    fn a_failed_query_is_a_question_mark_never_zero() {
        let kv = tsd_keys_with(|_| None, None, 0);
        assert_eq!(get(&kv, "SP_TSD_WHERE"), "?");
        assert_eq!(get(&kv, "SP_TSD_REWORK"), "?");
    }

    #[test_id(t7vdn3h)]
    #[test]
    fn unparseable_or_foreign_output_is_a_question_mark() {
        let kv = tsd_keys_with(|q| Some(if q == "where" { json!("Conversion Error: nope") } else { json!([{"x":1}]) }), None, 0);
        assert_eq!(get(&kv, "SP_TSD_WHERE"), "?");
        assert_eq!(get(&kv, "SP_TSD_REWORK"), "?");
    }

    #[test_id(t3ttwpy)]
    #[test]
    fn an_empty_pipeline_says_so() {
        let kv = tsd_keys_with(|_| Some(json!([])), None, 0);
        assert_eq!(get(&kv, "SP_TSD_WHERE"), "nothing in flight");
        assert_eq!(get(&kv, "SP_TSD_REWORK"), "?");
    }

    fn push_stage(store: &spira_otel::fixture::FakeStore, ts: &str) {
        push_move(store, tsd::parse_ts(ts).unwrap() as i64, "sp-a", 1, "WORKING");
    }

    #[test_id(tekb7ql)]
    #[test]
    fn the_stage_rows_are_fetched_once_a_pass() {
        let root = testkit::TempDir::new("cockpit-collect-tsd-stage");
        let store = spira_otel::fixture::FakeStore::start();
        let now = 1_700_000_000_i64;
        push_stage(&store, &tsd::iso_utc(now as u64 - 600));
        let before = store.export_requests();
        tsd_keys_in(root.path(), Some(store.addr()), None, now);
        assert_eq!(store.export_requests() - before, 1, "one bead-stage request answers both headlines");
    }

    #[test_id(tfnxf1h)]
    #[test]
    fn the_headlines_are_read_in_process_from_the_metrics_and_log_stores() {
        let root = testkit::TempDir::new("cockpit-collect-tsd-keys");
        let store = spira_otel::fixture::FakeStore::start();
        let now = 1_700_000_000_i64;
        let ts = tsd::iso_utc(now as u64 - 600);
        let pusher = tsd::store::Pusher::new(Some(store.addr().to_string()));
        let fields = |pairs: &[(&str, Value)]| pairs.iter().map(|(k, v)| (k.to_string(), v.clone())).collect::<Vec<_>>();
        pusher
            .push("bead-stage", &ts, &fields(&[("machine", "bead".into()), ("applied", true.into()), ("key", "sp-a".into()), ("seq", 1.into()), ("to_state", "WORKING".into())]))
            .unwrap();
        pusher
            .push("bead-stage", &ts, &fields(&[("machine", "bead".into()), ("applied", true.into()), ("key", "sp-b".into()), ("seq", 1.into()), ("to_state", "LANDED".into())]))
            .unwrap();
        pusher
            .push("bead-stage", &ts, &fields(&[("machine", "bead".into()), ("applied", true.into()), ("key", "sp-a".into()), ("seq", 2.into()), ("to_state", "REWORK".into()), ("reason", "gate".into())]))
            .unwrap();
        let logs = scripted("{\"tests\":\"1\",\"red\":\"0\"}\n", "{\"test_id\":\"a.sh::x\",\"ms\":\"1500\"}\n");
        let kv = tsd_keys_in(root.path(), Some(store.addr()), Some(&logs.url()), now);
        assert_eq!(shown(get(&kv, "SP_TSD_WHERE"), now), "REWORK 1 (10m)");
        assert!(get(&kv, "SP_TSD_REWORK").contains("landed"), "{}", get(&kv, "SP_TSD_REWORK"));
        assert!(get(&kv, "SP_TSD_TESTS").starts_with("1 tests"), "{}", get(&kv, "SP_TSD_TESTS"));
        let unread = tsd_keys_in(root.path(), None, Some(&logs.url()), now);
        assert_eq!(get(&unread, "SP_TSD_WHERE"), "?", "a moved family with no store is unread, not empty");
    }

    fn push_move(store: &spira_otel::fixture::FakeStore, at: i64, key: &str, seq: i64, to: &str) {
        let pusher = tsd::store::Pusher::new(Some(store.addr().to_string()));
        let mut fields: Vec<(String, Value)> = vec![("machine".into(), "bead".into()), ("applied".into(), true.into()), ("key".into(), key.into()), ("seq".into(), seq.into()), ("to_state".into(), to.into())];
        if to == "REWORK" {
            fields.push(("reason".into(), "gate".into()));
        }
        pusher.push("bead-stage", &tsd::iso_utc(at as u64), &fields).unwrap();
    }

    fn flow(endpoint: Option<&str>, now: i64) -> (String, String) {
        let root = testkit::TempDir::new("cockpit-collect-tsd-flow");
        let kv = tsd_keys_in(root.path(), endpoint, None, now);
        (shown(get(&kv, "SP_TSD_WHERE"), now), get(&kv, "SP_TSD_REWORK").to_string())
    }

    /// A new thread holds no cached rows, so its refresh is a full read.
    fn full_read(addr: &str, now: i64) -> (String, String) {
        let addr = addr.to_string();
        std::thread::spawn(move || flow(Some(&addr), now)).join().unwrap()
    }

    const NOW: i64 = 1_700_000_000;
    const HOUR: i64 = 3600;
    const WINDOW: i64 = 720 * HOUR;

    #[test_id(tov728p)]
    #[test]
    fn a_second_refresh_reads_only_the_trailing_slice() {
        let store = spira_otel::fixture::FakeStore::start();
        push_move(&store, NOW - 120 * HOUR, "sp-a", 1, "WORKING");
        flow(Some(store.addr()), NOW);
        let idle = flow(Some(store.addr()), NOW + 60);
        flow(Some(store.addr()), NOW + 120);
        let behind = NOW - 120 * HOUR - 600;
        assert_eq!(store.export_starts(), vec![NOW - WINDOW, behind, behind], "an empty slice keeps the cache");
        assert_eq!(idle, full_read(store.addr(), NOW + 60));
        assert_eq!(idle.0, "WORKING 1 (120h)");
    }

    #[test_id(tqpl2j0)]
    #[test]
    fn the_headlines_after_a_slice_equal_a_full_read() {
        let store = spira_otel::fixture::FakeStore::start();
        push_move(&store, NOW - 240 * HOUR, "sp-a", 1, "WORKING");
        push_move(&store, NOW - 240 * HOUR, "sp-b", 1, "LANDED");
        flow(Some(store.addr()), NOW);
        push_move(&store, NOW + 30, "sp-a", 2, "REWORK");
        push_move(&store, NOW - 1200, "sp-c", 1, "SUBMITTED");
        let cached = flow(Some(store.addr()), NOW + 60);
        assert_eq!(cached, full_read(store.addr(), NOW + 60));
        assert_eq!(cached, ("SUBMITTED 1 (21m) \u{b7} REWORK 1 (0m)".to_string(), "1 reopened / 1 landed  gate 1".to_string()));
    }

    #[test_id(tphtbcj)]
    #[test]
    fn a_row_that_ages_out_moves_the_headlines_only_when_a_new_row_recomputes_them() {
        let store = spira_otel::fixture::FakeStore::start();
        push_move(&store, NOW - 719 * HOUR, "sp-a", 1, "REWORK");
        push_move(&store, NOW - HOUR, "sp-b", 1, "LANDED");
        let root = testkit::TempDir::new("cockpit-collect-tsd-aged");
        let pass = |now: i64| tsd_keys_in(root.path(), Some(store.addr()), None, now);
        let first = pass(NOW);
        assert_eq!(get(&first, "SP_TSD_REWORK"), "1 reopened / 1 landed  gate 1");
        let later = pass(NOW + 2 * HOUR);
        assert_eq!(get(&later, "SP_TSD_REWORK"), get(&first, "SP_TSD_REWORK"));
        assert_eq!(later, first);
        assert_eq!(get(&first, "SP_TSD_FLOW_AT"), NOW.to_string());
        for stamp in ["SP_TSD_FLOW_AT", "SP_TSD_TESTS_AT"] {
            assert!(crate::probes::COMPUTED_AT_KEYS.contains(&stamp), "else {stamp} alone republishes the tier");
        }

        push_move(&store, NOW + 2 * HOUR + 30, "sp-c", 1, "LANDED");
        let moved = pass(NOW + 2 * HOUR + 60);
        assert_eq!(get(&moved, "SP_TSD_REWORK"), "0 reopened / 2 landed");
        assert_eq!(get(&moved, "SP_TSD_FLOW_AT"), (NOW + 2 * HOUR + 60).to_string());
        let rows = (get(&moved, "SP_TSD_WHERE").to_string(), get(&moved, "SP_TSD_REWORK").to_string());
        assert_eq!((shown(&rows.0, NOW + 2 * HOUR + 60), rows.1), full_read(store.addr(), NOW + 2 * HOUR + 60));
    }

    fn stage_value(at: i64, key: &str, seq: i64, to: &str) -> Value {
        json!({"ts": tsd::iso_utc(at as u64), "machine": "bead", "applied": true, "key": key, "seq": seq, "to_state": to, "reason": "gate"})
    }

    /// What a store holding `stored` answers a read from any `from` on.
    fn from_on(stored: &[Value]) -> impl Fn(u64) -> Result<Vec<Value>, Failure> + '_ {
        |from| Ok(stored.iter().filter(|r| ts_of(r).unwrap() >= from).cloned().collect())
    }

    fn headlines(cache: &mut StageRows, now: i64, fetch: impl Fn(u64) -> Result<Vec<Value>, Failure>) -> (String, String) {
        let kv = flow_keys(cache.refresh(now as u64, None, fetch), now as u64, None);
        (shown(get(&kv, "SP_TSD_WHERE"), now), get(&kv, "SP_TSD_REWORK").to_string())
    }

    #[test_id(tf7f8op)]
    #[test]
    fn two_passes_a_minute_apart_over_the_same_live_beads_give_identical_bytes() {
        let stored = [stage_value(NOW - 300, "sp-a", 1, "WORKING"), stage_value(NOW - 7300, "sp-b", 1, "READY"), stage_value(NOW - 400, "sp-c", 1, "READY")];
        let mut cache = StageRows::default();
        let first = flow_keys(cache.refresh(NOW as u64, None, from_on(&stored)), NOW as u64, None);
        let later = flow_keys(cache.refresh(NOW as u64 + 61, None, |_| Ok(vec![])), NOW as u64 + 61, None);
        assert!(get(&first, "SP_TSD_WHERE").contains("WORKING 1"), "{first:?}");
        assert_eq!(first, later);
    }

    #[test_id(t8r0ipu)]
    #[test]
    fn a_pass_that_brings_nothing_new_converts_no_row_and_recomputes_nothing() {
        let mut unused = stage_value(NOW - 300, "b-1", 1, "OPEN");
        unused["machine"] = json!("batch");
        let stored = [stage_value(NOW - 120 * HOUR, "sp-a", 1, "WORKING"), stage_value(NOW - 600, "sp-b", 1, "LANDED"), unused];
        let mut cache = StageRows::default();
        assert_eq!(headlines(&mut cache, NOW, from_on(&stored)).0, "WORKING 1 (120h)");
        let first = (cache.converted, cache.recomputes);
        assert_eq!(first, (3, 1));

        assert_eq!(headlines(&mut cache, NOW + HOUR, |_| Ok(vec![])).0, "WORKING 1 (121h)");
        assert_eq!((cache.converted, cache.recomputes), first, "an empty slice");

        let mut cache = StageRows::default();
        headlines(&mut cache, NOW, from_on(&stored));
        headlines(&mut cache, NOW + 60, |_| Ok(vec![]));
        let repeated = headlines(&mut cache, NOW + 120, from_on(&stored[1..]));
        assert_eq!((cache.converted, cache.recomputes), first, "a slice of held rows");
        assert_eq!(repeated, ("WORKING 1 (120h)".to_string(), "0 reopened / 1 landed".to_string()));
        assert_eq!(headlines(&mut cache, NOW + HOUR, from_on(&stored[1..])).0, "WORKING 1 (121h)");
        assert_eq!((cache.converted, cache.recomputes), first, "dwell advances without either");
    }

    #[test_id(thvgm9b)]
    #[test]
    fn a_new_row_recomputes_once_and_an_aged_out_row_alone_recomputes_nothing() {
        let mut stored = vec![stage_value(NOW - 719 * HOUR, "sp-a", 1, "REWORK"), stage_value(NOW - 600, "sp-b", 1, "WORKING")];
        let mut cache = StageRows::default();
        headlines(&mut cache, NOW, from_on(&stored));
        assert_eq!(cache.recomputes, 1);

        stored.push(stage_value(NOW - 1200, "sp-c", 1, "LANDED"));
        let grown = headlines(&mut cache, NOW + 60, from_on(&stored));
        assert_eq!((cache.converted, cache.recomputes), (3, 2));
        assert_eq!(grown, headlines(&mut StageRows::default(), NOW + 60, from_on(&stored)));

        let aged = headlines(&mut cache, NOW + 2 * HOUR, from_on(&stored));
        assert_eq!((cache.converted, cache.recomputes, cache.rows.len()), (3, 2, 2));
        assert_eq!(aged.1, grown.1);

        // sp-c arrived late and is older than sp-b: it must still be the first of the two to age out.
        let late = NOW - 1200 + WINDOW + 1;
        headlines(&mut cache, late, from_on(&stored));
        assert_eq!(cache.rows.iter().map(|r| r.ts).collect::<Vec<_>>(), [(NOW - 600) as u64]);

        stored.push(stage_value(late, "sp-d", 1, "READY"));
        let recomputed = headlines(&mut cache, late + 1, from_on(&stored));
        assert_eq!(cache.recomputes, 3);
        assert_eq!(recomputed, headlines(&mut StageRows::default(), late + 1, from_on(&stored)));
        assert_eq!(recomputed.1, "0 reopened / 0 landed");
    }

    #[test_id(tn37w6q)]
    #[test]
    fn a_window_of_unused_rows_is_read_once_and_renders_as_empty_not_unread() {
        let mut unused = stage_value(NOW - 600, "b-1", 1, "OPEN");
        unused["machine"] = json!("batch");
        let stored = [unused];
        let mut cache = StageRows::default();
        let empty = ("nothing in flight".to_string(), "0 reopened / 0 landed".to_string());
        assert_eq!(headlines(&mut cache, NOW, from_on(&stored)), empty);
        let from = std::cell::Cell::new(0);
        let idle = headlines(&mut cache, NOW + 60, |f| {
            from.set(f);
            from_on(&stored)(f)
        });
        assert_eq!(idle, empty);
        assert_eq!(from.get(), (NOW - 1200) as u64, "only what is past the newest row, less the exporter's lag");
        assert_eq!((cache.converted, cache.recomputes), (1, 1));
    }

    #[test_id(tqfcvyp)]
    #[test]
    fn a_distinct_row_with_the_same_move_is_counted_as_a_full_read_counts_it() {
        let mut stored = vec![stage_value(NOW - 600, "sp-a", 1, "REWORK")];
        let mut cache = StageRows::default();
        headlines(&mut cache, NOW, from_on(&stored));
        let mut twin = stored[0].clone();
        twin["host"] = json!("h2");
        stored.push(twin);
        let sliced = headlines(&mut cache, NOW + 60, from_on(&stored));
        assert_eq!(sliced, headlines(&mut StageRows::default(), NOW + 60, from_on(&stored)));
        assert_eq!(sliced.1, "2 reopened / 0 landed  gate 2");
    }

    #[test_id(tadkr6j)]
    #[test]
    fn a_gap_longer_than_the_window_reads_it_whole_and_holds_each_row_once() {
        let stored = [stage_value(NOW + WINDOW, "sp-a", 1, "REWORK")];
        let mut cache = StageRows::default();
        headlines(&mut cache, NOW + WINDOW, from_on(&stored));
        let after = headlines(&mut cache, NOW + 2 * WINDOW - 60, from_on(&stored));
        assert_eq!(after.1, "1 reopened / 0 landed  gate 1");
    }

    #[test_id(t00fdbi)]
    #[test]
    fn a_window_whose_cached_rows_all_aged_out_is_a_question_mark() {
        let store = spira_otel::fixture::FakeStore::start();
        push_move(&store, NOW - 719 * HOUR, "sp-a", 1, "WORKING");
        assert_eq!(flow(Some(store.addr()), NOW).0, "WORKING 1 (719h)");
        assert_eq!(flow(Some(store.addr()), NOW + 2 * HOUR), ("?".to_string(), "?".to_string()));
    }

    #[test_id(t3vns3u)]
    #[test]
    fn a_failed_read_is_a_question_mark_and_the_next_one_reads_the_whole_window() {
        let unread = ("?".to_string(), "?".to_string());
        let store = spira_otel::fixture::FakeStore::start();
        let addr = store.addr().to_string();
        push_move(&store, NOW - 120 * HOUR, "sp-a", 1, "WORKING");
        assert_ne!(flow(Some(&addr), NOW), unread);
        drop(store);
        assert_eq!(flow(Some(&addr), NOW + 60), unread, "cached rows do not stand in for a store that cannot be read");
        assert_eq!(flow(None, NOW + 60), unread);
        let store = spira_otel::fixture::FakeStore::start_on(&addr);
        push_move(&store, NOW - 120 * HOUR, "sp-a", 1, "WORKING");
        assert_ne!(flow(Some(&addr), NOW + 120), unread);
        assert_eq!(store.export_starts(), vec![NOW + 120 - WINDOW]);
    }

    #[test_id(tecenl0)]
    #[test]
    fn a_refresh_with_no_new_stage_row_pushed_asks_the_metrics_store_nothing() {
        let root = testkit::TempDir::new("cockpit-collect-tsd-unpushed");
        let store = spira_otel::fixture::FakeStore::start();
        let checkpoint = tsd::query::stage_checkpoint(root.path());
        std::fs::create_dir_all(checkpoint.parent().unwrap()).unwrap();
        std::fs::write(&checkpoint, r#"{"last_seq":1}"#).unwrap();
        push_move(&store, NOW - 120 * HOUR, "sp-a", 1, "WORKING");
        let pass = |now: i64| tsd_keys_in(root.path(), Some(store.addr()), None, now);
        let first = pass(NOW);
        let asked = store.export_requests();
        for later in [60, 2 * HOUR] {
            assert_eq!(pass(NOW + later), first);
        }
        assert_eq!(store.export_requests(), asked, "nothing was pushed, so nothing is asked");

        push_move(&store, NOW + 2 * HOUR, "sp-b", 1, "SUBMITTED");
        std::fs::write(&checkpoint, r#"{"last_seq":22}"#).unwrap();
        let moved = pass(NOW + 2 * HOUR + 60);
        assert!(get(&moved, "SP_TSD_WHERE").contains("SUBMITTED 1"), "{moved:?}");
        assert_eq!(store.export_starts().last(), Some(&(NOW - 120 * HOUR - 600)), "from the newest row held");
    }
}
