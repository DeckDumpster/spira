//! `tsd_keys` — the ops pane's flow headlines, read in-process through `tsd::query` (`where`, `rework`), and
//! the tests headline from the `test.result` events.
//! A query that fails, prints nothing parseable or names no known fields is `?`, never `0`.

use super::{push, Kv};
use crate::io;
use serde_json::Value;
use spira_otel::query::QueryError;
use spira_otel::testresult::Summary;
use spira_otel::vlogs::Logs;
use std::cell::RefCell;
use std::collections::HashMap;
use tsd::query::{ts_of, Failure, Source, STAGE};

pub fn tsd_keys() -> Kv {
    let logs = spira_config::process::cfg("SPIRA_VICTORIALOGS_URL").ok();
    match io::try_run_dir() {
        Ok(root) => tsd_keys_in(&root, spira_config::process::cfg("SPIRA_METRICS_ENDPOINT").ok().as_deref(), logs.as_deref(), io::now()),
        Err(_) => tsd_keys_with(|_| None, test_summary(logs.as_deref())),
    }
}

/// The flow headlines from the run directory's family files and the metrics store at `endpoint`,
/// read in-process the way `tsd-read` reads them; the tests headline from the log store at `logs`.
fn tsd_keys_in(root: &std::path::Path, endpoint: Option<&str>, logs: Option<&str>, now: i64) -> Kv {
    let reader = tsd::store::Reader::new(endpoint).ok();
    let src = Source { reader: reader.as_ref(), root };
    let now = now.max(0) as u64;
    let tests = test_summary(logs);
    STAGE_CACHE.with_borrow_mut(|caches| {
        let cache = caches.entry(endpoint.unwrap_or_default().to_string()).or_default();
        let stage = cache.refresh(now, |from| fetch_stage(&src, now, from));
        tsd_keys_with(
            |q| match q {
                "where" => stage.map(|r| tsd::query::wip_of(r, now).to_string()),
                _ => stage.map(|r| tsd::query::rework_of(r).to_string()),
            },
            tests,
        )
    })
}

thread_local! {
    static STAGE_CACHE: RefCell<HashMap<String, StageRows>> = RefCell::default();
}

/// How far behind the last refresh a slice reaches. Rows carry their event time, so this must
/// exceed the lag at which the exporter's check fails (`tsd_lifecycle_export::LAG_LIMIT_SECS`,
/// 600). That does not bound lateness: a row arriving further back than this is not read until
/// the next full read.
const LOOKBACK_SECS: u64 = 3600;

/// The `bead-stage` rows of the query window, kept between refreshes. Holding none means the
/// next refresh reads the whole window.
#[derive(Default)]
struct StageRows {
    rows: Vec<Value>,
    last_now: u64,
}

impl StageRows {
    /// The window's rows at `now`, oldest first; `fetch(from)` reads the store from `from` on.
    /// A failed read or an empty window is `None` and drops what was held.
    fn refresh(&mut self, now: u64, fetch: impl Fn(u64) -> Result<Vec<Value>, Failure>) -> Option<&[Value]> {
        let floor = tsd::query::since(now, QUERY_HOURS);
        let from = if self.rows.is_empty() { floor } else { floor.max(self.last_now.saturating_sub(LOOKBACK_SECS)) };
        let mut rows = std::mem::take(&mut self.rows);
        let fresh = fetch(from).ok()?;
        rows.retain(|r| ts_of(r).is_some_and(|t| t >= floor && t < from));
        rows.extend(fresh);
        self.rows = rows;
        self.last_now = now;
        (!self.rows.is_empty()).then_some(self.rows.as_slice())
    }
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

fn test_summary(logs: Option<&str>) -> Option<Summary> {
    Logs::new(logs?).ok()?.test_summary(TESTS_WINDOW_HOURS * 3600).ok()
}

fn tsd_keys_with(run: impl Fn(&str) -> Option<String>, tests: Option<Summary>) -> Kv {
    let mut out = Kv::new();
    push(&mut out, "SP_TSD_WHERE", rows(run("where")).and_then(|r| where_line(&r)).unwrap_or_else(unread));
    push(&mut out, "SP_TSD_REWORK", rows(run("rework")).and_then(|r| rework_line(&r)).unwrap_or_else(unread));
    push(&mut out, "SP_TSD_TESTS", tests.and_then(|s| tests_line(&s)).unwrap_or_else(unread));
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

fn rows(raw: Option<String>) -> Option<Vec<Value>> {
    match serde_json::from_str::<Value>(raw?.trim()).ok()? {
        Value::Array(a) => Some(a),
        _ => None,
    }
}

fn mins(secs: i64) -> String {
    if secs >= 3600 { format!("{}h", secs / 3600) } else { format!("{}m", secs / 60) }
}

fn where_line(rows: &[Value]) -> Option<String> {
    let mut parts = Vec::new();
    for r in rows {
        let state = r.get("state")?.as_str()?;
        let wip = r.get("wip")?.as_i64()?;
        let dwell = r.get("dwell_p50_s")?.as_i64()?;
        parts.push(format!("{state} {wip} ({})", mins(dwell)));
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
    use spira_otel::vlogs::fake::{FakeLogs, Script};

    fn get<'a>(kv: &'a Kv, k: &str) -> &'a str {
        &kv.iter().find(|(key, _)| key == k).unwrap().1
    }

    #[test_id(tr0wdw8)]
    #[test]
    fn known_rows_render_the_headlines() {
        let kv = tsd_keys_with(|q| {
            Some(match q {
                "where" => r#"[{"state":"WORKING","wip":3,"dwell_p50_s":720,"dwell_max_s":900},{"state":"REWORK","wip":1,"dwell_p50_s":7300,"dwell_max_s":7300}]"#,
                _ => r#"[{"reason":"*","reopens":3,"landed":9},{"reason":"gate-red","reopens":2,"landed":9},{"reason":"ejected","reopens":1,"landed":9}]"#,
            }
            .to_string())
        }, None);
        assert_eq!(get(&kv, "SP_TSD_WHERE"), "WORKING 3 (12m) \u{b7} REWORK 1 (2h)");
        assert_eq!(get(&kv, "SP_TSD_REWORK"), "3 reopened / 9 landed  gate-red 2, ejected 1");
    }

    fn scripted(counts: &str, slowest: &str) -> FakeLogs {
        let fake = FakeLogs::start();
        fake.answer("count_uniq", Script { status: 200, body: counts.into(), hang: false });
        fake.answer("max(duration_ms)", Script { status: 200, body: slowest.into(), hang: false });
        fake
    }

    fn tests_row(url: Option<&str>) -> String {
        let root = testkit::TempDir::new("cockpit-collect-tsd-tests");
        get(&tsd_keys_in(root.path(), None, url, 1_700_000_000), "SP_TSD_TESTS").to_string()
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
        let kv = tsd_keys_with(|_| None, None);
        assert_eq!(get(&kv, "SP_TSD_WHERE"), "?");
        assert_eq!(get(&kv, "SP_TSD_REWORK"), "?");
    }

    #[test_id(t7vdn3h)]
    #[test]
    fn unparseable_or_foreign_output_is_a_question_mark() {
        let kv = tsd_keys_with(|q| Some(if q == "where" { "Conversion Error: nope".into() } else { r#"[{"x":1}]"#.into() }), None);
        assert_eq!(get(&kv, "SP_TSD_WHERE"), "?");
        assert_eq!(get(&kv, "SP_TSD_REWORK"), "?");
    }

    #[test_id(t3ttwpy)]
    #[test]
    fn an_empty_pipeline_says_so() {
        let kv = tsd_keys_with(|_| Some("[]".to_string()), None);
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
        assert_eq!(get(&kv, "SP_TSD_WHERE"), "REWORK 1 (10m)");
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
        (get(&kv, "SP_TSD_WHERE").to_string(), get(&kv, "SP_TSD_REWORK").to_string())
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
        assert_eq!(store.export_starts(), vec![NOW - WINDOW, NOW - 3600, NOW + 60 - 3600], "an empty slice keeps the cache");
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
    fn a_cached_row_leaves_the_window_when_it_ages_out() {
        let store = spira_otel::fixture::FakeStore::start();
        push_move(&store, NOW - 719 * HOUR, "sp-a", 1, "REWORK");
        push_move(&store, NOW - HOUR, "sp-b", 1, "LANDED");
        assert_eq!(flow(Some(store.addr()), NOW).1, "1 reopened / 1 landed  gate 1");
        let later = flow(Some(store.addr()), NOW + 2 * HOUR);
        assert_eq!(later.1, "0 reopened / 1 landed");
        assert_eq!(later, full_read(store.addr(), NOW + 2 * HOUR));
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
}
