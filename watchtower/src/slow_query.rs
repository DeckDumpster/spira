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
