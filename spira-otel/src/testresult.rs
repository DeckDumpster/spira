//! The one definition of the `test.result` event: one record per test a run executed. Every
//! producer builds its attributes here, and every query over it is built here.

use std::collections::BTreeMap;

use serde_json::Value;

use crate::logs::Attr;
use crate::vlogs::{number, quote, Logs, LogsError};

pub const EVENT: &str = "test.result";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tier {
    Unit,
    Integration,
    /// A shell-suite case.
    Suite,
}

impl Tier {
    pub fn as_str(self) -> &'static str {
        match self {
            Tier::Unit => "unit",
            Tier::Integration => "integration",
            Tier::Suite => "suite",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    Pass,
    Fail,
    Timeout,
    Skipped,
}

impl Outcome {
    pub fn as_str(self) -> &'static str {
        match self {
            Outcome::Pass => "pass",
            Outcome::Fail => "fail",
            Outcome::Timeout => "timeout",
            Outcome::Skipped => "skipped",
        }
    }
}

#[derive(Clone, Debug)]
pub struct Result {
    /// Empty for a test without an id.
    pub test_id: String,
    pub name: String,
    pub crate_name: String,
    pub tier: Tier,
    /// Equal while nothing the test's crate builds from changes; empty when it could not be read.
    pub input_hash: String,
    pub outcome: Outcome,
    pub duration_ms: u64,
    pub runner: String,
    pub load1: Option<f64>,
    pub source: &'static str,
    pub gate: String,
    pub bead: String,
    pub repo: String,
    pub tree: String,
    /// The round's batch id and member beads; empty outside a round, and then not sent.
    pub round: String,
    pub members: Vec<String>,
}

pub fn attrs(r: &Result) -> Vec<(String, Attr)> {
    let s = |v: &str| Attr::Str(v.to_string());
    let mut out: Vec<(String, Attr)> = [
        ("test_id", s(&r.test_id)),
        ("name", s(&r.name)),
        ("crate", s(&r.crate_name)),
        ("tier", s(r.tier.as_str())),
        ("input_hash", s(&r.input_hash)),
        ("outcome", s(r.outcome.as_str())),
        (
            "duration_ms",
            Attr::Int(i64::try_from(r.duration_ms).unwrap_or(i64::MAX)),
        ),
        ("runner", s(&r.runner)),
        ("source", s(r.source)),
        ("gate", s(&r.gate)),
        ("bead", s(&r.bead)),
        ("repo", s(&r.repo)),
        ("tree", s(&r.tree)),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_string(), v))
    .collect();
    if !r.round.is_empty() {
        out.push(("round".to_string(), s(&r.round)));
    }
    if !r.members.is_empty() {
        out.push(("members".to_string(), Attr::Strs(r.members.clone())));
    }
    out.extend(r.load1.map(|l| ("load1".to_string(), Attr::Float(l))));
    out
}

/// One case of a run's `results.jsonl`.
#[derive(Clone, Debug)]
pub struct SuiteCase {
    pub test_id: String,
    pub name: String,
    pub outcome: Outcome,
    pub duration_ms: u64,
}

/// The cases of a `results.jsonl`. `(verdict)` rows are the retry classifier's, not tests, and a
/// row with no suite or no case names nothing.
pub fn suite_results(jsonl: &str) -> Vec<SuiteCase> {
    jsonl
        .lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .filter_map(|row| {
            let (suite, case) = (row["suite"].as_str()?, row["case"].as_str()?);
            if suite.is_empty() || case.is_empty() || case == "(verdict)" {
                return None;
            }
            Some(SuiteCase {
                test_id: format!("{suite}::{case}"),
                name: case.to_string(),
                outcome: match row["status"].as_str().unwrap_or_default() {
                    "pass" => Outcome::Pass,
                    "skip" | "unreached" | "bail" => Outcome::Skipped,
                    _ => Outcome::Fail,
                },
                duration_ms: (row["seconds"].as_f64().unwrap_or(0.0) * 1000.0).round() as u64,
            })
        })
        .collect()
}

/// A test that both passed and went red on one input.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Flip {
    pub test_id: String,
    pub name: String,
    pub crate_name: String,
    pub input_hash: String,
    pub passes: u64,
    /// `fail` and `timeout` together.
    pub fails: u64,
    pub first_seen: String,
    pub last_seen: String,
}

/// One test's verdicts over every input; a skip is not a run.
#[derive(Clone, Debug, PartialEq)]
pub struct Rate {
    pub test_id: String,
    pub name: String,
    pub crate_name: String,
    pub runs: u64,
    pub reds: u64,
    pub rate: f64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Summary {
    /// Distinct tests with a record.
    pub tests: u64,
    /// Distinct tests with a `fail` or `timeout`.
    pub red: u64,
    /// The test of the longest single run, and its milliseconds.
    pub slowest: Option<(String, u64)>,
}

fn window(window_secs: u64) -> String {
    format!("_time:{window_secs}s _msg:\"{EVENT}\"")
}

/// Only a test that went red can have flipped, so the store narrows to those before it groups:
/// every test's groups are too large an answer for one call.
pub fn flips_query(window_secs: u64) -> String {
    let all = window(window_secs);
    format!("{all} test_id:* test_id:in({all} outcome:in(fail,timeout) | fields test_id) | stats by (test_id, input_hash, outcome, name, crate) count() n, min(_time) first, max(_time) last")
}

pub fn rates_query(window_secs: u64, test: Option<&str>) -> String {
    let one = test.map(|t| format!(":={}", quote(t)));
    format!(
        "{} test_id{} | stats by (test_id, outcome, name, crate) count() n, max(_time) last",
        window(window_secs),
        one.as_deref().unwrap_or(":*")
    )
}

fn counts_query(window_secs: u64) -> String {
    format!("{} test_id:* | stats count_uniq(test_id) tests, count_uniq(test_id) if (outcome:in(fail,timeout)) red", window(window_secs))
}

fn slowest_query(window_secs: u64) -> String {
    format!(
        "{} test_id:* | stats by (test_id) max(duration_ms) ms | sort by (ms desc) limit 1",
        window(window_secs)
    )
}

const FIRST_PROBE_SECS: u64 = 3600;
const PROBE_GROWTH: u64 = 4;

/// The windows the newest round is looked for in, each wider than the last; the last is the retention.
fn probe_windows(retention_secs: u64) -> Vec<u64> {
    let mut out = vec![];
    let mut w = FIRST_PROBE_SECS;
    while w < retention_secs {
        out.push(w);
        w *= PROBE_GROWTH;
    }
    out.push(retention_secs);
    out
}

/// How long before its newest passing record a round's records can start: they ship together.
const ROUND_SPAN_SECS: i64 = 3 * 3600;

/// The round and time of the newest passing record the rounds shipped in the last `window_secs`.
pub fn newest_round_query(window_secs: u64) -> String {
    format!(
        "{} source:round outcome:pass round:* | sort by (_time desc) limit 1 | fields round, _time",
        window(window_secs)
    )
}

/// The newest passing record of each test one round ran, read in the round's own hours: the run
/// time of a test on the landing ref. `newest` is the round's newest record's epoch second.
pub fn landing_query(newest: i64, round: &str) -> String {
    format!(
        "_time:[{}, {}] _msg:\"{EVENT}\" source:round outcome:pass round:={} | stats by (test_id, crate, name) row_max(_time, duration_ms) newest",
        rfc3339(newest - ROUND_SPAN_SECS),
        rfc3339(newest + 1),
        quote(round)
    )
}

fn rfc3339(epoch: i64) -> String {
    let (y, m, d) = crate::civil(epoch.div_euclid(86_400));
    let rest = epoch.rem_euclid(86_400);
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z",
        rest / 3600,
        rest % 3600 / 60,
        rest % 60
    )
}

/// The epoch second of an RFC 3339 UTC stamp such as `2026-12-10T06:05:34.5Z`.
fn epoch_of(stamp: &str) -> std::result::Result<i64, LogsError> {
    let bad = || LogsError::Malformed(format!("not an RFC 3339 UTC time: {stamp:?}"));
    let (date, time) = stamp
        .trim_end_matches('Z')
        .split_once('T')
        .ok_or_else(bad)?;
    let num = |s: Option<&str>| s.and_then(|v| v.split('.').next()?.parse::<i64>().ok());
    let mut d = date.split('-');
    let (y, m, day) = (num(d.next()), num(d.next()), num(d.next()));
    let mut t = time.split(':');
    let (h, mi, sec) = (num(t.next()), num(t.next()), num(t.next()));
    let (Some(y), Some(m), Some(day), Some(h), Some(mi), Some(sec)) = (y, m, day, h, mi, sec)
    else {
        return Err(bad());
    };
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    Ok((era * 146_097 + doe - 719_468) * 86_400 + h * 3600 + mi * 60 + sec)
}

/// A test's key in [`Logs::landing_times`]: its id, or its crate and name when it has none.
pub fn landing_key(test_id: &str, crate_name: &str, name: &str) -> String {
    if test_id.is_empty() {
        format!("{crate_name} {name}")
    } else {
        test_id.to_string()
    }
}

fn field<'a>(row: &'a Value, key: &str) -> std::result::Result<&'a str, LogsError> {
    row.get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| LogsError::Malformed(format!("row has no {key}")))
}

/// A record without the field groups under no value.
fn label(row: &Value, key: &str) -> String {
    row.get(key)
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string()
}

fn red(outcome: &str) -> std::result::Result<Option<bool>, LogsError> {
    match outcome {
        "pass" => Ok(Some(false)),
        "fail" | "timeout" => Ok(Some(true)),
        "skipped" => Ok(None),
        other => Err(LogsError::Malformed(format!("unknown outcome {other:?}"))),
    }
}

/// An RFC 3339 UTC stamp as a sort key: without its `Z`, a whole second sorts before its fractions.
fn when(stamp: &str) -> &str {
    stamp.trim_end_matches('Z')
}

/// Passes, reds, and the name and crate of the newest record, over one key's groups.
#[derive(Default)]
struct Seen {
    passes: u64,
    reds: u64,
    first: String,
    last: String,
    name: String,
    crate_name: String,
}

impl Seen {
    fn add(
        &mut self,
        row: &Value,
        is_red: bool,
        first: Option<&str>,
    ) -> std::result::Result<(), LogsError> {
        let n = number(row, "n")?;
        if is_red {
            self.reds += n;
        } else {
            self.passes += n;
        }
        if let Some(first) = first {
            if self.first.is_empty() || when(first) < when(&self.first) {
                self.first = first.to_string();
            }
        }
        let last = field(row, "last")?;
        if self.last.is_empty() || when(last) > when(&self.last) {
            self.last = last.to_string();
            self.name = label(row, "name");
            self.crate_name = label(row, "crate");
        }
        Ok(())
    }
}

impl Logs {
    /// The flips of the last `window_secs`. A record with no test id names no test, and one with
    /// no input hash cannot be shown to share an input with another.
    pub fn flips(&self, window_secs: u64) -> std::result::Result<Vec<Flip>, LogsError> {
        let mut seen: BTreeMap<(String, String), Seen> = BTreeMap::new();
        for row in self.rows(&flips_query(window_secs))? {
            let (id, hash, first) = (
                field(&row, "test_id")?,
                label(&row, "input_hash"),
                field(&row, "first")?,
            );
            let Some(is_red) = red(field(&row, "outcome")?)? else {
                continue;
            };
            if id.is_empty() || hash.is_empty() {
                continue;
            }
            seen.entry((id.to_string(), hash))
                .or_default()
                .add(&row, is_red, Some(first))?;
        }
        Ok(seen
            .into_iter()
            .filter(|(_, s)| s.passes > 0 && s.reds > 0)
            .map(|((test_id, input_hash), s)| Flip {
                test_id,
                name: s.name,
                crate_name: s.crate_name,
                input_hash,
                passes: s.passes,
                fails: s.reds,
                first_seen: s.first,
                last_seen: s.last,
            })
            .collect())
    }

    /// Each test's runs and reds over the last `window_secs`, worst failure rate first.
    pub fn rates(
        &self,
        window_secs: u64,
        test: Option<&str>,
    ) -> std::result::Result<Vec<Rate>, LogsError> {
        let mut seen: BTreeMap<String, Seen> = BTreeMap::new();
        for row in self.rows(&rates_query(window_secs, test))? {
            let id = field(&row, "test_id")?;
            let Some(is_red) = red(field(&row, "outcome")?)? else {
                continue;
            };
            if !id.is_empty() {
                seen.entry(id.to_string())
                    .or_default()
                    .add(&row, is_red, None)?;
            }
        }
        let mut out: Vec<Rate> = seen
            .into_iter()
            .map(|(test_id, s)| {
                let runs = s.passes + s.reds;
                Rate {
                    test_id,
                    name: s.name,
                    crate_name: s.crate_name,
                    runs,
                    reds: s.reds,
                    rate: s.reds as f64 / runs as f64,
                }
            })
            .collect();
        out.sort_by(|a, b| {
            b.rate
                .total_cmp(&a.rate)
                .then(b.reds.cmp(&a.reds))
                .then_with(|| a.test_id.cmp(&b.test_id))
        });
        Ok(out)
    }

    /// Each test's run time in milliseconds in the newest round that passed tests within the last
    /// `retention_secs`, keyed by [`landing_key`]. The round is looked for in growing windows, so
    /// the store reads what a round's age needs, and its records alone are then grouped.
    pub fn landing_times(
        &self,
        retention_secs: u64,
    ) -> std::result::Result<BTreeMap<String, u64>, LogsError> {
        let mut found = None;
        for w in probe_windows(retention_secs) {
            if let Some(row) = self.rows(&newest_round_query(w))?.first() {
                found = Some((
                    epoch_of(field(row, "_time")?)?,
                    field(row, "round")?.to_string(),
                ));
                break;
            }
        }
        let (newest, round) = found.ok_or_else(|| {
            LogsError::Malformed(format!(
                "no round shipped a passing test.result in the last {retention_secs}s"
            ))
        })?;
        let mut out = BTreeMap::new();
        for row in self.rows(&landing_query(newest, &round))? {
            let newest = field(&row, "newest")?;
            let newest: Value = serde_json::from_str(newest)
                .map_err(|e| LogsError::Malformed(format!("newest: {e}")))?;
            let ms = match &newest["duration_ms"] {
                Value::String(s) => s.parse::<u64>().ok(),
                v => v.as_u64(),
            }
            .ok_or_else(|| LogsError::Malformed("newest has no duration_ms".into()))?;
            let key = landing_key(
                &label(&row, "test_id"),
                &label(&row, "crate"),
                &label(&row, "name"),
            );
            out.insert(key, ms);
        }
        if out.is_empty() {
            return Err(LogsError::Malformed(format!(
                "round {round} answered no passing test"
            )));
        }
        Ok(out)
    }

    /// Whether any record arrived in the last `window_secs`; the store stops at the first.
    pub fn has_test_result(&self, window_secs: u64) -> std::result::Result<bool, LogsError> {
        Ok(!self
            .rows(&format!("{} | limit 1", window(window_secs)))?
            .is_empty())
    }

    /// The headline counts of the last `window_secs`, computed by the store.
    pub fn test_summary(&self, window_secs: u64) -> std::result::Result<Summary, LogsError> {
        let counts = self.rows(&counts_query(window_secs))?;
        let counts = counts
            .first()
            .ok_or_else(|| LogsError::Malformed("a count answered no row".into()))?;
        let longest = self.rows(&slowest_query(window_secs))?;
        let slowest = longest
            .first()
            .map(|r| Ok::<_, LogsError>((field(r, "test_id")?.to_string(), number(r, "ms")?)))
            .transpose()?;
        Ok(Summary {
            tests: number(counts, "tests")?,
            red: number(counts, "red")?,
            slowest,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vlogs::fake::{FakeLogs, Script};

    fn round_rows() -> String {
        [
            r#"{"test_id":"tm1a9x4","crate":"queue","name":"a::tm1a9x4","newest":"{\"duration_ms\":\"2500\"}"}"#,
            r#"{"test_id":"","crate":"queue","name":"b::no_id","newest":"{\"duration_ms\":\"40\"}"}"#,
        ]
        .join("\n")
    }

    const NEWEST: &str = r#"{"round":"b7","_time":"2026-12-10T06:05:34.5Z"}"#;
    const NEWEST_AT: i64 = 1_796_882_734;

    fn ok(body: &str) -> Script {
        Script {
            status: 200,
            body: body.into(),
            hang: false,
        }
    }

    #[test_id(t3iezmu)]
    #[test]
    fn a_tests_landing_time_is_its_newest_passing_round_record_keyed_by_id_or_crate_and_name() {
        let fake = FakeLogs::start();
        fake.answer("limit 1", ok(NEWEST));
        fake.answer("round:=\"b7\"", ok(&round_rows()));
        let got = Logs::new(&fake.url()).unwrap().landing_times(3600).unwrap();
        assert_eq!(got.len(), 2, "{got:?}");
        assert_eq!(got["tm1a9x4"], 2500);
        assert_eq!(got["queue b::no_id"], 40);
        let queries = fake.queries();
        assert_eq!(queries[0], newest_round_query(3600));
        assert_eq!(queries[1], landing_query(NEWEST_AT, "b7"));
        assert!(queries[1].contains("row_max(_time, duration_ms)"));
    }

    #[test_id(tn7xq3b)]
    #[test]
    fn a_rounds_hours_are_a_window_of_stamps_that_read_back_to_the_same_second() {
        assert_eq!(epoch_of("2026-12-10T06:05:34.5Z").unwrap(), NEWEST_AT);
        assert_eq!(rfc3339(NEWEST_AT), "2026-12-10T06:05:34Z");
        assert_eq!(
            landing_query(NEWEST_AT, "b7"),
            "_time:[2026-12-10T03:05:34Z, 2026-12-10T06:05:35Z] _msg:\"test.result\" source:round outcome:pass round:=\"b7\" | stats by (test_id, crate, name) row_max(_time, duration_ms) newest"
        );
        assert!(epoch_of("yesterday").is_err());
    }

    #[test_id(tw5c8nr)]
    #[test]
    fn a_newest_round_that_cannot_be_found_is_an_error_and_never_an_empty_set() {
        let none = FakeLogs::start();
        let err = Logs::new(&none.url())
            .unwrap()
            .landing_times(86_400)
            .unwrap_err();
        assert!(err.to_string().contains("no round shipped"), "{err}");
        let down = FakeLogs::start();
        down.answer(
            "limit 1",
            Script {
                status: 503,
                body: "busy".into(),
                hang: false,
            },
        );
        let err = Logs::new(&down.url())
            .unwrap()
            .landing_times(86_400)
            .unwrap_err();
        assert!(matches!(err, LogsError::Status(503, _)), "{err}");
        let empty = FakeLogs::start();
        empty.answer("limit 1", ok(NEWEST));
        let err = Logs::new(&empty.url())
            .unwrap()
            .landing_times(86_400)
            .unwrap_err();
        assert!(
            err.to_string().contains("answered no passing test"),
            "{err}"
        );
    }

    fn group(id: &str, hash: &str, outcome: &str, n: u32, first: &str, last: &str) -> String {
        format!(
            r#"{{"test_id":"{id}","input_hash":"{hash}","outcome":"{outcome}","name":"a::{id}","crate":"queue","n":"{n}","first":"{first}","last":"{last}"}}"#
        )
    }

    fn two_runs() -> FakeLogs {
        let (a, b) = ("2026-11-27T01:00:00.5Z", "2026-11-27T02:00:00Z");
        let rows = [
            group("tm1a9x4", "h1", "pass", 1, b, b),
            group("tm1a9x4", "h1", "fail", 1, a, a),
            group("tm1a9x4", "h2", "pass", 1, b, b),
            group("tabc123", "h1", "fail", 1, a, a),
            group("tabc123", "h3", "pass", 1, b, b),
            group("", "h1", "pass", 1, a, a),
            group("", "h1", "fail", 1, a, a),
            group("tnohash", "", "pass", 1, a, a),
            group("tnohash", "", "fail", 1, a, a),
            group("tskip00", "h1", "pass", 1, a, a),
            group("tskip00", "h1", "skipped", 4, a, a),
        ];
        let fake = FakeLogs::start();
        fake.answer(
            "test.result",
            Script {
                status: 200,
                body: rows.join("\n"),
                hang: false,
            },
        );
        fake
    }

    #[test_id(t4izwy1)]
    #[test]
    fn a_flip_is_a_pass_and_a_red_on_one_input_hash_and_never_across_two() {
        let fake = two_runs();
        let got = Logs::new(&fake.url()).unwrap().flips(3600).unwrap();
        let want = Flip {
            test_id: "tm1a9x4".into(),
            name: "a::tm1a9x4".into(),
            crate_name: "queue".into(),
            input_hash: "h1".into(),
            passes: 1,
            fails: 1,
            first_seen: "2026-11-27T01:00:00.5Z".into(),
            last_seen: "2026-11-27T02:00:00Z".into(),
        };
        assert_eq!(got, [want]);
        assert_eq!(fake.queries(), [flips_query(3600)]);
        assert_eq!(flips_query(3600), "_time:3600s _msg:\"test.result\" test_id:* test_id:in(_time:3600s _msg:\"test.result\" outcome:in(fail,timeout) | fields test_id) | stats by (test_id, input_hash, outcome, name, crate) count() n, min(_time) first, max(_time) last");
    }

    #[test_id(t6adah8)]
    #[test]
    fn a_timeout_is_a_red_and_a_renamed_test_keeps_one_flip_with_its_newest_name() {
        let fake = FakeLogs::start();
        let rows = [
            group(
                "t1",
                "h",
                "pass",
                2,
                "2026-11-27T01:00:00Z",
                "2026-11-27T01:00:00Z",
            ),
            group(
                "t1",
                "h",
                "timeout",
                1,
                "2026-11-27T01:00:00.1Z",
                "2026-11-27T01:00:00.1Z",
            )
            .replace("a::t1", "b::t1"),
        ];
        fake.answer(
            "test.result",
            Script {
                status: 200,
                body: rows.join("\n"),
                hang: false,
            },
        );
        let got = Logs::new(&fake.url()).unwrap().flips(60).unwrap();
        assert_eq!(got.len(), 1);
        assert_eq!(
            (got[0].passes, got[0].fails, got[0].name.as_str()),
            (2, 1, "b::t1")
        );
        assert_eq!(
            (got[0].first_seen.as_str(), got[0].last_seen.as_str()),
            ("2026-11-27T01:00:00Z", "2026-11-27T01:00:00.1Z"),
            "a whole second is earlier than its own fraction"
        );
    }

    #[test_id(tbcub4q)]
    #[test]
    fn rates_count_every_run_that_reached_a_verdict_across_input_hashes() {
        let fake = two_runs();
        let got = Logs::new(&fake.url()).unwrap().rates(3600, None).unwrap();
        let seen: Vec<(&str, u64, u64)> = got
            .iter()
            .map(|r| (r.test_id.as_str(), r.runs, r.reds))
            .collect();
        assert_eq!(
            seen,
            [
                ("tabc123", 2, 1),
                ("tnohash", 2, 1),
                ("tm1a9x4", 3, 1),
                ("tskip00", 1, 0)
            ],
            "worst rate first; a skip is not a run"
        );
        assert!((got[2].rate - 1.0 / 3.0).abs() < 1e-9);
        assert!(
            rates_query(60, Some("a\"b")).contains("test_id:=\"a\\\"b\""),
            "{}",
            rates_query(60, Some("a\"b"))
        );
        assert_eq!(rates_query(60, None), "_time:60s _msg:\"test.result\" test_id:* | stats by (test_id, outcome, name, crate) count() n, max(_time) last");
    }

    #[test_id(t666mdj)]
    #[test]
    fn a_summary_is_the_distinct_tests_the_red_ones_and_the_slowest() {
        let fake = FakeLogs::start();
        fake.answer(
            "count_uniq",
            Script {
                status: 200,
                body: "{\"tests\":\"10914\",\"red\":\"4\"}\n".into(),
                hang: false,
            },
        );
        fake.answer(
            "max(duration_ms)",
            Script {
                status: 200,
                body: "{\"test_id\":\"a.sh::x\",\"ms\":\"4250\"}\n".into(),
                hang: false,
            },
        );
        let got = Logs::new(&fake.url()).unwrap().test_summary(3600).unwrap();
        assert_eq!(
            got,
            Summary {
                tests: 10914,
                red: 4,
                slowest: Some(("a.sh::x".into(), 4250))
            }
        );
        assert_eq!(fake.queries(), [
            "_time:3600s _msg:\"test.result\" test_id:* | stats count_uniq(test_id) tests, count_uniq(test_id) if (outcome:in(fail,timeout)) red",
            "_time:3600s _msg:\"test.result\" test_id:* | stats by (test_id) max(duration_ms) ms | sort by (ms desc) limit 1",
        ]);
    }

    #[test_id(t5a4c5s)]
    #[test]
    fn a_read_that_fails_is_an_error_never_an_empty_list() {
        let fake = FakeLogs::start();
        fake.answer(
            "test.result",
            Script {
                status: 500,
                body: "down".into(),
                hang: false,
            },
        );
        let logs = Logs::new(&fake.url()).unwrap();
        assert!(matches!(logs.flips(60), Err(LogsError::Status(500, _))));
        assert!(matches!(
            logs.rates(60, None),
            Err(LogsError::Status(500, _))
        ));
        assert!(matches!(
            logs.test_summary(60),
            Err(LogsError::Status(500, _))
        ));
        let gone = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", gone.local_addr().unwrap());
        drop(gone);
        assert!(matches!(
            Logs::new(&url).unwrap().flips(60),
            Err(LogsError::Unreachable(_))
        ));
        let garbled = FakeLogs::start();
        garbled.answer(
            "test.result",
            Script {
                status: 200,
                body: "{\"test_id\":\"t1\",\"n\":\"1\"}\n".into(),
                hang: false,
            },
        );
        assert!(
            matches!(
                Logs::new(&garbled.url()).unwrap().flips(60),
                Err(LogsError::Malformed(_))
            ),
            "a row without its fields is not skipped"
        );
    }

    #[test_id(tcwoflp)]
    #[test]
    fn suite_results_reads_each_case_of_results_jsonl_and_leaves_out_the_verdict_rows() {
        let jsonl = concat!(
            "{\"suite\":\"a.sh\",\"case\":\"x\",\"status\":\"pass\",\"seconds\":2}\n",
            "{\"suite\":\"a.sh\",\"case\":\"y\",\"status\":\"fail\",\"seconds\":0.5}\n",
            "{\"suite\":\"b.sh\",\"case\":\"z\",\"status\":\"unreached\",\"seconds\":0}\n",
            "{\"suite\":\"a.sh\",\"case\":\"(verdict)\",\"status\":\"red-red\",\"seconds\":0}\n",
        );
        let got: Vec<(String, String, Outcome, u64)> = suite_results(jsonl)
            .into_iter()
            .map(|c| (c.test_id, c.name, c.outcome, c.duration_ms))
            .collect();
        let case = |id: &str, name: &str, o, ms| (id.to_string(), name.to_string(), o, ms);
        assert_eq!(
            got,
            [
                case("a.sh::x", "x", Outcome::Pass, 2000),
                case("a.sh::y", "y", Outcome::Fail, 500),
                case("b.sh::z", "z", Outcome::Skipped, 0)
            ]
        );
        let other = "{\"suite\":\"c.sh\",\"case\":\"s\",\"status\":\"skip\",\"seconds\":1}\n{\"suite\":\"c.sh\",\"case\":\"b\",\"status\":\"bail\",\"seconds\":1}\n{\"suite\":\"\",\"case\":\"n\",\"status\":\"pass\"}\nnot json\n";
        assert_eq!(
            suite_results(other)
                .iter()
                .map(|c| c.outcome)
                .collect::<Vec<_>>(),
            [Outcome::Skipped, Outcome::Skipped],
            "a row naming no suite is no test"
        );
    }

    #[test_id(t6e6bag)]
    #[test]
    fn the_event_carries_every_field_under_its_pinned_name() {
        let r = Result {
            test_id: "t0aaaaa".into(),
            name: "a::t0aaaaa".into(),
            crate_name: "queue".into(),
            tier: Tier::Integration,
            input_hash: "h".into(),
            outcome: Outcome::Timeout,
            duration_ms: 1500,
            runner: "box".into(),
            load1: Some(2.5),
            source: "gate",
            gate: "k".into(),
            bead: "sp-a".into(),
            repo: "r".into(),
            tree: "m".into(),
            round: String::new(),
            members: Vec::new(),
        };
        let s = |v: &str| Attr::Str(v.into());
        let want = vec![
            ("test_id", s("t0aaaaa")),
            ("name", s("a::t0aaaaa")),
            ("crate", s("queue")),
            ("tier", s("integration")),
            ("input_hash", s("h")),
            ("outcome", s("timeout")),
            ("duration_ms", Attr::Int(1500)),
            ("runner", s("box")),
            ("source", s("gate")),
            ("gate", s("k")),
            ("bead", s("sp-a")),
            ("repo", s("r")),
            ("tree", s("m")),
            ("load1", Attr::Float(2.5)),
        ];
        assert_eq!(
            attrs(&r),
            want.into_iter()
                .map(|(k, v)| (k.to_string(), v))
                .collect::<Vec<_>>()
        );
        let in_round = attrs(&Result {
            round: "b1".into(),
            members: vec!["sp-x".into()],
            ..r.clone()
        });
        assert!(
            in_round.contains(&("round".to_string(), s("b1")))
                && in_round.contains(&("members".to_string(), Attr::Strs(vec!["sp-x".into()]))),
            "{in_round:?}"
        );
        assert!(
            attrs(&r)
                .iter()
                .all(|(k, _)| k != "round" && k != "members"),
            "outside a round neither is sent"
        );
        assert!(
            attrs(&Result { load1: None, ..r })
                .iter()
                .all(|(k, _)| k != "load1"),
            "an unread load is absent, never a number"
        );
    }
}
