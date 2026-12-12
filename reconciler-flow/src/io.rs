//! The IO seam: everywhere this crate touches a clock, a file, a subprocess or the network.
//! Every function returns a `Result` and never guesses — a query that cannot run comes back
//! `Err`, and [`crate::main`] turns that into `RawStatus::Unobservable`, never `Satisfied`
//! (law-a-control-that-cannot-check-must-refuse). Nothing in [`crate::core`] calls any of
//! this directly, so the pure half never needs a duckdb binary, a bead store or a mailbox to
//! run its own tests.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex, OnceLock};

use serde_json::Value;

use crate::core::{
    backlog_trend_raw, BacklogObserved, BATCH_DWELL_STATES, BEAD_DWELL_STATES,
    DWELL_REGRESSION_PERCENTILE, DWELL_REGRESSION_STATES,
};
use reconciler_engine::core::RawStatus;
pub use reconciler_pure::flow::{DwellReading, StateDwell};

/// One duckdb -json -c invocation, parsed. Empty stdout (a `SELECT` with no matching rows in
/// an old duckdb, or a query that legitimately returns nothing) is `Ok(vec![])`, not an
/// error — the caller decides whether "no rows" is itself a gap.
pub fn duckdb_json(bin: &str, sql: &str) -> Result<Vec<Value>, String> {
    let out = spira_config::bounded::bounded(bin)
        .args(["-json", "-c", sql])
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("{bin}: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "{bin}: exit {}: {}",
            out.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let text = text.trim();
    if text.is_empty() {
        return Ok(Vec::new());
    }
    serde_json::from_str::<Vec<Value>>(text).map_err(|e| format!("{bin}: unparsable json: {e}"))
}

fn family_path(root: &Path, family: &str) -> PathBuf {
    tsd::family_path(root, family)
}

fn f64_field(row: &Value, key: &str) -> f64 {
    row.get(key).and_then(Value::as_f64).unwrap_or(0.0)
}

/// How many of `ids` are still in the backlog: a lifecycle row that is not terminal
/// (sp-mve9i: a bead's state is spira-lc's, never bd's `status`). A bead with no row can
/// never be worked, so it is not backlog.
pub fn backlog_of(
    ids: &[String],
    lc: &std::collections::HashMap<String, spira_store::lc_state::Row>,
) -> u64 {
    ids.iter()
        .filter(|id| lc.get(*id).is_some_and(|r| !r.terminal()))
        .count() as u64
}

/// How far behind the newest row held a later read reaches: rows carry their event time, and
/// the exporter's check fails at this lag.
const LATE_ROW_SECS: u64 = tsd::query::STAGE_LAG_LIMIT_SECS;

/// By store endpoint and family, its rows, oldest first.
type ByFamily = BTreeMap<(String, &'static str), Arc<Vec<Value>>>;

/// The rows read so far, kept so a later read asks only for what is past the newest of them.
#[derive(Default)]
struct HeldRows(Mutex<ByFamily>);

impl HeldRows {
    /// `family`'s rows from `since` on: those held, and what the store has past the newest of
    /// them. A window holding no row is an `Err`, and a failed read drops what was held.
    fn from(
        &self,
        endpoint: Option<&str>,
        family: &'static str,
        since: u64,
    ) -> Result<Arc<Vec<Value>>, String> {
        let reader = tsd::store::Reader::new(endpoint).map_err(|e| e.to_string())?;
        let key = (endpoint.unwrap_or_default().to_string(), family);
        let mut held = self.0.lock().unwrap_or_else(|p| p.into_inner());
        let mut rows = held.remove(&key).unwrap_or_default();
        if rows
            .first()
            .is_some_and(|r| tsd::query::ts_of(r).is_some_and(|t| t < since))
        {
            Arc::make_mut(&mut rows).retain(|r| tsd::query::ts_of(r).is_some_and(|t| t >= since));
        }
        match rows.last().and_then(tsd::query::ts_of) {
            None => rows = Arc::new(reader.rows(family, since).map_err(|e| e.to_string())?),
            Some(newest) => {
                let from = newest.saturating_sub(LATE_ROW_SECS).max(since);
                merge(
                    &mut rows,
                    from,
                    reader
                        .rows_or_empty(family, from)
                        .map_err(|e| e.to_string())?,
                );
            }
        }
        held.insert(key, rows.clone());
        Ok(rows)
    }
}

/// Adds to `rows` each of `read`, a read from `from` on, that it does not hold, keeping order.
fn merge(rows: &mut Arc<Vec<Value>>, from: u64, read: Vec<Value>) {
    let at = |r: &Value| (tsd::query::ts_of(r), seq(r));
    let tail = rows.partition_point(|r| tsd::query::ts_of(r).is_some_and(|t| t < from));
    let fresh: Vec<Value> = read
        .into_iter()
        .filter(|r| !rows[tail..].contains(r))
        .collect();
    if fresh.is_empty() {
        return;
    }
    let rows = Arc::make_mut(rows);
    rows.extend(fresh);
    rows[tail..].sort_by(|a, b| {
        at(a)
            .partial_cmp(&at(b))
            .unwrap_or(std::cmp::Ordering::Equal)
    });
}

fn held_rows() -> &'static HeldRows {
    static HELD: OnceLock<HeldRows> = OnceLock::new();
    HELD.get_or_init(Default::default)
}

/// Every `bead-stage` row the store holds, shared by the stage queries below. The whole
/// retention is read once and then only what is past it: [`rework_metrics`] reports how much
/// history exists. A store that cannot be reached, or holds no row, is the `Err` every one of
/// them then returns by name.
pub fn stage_rows(endpoint: Option<&str>) -> Result<Arc<Vec<Value>>, String> {
    held_rows().from(endpoint, "bead-stage", 0)
}

fn ts_secs(row: &Value) -> Option<f64> {
    tsd::query::ts_of(row).map(|t| t as f64)
}

fn applied(row: &Value) -> bool {
    tsd::query::flag(row, "applied")
}

fn machine(row: &Value) -> &str {
    tsd::query::text(row, "machine").unwrap_or("")
}

fn to_state(row: &Value) -> &str {
    tsd::query::text(row, "to_state").unwrap_or("")
}

fn seq(row: &Value) -> f64 {
    tsd::query::num(row, "seq").unwrap_or(f64::INFINITY)
}

fn cutoff(now: u64, hours: f64) -> f64 {
    now as f64 - hours * 3600.0
}

/// The first instant after `now` at which one of `times` leaves a window of one of `spans` seconds:
/// a reading cut by that window can differ then with no new row.
pub fn ages_out_next(now: u64, times: impl IntoIterator<Item = u64>, spans: &[u64]) -> Option<u64> {
    times
        .into_iter()
        .flat_map(|t| {
            spans
                .iter()
                .map(move |s| t.saturating_add(*s).saturating_add(1))
        })
        .filter(|at| *at > now)
        .min()
}

/// [`ages_out_next`] for every window the `bead-stage` readings are cut by.
pub fn stage_ages_next(
    rows: &[Value],
    now: u64,
    window_hours: f64,
    baseline_hours: f64,
    rework_window_hours: f64,
) -> Option<u64> {
    let secs = |hours: f64| (hours * 3600.0) as u64;
    ages_out_next(
        now,
        rows.iter().filter_map(tsd::query::ts_of),
        &[
            secs(window_hours),
            secs(rework_window_hours),
            secs(baseline_hours),
            secs(window_hours + baseline_hours),
        ],
    )
}

/// How many beads still need to land and are not held on purpose. A `wait` hold lifts itself and
/// a poisoned bead that does not move is a fault, so both still count.
pub fn is_waiting_unheld(r: &spira_store::lc_state::Row) -> bool {
    ["SUBMITTED", "CERTIFIED", "IN_DELIVERY"].contains(&r.state.as_str())
        && !r.held("manual")
        && !r.held("ask")
}

/// Each applied row's previous state and the seconds since it, per `part` of the rows ordered by seq.
fn transitions(
    rows: &[Value],
    part: impl Fn(&Value) -> String,
    keep: impl Fn(&Value) -> bool,
) -> Vec<(&Value, Option<(&str, f64)>)> {
    let mut by: std::collections::BTreeMap<String, Vec<&Value>> = Default::default();
    for r in rows.iter().filter(|r| applied(r) && keep(r)) {
        by.entry(part(r)).or_default().push(r);
    }
    let mut out = Vec::new();
    for (_, mut v) in by {
        v.sort_by(|a, b| {
            seq(a)
                .partial_cmp(&seq(b))
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        let mut prev: Option<&Value> = None;
        for r in v {
            let before = prev.and_then(|p| Some((tsd::query::text(p, "to_state")?, ts_secs(p)?)));
            out.push((r, before));
            prev = Some(r);
        }
    }
    out
}

/// The deliberate holds in force on a bead, as its rows are read in order. `wait` and `poison`
/// are not among them.
#[derive(Default)]
struct Holds {
    manual: bool,
    ask: bool,
    /// A `Hold` row with no `hold_kind`: it could be `wait`, so it also ends with its stay.
    unrecorded: bool,
}

impl Holds {
    fn read(&mut self, row: &Value) {
        let kind = tsd::query::text(row, "hold_kind");
        match tsd::query::text(row, "event") {
            Some("Hold") => match kind {
                Some("manual") => self.manual = true,
                Some("ask") => self.ask = true,
                None => self.unrecorded = true,
                Some(_) => {}
            },
            Some("Unhold") => {
                self.unrecorded = false;
                if kind == Some("manual") {
                    self.manual = false;
                }
            }
            Some("Reply" | "AskWithdrawn") => {
                self.ask = false;
                self.unrecorded = false;
            }
            _ => {}
        }
    }

    fn any(&self) -> bool {
        self.manual || self.ask || self.unrecorded
    }
}

/// One `machine`'s completed stays in `states`, bucketed by state, each as (left at, seconds, key).
/// A stay is entering a state to leaving it for a different one; a row re-recording the state continues it.
/// A READY or REWORK stay's seconds leave out those under a deliberate hold.
fn stays<'a>(
    rows: &'a [Value],
    of: &str,
    states: &[&str],
) -> std::collections::BTreeMap<&'a str, Vec<(f64, f64, String)>> {
    let key = |r: &Value| tsd::query::text(r, "key").unwrap_or("").to_string();
    let mut out: std::collections::BTreeMap<&str, Vec<(f64, f64, String)>> = Default::default();
    // (state, entered at, the bead's held seconds by then)
    let mut entered: Option<(&str, Option<f64>, f64)> = None;
    let mut holds = Holds::default();
    let mut held_secs = 0.0;
    for (r, before) in transitions(rows, key, |r| machine(r) == of) {
        if before.is_none() {
            entered = None;
            holds = Holds::default();
        }
        if let (true, Some((_, last)), Some(at)) = (holds.any(), before, ts_secs(r)) {
            held_secs += at - last;
        }
        holds.read(r);
        let state = to_state(r);
        if entered.is_some_and(|(stayed, ..)| stayed == state) {
            continue;
        }
        if let (Some((stayed, Some(since), held_at_entry)), Some(left)) = (entered, ts_secs(r)) {
            if states.contains(&stayed) {
                let held = match stayed {
                    "READY" | "REWORK" => held_secs - held_at_entry,
                    _ => 0.0,
                };
                out.entry(stayed)
                    .or_default()
                    .push((left, left - since - held, key(r)));
            }
        }
        if entered.is_some() {
            holds.unrecorded = false;
        }
        // The lifecycle drops a finished bead's holds with no lifting event.
        if spira_store::lc_state::is_terminal(state) {
            holds = Holds::default();
        }
        entered = Some((state, ts_secs(r), held_secs));
    }
    out
}

type Dwells = Vec<(String, f64)>;

/// (key, seconds) of the stays that ended since `window_start`, and of those that ended in
/// `[baseline_start, window_start)`.
fn window_and_baseline(
    stays: impl IntoIterator<Item = (f64, f64, String)>,
    window_start: f64,
    baseline_start: f64,
) -> (Dwells, Dwells) {
    let (mut current, mut baseline) = (Vec::new(), Vec::new());
    for (left, secs, key) in stays {
        if left >= window_start {
            current.push((key, secs));
        } else if left >= baseline_start {
            baseline.push((key, secs));
        }
    }
    (current, baseline)
}

fn longest_first(mut dwells: Vec<(String, f64)>) -> Vec<(String, f64)> {
    dwells.sort_by(|a, b| b.1.total_cmp(&a.1));
    dwells.truncate(SLOWEST_NAMED);
    dwells
}

fn percentile_of(dwells: &[(String, f64)], percentile: f64) -> f64 {
    let v: Vec<f64> = dwells.iter().map(|(_, d)| *d).collect();
    tsd::query::quantile(&v, percentile).unwrap_or(0.0)
}

/// The p95 whole stay of every bead and batch dwell state: those that ended in the current window,
/// against those that ended in the `baseline_hours` before it, so a slow window cannot raise its
/// own baseline. Every state has a reading, with `n == 0` where nothing left it.
pub fn dwell_metrics(
    rows: &[Value],
    now: u64,
    window_hours: f64,
    baseline_hours: f64,
) -> Vec<DwellReading> {
    let window_start = cutoff(now, window_hours);
    let baseline_start = cutoff(now, window_hours + baseline_hours);
    let mut out = Vec::new();
    for (of, states) in [("bead", BEAD_DWELL_STATES), ("batch", BATCH_DWELL_STATES)] {
        let mut by_state = stays(rows, of, &states);
        for state in states {
            let (current, baseline) = window_and_baseline(
                by_state.remove(state).unwrap_or_default(),
                window_start,
                baseline_start,
            );
            out.push(DwellReading {
                machine: of.to_string(),
                state: state.to_string(),
                p95_seconds: percentile_of(&current, 0.95),
                n: current.len() as u64,
                baseline_p95_seconds: percentile_of(&baseline, 0.95),
                baseline_n: baseline.len() as u64,
                slowest: longest_first(current),
            });
        }
    }
    out
}

/// Flips (a round reaching ATTRIBUTING — the batch machine's own Red transition, legal only
/// from CI_RUNNING) and total batch transitions, for the current window and the trailing
/// baseline, both read from the `bead-stage` family's `machine = 'batch'` rows.
pub fn round_health_metrics(
    rows: &[Value],
    now: u64,
    window_hours: f64,
    baseline_hours: f64,
) -> (u64, u64, u64, u64) {
    let moves: Vec<(f64, bool)> = transitions(
        rows,
        |r| tsd::query::text(r, "key").unwrap_or("").to_string(),
        |r| machine(r) == "batch",
    )
    .into_iter()
    .filter_map(|(r, before)| {
        let (prev_state, _) = before?;
        Some((
            ts_secs(r)?,
            to_state(r) == "ATTRIBUTING" && prev_state == "CI_RUNNING",
        ))
    })
    .collect();
    let count = |hours: f64| {
        let in_window: Vec<&(f64, bool)> = moves
            .iter()
            .filter(|(t, _)| *t >= cutoff(now, hours))
            .collect();
        (
            in_window.iter().filter(|(_, flip)| *flip).count() as u64,
            in_window.len() as u64,
        )
    };
    let (cur_flips, cur_transitions) = count(window_hours);
    let (base_flips, base_transitions) = count(baseline_hours);
    (cur_flips, cur_transitions, base_flips, base_transitions)
}

/// Trailing-baseline average backlog size, from the `backlog` family this crate's own pass
/// appends to every run (see [`append_backlog_sample`]) — there is no other producer of a
/// backlog series, so the first several passes on a fresh install have little history and a
/// baseline near the current value, which is safe: [`crate::core::backlog_trend_raw`] treats
/// a zero baseline as "nothing to compare against" rather than a gap.
pub fn backlog_baseline(duckdb_bin: &str, root: &Path, baseline_hours: f64) -> Result<f64, String> {
    let path = family_path(root, "backlog");
    if !path.exists() {
        return Ok(0.0);
    }
    let path_str = path.to_string_lossy();
    let sql = format!(
        "SELECT avg(count) AS baseline
         FROM read_ndjson_auto('{path_str}')
         WHERE CAST(ts AS TIMESTAMP) >= now() - INTERVAL '{baseline_hours} hours';"
    );
    let rows = duckdb_json(duckdb_bin, &sql)?;
    Ok(rows
        .first()
        .map(|r| f64_field(r, "baseline"))
        .unwrap_or(0.0))
}

/// Appends this pass's backlog count to the `backlog` family in-process, through
/// [`append_backlog_sample_in_process`] (the library `tsd-write` itself calls), stamped now —
/// best-effort: a failed write leaves the family unwritten, never fails the pass that is
/// trying to observe it. `write` false (a unit test's "no writer") skips.
pub fn append_backlog_sample(write: bool, root: &Path, count: u64) {
    if !write {
        return;
    }
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    if let Err(e) = append_backlog_sample_in_process(root, now, count) {
        eprintln!("reconciler-flow: backlog sample not written: {e}");
    }
}

/// The `backlog` family as (stamp, count), oldest first; no file is no samples.
fn backlog_series(root: &Path) -> Result<Vec<(u64, f64)>, String> {
    let rows = match (tsd::query::Source { reader: None, root }).rows("backlog", 0) {
        Ok(rows) => rows,
        Err(f) if f.code == tsd::query::ERR_NO_FAMILY => return Ok(vec![]),
        Err(f) => return Err(f.message),
    };
    let mut series: Vec<(u64, f64)> = rows
        .iter()
        .filter_map(|r| Some((tsd::query::ts_of(r)?, tsd::query::num(r, "count")?)))
        .collect();
    series.sort_by_key(|(at, _)| *at);
    Ok(series)
}

/// [`backlog_baseline`] read in-process: the mean backlog over the window, each sample weighted by
/// how long it held. A sample holds until the next one, and the last holds until `now`; the sample
/// in force when the window opened counts from the window's start. `0.0` when there is no sample
/// at or before `now`.
pub fn backlog_baseline_in_process(
    root: &Path,
    now: u64,
    baseline_hours: f64,
) -> Result<f64, String> {
    Ok(mean_held(&backlog_series(root)?, now, baseline_hours))
}

fn mean_held(series: &[(u64, f64)], now: u64, baseline_hours: f64) -> f64 {
    let opens = cutoff(now, baseline_hours).max(0.0) as u64;
    let series = &series[..series.partition_point(|(at, _)| *at <= now)];
    let Some(latest) = series.last().map(|(_, count)| *count) else {
        return 0.0;
    };
    let (mut held, mut area, mut span) = (None::<(u64, f64)>, 0.0, 0u64);
    for &(at, count) in series {
        let at = at.max(opens);
        if let Some((since, was)) = held {
            area += was * (at - since) as f64;
            span += at - since;
        }
        held = Some((at, count));
    }
    if let Some((since, was)) = held {
        area += was * (now - since) as f64;
        span += now - since;
    }
    if span == 0 {
        latest
    } else {
        area / span as f64
    }
}

/// The first instant after `now` at which a backlog standing at `current` is judged differently
/// against its trailing mean, no new sample arriving. The mean moves one way between the instants a
/// sample leaves the window, so each such stretch is searched by halving.
pub fn backlog_turns_at(
    root: &Path,
    now: u64,
    baseline_hours: f64,
    current: u64,
) -> Result<Option<u64>, String> {
    let mut series = backlog_series(root)?;
    let window = (baseline_hours * 3600.0) as u64;
    let in_force = series
        .partition_point(|(at, _)| *at <= now.saturating_sub(window))
        .saturating_sub(1);
    series.drain(..in_force);
    let gap = |at: u64| {
        backlog_trend_raw(&BacklogObserved {
            current,
            baseline: mean_held(&series, at, baseline_hours),
        }) != RawStatus::Satisfied
    };
    let (was, mut from) = (gap(now), now);
    for to in series
        .iter()
        .map(|(at, _)| at.saturating_add(window))
        .filter(|at| *at > now)
    {
        if gap(to) != was {
            let mut to = to;
            while to - from > 1 {
                let mid = from + (to - from) / 2;
                if gap(mid) == was {
                    from = mid;
                } else {
                    to = mid;
                }
            }
            return Ok(Some(to));
        }
        from = to;
    }
    Ok(None)
}

/// Records the backlog count when it differs from the last sample, or when that sample is
/// `keep_secs` old or older, so a count that holds still is kept in the family without a sample
/// a pass. Whether a sample was written.
pub fn record_backlog_in_process(
    root: &Path,
    now: u64,
    count: u64,
    keep_secs: u64,
) -> Result<bool, String> {
    let last = backlog_series(root)?
        .into_iter()
        .rfind(|(at, _)| *at <= now);
    if last.is_some_and(|(at, was)| was == count as f64 && now - at < keep_secs) {
        return Ok(false);
    }
    append_backlog_sample_in_process(root, now, count).map(|()| true)
}

/// [`append_backlog_sample`] through the library `tsd-write` itself calls, stamped `now`.
pub fn append_backlog_sample_in_process(root: &Path, now: u64, count: u64) -> Result<(), String> {
    let field = tsd::parse_field(&format!("count={count}"))?;
    let line = tsd::build_row(
        &tsd::iso_utc(now),
        &tsd::default_host(),
        "backlog",
        &[field],
    )?;
    tsd::append_line(&family_path(root, "backlog"), &line)
}

/// [`slots_samples`] read in-process.
///
/// A row is written only when a field changes. One that has stood two of the sampling tier's
/// `cadence_s` at `now` is both samples: the next pass lands a cadence plus its probe time
/// after it, so by then the row was read the same at both ends of a pass.
pub fn slots_samples_in_process(
    root: &Path,
    now: u64,
    cadence_s: u64,
) -> Result<(crate::core::SlotsSample, crate::core::SlotsSample), String> {
    let path = family_path(root, "slots");
    let rows = match (tsd::query::Source { reader: None, root }).rows("slots", 0) {
        Ok(rows) => rows,
        Err(f) if f.code == tsd::query::ERR_NO_FAMILY => {
            return Err(format!("{}: no rows yet", path.display()))
        }
        Err(f) => return Err(f.message),
    };
    let mut stamped: Vec<(u64, usize, &Value)> = rows
        .iter()
        .enumerate()
        .filter_map(|(i, r)| Some((tsd::query::ts_of(r)?, i, r)))
        .collect();
    stamped.sort_by_key(|a| std::cmp::Reverse((a.0, a.1)));
    let held = stamped
        .first()
        .is_some_and(|newest| now.saturating_sub(newest.0) >= cadence_s.saturating_mul(2));
    let previous = usize::from(!held);
    if stamped.len() <= previous {
        return Err(format!("{}: fewer than two samples yet", path.display()));
    }
    let sample = |row: &Value| -> Result<crate::core::SlotsSample, String> {
        let int = |key: &str| {
            tsd::query::num(row, key)
                .filter(|n| n.fract() == 0.0 && *n >= 0.0)
                .map(|n| n as u64)
        };
        let live = int("live").ok_or_else(|| "slots: unreadable live field".to_string())?;
        let ceiling =
            int("ceiling").ok_or_else(|| "slots: unreadable ceiling field".to_string())?;
        let ready = int("ready").ok_or_else(|| "slots: unreadable ready field".to_string())?;
        Ok(crate::core::SlotsSample {
            live,
            ceiling,
            ready,
            capacity_paused: tsd::query::flag(row, "capacity_paused")
                || int("capacity_paused").unwrap_or(0) != 0,
        })
    };
    Ok((sample(stamped[previous].2)?, sample(stamped[0].2)?))
}

/// When the newest `slots` row, standing, becomes both samples of [`slots_samples_in_process`].
pub fn slots_settle_at(root: &Path, now: u64, cadence_s: u64) -> Option<u64> {
    let rows = (tsd::query::Source { reader: None, root })
        .rows("slots", 0)
        .ok()?;
    rows.iter()
        .filter_map(tsd::query::ts_of)
        .max()
        .map(|newest| newest.saturating_add(cadence_s.saturating_mul(2)))
        .filter(|at| *at > now)
}

/// The last two `slots` samples, most recent second — "two samples a pass apart" (design §3).
/// `Err` when fewer than two rows exist yet (a fresh install, or the collector not running
/// long enough), or when a sample has a field the collector could not read (written as the
/// literal string `"?"` by the slots sampler, never fabricated as a number).
pub fn slots_samples(
    duckdb_bin: &str,
    root: &Path,
) -> Result<(crate::core::SlotsSample, crate::core::SlotsSample), String> {
    let path = family_path(root, "slots");
    if !path.exists() {
        return Err(format!("{}: no rows yet", path.display()));
    }
    let path_str = path.to_string_lossy();
    let sql = format!(
        "SELECT TRY_CAST(live AS BIGINT) AS live, TRY_CAST(ceiling AS BIGINT) AS ceiling,
                TRY_CAST(ready AS BIGINT) AS ready, TRY_CAST(capacity_paused AS BIGINT) AS capacity_paused
         FROM read_ndjson_auto('{path_str}')
         ORDER BY CAST(ts AS TIMESTAMP) DESC
         LIMIT 2;"
    );
    let rows = duckdb_json(duckdb_bin, &sql)?;
    if rows.len() < 2 {
        return Err(format!("{}: fewer than two samples yet", path.display()));
    }
    let sample = |row: &Value| -> Result<crate::core::SlotsSample, String> {
        let live = row
            .get("live")
            .and_then(Value::as_u64)
            .ok_or_else(|| "slots: unreadable live field".to_string())?;
        let ceiling = row
            .get("ceiling")
            .and_then(Value::as_u64)
            .ok_or_else(|| "slots: unreadable ceiling field".to_string())?;
        let ready = row
            .get("ready")
            .and_then(Value::as_u64)
            .ok_or_else(|| "slots: unreadable ready field".to_string())?;
        let capacity_paused = row
            .get("capacity_paused")
            .and_then(Value::as_u64)
            .unwrap_or(0)
            != 0;
        Ok(crate::core::SlotsSample {
            live,
            ceiling,
            ready,
            capacity_paused,
        })
    };
    // rows[0] is the most recent sample (DESC); the pure function takes (prev, current).
    Ok((sample(&rows[1])?, sample(&rows[0])?))
}

/// Reopens (transitions to REWORK) and beads landed over `window_hours`, plus how many hours
/// of `bead-stage` history exist at all — the caller holds the rework invariant report-only
/// until that history passes 24h (design: "report-only for 24h, then alerting"), since a
/// ratio computed from a few hours of a brand-new series has no baseline behind it yet.
pub fn rework_metrics(rows: &[Value], now: u64, window_hours: f64) -> (u64, u64, f64) {
    let in_window =
        |r: &&Value| applied(r) && ts_secs(r).is_some_and(|t| t >= cutoff(now, window_hours));
    let reopens = rows
        .iter()
        .filter(in_window)
        .filter(|r| to_state(r) == "REWORK")
        .count() as u64;
    let landed = rows
        .iter()
        .filter(in_window)
        .filter(|r| to_state(r) == "LANDED")
        .count() as u64;
    let oldest = rows
        .iter()
        .filter_map(ts_secs)
        .fold(f64::INFINITY, f64::min);
    (reopens, landed, (now as f64 - oldest).max(0.0) / 3600.0)
}

/// How many of the current window's longest dwells a reading names.
const SLOWEST_NAMED: usize = 3;

/// The p90 whole bead stay per lifecycle state: stays that ended in the current window, against
/// those that ended in the `baseline_hours` before it. A state no bead has ever left is absent;
/// the caller reads it as "no history".
pub fn dwell_regression_metrics(
    rows: &[Value],
    now: u64,
    window_hours: f64,
    baseline_hours: f64,
) -> Vec<StateDwell> {
    let window_start = cutoff(now, window_hours);
    let baseline_start = cutoff(now, window_hours + baseline_hours);
    let percentile = |dwells: &[(String, f64)]| {
        percentile_of(dwells, DWELL_REGRESSION_PERCENTILE as f64 / 100.0)
    };
    stays(rows, "bead", &DWELL_REGRESSION_STATES)
        .into_iter()
        .map(|(state, dwells)| {
            let ended = dwells.into_iter().filter(|(left, ..)| *left <= now as f64);
            let (current, baseline) = window_and_baseline(ended, window_start, baseline_start);
            StateDwell {
                state: state.to_string(),
                p90_seconds: percentile(&current),
                n: current.len() as u64,
                baseline_p90_seconds: percentile(&baseline),
                baseline_n: baseline.len() as u64,
                slowest: longest_first(current),
            }
        })
        .collect()
}

#[cfg(test)]
mod backlog_tests {
    use super::*;
    use spira_store::lc_state::Row;

    /// sp-mve9i: the backlog is the beads whose lifecycle row is not terminal.
    #[test_id(tb0atxu)]
    #[test]
    fn the_backlog_is_the_non_terminal_lifecycle_rows() {
        let lc = ["READY", "WORKING", "SUBMITTED", "LANDED", "DROPPED"]
            .iter()
            .enumerate()
            .map(|(i, st)| {
                (
                    format!("sp-{i}"),
                    Row {
                        bead_id: format!("sp-{i}"),
                        state: st.to_string(),
                        ..Default::default()
                    },
                )
            })
            .collect();
        let ids: Vec<String> = (0..6).map(|i| format!("sp-{i}")).collect();
        assert_eq!(backlog_of(&ids, &lc), 3);
    }
}

#[cfg(test)]
mod waiting_tests {
    use super::*;
    use spira_store::lc_state::Row;

    #[test_id(tvcp224)]
    #[test]
    fn only_unlanded_work_with_no_manual_or_ask_hold_is_waiting() {
        let rows: Vec<Row> = [
            ("CERTIFIED", Some("manual")),
            ("SUBMITTED", Some("ask")),
            ("CERTIFIED", None),
            ("IN_DELIVERY", None),
            ("REWORK", None),
            ("LANDED", None),
        ]
        .iter()
        .map(|(state, hold)| Row {
            state: state.to_string(),
            holds: hold.iter().map(|h| h.to_string()).collect(),
            ..Default::default()
        })
        .collect();
        assert_eq!(rows.iter().filter(|r| is_waiting_unheld(r)).count(), 2);
    }
}

#[cfg(test)]
mod held_slots_tests {
    use super::*;

    const AT: u64 = 1_800_000_000;

    fn samples(rows: &[(u64, u64)], now: u64) -> Result<(u64, u64), String> {
        samples_every(60, rows, now)
    }

    fn samples_every(cadence_s: u64, rows: &[(u64, u64)], now: u64) -> Result<(u64, u64), String> {
        let t = testkit::TempDir::new("flow-held-slots");
        for (ts, live) in rows {
            let fields: Vec<_> = [
                format!("live={live}"),
                "ceiling=4".into(),
                "ready=2".into(),
                "capacity_paused=0".into(),
            ]
            .iter()
            .map(|f| tsd::parse_field(f).unwrap())
            .collect();
            let line = tsd::build_row(&tsd::iso_utc(*ts), "host", "slots", &fields).unwrap();
            tsd::append_line(&family_path(t.path(), "slots"), &line).unwrap();
        }
        slots_samples_in_process(t.path(), now, cadence_s)
            .map(|(prev, current)| (prev.live, current.live))
    }

    #[test_id(ti9afwh)]
    #[test]
    fn the_newest_slots_row_names_when_it_will_have_stood_for_both_samples() {
        let t = testkit::TempDir::new("flow-slots-settle");
        let fields: Vec<_> = ["live=1", "ceiling=4", "ready=2", "capacity_paused=0"]
            .iter()
            .map(|f| tsd::parse_field(f).unwrap())
            .collect();
        tsd::append_line(
            &family_path(t.path(), "slots"),
            &tsd::build_row(&tsd::iso_utc(AT), "host", "slots", &fields).unwrap(),
        )
        .unwrap();
        assert_eq!(slots_settle_at(t.path(), AT + 10, 60), Some(AT + 120));
        assert_eq!(slots_settle_at(t.path(), AT + 120, 60), None);
    }

    /// A pass lands one cadence plus its probe time after the last, so a row is only known to
    /// have held once a second cadence has gone by with no newer one.
    #[test_id(t0whrux)]
    #[test]
    fn a_row_is_both_samples_only_once_it_has_stood_past_the_next_pass() {
        let rows = [(AT - 600, 4), (AT, 1)];
        assert_eq!(
            samples(&rows, AT + 90),
            Ok((4, 1)),
            "one blip must not be counted twice"
        );
        assert_eq!(samples(&rows, AT + 120), Ok((1, 1)));
        assert!(
            samples(&[(AT, 1)], AT + 90).is_err(),
            "a single new row is one sample"
        );
        assert_eq!(samples(&[(AT, 1)], AT + 120), Ok((1, 1)));
    }

    #[test_id(ty8zip9)]
    #[test]
    fn the_wait_follows_the_sampling_cadence() {
        let rows = [(AT - 900, 4), (AT, 1)];
        assert_eq!(samples_every(300, &rows, AT + 599), Ok((4, 1)));
        assert_eq!(samples_every(300, &rows, AT + 600), Ok((1, 1)));
    }
}

#[cfg(test)]
mod backlog_sample_tests {
    use super::*;

    #[test_id(t7cqm1z)]
    #[test]
    fn a_backlog_sample_lands_in_the_family_and_is_read_back_by_the_baseline() {
        let t = testkit::TempDir::new("flow-backlog-sample");
        append_backlog_sample(false, t.path(), 99);
        assert!(!tsd::family_path(t.path(), "backlog").exists());
        append_backlog_sample_in_process(t.path(), 1_000_000, 12).unwrap();
        append_backlog_sample_in_process(t.path(), 1_000_060, 4).unwrap();
        let text = std::fs::read_to_string(tsd::family_path(t.path(), "backlog")).unwrap();
        assert_eq!(text.lines().count(), 2, "{text}");
        assert_eq!(
            backlog_baseline_in_process(t.path(), 1_000_100, 1.0).unwrap(),
            8.8,
            "12 held 60 s and 4 held 40 s"
        );
    }

    fn family(samples: &[(u64, u64)]) -> testkit::TempDir {
        let t = testkit::TempDir::new("flow-backlog-series");
        for (at, count) in samples {
            append_backlog_sample_in_process(t.path(), *at, *count).unwrap();
        }
        t
    }

    const DAY: u64 = 86_400;

    #[test_id(t42hzsz)]
    #[test]
    fn a_backlog_that_only_time_turns_into_a_gap_names_the_first_second_it_reads_as_one() {
        let t = family(&[(DAY, 100), (DAY + 36_000, 20), (DAY + 72_000, 60)]);
        let now = DAY + 80_000;
        let gap = |at: u64| 60.0 > 1.25 * backlog_baseline_in_process(t.path(), at, 24.0).unwrap();
        assert!(!gap(now), "positive control: no gap yet");
        let turns = backlog_turns_at(t.path(), now, 24.0, 60)
            .unwrap()
            .expect("the hundreds leave the window and the mean falls");
        assert!(turns > now && gap(turns) && !gap(turns - 1), "{turns}");
        assert_eq!(
            backlog_turns_at(family(&[(DAY, 33)]).path(), now, 24.0, 33).unwrap(),
            None,
            "a count that never moved turns nothing"
        );
    }

    #[test_id(tn172r8)]
    #[test]
    fn a_time_leaves_each_of_its_windows_once_and_a_past_one_is_not_named() {
        assert_eq!(ages_out_next(1_000, [100, 900], &[500, 2_000]), Some(1_401));
        assert_eq!(ages_out_next(1_401, [100, 900], &[500, 2_000]), Some(2_101));
        assert_eq!(ages_out_next(10_000, [100, 900], &[500, 2_000]), None);
    }

    #[test_id(tpzowey)]
    #[test]
    fn a_count_that_holds_still_is_recorded_once_and_again_only_when_the_sample_is_old() {
        let t = family(&[]);
        let wrote: Vec<bool> = (0..1_000u64)
            .map(|i| record_backlog_in_process(t.path(), DAY + i * 5, 33, DAY / 2).unwrap())
            .collect();
        assert_eq!(
            wrote.iter().filter(|w| **w).count(),
            1,
            "a thousand passes five seconds apart at one count"
        );
        assert!(wrote[0]);
        assert!(
            record_backlog_in_process(t.path(), DAY + 5_001, 34, DAY / 2).unwrap(),
            "a changed count is recorded"
        );
        assert!(!record_backlog_in_process(t.path(), DAY + 5_002, 34, DAY / 2).unwrap());
        assert!(
            record_backlog_in_process(t.path(), DAY + 5_001 + DAY / 2, 34, DAY / 2).unwrap(),
            "a sample half a window old is renewed"
        );
    }

    #[test_id(t1vdgjt)]
    #[test]
    fn the_baseline_is_the_same_whether_a_still_count_was_sampled_once_or_every_five_seconds() {
        let sparse = family(&[(DAY, 10), (DAY + 3_600, 40)]);
        let mut every: Vec<(u64, u64)> = (0..720).map(|i| (DAY + i * 5, 10)).collect();
        every.extend((0..720).map(|i| (DAY + 3_600 + i * 5, 40)));
        let dense = family(&every);
        let now = DAY + 7_200;
        let read = |t: &testkit::TempDir| backlog_baseline_in_process(t.path(), now, 24.0).unwrap();
        assert_eq!(read(&sparse), 25.0, "10 for an hour and 40 for an hour");
        assert_eq!(read(&dense), read(&sparse));
    }

    #[test_id(tksk1ru)]
    #[test]
    fn a_count_set_before_the_window_opened_and_unchanged_since_is_the_baseline() {
        let t = family(&[(DAY, 33)]);
        assert_eq!(
            backlog_baseline_in_process(t.path(), DAY * 4, 24.0).unwrap(),
            33.0,
            "one sample three days old still holds"
        );
        let t = family(&[(DAY, 10), (DAY * 4 - 21_600, 50)]);
        assert_eq!(
            backlog_baseline_in_process(t.path(), DAY * 4, 24.0).unwrap(),
            20.0,
            "10 for eighteen hours of the window and 50 for six"
        );
        assert_eq!(
            backlog_baseline_in_process(family(&[]).path(), DAY, 24.0).unwrap(),
            0.0,
            "no sample is no baseline"
        );
        assert_eq!(
            backlog_baseline_in_process(family(&[(DAY, 7)]).path(), DAY, 24.0).unwrap(),
            7.0,
            "a sample taken this instant"
        );
    }
}

#[cfg(test)]
mod recorded_slice {
    use serde_json::Value;
    use std::sync::OnceLock;

    /// The instant of the recorded page; provenance in `tests/fixtures/MANIFEST.md`.
    pub const PAGE: u64 = 1_795_794_263;

    pub fn recorded() -> &'static [Value] {
        static ROWS: OnceLock<Vec<Value>> = OnceLock::new();
        ROWS.get_or_init(|| {
            include_str!("../tests/fixtures/bead-stage-20261127.ndjson")
                .lines()
                .map(|l| serde_json::from_str(l).unwrap())
                .collect()
        })
    }
}

#[cfg(test)]
mod dwell_regression_tests {
    use super::recorded_slice::{recorded, PAGE};
    use super::*;
    use serde_json::json;

    #[test_id(t1i7oi6)]
    #[test]
    fn the_ready_reading_names_the_three_slowest_beads_that_left_inside_the_window() {
        const NOW: u64 = 1_000_000;
        let row = |key: &str, to: &str, seq: u64, ts: u64| json!({"machine": "bead", "key": key, "to_state": to, "seq": seq, "applied": true, "ts": tsd::iso_utc(ts)});
        let mut rows = Vec::new();
        for k in 0..12u64 {
            let (left, dwell) = (NOW - 100, 100 + (k * 5 % 12) * 10);
            rows.push(row(&format!("sp-{k}"), "READY", 2 * k, left - dwell));
            rows.push(row(&format!("sp-{k}"), "WORKING", 2 * k + 1, left));
        }
        let before_window = NOW - 2 * 3600;
        rows.push(row("sp-old", "READY", 100, before_window - 50_000));
        rows.push(row("sp-old", "WORKING", 101, before_window));

        let got = dwell_regression_metrics(&rows, NOW, 1.0, 24.0);
        let ready = got
            .iter()
            .find(|s| s.state == "READY")
            .expect("a READY reading");
        assert_eq!(ready.n, 12);
        assert_eq!(ready.baseline_n, 1);
        assert!((ready.p90_seconds - 199.0).abs() < 1e-9, "{ready:?}");
        assert!(
            (ready.baseline_p90_seconds - 50_000.0).abs() < 1e-9,
            "{ready:?}"
        );
        assert_eq!(
            ready.slowest,
            [
                ("sp-7".to_string(), 210.0),
                ("sp-2".to_string(), 200.0),
                ("sp-9".to_string(), 190.0)
            ]
        );
    }

    fn row(machine: &str, to: &str, seq: u64, ts: u64) -> Value {
        json!({"machine": machine, "key": "b-1", "to_state": to, "seq": seq, "applied": true, "ts": tsd::iso_utc(ts)})
    }

    fn reading<'a>(got: &'a [StateDwell], state: &str) -> &'a StateDwell {
        got.iter().find(|s| s.state == state).unwrap()
    }

    #[test_id(th9t869)]
    #[test]
    fn heartbeats_extend_a_working_stay() {
        let states = [
            "READY",
            "WORKING",
            "WORKING",
            "WORKING",
            "WORKING",
            "SUBMITTED",
        ];
        let rows: Vec<Value> = states
            .iter()
            .zip(0u64..)
            .map(|(to, i)| row("bead", to, i, 100 + 30 * i))
            .collect();
        let got = dwell_regression_metrics(&rows, 250, 1.0, 24.0);
        let working = reading(&got, "WORKING");
        assert_eq!(working.n, 1, "{working:?}");
        assert_eq!(working.slowest, [("b-1".to_string(), 120.0)]);
    }

    #[test_id(tmaq65o)]
    #[test]
    fn delivery_rows_sharing_the_key_do_not_cut_a_bead_stay() {
        let rows = [
            row("bead", "SUBMITTED", 1, 100),
            row("bead", "IN_DELIVERY", 2, 200),
            row("delivery", "QUEUED", 3, 300),
            row("delivery", "BATCHED", 4, 400),
            row("bead", "LANDED", 5, 900),
        ];
        let got = dwell_regression_metrics(&rows, 900, 1.0, 24.0);
        let delivery = reading(&got, "IN_DELIVERY");
        assert_eq!(delivery.n, 1, "{delivery:?}");
        assert_eq!(delivery.slowest, [("b-1".to_string(), 700.0)]);
        assert!(
            got.iter()
                .all(|s| s.state != "QUEUED" && s.state != "BATCHED"),
            "{got:?}"
        );
    }

    #[test_id(tm4ocix)]
    #[test]
    fn a_stay_that_ends_after_now_is_in_neither_sample() {
        let rows = [
            row("bead", "WORKING", 1, 100),
            row("bead", "SUBMITTED", 2, 500),
        ];
        let got = dwell_regression_metrics(&rows, 400, 1.0, 24.0);
        let working = reading(&got, "WORKING");
        assert_eq!((working.n, working.baseline_n), (0, 0), "{working:?}");
    }

    #[test_id(t08aul2)]
    #[test]
    fn the_recorded_slice_reads_whole_working_stays() {
        let got = dwell_regression_metrics(recorded(), PAGE, 0.5, 24.0);
        let working = reading(&got, "WORKING");
        assert_eq!(
            (working.baseline_n, working.baseline_p90_seconds.round()),
            (324, 3376.0),
            "{working:?}"
        );
    }
}

#[cfg(test)]
mod dwell_tests {
    use super::recorded_slice::{recorded, PAGE};
    use super::*;
    use crate::core::{dwell_key, dwell_raw, DwellObserved};
    use reconciler_engine::core::RawStatus;
    use serde_json::json;

    fn judged(rows: &[Value]) -> Vec<(DwellReading, RawStatus)> {
        dwell_metrics(rows, PAGE, 0.5, 24.0)
            .into_iter()
            .map(|d| {
                let observed = DwellObserved {
                    p95_seconds: d.p95_seconds,
                    n: d.n,
                    slowest: d.slowest.clone(),
                };
                let raw = dwell_raw(
                    &observed,
                    None,
                    (d.baseline_n > 0).then_some(d.baseline_p95_seconds),
                );
                (d, raw)
            })
            .collect()
    }

    fn gaps(judged: &[(DwellReading, RawStatus)]) -> Vec<&(DwellReading, RawStatus)> {
        judged
            .iter()
            .filter(|(_, raw)| *raw != RawStatus::Satisfied)
            .collect()
    }

    /// The recording with every SUBMITTED stay that ended in the window made `factor` times as long,
    /// each bead's later rows moving with it.
    fn with_a_slowed_gate(factor: u64) -> Vec<Value> {
        let mut rows = recorded().to_vec();
        let mut beads: std::collections::HashMap<&str, Vec<usize>> = Default::default();
        for (i, r) in recorded()
            .iter()
            .enumerate()
            .filter(|(_, r)| machine(r) == "bead")
        {
            beads
                .entry(tsd::query::text(r, "key").unwrap())
                .or_default()
                .push(i);
        }
        for mut ix in beads.into_values() {
            ix.sort_by(|a, b| seq(&recorded()[*a]).total_cmp(&seq(&recorded()[*b])));
            let (mut held, mut since, mut shift) = ("", 0.0, 0.0);
            for i in ix {
                let r = &recorded()[i];
                let t = ts_secs(r).unwrap();
                if applied(r) && to_state(r) != held {
                    if held == "SUBMITTED" && t >= cutoff(PAGE, 0.5) {
                        shift += (factor - 1) as f64 * (t - since);
                    }
                    (held, since) = (to_state(r), t);
                }
                if shift > 0.0 {
                    rows[i]["ts"] = tsd::iso_utc((t + shift) as u64).into();
                }
            }
        }
        rows
    }

    #[test_id(ttsirn3)]
    #[test]
    fn the_recorded_morning_reads_no_dwell_gap_in_any_state() {
        let got = judged(recorded());
        assert_eq!(got.len(), 10);
        assert!(gaps(&got).is_empty(), "{:?}", gaps(&got));
        let submitted = got
            .iter()
            .find(|(d, _)| d.machine == "bead" && d.state == "SUBMITTED")
            .unwrap();
        assert_eq!(
            submitted.0.n, 5,
            "positive control: the window holds gate stays"
        );
    }

    fn row(key: &str, to: &str, seq: u64, ts: u64) -> Value {
        json!({"machine": "bead", "key": key, "to_state": to, "seq": seq, "applied": true, "ts": tsd::iso_utc(ts)})
    }

    fn reading<'a>(got: &'a [DwellReading], state: &str) -> &'a DwellReading {
        got.iter()
            .find(|d| d.machine == "bead" && d.state == state)
            .unwrap()
    }

    #[test_id(tz3z8sl)]
    #[test]
    fn a_slowed_gate_gaps_on_bead_submitted_and_on_nothing_else() {
        let slowed = judged(&with_a_slowed_gate(4));
        let found = gaps(&slowed);
        assert_eq!(found.len(), 1, "{found:?}");
        let (d, RawStatus::Gap { desired, .. }) = found[0] else {
            panic!("expected a gap, got {found:?}")
        };
        assert_eq!(dwell_key(&d.machine, &d.state), "flow:dwell:bead:submitted");
        assert!((975.0..985.0).contains(&d.baseline_p95_seconds), "{d:?}");
        assert!(
            desired.contains(&format!(
                "2x the trailing baseline p95 {:.0}s",
                d.baseline_p95_seconds
            )),
            "{desired}"
        );
        let doubled = judged(&with_a_slowed_gate(2));
        assert!(gaps(&doubled).is_empty(), "{:?}", gaps(&doubled));
    }

    #[test_id(tzu52nz)]
    #[test]
    fn a_heartbeat_continues_a_stay() {
        let rows = [
            row("b-1", "WORKING", 1, 100),
            row("b-1", "WORKING", 2, 200),
            row("b-1", "WORKING", 3, 300),
            row("b-1", "SUBMITTED", 4, 400),
        ];
        let got = dwell_metrics(&rows, 400, 1.0, 24.0);
        let working = reading(&got, "WORKING");
        assert_eq!((working.n, working.p95_seconds), (1, 300.0));
        assert_eq!(working.slowest, [("b-1".to_string(), 300.0)]);
    }

    #[test_id(ta36u36)]
    #[test]
    fn the_baseline_excludes_the_window_it_judges() {
        const NOW: u64 = 1_000_000;
        let mut rows = Vec::new();
        let older_than_the_baseline = (NOW - 25 * 3600, 5000);
        for (k, (left, secs)) in [
            older_than_the_baseline,
            (NOW - 7200, 100),
            (NOW - 7000, 100),
            (NOW - 600, 1000),
            (NOW - 500, 1000),
        ]
        .into_iter()
        .enumerate()
        {
            rows.push(row(
                &format!("b-{k}"),
                "SUBMITTED",
                2 * k as u64,
                left - secs,
            ));
            rows.push(row(&format!("b-{k}"), "CERTIFIED", 2 * k as u64 + 1, left));
        }
        let got = dwell_metrics(&rows, NOW, 0.5, 24.0);
        let d = reading(&got, "SUBMITTED");
        assert_eq!((d.n, d.baseline_n, d.baseline_p95_seconds), (2, 2, 100.0));
        let raw = dwell_raw(
            &DwellObserved {
                p95_seconds: d.p95_seconds,
                n: d.n,
                slowest: d.slowest.clone(),
            },
            None,
            Some(d.baseline_p95_seconds),
        );
        assert!(matches!(raw, RawStatus::Gap { .. }), "{raw:?}");
    }

    const AT: u64 = 1_000_000;

    /// One bead's recorded rows as (seconds after `AT`, to_state, event, hold_kind).
    fn lived(key: &str, steps: &[(u64, &str, &str, Option<&str>)]) -> Vec<Value> {
        steps
            .iter()
            .zip(0u64..)
            .map(|(&(at, to, event, kind), seq)| {
                let mut r = row(key, to, seq, AT + at);
                r["event"] = event.into();
                if let Some(kind) = kind {
                    r["hold_kind"] = kind.into();
                }
                r
            })
            .collect()
    }

    /// READY (or `state`) entered at `AT`, one hold of `kind` from +60 lifted by `lift` at
    /// +400000, claimed at +400100: 160 s of it unheld.
    fn held_stay(state: &str, kind: Option<&str>, lift: &str) -> Vec<Value> {
        lived(
            "b-1",
            &[
                (0, state, "Release", None),
                (60, state, "Hold", kind),
                (400_000, state, lift, kind.filter(|_| lift == "Unhold")),
                (400_100, "WORKING", "Claim", None),
            ],
        )
    }

    fn whole_window(rows: &[Value], state: &str) -> (u64, f64, Vec<(String, f64)>) {
        let got = dwell_metrics(rows, AT + 500_000, 200.0, 24.0);
        let d = reading(&got, state);
        (d.n, d.p95_seconds, d.slowest.clone())
    }

    fn one_stay(secs: f64) -> (u64, f64, Vec<(String, f64)>) {
        (1, secs, vec![("b-1".to_string(), secs)])
    }

    #[test_id(t4z5gzl)]
    #[test]
    fn a_manually_held_ready_stay_counts_only_its_unheld_seconds() {
        let rows = held_stay("READY", Some("manual"), "Unhold");
        assert_eq!(whole_window(&rows, "READY"), one_stay(160.0));
    }

    #[test_id(tqz1ypb)]
    #[test]
    fn a_ready_stay_waiting_on_an_answer_counts_only_its_unheld_seconds() {
        for lift in ["Reply", "AskWithdrawn"] {
            let rows = held_stay("READY", Some("ask"), lift);
            assert_eq!(whole_window(&rows, "READY"), one_stay(160.0), "{lift}");
        }
    }

    #[test_id(tmkh58i)]
    #[test]
    fn overlapping_holds_are_subtracted_once() {
        let rows = lived(
            "b-1",
            &[
                (0, "READY", "Release", None),
                (100, "READY", "Hold", Some("manual")),
                (200, "READY", "Hold", Some("ask")),
                (300, "READY", "Unhold", Some("manual")),
                (400, "READY", "Reply", None),
                (450, "WORKING", "Claim", None),
            ],
        );
        assert_eq!(whole_window(&rows, "READY"), one_stay(150.0));
    }

    #[test_id(tlg7u2n)]
    #[test]
    fn a_manually_held_rework_stay_counts_only_its_unheld_seconds() {
        let rows = held_stay("REWORK", Some("manual"), "Unhold");
        assert_eq!(whole_window(&rows, "REWORK"), one_stay(160.0));
    }

    #[test_id(tdf5kbk)]
    #[test]
    fn a_hold_still_in_force_when_a_stay_opens_is_not_counted_in_it() {
        let rows = lived(
            "b-1",
            &[
                (0, "WORKING", "Claim", None),
                (10, "WORKING", "Hold", Some("manual")),
                (20, "REWORK", "Release", None),
                (500, "REWORK", "Unhold", Some("manual")),
                (530, "WORKING", "Claim", None),
            ],
        );
        assert_eq!(whole_window(&rows, "REWORK"), one_stay(30.0));
    }

    #[test_id(tbz9bds)]
    #[test]
    fn a_hold_ends_with_the_bead_it_was_on() {
        let rows = lived(
            "b-1",
            &[
                (0, "WORKING", "Claim", None),
                (10, "WORKING", "Hold", Some("manual")),
                (20, "LANDED", "FastForward", None),
                (30, "REWORK", "Unland", None),
                (130, "WORKING", "Claim", None),
            ],
        );
        assert_eq!(whole_window(&rows, "REWORK"), one_stay(100.0));
    }

    #[test_id(tmkohov)]
    #[test]
    fn a_hold_of_unrecorded_kind_is_lifted_by_an_answer_or_a_withdrawal() {
        for lift in ["Reply", "AskWithdrawn"] {
            let rows = held_stay("READY", None, lift);
            assert_eq!(whole_window(&rows, "READY"), one_stay(160.0), "{lift}");
        }
    }

    #[test_id(ts62wqr)]
    #[test]
    fn a_hold_of_unrecorded_kind_ends_with_its_stay() {
        let rows = lived(
            "b-1",
            &[
                (0, "SUBMITTED", "Submit", None),
                (10, "SUBMITTED", "Hold", None),
                (20, "REWORK", "GateRed", None),
                (120, "WORKING", "Claim", None),
            ],
        );
        assert_eq!(whole_window(&rows, "REWORK"), one_stay(100.0));
    }

    #[test_id(tag8bie)]
    #[test]
    fn a_wait_or_poison_hold_and_a_held_working_stay_count_in_full() {
        for (state, kind, lift) in [
            ("READY", "wait", "Unhold"),
            ("READY", "poison", "Unhold"),
            ("WORKING", "ask", "Reply"),
        ] {
            let mut rows = held_stay(state, Some(kind), lift);
            rows[3]["to_state"] = "SUBMITTED".into();
            assert_eq!(
                whole_window(&rows, state),
                one_stay(400_100.0),
                "{state} {kind}"
            );
        }
    }

    #[test_id(t6xcv6u)]
    #[test]
    fn a_held_stay_in_the_baseline_sample_counts_only_its_unheld_seconds() {
        let got = dwell_metrics(
            &held_stay("READY", Some("manual"), "Unhold"),
            AT + 400_100 + 7200,
            1.0,
            200.0,
        );
        let d = reading(&got, "READY");
        assert_eq!((d.n, d.baseline_n, d.baseline_p95_seconds), (0, 1, 160.0));
    }

    #[test_id(t7i98y7)]
    #[test]
    fn the_regression_reading_counts_only_unheld_seconds() {
        let got = dwell_regression_metrics(
            &held_stay("READY", Some("manual"), "Unhold"),
            AT + 500_000,
            200.0,
            24.0,
        );
        let ready = got.iter().find(|s| s.state == "READY").unwrap();
        assert_eq!(
            (ready.n, ready.p90_seconds, ready.slowest.clone()),
            one_stay(160.0)
        );
    }

    #[test_id(ti338i2)]
    #[test]
    fn releasing_a_batch_held_before_hold_kinds_were_exported_reads_no_ready_gap() {
        const NOW: u64 = AT + 600_000;
        let mut rows = Vec::new();
        for k in 0..8u64 {
            let left = 600_000 - 7200 - k * 100;
            rows.extend(lived(
                &format!("b-{k}"),
                &[
                    (left - 600, "READY", "Release", None),
                    (left, "WORKING", "Claim", None),
                ],
            ));
        }
        for (k, secs) in [472_028u64, 471_679, 470_500, 331_000]
            .into_iter()
            .enumerate()
        {
            let left = 600_000 - 100 - k as u64;
            rows.extend(lived(
                &format!("held-{k}"),
                &[
                    (left - secs, "READY", "Release", None),
                    (left - secs + 30, "READY", "Hold", None),
                    (left - 200, "READY", "Unhold", None),
                    (left, "WORKING", "Claim", None),
                ],
            ));
        }
        let got = dwell_metrics(&rows, NOW, 0.5, 24.0);
        let d = reading(&got, "READY");
        assert_eq!((d.n, d.baseline_n), (4, 8), "{d:?}");
        let raw = reconciler_pure::flow::dwell_raw(
            &DwellObserved {
                p95_seconds: d.p95_seconds,
                n: d.n,
                slowest: d.slowest.clone(),
            },
            None,
            Some(d.baseline_p95_seconds),
        );
        assert_eq!(raw, RawStatus::Satisfied, "{d:?}");
    }
}

#[cfg(test)]
mod held_rows_tests {
    use super::*;
    use spira_otel::fixture::FakeStore;

    const NOW: u64 = 1_800_000_000;

    fn push(store: &FakeStore, family: &str, at: u64, key: &str) {
        let fields = [
            ("machine".to_string(), Value::from("bead")),
            ("key".to_string(), Value::from(key)),
            ("pass".to_string(), Value::from(key)),
            ("secs".to_string(), Value::from(5)),
        ];
        tsd::store::Pusher::new(Some(store.addr().to_string()))
            .push(family, &tsd::iso_utc(at), &fields)
            .unwrap();
    }

    #[test_id(t6hxv9a)]
    #[test]
    fn a_second_stage_read_asks_only_past_the_newest_row_held_and_holds_each_row_once() {
        let store = FakeStore::start();
        push(&store, "bead-stage", NOW - 90_000, "sp-old");
        push(&store, "bead-stage", NOW - 5_000, "sp-new");
        let first = stage_rows(Some(store.addr())).unwrap();
        assert_eq!(first.len(), 2);
        assert_eq!(
            *stage_rows(Some(store.addr())).unwrap(),
            *first,
            "nothing new is the same rows"
        );
        push(&store, "bead-stage", NOW - 10, "sp-later");
        let grown = stage_rows(Some(store.addr())).unwrap();
        assert_eq!(
            grown
                .iter()
                .filter_map(|r| tsd::query::text(r, "key"))
                .collect::<Vec<_>>(),
            ["sp-old", "sp-new", "sp-later"]
        );
        let behind = (NOW - 5_000 - LATE_ROW_SECS) as i64;
        assert_eq!(
            store.export_starts(),
            [0, behind, behind],
            "the whole retention once, then only past the newest held"
        );
    }
}
