//! The rotation record: one JSON line when a rotation starts and one when it ends. `status` reads
//! the last pair; a start with no end is a rotation still running or one that died.

use std::io::Write;

use serde::{Deserialize, Serialize};

use super::conf::Conf;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Event {
    Start,
    End,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Outcome {
    Confirmed,
    Unconfirmed,
    Failed,
    Refused,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Record {
    pub id: String,
    pub event: Event,
    pub at: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outcome: Option<Outcome>,
    #[serde(default)]
    pub detail: String,
}

pub fn append(conf: &Conf, r: &Record) -> Result<(), String> {
    let path = conf.rotation_records();
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    }
    let mut f = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .map_err(|e| format!("{}: {e}", path.display()))?;
    let line = serde_json::to_string(r).map_err(|e| e.to_string())?;
    writeln!(f, "{line}").map_err(|e| format!("{}: {e}", path.display()))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Last {
    pub id: String,
    pub started: u64,
    pub ended: Option<(u64, Outcome, String)>,
}

/// The newest start, with its end when one was written.
pub fn last(conf: &Conf) -> Option<Last> {
    let text = std::fs::read_to_string(conf.rotation_records()).ok()?;
    let rows: Vec<Record> = text
        .lines()
        .filter_map(|l| serde_json::from_str(l).ok())
        .collect();
    let start = rows.iter().rev().find(|r| r.event == Event::Start)?;
    let ended = rows
        .iter()
        .rev()
        .find(|r| r.event == Event::End && r.id == start.id)
        .and_then(|r| Some((r.at, r.outcome?, r.detail.clone())));
    Some(Last {
        id: start.id.clone(),
        started: start.at,
        ended,
    })
}

/// `2026-12-07T16:20:55Z`.
pub fn utc(secs: u64) -> String {
    let (days, rem) = ((secs / 86_400) as i64, secs % 86_400);
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z",
        rem / 3600,
        rem % 3600 / 60,
        rem % 60
    )
}

/// `20261207T162055Z`, for a file name.
pub fn stamp(secs: u64) -> String {
    utc(secs).replace(['-', ':'], "")
}

#[cfg(test)]
mod tests {
    use super::*;

    // covers: UC-operator-launchers-12
    #[test_id(tskabge)]
    #[test]
    fn utc_formats_a_known_instant() {
        assert_eq!(utc(1_796_660_455), "2026-12-07T16:20:55Z");
        assert_eq!(stamp(0), "19700101T000000Z");
    }

    // covers: UC-operator-launchers-12
    #[test_id(trhp6qa)]
    #[test]
    fn last_pairs_the_newest_start_with_its_own_end() {
        let dir = testkit::TempDir::new("record");
        let conf = Conf {
            run: dir.join("run"),
            ..Conf::default()
        };
        let rec = |id: &str, event, at, outcome| Record {
            id: id.into(),
            event,
            at,
            outcome,
            detail: String::new(),
        };
        for r in [
            rec("a", Event::Start, 1, None),
            rec("a", Event::End, 2, Some(Outcome::Confirmed)),
            rec("b", Event::Start, 3, None),
        ] {
            append(&conf, &r).unwrap();
        }
        let l = last(&conf).unwrap();
        assert_eq!((l.id.as_str(), l.started, l.ended), ("b", 3, None));
    }
}
