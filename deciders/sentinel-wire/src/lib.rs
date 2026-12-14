//! What the sentinel's store and log checks, the `source-disk` program that reads for them and the
//! two runners that act for them say to each other: the readings a source answers, the alarm and
//! throttle requests a decider makes, and the time words both ends parse. It decides nothing.

use decider::{Effect, Event, Outcome, Request};
use serde::{Deserialize, Serialize};

/// The source program the checks read through.
pub const SOURCE: &str = "source-disk";

/// The message that asks for the queue's branch and lock readings.
pub const QUEUE_READ: &str = "source-disk.queue.read";
/// The message that asks which repository holds each certified branch.
pub const REPO_BRANCHES: &str = "source-disk.repo.branches";
/// The message that asks for the slow-query log's new lines and the spent retry budgets.
pub const SLOW_QUERY_READ: &str = "source-disk.slow-query.read";
/// The message that asks for the dolt log's client-drop warnings.
pub const DOLT_LOG_READ: &str = "source-disk.dolt-log.read";
/// The message that asks which alarms the intake holds.
pub const ALARMS_HELD: &str = "source-disk.alarms.held";

/// The fact `source-disk` publishes about holders, sessions and repositories.
pub const LIVENESS: &str = "liveness.read";
/// The message that asks for [`LIVENESS`].
pub const LIVENESS_READ: &str = "source-disk.liveness.read";

/// The request that raises or clears an incident alarm.
pub const ALARM: &str = "sentinel-pass.alarm";
/// The request that writes or removes the queue-throttle stamp and says it on its topic.
pub const THROTTLE: &str = "sentinel-pass.throttle";

/// The least time between two turns of a check: the sentinel pass's own cadence, which they ran in.
pub const EVERY_MS: u64 = 120_000;

/// How long a message to the source may wait.
pub const READ_DEADLINE_MS: u64 = 5_000;
/// How long an alarm or a throttle write may take.
pub const ACT_DEADLINE_MS: u64 = 30_000;

/// How long a store write of a repair may take.
pub const STORE_MS: u64 = 5_000;

/// `SPIRA_RECLAIM_GRACE_SECS` as the reaper reads it: unreadable is three hours.
pub fn reclaim_grace_secs(raw: &str) -> u64 {
    raw.trim().parse().unwrap_or(10_800)
}

/// `SPIRA_SKIP_RECLAIM`: `1` turns the reaper off.
pub fn reaper_off(raw: &str) -> bool {
    raw.trim() == "1"
}

/// What `source-disk` publishes as [`LIVENESS`]: what only the host can tell about the lifecycle
/// rows. A name absent from a map could not be told, and nothing is decided on it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Liveness {
    /// Whether the holder of each WORKING row lives.
    pub holder_alive: std::collections::BTreeMap<String, bool>,
    /// Whether the session behind each holder and takeover owner is provably gone.
    pub session_gone: std::collections::BTreeMap<String, bool>,
    /// Whether each repository an unmapped-repo ask hold waits on resolves now.
    pub repo_resolves: std::collections::BTreeMap<String, bool>,
}

/// An incident alarm to raise, or held references to clear.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Alarm {
    Raise {
        title: String,
        body: String,
        priority: u32,
        reference: String,
        cause: String,
        /// The raiser repeats this every pass a condition stands. The intake counts each raise.
        #[serde(default)]
        if_due: bool,
        /// Not exempt from fenrir: a finding nobody acts on escalates.
        #[serde(default)]
        escalates: bool,
    },
    Clear {
        references: Vec<String>,
    },
}

impl Alarm {
    pub fn raise(title: &str, body: &str, priority: u32, reference: &str, cause: &str) -> Alarm {
        Alarm::Raise {
            title: title.into(),
            body: body.into(),
            priority,
            reference: reference.into(),
            cause: cause.into(),
            if_due: false,
            escalates: false,
        }
    }

    /// Marks a raise that is repeated while its condition stands.
    pub fn if_due(mut self) -> Alarm {
        if let Alarm::Raise { if_due, .. } = &mut self {
            *if_due = true;
        }
        self
    }

    /// Raises a finding that escalates while nobody acts on it.
    pub fn escalates(mut self) -> Alarm {
        if let Alarm::Raise { escalates, .. } = &mut self {
            *escalates = true;
        }
        self
    }

    /// The request that carries it out, keyed by what it names and when it was asked.
    pub fn effect(&self, now_ms: u64) -> Effect {
        let what = match self {
            Alarm::Raise { reference, .. } => reference.clone(),
            Alarm::Clear { references } => references.join(","),
        };
        act(ALARM, &what, self, now_ms)
    }
}

/// The queue throttle's stamp: written when it engages, removed when it lifts.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Throttle {
    Engage {
        since: String,
        depth: i64,
        since_land_m: i64,
    },
    Lift,
}

impl Throttle {
    pub fn effect(&self, now_ms: u64) -> Effect {
        let what = match self {
            Throttle::Engage { .. } => "engage",
            Throttle::Lift => "lift",
        };
        act(THROTTLE, what, self, now_ms)
    }
}

fn act(name: &str, what: &str, body: &impl Serialize, now_ms: u64) -> Effect {
    Effect::Request(Request {
        name: name.into(),
        key: format!("{name}:{what}:{now_ms}"),
        input: serde_json::to_string(body).unwrap_or_default(),
        deadline_ms: ACT_DEADLINE_MS,
    })
}

/// A message to the source for `message`, asked with `input` and never journaled.
pub fn read(message: &str, input: &impl Serialize) -> Effect {
    Effect::Probe(Request {
        name: message.into(),
        key: String::new(),
        input: serde_json::to_string(input).unwrap_or_default(),
        deadline_ms: READ_DEADLINE_MS,
    })
}

/// What a turn of a check was woken by.
#[derive(Debug, PartialEq, Eq)]
pub enum Heard<'a> {
    /// Its own wake.
    Wake,
    /// The source's answer to `message`, with the input it was asked with: the body, or why there is none.
    Read {
        asked: &'a str,
        body: Result<&'a str, String>,
    },
    /// The end of anything else it asked, or anything else it was told.
    Other,
}

pub fn heard<'a>(event: &'a Event, message: &str) -> Heard<'a> {
    match event {
        Event::Woke => Heard::Wake,
        Event::Answered { asked, outcome } if asked.name == message => Heard::Read {
            asked: &asked.input,
            body: match outcome {
                Outcome::Succeeded(body) => Ok(body),
                Outcome::Failed(why) => Err(why.clone()),
                Outcome::TimedOut { .. } | Outcome::Shadowed => {
                    Err(format!("{message} gave no answer"))
                }
            },
        },
        _ => Heard::Other,
    }
}

/// One certified row, as the store lists it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Certified {
    pub id: String,
    pub tip: String,
    pub since: Option<i64>,
}

/// The certified rows of `list --state CERTIFIED`; a row the store printed without a `bead_id` is refused.
pub fn certified(listed: &str) -> Result<Vec<Certified>, String> {
    let rows: Vec<serde_json::Value> = serde_json::from_str(listed)
        .map_err(|e| format!("the certified list is unreadable: {e}"))?;
    let text = |v: &serde_json::Value, key: &str| match v.get(key) {
        Some(serde_json::Value::String(s)) => s.clone(),
        Some(serde_json::Value::Number(n)) => n.to_string(),
        _ => String::new(),
    };
    let epoch = |v: &serde_json::Value, key: &str| match v.get(key) {
        Some(serde_json::Value::Number(n)) => n.as_i64(),
        Some(serde_json::Value::String(s)) => s.parse().ok(),
        _ => None,
    };
    rows.iter()
        .map(|r| {
            let id = text(r, "bead_id");
            if id.is_empty() {
                return Err(format!("a certified row has no bead_id: {r}"));
            }
            Ok(Certified {
                id,
                tip: text(r, "tip"),
                since: epoch(r, "since"),
            })
        })
        .collect()
}

/// The newest landing's time from `audits --newest --to-state LANDED`; none when it names none.
pub fn last_landed(audit: &str) -> Option<i64> {
    serde_json::from_str::<serde_json::Value>(audit)
        .ok()?
        .get("newest_at")?
        .as_i64()
}

/// The queue's branches as the source saw them for the rows it was asked about.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueueAsk {
    pub rows: Vec<Certified>,
    /// Whether to probe the queue's lock files.
    #[serde(default)]
    pub locks: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Branch {
    pub id: String,
    /// Whether `refs/heads/spira/<id>` exists in the queue's checkout.
    pub branch: bool,
    /// Whether its tip is an ancestor of the land ref; none when the row has no real tip to ask about.
    pub landed: Option<bool>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Holder {
    pub lock: String,
    pub pid: Option<u32>,
    pub who: String,
    pub alive: bool,
}

impl Holder {
    pub fn suspect(&self) -> bool {
        self.pid.is_none() || !self.alive
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueueSeen {
    pub rows: Vec<Branch>,
    /// Whether the throttle stamp file exists.
    pub stamped: bool,
    /// The references the intake holds an alarm for.
    pub noted: Vec<String>,
    #[serde(default)]
    pub holders: Vec<Holder>,
    /// How many lock files exist.
    #[serde(default)]
    pub lock_files: usize,
}

/// CERTIFIED beads whose branch still exists and whose tip is not yet on the land ref. A stale row
/// (branch gone, or tip already merged) does not count.
/// Where the queue throttle's stamp is: the path the environment names, else `queue-throttled` in `run`.
pub fn stamp_path(named: Option<String>, run: &std::path::Path) -> std::path::PathBuf {
    named.map_or_else(|| run.join("queue-throttled"), std::path::PathBuf::from)
}

pub fn depth(rows: &[Certified], seen: &[Branch]) -> i64 {
    rows.iter()
        .filter(|b| {
            let Some(s) = seen.iter().find(|s| s.id == b.id) else {
                return false;
            };
            s.branch && (b.tip.is_empty() || b.tip == "none" || s.landed != Some(true))
        })
        .count() as i64
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BranchesAsk {
    pub ids: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Found {
    pub id: String,
    /// The first registered repository holding the branch.
    pub repo: Option<String>,
    /// Whether that repository lands by pull request.
    pub pr: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BranchesSeen {
    pub found: Vec<Found>,
    pub noted: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HeldSeen {
    pub noted: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SlowAsk {
    /// Where the last pass stopped; none before any pass has.
    pub offset: Option<u64>,
    pub after_ms: i64,
    pub upto_ms: i64,
    pub endpoint: String,
}

/// The slow-query log's lines past the offset, whole lines only.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Tail {
    pub from: u64,
    pub end: u64,
    pub text: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Spent {
    pub verb: String,
    pub caller: String,
    pub attempts: String,
    pub millis: u64,
    pub last: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SlowSeen {
    /// None when there is no slow-query log.
    pub log: Option<Tail>,
    /// The retry budgets spent in the window, or why the metrics store could not be read.
    pub spent: Result<Vec<Spent>, String>,
    pub noted: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Drop {
    pub at: i64,
    /// `YYYY-MM-DDTHH:MM` of the warning's own stamp.
    pub minute: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DoltSeen {
    /// Whether there is a dolt log.
    pub present: bool,
    pub drops: Vec<Drop>,
    /// The spans a release activation was restarting units, or why they are unknown.
    pub spans: Result<Vec<(u64, Option<u64>)>, String>,
    pub window_mins: usize,
    pub per_min: usize,
    pub noted: Vec<String>,
}

/// `YYYY-MM-DDTHH:MM:SSZ` of an epoch second.
pub fn iso_utc(epoch_secs: i64) -> String {
    let z = epoch_secs.div_euclid(86400);
    let secs_of_day = epoch_secs.rem_euclid(86400);
    let (h, m, s) = (
        secs_of_day / 3600,
        (secs_of_day % 3600) / 60,
        secs_of_day % 60,
    );
    let z2 = z + 719468;
    let era = if z2 >= 0 { z2 } else { z2 - 146096 } / 146097;
    let doe = (z2 - era * 146097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as i64;
    let m_ = (if mp < 10 { mp + 3 } else { mp - 9 }) as i64;
    let year = if m_ <= 2 { y + 1 } else { y };
    format!("{year:04}-{m_:02}-{d:02}T{h:02}:{m:02}:{s:02}Z")
}

/// The epoch second of `YYYY-MM-DDTHH:MM:SS` with an optional trailing `Z`, read as UTC.
pub fn parse_iso_utc(s: &str) -> Option<i64> {
    let s = s.strip_suffix('Z').unwrap_or(s);
    let (date, time) = s.split_once('T')?;
    let mut d = date.split('-');
    let y: i64 = d.next()?.parse().ok()?;
    let mo: i64 = d.next()?.parse().ok()?;
    let da: i64 = d.next()?.parse().ok()?;
    if d.next().is_some() {
        return None;
    }
    let mut t = time.split(':');
    let h: i64 = t.next()?.parse().ok()?;
    let mi: i64 = t.next()?.parse().ok()?;
    let se: i64 = t.next()?.parse().ok()?;
    if t.next().is_some() || !(1..=12).contains(&mo) || !(1..=31).contains(&da) {
        return None;
    }
    let y = y - i64::from(mo <= 2);
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = (mo + 9) % 12;
    let doy = (153 * mp + 2) / 5 + da - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146097 + doe - 719468;
    Some(days * 86400 + h * 3600 + mi * 60 + se)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(tzvmm0t)]
    #[test]
    fn a_time_formats_and_parses_back_and_a_malformed_one_is_none() {
        for t in [0, 86_399, 1_700_000_000, 1_781_000_123] {
            assert_eq!(parse_iso_utc(&iso_utc(t)), Some(t), "{t}");
        }
        assert_eq!(iso_utc(1_700_000_000), "2023-11-14T22:13:20Z");
        for bad in ["", "2026-13-01T00:00:00", "2026-01-01 00:00:00", "x"] {
            assert_eq!(parse_iso_utc(bad), None, "{bad}");
        }
    }

    #[test_id(tazyfo0)]
    #[test]
    fn a_row_counts_toward_the_depth_only_while_its_branch_stands_and_its_tip_is_not_landed() {
        let row = |id: &str, tip: &str| Certified {
            id: id.into(),
            tip: tip.into(),
            since: None,
        };
        let seen = |id: &str, branch, landed| Branch {
            id: id.into(),
            branch,
            landed,
        };
        let rows = [
            row("a", "t1"),
            row("b", "t2"),
            row("c", ""),
            row("d", "none"),
            row("e", "t5"),
        ];
        let seen = [
            seen("a", true, Some(false)),
            seen("b", true, Some(true)),
            seen("c", true, None),
            seen("d", false, None),
            seen("e", true, Some(false)),
        ];
        assert_eq!(depth(&rows, &seen), 3);
        assert_eq!(depth(&rows, &[]), 0);
    }

    #[test_id(tdk70f8)]
    #[test]
    fn a_certified_list_reads_ids_tips_and_times_and_refuses_a_row_without_an_id() {
        let rows = certified(
            r#"[{"bead_id":"sp-a","tip":"abc","since":"90"},{"bead_id":"sp-b","since":7}]"#,
        )
        .unwrap();
        assert_eq!(
            rows.iter()
                .map(|r| (r.id.as_str(), r.tip.as_str(), r.since))
                .collect::<Vec<_>>(),
            [("sp-a", "abc", Some(90)), ("sp-b", "", Some(7))]
        );
        assert!(certified(r#"[{"tip":"x"}]"#)
            .unwrap_err()
            .contains("no bead_id"));
        assert_eq!(
            last_landed(r#"{"lc_key":"sp-x","newest_at":120}"#),
            Some(120)
        );
        assert_eq!(last_landed(r#"{"lc_key":"sp-x"}"#), None);
    }
}
