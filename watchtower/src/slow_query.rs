//! `--slow-query-check` — one incident per pass for every slow shape found in the slow-query log that
//! `spira-lc` appends to (`<epoch>\t<verb>\t<caller>\t<millis>\t<shape>`, then any `key=value` fields; the older four-field line has no caller). A `REQUEST` whose
//! `waited_ms=` is most of its time is grouped as `REQUEST-STALLED`: no query accounts for it; a
//! `REQUEST-CUT` like that stays a cut and is named a stall. Only lines past the saved
//! offset are read, so new slow lines are reported on the pass that sees them; the incident
//! reference is fixed, so one slow store is one incident however many statements it slows.
//! A line carrying one of [`UNALARMED_MARKS`] is not read. A caller whose retry budget
//! ran out says so over OTLP ([`BUDGET_SPENT_SERIES`]), and is part of the same incident.

use crate::incident::{self, Finding};
use crate::log::log;
use spira_store::lc_call::{BUDGET_SPENT_SERIES, UNALARMED_MARKS};
use std::collections::BTreeMap;
use std::path::Path;

#[derive(Debug, PartialEq, Eq)]
pub struct Shape {
    pub shape: String,
    pub verbs: Vec<String>,
    pub callers: Vec<String>,
    pub millis: Vec<u64>,
    pub slowest: (String, String),
    /// How many of these calls spent most of their time waiting for their work to begin.
    pub stalled: usize,
}

impl Shape {
    pub fn count(&self) -> usize {
        self.millis.len()
    }
    pub fn max(&self) -> u64 {
        self.millis.iter().copied().max().unwrap_or(0)
    }
    pub fn p50(&self) -> u64 {
        let mut m = self.millis.clone();
        m.sort_unstable();
        m.get(m.len() / 2).copied().unwrap_or(0)
    }
}

pub fn group(text: &str) -> Vec<Shape> {
    let mut by: BTreeMap<String, Shape> = BTreeMap::new();
    for l in text.lines() {
        let f: Vec<&str> = l.split('\t').collect();
        if f.iter().any(|x| UNALARMED_MARKS.contains(x)) {
            continue;
        }
        let (verb, caller, ms, shape) = match f[..] {
            [_, verb, caller, ms, shape, ..] if ms.parse::<u64>().is_ok() => {
                (verb, caller, ms, shape)
            }
            [_, verb, ms, ..] => (verb, "-", ms, l.splitn(4, '\t').nth(3).unwrap_or("")),
            _ => continue,
        };
        let Ok(ms) = ms.parse::<u64>() else { continue };
        let waited = f
            .iter()
            .find_map(|x| x.strip_prefix("waited_ms=")?.parse::<u64>().ok());
        let stalled = waited.is_some_and(|w| w.saturating_mul(2) > ms);
        let shape = if shape == "REQUEST" && stalled {
            STALLED
        } else {
            shape
        };
        let s = by.entry(shape.to_string()).or_insert_with(|| Shape {
            shape: shape.to_string(),
            verbs: vec![],
            callers: vec![],
            millis: vec![],
            slowest: (String::new(), String::new()),
            stalled: 0,
        });
        if !s.verbs.iter().any(|v| v == verb) {
            s.verbs.push(verb.to_string());
        }
        if !s.callers.iter().any(|c| c == caller) {
            s.callers.push(caller.to_string());
        }
        if s.millis.iter().all(|m| *m < ms) {
            s.slowest = (verb.to_string(), caller.to_string());
        }
        s.millis.push(ms);
        s.stalled += usize::from(stalled);
    }
    by.into_values().collect()
}

/// A request that spent most of its time waiting for its work to begin.
const STALLED: &str = "REQUEST-STALLED";

fn is_stall(shape: &str) -> bool {
    shape == STALLED
}

/// The verb a shape's `verbs:` line names: a brokered lane verb reads as `work`, which standing
/// procedures match on. `work:open-items` is a read of its own and keeps its name.
fn family(verb: &str) -> String {
    match verb.strip_prefix("work:") {
        Some(lane) if !lane.starts_with("open-items") => match lane.split_once('@') {
            Some((_, phase)) => format!("work@{phase}"),
            None => "work".to_string(),
        },
        _ => verb.to_string(),
    }
}

fn verb_lines(s: &Shape) -> String {
    let mut families: Vec<String> = Vec::new();
    for f in s.verbs.iter().map(|v| family(v)) {
        if !families.contains(&f) {
            families.push(f);
        }
    }
    let lanes: Vec<&str> = s
        .verbs
        .iter()
        .filter(|v| family(v) != **v)
        .map(String::as_str)
        .collect();
    let mut out = format!(
        "verbs: {}\ncallers: {}\n",
        families.join(", "),
        s.callers.join(", ")
    );
    if !lanes.is_empty() {
        out.push_str(&format!("lane verbs: {}\n", lanes.join(", ")));
    }
    out
}

fn is_host_bound(shape: &str) -> bool {
    let u = shape.trim().to_ascii_uppercase();
    u == "CONNECT" || u.starts_with("START TRANSACTION") || u.starts_with("BEGIN")
}

/// A request the server abandoned at its deadline: its time is the deadline, and no statement is on the line.
fn is_cut(shape: &str) -> bool {
    shape == "REQUEST-CUT"
}

/// The store's single writer kept past the threshold by one job: its verb is the holder, not a caller's query.
fn is_hold(shape: &str) -> bool {
    shape == "WRITER-HOLD"
}

fn is_wal(shape: &str) -> bool {
    shape == "WAL-RESET-ENDED" || shape == "WAL-OVER-LINE"
}

/// How long no new slow call must be logged before the store counts as recovered: one quiet
/// pass is the gap between two slow calls.
pub const QUIET_SECS: i64 = 3600;

/// Seconds since the first of the unbroken run of quiet passes `since` records.
fn quiet_for(since: &Path, now: i64) -> i64 {
    match std::fs::read_to_string(since)
        .ok()
        .and_then(|s| s.trim().parse::<i64>().ok())
    {
        Some(first) => now - first,
        None => {
            let _ = std::fs::write(since, now.to_string());
            0
        }
    }
}

/// A point younger than this is left for the next pass: the metrics store may not show it yet.
const SETTLE_SECS: i64 = 30;

struct Spent {
    verb: String,
    caller: String,
    attempts: String,
    millis: u64,
    last: String,
}

/// The budgets spent since the saved mark, and the mark to save once they are filed. `Err` is a
/// store that could not be read, which says nothing either way; no endpoint is no metrics stack.
fn spent_since(now: i64, mark: &Path, endpoint: &str) -> Result<(Vec<Spent>, i64), String> {
    let upto = (now - SETTLE_SECS) * 1000;
    if endpoint.trim().is_empty() {
        return Ok((Vec::new(), upto));
    }
    let after = std::fs::read_to_string(mark)
        .ok()
        .and_then(|s| s.trim().parse::<i64>().ok())
        .unwrap_or((now - QUIET_SECS) * 1000);
    let series = spira_otel::query::Store::new(Some(endpoint))
        .and_then(|s| s.export(BUDGET_SPENT_SERIES, (after / 1000).max(0) as u64))
        .map_err(|e| e.to_string())?;
    let mut spent = Vec::new();
    for s in series {
        let label = |k: &str| s.labels.get(k).cloned().unwrap_or_else(|| "-".into());
        for (_, millis) in s
            .samples
            .iter()
            .filter(|(at, _)| *at > after && *at <= upto)
        {
            spent.push(Spent {
                verb: label("verb"),
                caller: label("caller"),
                attempts: label("attempts"),
                millis: *millis as u64,
                last: label("last"),
            });
        }
    }
    Ok((spent, upto.max(after)))
}

fn spent_lines(spent: &[Spent]) -> String {
    let mut out = String::from(
        "Callers gave up: their retry budget ran out with no answer, whether or not the store was restarting.\n",
    );
    for s in spent {
        out.push_str(&format!(
            "verb: {}, caller: {}, attempts: {}, spent: {}ms, the last: {}\n",
            s.verb, s.caller, s.attempts, s.millis, s.last
        ));
    }
    out.push('\n');
    out
}

fn spent_title(first: &Spent, count: usize) -> String {
    format!(
        "RETRY BUDGET SPENT: {} by {} after {} attempt(s) over {}ms; {count} call(s) given up in window",
        first.verb, first.caller, first.attempts, first.millis
    )
}

pub fn run(
    now: i64,
    run_dir: &Path,
    log_path: &Path,
    db: &str,
    home_repo: &str,
    threshold_ms: u64,
    metrics: &str,
) {
    let mark = run_dir.join("slow-queries.spent-upto");
    let (spent, upto, unread) = match spent_since(now, &mark, metrics) {
        Ok((spent, upto)) => (spent, Some(upto), false),
        Err(e) => {
            log(&format!(
                "watchtower: slow-query-check — spent retry budgets unread: {e}"
            ));
            (Vec::new(), None, true)
        }
    };
    let bytes = std::fs::read(log_path);
    if bytes.is_err() && spent.is_empty() {
        log("watchtower: slow-query-check — no slow-query log");
        return;
    }
    let bytes = bytes.unwrap_or_default();
    let stamp = run_dir.join("slow-queries.offset");
    let mut off: usize = std::fs::read_to_string(&stamp)
        .ok()
        .and_then(|s| s.trim().parse().ok())
        .unwrap_or(0);
    if off > bytes.len() {
        off = 0;
    }
    let end = bytes[off..]
        .iter()
        .rposition(|b| *b == b'\n')
        .map(|i| off + i + 1)
        .unwrap_or(off);
    let text = String::from_utf8_lossy(&bytes[off..end]).into_owned();
    let shapes = group(&text);
    let quiet = run_dir.join("slow-queries.quiet-since");
    let save_mark = || {
        if let Some(upto) = upto {
            let _ = std::fs::write(&mark, upto.to_string());
        }
    };
    if shapes.is_empty() && spent.is_empty() {
        save_mark();
        if !unread && quiet_for(&quiet, now) >= QUIET_SECS {
            incident::clear_ended(run_dir, |r| r == "incident:slow-query");
        }
        return;
    }
    let _ = std::fs::remove_file(&quiet);
    let contended = shapes.iter().any(|s| is_host_bound(&s.shape));
    let cut = shapes.iter().find(|s| is_cut(&s.shape));
    let cuts = cut.map_or(0, Shape::count);
    let hold = shapes.iter().find(|s| is_hold(&s.shape));
    let holds = hold.map_or(0, Shape::count);
    let stall = shapes.iter().find(|s| is_stall(&s.shape));
    let stalls = stall.map_or(0, Shape::count);
    let slowest = shapes
        .iter()
        .filter(|s| !is_cut(&s.shape) && !is_hold(&s.shape) && !is_stall(&s.shape))
        .max_by_key(|s| s.max());
    let worst = shapes.iter().map(Shape::max).max().unwrap_or(0);
    let hits: usize = shapes.iter().map(Shape::count).sum();
    let only_cuts = shapes.iter().all(|s| is_cut(&s.shape));
    let only_stalled = stall.is_some() && slowest.is_none() && hold.is_none();
    let cuts_stalled = cut.map_or(0, |c| c.stalled);
    let mut body = String::from(if only_stalled {
        "Requests waited before their work began. No statement was logged as slow in this window.\n\n"
    } else if only_cuts {
        "Requests were abandoned at the server's request deadline. No statement was logged as slow in this window.\n\n"
    } else if hold.is_some() && slowest.is_none() {
        "The control store's single writer was held past the threshold. No statement was logged as slow in this window.\n\n"
    } else {
        "The lifecycle store is responding slowly. One incident covers every statement seen slow; the shapes are listed as evidence.\n\n"
    });
    let wal: Vec<&Shape> = shapes.iter().filter(|s| is_wal(&s.shape)).collect();
    if !wal.is_empty() {
        body.push_str(&format!(
            "Verdict: WAL pressure. The control store's WAL stood past its line, or a restart past it cut a read at its limit; the verbs open were: {}. Find what holds a read open across checkpoints, not a slow query.\n\n",
            wal.iter().flat_map(|s| s.verbs.iter().cloned()).collect::<Vec<_>>().join(", ")
        ));
    } else if contended {
        body.push_str("Verdict: host contention. A connection handshake or transaction start has no plan and no index, and it was slow in the same window, so the latency is the host (process churn, CPU or memory pressure), not any one query. Do not tune indexes; find what is loading the box.\n\n");
    } else if only_stalled || (only_cuts && cuts_stalled == cuts) {
        body.push_str("Verdict: pre-work stall.\n\n");
    } else if only_cuts {
        body.push_str("Verdict: abandoned at the deadline.\n\n");
    } else if hold.is_some() && slowest.is_none() {
        body.push_str("Verdict: writer held. Every other commit waited behind it; find why the job named below keeps the writer, not a query plan.\n\n");
    } else {
        let others: Vec<&str> = [cut, hold, stall]
            .into_iter()
            .flatten()
            .map(|s| s.shape.as_str())
            .collect();
        let scope = if others.is_empty() {
            String::new()
        } else {
            format!(" For the shapes other than {}:", others.join(" and "))
        };
        body.push_str(&format!("Verdict: query-attributable.{scope} No connect or transaction-start was slow in this window; find each verb's query and fix its plan or its index.\n\n"));
    }
    if let Some(s) = stall {
        body.push_str(&format!(
            "Stalled before the work began: {} (callers: {}). Most of each call's time passed before the server started its work, so there is no plan or index to fix: find what kept the server from running it (host CPU or IO pressure, no thread free).\n\n",
            s.verbs.join(", "),
            s.callers.join(", ")
        ));
    }
    if let Some(h) = hold {
        body.push_str(&format!(
            "Writer held past the threshold by: {} (callers: {}). A cut line's held_by= names the holder at that cut.\n\n",
            h.verbs.join(", "),
            h.callers.join(", ")
        ));
    }
    if let Some(c) = cut {
        let stalled = match cuts_stalled {
            0 => String::new(),
            n => format!(" {n} of them waited most of that time before their work began: a pre-work stall (host CPU or IO pressure, no thread free), not slow work."),
        };
        body.push_str(&format!(
            "Abandoned at the deadline: {} (callers: {}). The server stopped waiting at its request deadline and answered \"cannot tell: deadline\". The logged time is not how long the work takes, and the line names no query: find why that call does not answer inside the deadline.{stalled}\n\n",
            c.verbs.join(", "),
            c.callers.join(", ")
        ));
    }
    for s in &shapes {
        body.push_str(&format!(
            "shape: {}\n{}count: {}\np50: {}ms\nmax: {}ms\n\n",
            s.shape,
            verb_lines(s),
            s.count(),
            s.p50(),
            s.max()
        ));
    }
    let title = if !wal.is_empty() {
        format!(
            "WAL PRESSURE: {} open; {} shape(s) in window",
            wal.iter()
                .flat_map(|s| s.verbs.iter().cloned())
                .collect::<Vec<_>>()
                .join("/"),
            wal.len()
        )
    } else if let Some(s) = slowest {
        let mut slow = format!(
            "SLOW STORE: {} by {} {}ms over {threshold_ms}ms; {} call(s) over in window",
            s.slowest.0,
            s.slowest.1,
            s.max(),
            hits - cuts - holds - stalls
        );
        if stalls > 0 {
            slow.push_str(&format!("; {stalls} pre-work stall(s)"));
        }
        if holds > 0 {
            slow.push_str(&format!("; {holds} writer hold(s)"));
        }
        if cuts > 0 {
            slow.push_str(&format!("; {cuts} call(s) cut at the deadline"));
        }
        slow
    } else if let Some(h) = hold {
        let held = format!(
            "WRITER HELD: {} by {} {}ms over {threshold_ms}ms; {holds} hold(s) in window",
            h.slowest.0,
            h.slowest.1,
            h.max()
        );
        if cuts == 0 {
            held
        } else {
            format!("{held}; {cuts} call(s) cut at the deadline")
        }
    } else if let Some(s) = stall {
        let stalled = format!(
            "PRE-WORK STALL: {} by {} {}ms over {threshold_ms}ms; {stalls} call(s) in window",
            s.slowest.0,
            s.slowest.1,
            s.max()
        );
        if cuts == 0 {
            stalled
        } else {
            format!("{stalled}; {cuts} call(s) cut at the deadline")
        }
    } else {
        let verbs = cut.map(|c| c.verbs.join("/")).unwrap_or_default();
        format!(
            "DEADLINE CUT: {verbs} abandoned at the request deadline; {cuts} call(s) cut in window"
        )
    };
    let (title, body) = match spent.first() {
        None => (title, body),
        Some(first) if shapes.is_empty() => (spent_title(first, spent.len()), spent_lines(&spent)),
        Some(_) => (
            format!("{title}; {} retry budget(s) spent", spent.len()),
            format!("{}{body}", spent_lines(&spent)),
        ),
    };
    let f = Finding::new(db, home_repo, &title, &body)
        .priority(1)
        .reference("incident:slow-query".to_string())
        .cause("slow-query");
    incident::alarm(&f);
    log(&format!("watchtower: slow-query-check filed one incident for {} shape(s) ({hits} hit(s), max {worst}ms, contended: {contended})", shapes.len()));
    let _ = std::fs::write(&stamp, end.to_string());
    save_mark();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(t0r9l4t)]
    #[test]
    fn an_empty_log_files_nothing() {
        let d = testkit::TempDir::new("wt-slow-none");
        incident::recorder::start();
        let log_path = d.join("slow-queries.log");
        std::fs::write(&log_path, "").unwrap();
        run(0, &d, &log_path, "db", "spira", 1000, "");
        assert!(incident::recorder::calls().is_empty());
    }

    #[test_id(t4sy048)]
    #[test]
    fn the_title_names_the_slowest_verb_its_duration_the_threshold_and_the_count() {
        let d = testkit::TempDir::new("wt-slow-title");
        incident::recorder::start();
        let log_path = d.join("slow-queries.log");
        let toml = spira_config::process::fixture_toml(&d, &[]);
        let home = spira_config::process::spira_home();
        let release = spira_config::process::fixture_release(&d, true);
        let _env = testkit::env(&[
            ("SPIRA_TOML", Some(toml.to_str().unwrap())),
            ("SPIRA_HOME", home.to_str()),
            ("SPIRA_RELEASE", release.to_str()),
        ]);
        std::fs::write(
            &log_path,
            "1\tlist\tc\t1300\tSELECT a\n2\tshow\td\t1100\tSELECT b\n",
        )
        .unwrap();
        run(0, &d, &log_path, "db", "spira", 1000, "");
        let got = incident::recorder::raised_text();
        let first = got.lines().next().unwrap();
        for want in [
            "incident:slow-query",
            "SLOW STORE: list by c 1300ms over 1000ms; 2 call(s) over in window",
            "callers: c\n",
            "callers: d\n",
        ] {
            assert!(got.contains(want), "{want} missing from {first}");
        }
    }

    #[test_id(tvtz80k)]
    #[test]
    fn a_wal_shape_files_an_incident_naming_the_open_verb_and_wal_pressure() {
        let d = testkit::TempDir::new("wt-slow-wal");
        incident::recorder::start();
        let log_path = d.join("slow-queries.log");
        let toml = spira_config::process::fixture_toml(&d, &[]);
        let home = spira_config::process::spira_home();
        let release = spira_config::process::fixture_release(&d, true);
        let _env = testkit::env(&[
            ("SPIRA_TOML", Some(toml.to_str().unwrap())),
            ("SPIRA_HOME", home.to_str()),
            ("SPIRA_RELEASE", release.to_str()),
        ]);
        std::fs::write(
            &log_path,
            "1\tlist-probe\tc\t40\tWAL-RESET-ENDED\n2\tclaim\tc\t3\tWAL-OVER-LINE\n",
        )
        .unwrap();
        run(0, &d, &log_path, "db", "spira", 1000, "");
        let got = incident::recorder::raised_text();
        for want in [
            "incident:slow-query",
            "WAL PRESSURE: claim/list-probe",
            "Verdict: WAL pressure",
            "shape: WAL-RESET-ENDED",
            "shape: WAL-OVER-LINE",
        ] {
            assert!(got.contains(want), "{want} missing from {got}");
        }
        assert!(!got.contains("query-attributable"), "{got}");
    }

    fn filed_for(lines: &str) -> String {
        let d = testkit::TempDir::new("wt-slow-cut");
        incident::recorder::start();
        let log_path = d.join("slow-queries.log");
        let toml = spira_config::process::fixture_toml(&d, &[]);
        let home = spira_config::process::spira_home();
        let release = spira_config::process::fixture_release(&d, true);
        let _env = testkit::env(&[
            ("SPIRA_TOML", Some(toml.to_str().unwrap())),
            ("SPIRA_HOME", home.to_str()),
            ("SPIRA_RELEASE", release.to_str()),
        ]);
        std::fs::write(&log_path, lines).unwrap();
        run(0, &d, &log_path, "db", "spira", 1000, "");
        incident::recorder::raised_text()
    }

    #[test_id(tts5vyb)]
    #[test]
    fn a_window_of_cuts_says_the_requests_were_abandoned_at_the_deadline_and_blames_no_plan() {
        let got = filed_for("1\tcontent:list\tspira-runtime\t999\tREQUEST-CUT\n");
        for want in [
            "DEADLINE CUT: content:list",
            "Verdict: abandoned at the deadline",
            "content:list",
            "spira-runtime",
            "shape: REQUEST-CUT",
        ] {
            assert!(got.contains(want), "{want} missing from {got}");
        }
        for never in [
            "query-attributable",
            "fix its plan",
            "SLOW STORE",
            "responding slowly",
        ] {
            assert!(!got.contains(never), "{never} in {got}");
        }
    }

    #[test_id(t2xjtzs)]
    #[test]
    fn cuts_beside_a_slow_statement_keep_the_query_verdict_off_the_cut_lines() {
        let got = filed_for(
            "1\tcontent:list\tspira-runtime\t1000\tREQUEST-CUT\n2\tshow\td\t1100\tSELECT b\n",
        );
        for want in [
            "SLOW STORE",
            "Verdict: query-attributable",
            "other than REQUEST-CUT",
            "Abandoned at the deadline: content:list",
        ] {
            assert!(got.contains(want), "{want} missing from {got}");
        }
    }

    #[test_id(tpqusaa)]
    #[test]
    fn a_cut_slower_than_every_slow_statement_is_not_titled_or_counted_as_a_slow_call() {
        let got = filed_for(
            "1\tcontent:list\tspira-runtime\t1900\tREQUEST-CUT\n2\tshow\td\t1100\tSELECT b\n",
        );
        let want = "SLOW STORE: show by d 1100ms over 1000ms; 1 call(s) over in window; 1 call(s) cut at the deadline";
        assert!(got.contains(want), "{want} missing from {got}");
    }

    #[test_id(tkqlekz)]
    #[test]
    fn a_request_that_mostly_waited_for_its_work_to_begin_is_a_pre_work_stall_and_blames_no_query()
    {
        let got = filed_for("1\tlist-duties\tspira-runtime\t1193\tREQUEST\twaited_ms=1191\n");
        for want in [
            "PRE-WORK STALL: list-duties by spira-runtime 1193ms",
            "Verdict: pre-work stall",
            "shape: REQUEST-STALLED",
            "count: 1\n",
        ] {
            assert!(got.contains(want), "{want} missing from {got}");
        }
        for never in [
            "query-attributable",
            "fix its plan",
            "SLOW STORE",
            "responding slowly",
        ] {
            assert!(!got.contains(never), "{never} in {got}");
        }
    }

    #[test_id(tvfrobk)]
    #[test]
    fn a_stall_beside_a_slow_statement_is_neither_titled_nor_counted_as_the_slow_call() {
        let got = filed_for("1\tlist-duties\tspira-runtime\t1900\tREQUEST\twaited_ms=1800\n2\tshow\td\t1100\tSELECT b\n");
        for want in [
            "SLOW STORE: show by d 1100ms over 1000ms; 1 call(s) over in window; 1 pre-work stall(s)",
            "Verdict: query-attributable. For the shapes other than REQUEST-STALLED:",
            "Stalled before the work began: list-duties",
        ] {
            assert!(got.contains(want), "{want} missing from {got}");
        }
    }

    #[test_id(triv95u)]
    #[test]
    fn a_request_whose_time_was_mostly_its_work_keeps_the_query_verdict() {
        let got = filed_for("1\tlist\tc\t1300\tREQUEST\twaited_ms=650\n");
        for want in [
            "SLOW STORE: list by c 1300ms",
            "Verdict: query-attributable",
            "shape: REQUEST\n",
        ] {
            assert!(got.contains(want), "{want} missing from {got}");
        }
        assert!(!got.contains("stall"), "{got}");
    }

    #[test_id(t3aiguc)]
    #[test]
    fn a_cut_that_mostly_waited_for_its_work_to_begin_is_named_a_pre_work_stall_and_stays_a_cut() {
        let got = filed_for("1\tlist-duties\tspira-runtime\t1000\tREQUEST-CUT\twaited_ms=1000\n");
        for want in [
            "DEADLINE CUT: list-duties",
            "Verdict: pre-work stall",
            "1 of them waited most of that time before their work began",
            "shape: REQUEST-CUT",
        ] {
            assert!(got.contains(want), "{want} missing from {got}");
        }
        let mixed = filed_for("1\tlist-duties\tspira-runtime\t1000\tREQUEST-CUT\twaited_ms=1000\n2\tshow\td\t1000\tREQUEST-CUT\twaited_ms=0\n");
        for want in [
            "Verdict: abandoned at the deadline",
            "1 of them waited most of that time",
        ] {
            assert!(mixed.contains(want), "{want} missing from {mixed}");
        }
    }

    #[test_id(toqm18z)]
    #[test]
    fn work_lane_verbs_title_the_incident_and_leave_the_shapes_verbs_line_naming_work() {
        let got = filed_for("1\twork:done\twork\t6535\tREQUEST\n2\twork:submit\twork\t1200\tREQUEST\n3\twork:open-items\twork\t1100\tREQUEST\n4\twork:note@commit\twork\t1000\tREQUEST-CUT\n");
        for want in [
            "SLOW STORE: work:done by work 6535ms",
            "shape: REQUEST\nverbs: work, work:open-items\ncallers: work\nlane verbs: work:done, work:submit\ncount: 3\n",
            "shape: REQUEST-CUT\nverbs: work@commit\ncallers: work\nlane verbs: work:note@commit\ncount: 1\n",
            "Abandoned at the deadline: work:note@commit",
        ] {
            assert!(got.contains(want), "{want} missing from {got}");
        }
        let plain = filed_for("1\tlist\tc\t1300\tSELECT a\n");
        assert!(!plain.contains("lane verbs"), "{plain}");
    }

    #[test_id(tg1bjip)]
    #[test]
    fn the_fields_after_a_cuts_shape_neither_change_nor_split_it() {
        let g = group("1\tjournal:turn@writer_wait\tspira-runtime\t1000\tREQUEST-CUT\theld_by=sqlite-drain\theld_by_caller=-\theld_ms=8123\n2\trenew\tdwarf\t1000\tREQUEST-CUT\theld_by=-\n");
        let shapes: Vec<(&str, usize)> = g.iter().map(|s| (s.shape.as_str(), s.count())).collect();
        assert_eq!(shapes, [("REQUEST-CUT", 2)]);
    }

    #[test_id(tq09js6)]
    #[test]
    fn writer_holds_are_filed_as_the_writer_held_and_not_as_slow_queries() {
        let got = filed_for("1\tsqlite-drain\t-\t20116\tWRITER-HOLD\n2\tjournal:turn@writer_wait\tspira-runtime\t1000\tREQUEST-CUT\theld_by=sqlite-drain\theld_by_caller=-\theld_ms=8123\n");
        for want in ["WRITER HELD: sqlite-drain by - 20116ms over 1000ms; 1 hold(s) in window; 1 call(s) cut at the deadline", "Verdict: writer held", "sqlite-drain", "shape: WRITER-HOLD", "shape: REQUEST-CUT"] {
            assert!(got.contains(want), "{want} missing from {got}");
        }
        for never in [
            "query-attributable",
            "fix its plan",
            "SLOW STORE",
            "No statement was logged as slow in this window.\n\nVerdict: abandoned",
        ] {
            assert!(!got.contains(never), "{never} in {got}");
        }
    }

    #[test_id(tmlp3oc)]
    #[test]
    fn a_writer_hold_beside_a_slow_statement_keeps_both_verdicts_apart() {
        let got = filed_for("1\tsqlite-drain\t-\t20116\tWRITER-HOLD\n2\tshow\td\t1100\tSELECT b\n");
        for want in [
            "SLOW STORE: show by d 1100ms over 1000ms; 1 call(s) over in window; 1 writer hold(s)",
            "Verdict: query-attributable. For the shapes other than WRITER-HOLD:",
            "Writer held past the threshold by: sqlite-drain",
        ] {
            assert!(got.contains(want), "{want} missing from {got}");
        }
    }

    #[test_id(ts328nc)]
    #[test]
    fn older_line_forms_still_parse_beside_the_cut_form() {
        let g = group("1\tcontent\tspira-runtime\t1000\tREQUEST\n2\tcontent\t1200\tREQUEST\n3\tcontent:list\tspira-runtime\t1000\tREQUEST-CUT\n");
        let shapes: Vec<(&str, usize)> = g.iter().map(|s| (s.shape.as_str(), s.count())).collect();
        assert_eq!(shapes, [("REQUEST", 2), ("REQUEST-CUT", 1)]);
    }

    #[test_id(tg3e7xv)]
    #[test]
    fn distinct_shapes_group_separately() {
        let g = group("1\ta\t1100\tX\n2\tb\t1200\tY\n3\ta\t1300\tX\n");
        assert_eq!(g.len(), 2);
    }

    #[test_id(tlrsqxm)]
    #[test]
    fn a_shape_keeps_every_caller_and_the_slowest_calls_verb_and_caller() {
        let g = group(
            "1\tlist\ta\t1100\tX\n2\tshow\tb\t1900\tX\n3\tlist\ta\t1300\tX\n4\told\t1200\tX\n",
        );
        assert_eq!(g[0].callers, ["a", "b", "-"]);
        assert_eq!(g[0].slowest, ("show".to_string(), "b".to_string()));
    }

    #[test_id(tsolnez)]
    #[test]
    fn a_line_with_a_caller_groups_with_the_same_shape_without_one() {
        let g = group("1\ta\t1100\tX\n2\ta\tspira-lc\t1200\tX\n3\tb\tclaim\t1300\tREQUEST\n");
        assert_eq!(g.len(), 2);
        let x = g.iter().find(|s| s.shape == "X").unwrap();
        assert_eq!((x.count(), x.max()), (2, 1200));
    }

    #[test_id(tyo7qkx)]
    #[test]
    fn a_held_slow_query_alarm_is_cleared_only_after_a_quiet_window() {
        let d = testkit::TempDir::new("wt-slow-quiet");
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
            "incident:slow-query\t1\t1\tslow\n",
        )
        .unwrap();
        let log_path = d.join("slow-queries.log");
        std::fs::write(&log_path, "").unwrap();
        let pass = |now| run(now, &d, &log_path, "db", "spira", 1000, "");
        pass(100);
        pass(100 + QUIET_SECS - 1);
        assert!(
            incident::recorder::calls().is_empty(),
            "one quiet pass is the gap between two slow calls"
        );
        pass(100 + QUIET_SECS);
        assert_eq!(
            incident::recorder::calls(),
            [incident::recorder::Call::Cleared(
                "incident:slow-query".into()
            )]
        );
    }

    #[test_id(tj3q1hr)]
    #[test]
    fn a_pass_with_nothing_new_logs_nothing_and_one_with_a_slow_call_says_what_it_filed() {
        let d = testkit::TempDir::new("wt-slow-lines");
        incident::recorder::start();
        let log_path = d.join("slow-queries.log");
        let toml = spira_config::process::fixture_toml(&d, &[]);
        let home = spira_config::process::spira_home();
        let release = spira_config::process::fixture_release(&d, true);
        let _env = testkit::env(&[
            ("SPIRA_TOML", Some(toml.to_str().unwrap())),
            ("SPIRA_HOME", home.to_str()),
            ("SPIRA_RELEASE", release.to_str()),
        ]);
        std::fs::write(&log_path, "").unwrap();
        crate::log::capture::start();
        run(0, &d, &log_path, "db", "spira", 1000, "");
        assert_eq!(crate::log::capture::take(), Vec::<String>::new());
        std::fs::write(&log_path, "1\tlist\tc\t1300\tSELECT a\n").unwrap();
        run(1, &d, &log_path, "db", "spira", 1000, "");
        assert_eq!(crate::log::capture::take(), ["watchtower: slow-query-check filed one incident for 1 shape(s) (1 hit(s), max 1300ms, contended: false)"]);
    }

    #[test_id(tbmdf91)]
    #[test]
    fn a_window_of_only_restart_lines_raises_and_files_nothing() {
        let got = filed_for("1\tlist-duties\tspira-runtime\t1000\tREQUEST-CUT\twaited_ms=1000\trestart=1\n2\tlist-duties\tspira-runtime\t1391\tREQUEST\twaited_ms=1390\trestart=1\n");
        assert_eq!(got, "");
    }

    #[test_id(tf9hhrz)]
    #[test]
    fn a_line_cut_while_the_content_store_was_unreachable_raises_nothing() {
        let got = filed_for(
            "1\tcontent:list@content_wait\tspira-runtime\t1000\tREQUEST-CUT\twaited_ms=0\tcontent_store_unreachable=1\n2\tshow\td\t1100\tSELECT a\tcontent_store_unreachable=1\n",
        );
        assert_eq!(got, "");
    }

    #[test_id(to5bjgg)]
    #[test]
    fn a_restart_line_is_left_out_of_the_title_and_counts_of_the_incident_beside_it() {
        let got = filed_for("1\tlist-duties\tspira-runtime\t1900\tREQUEST-CUT\trestart=1\n2\tshow\td\t1100\tSELECT b\n");
        for want in [
            "SLOW STORE: show by d 1100ms over 1000ms; 1 call(s) over in window\n",
            "count: 1\n",
        ] {
            assert!(got.contains(want), "{want} missing from {got}");
        }
        for never in ["list-duties", "cut at the deadline", "REQUEST-CUT"] {
            assert!(!got.contains(never), "{never} in {got}");
        }
    }

    /// The whole path of a spent budget: the client's call against a socket that never answers,
    /// the OTLP push to a stand-in metrics store, and the check that reads it back.
    #[test_id(tpatfxm)]
    #[test]
    fn a_caller_whose_retry_budget_ran_out_raises_the_slow_store_alarm_naming_it() {
        let d = testkit::TempDir::new("wt-slow-spent");
        let store = spira_otel::fixture::FakeStore::start();
        let socket = d.join("never-answers.sock");
        let _listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
        let toml = spira_config::process::fixture_toml(
            &d,
            &[
                ("SPIRA_METRICS_ENDPOINT", store.addr()),
                ("SPIRA_LC_RETRY_BUDGET_MS", "60"),
                ("SPIRA_LC_RETRY_BACKOFF_MS", "10"),
                ("SPIRA_LC_RETRY_BACKOFF_MAX_MS", "20"),
            ],
        );
        let home = spira_config::process::spira_home();
        let release = spira_config::process::fixture_release(&d, true);
        let _env = testkit::env(&[
            ("SPIRA_TOML", Some(toml.to_str().unwrap())),
            ("SPIRA_HOME", home.to_str()),
            ("SPIRA_RELEASE", release.to_str()),
        ]);
        spira_config::process::with_fresh(|| {
            spira_store::lc_call::LcClient::socket(&socket)
                .within(std::time::Duration::from_millis(20))
                .call(&["list-duties"])
                .unwrap_err();
            incident::recorder::start();
            let log_path = d.join("slow-queries.log");
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_secs() as i64
                + 120;
            let pass = || run(now, &d, &log_path, "db", "spira", 1000, store.addr());
            pass();
            let got = incident::recorder::raised_text();
            let comm =
                std::fs::read_to_string(format!("{}/self/comm", system_paths::PROC)).unwrap();
            let named = format!("RETRY BUDGET SPENT: list-duties by {} after ", comm.trim());
            for want in [
                "incident:slow-query",
                named.as_str(),
                "attempt(s) over ",
                "the last: cannot tell: the lifecycle service took the request",
            ] {
                assert!(got.contains(want), "{want} missing from {got}");
            }
            pass();
            assert_eq!(
                incident::recorder::calls().len(),
                1,
                "a spent budget is raised once"
            );
        })
        .expect("the fixture resolves");
    }

    #[test_id(twh9uxn)]
    #[test]
    fn a_metrics_store_that_cannot_be_read_ends_no_held_alarm() {
        let d = testkit::TempDir::new("wt-slow-unread");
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
            "incident:slow-query\t1\t1\tslow\n",
        )
        .unwrap();
        let log_path = d.join("slow-queries.log");
        std::fs::write(&log_path, "").unwrap();
        let pass = |now| run(now, &d, &log_path, "db", "spira", 1000, "127.0.0.1:1");
        pass(100);
        pass(100 + QUIET_SECS);
        assert!(incident::recorder::calls().is_empty());
    }

    #[test_id(twcww20)]
    #[test]
    fn restart_lines_keep_no_held_slow_query_alarm_held() {
        let d = testkit::TempDir::new("wt-slow-restart-quiet");
        incident::recorder::start();
        std::fs::write(
            d.join("incident-alarms.tsv"),
            "incident:slow-query\t1\t1\tslow\n",
        )
        .unwrap();
        let log_path = d.join("slow-queries.log");
        std::fs::write(
            &log_path,
            "1\tlist-duties\tspira-runtime\t1000\tREQUEST-CUT\trestart=1\n",
        )
        .unwrap();
        let pass = |now| run(now, &d, &log_path, "db", "spira", 1000, "");
        pass(100);
        pass(100 + QUIET_SECS);
        assert_eq!(
            incident::recorder::calls(),
            [incident::recorder::Call::Cleared(
                "incident:slow-query".into()
            )]
        );
    }
}
