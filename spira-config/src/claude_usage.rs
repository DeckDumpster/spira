//! A Claude account's usage windows as read from `rate_limit_event` lines in session traces,
//! and the last reading kept per config directory under `<run>/account-reading.d`.

use serde_json::Value;
use std::path::{Path, PathBuf};

pub struct Window {
    pub util: Option<f64>,
    pub reset: Option<i64>,
}

pub fn win_vals(w: &Value, now: i64) -> Window {
    let u = w
        .get("utilization")
        .and_then(|v| if v.is_boolean() { None } else { v.as_f64() });
    let r = w
        .get("resetsAt")
        .and_then(|v| if v.is_boolean() { None } else { v.as_f64() });
    match (u, r) {
        (Some(u), Some(r)) if (0.0..=1.0).contains(&u) && (r as i64) > now => Window {
            util: Some(u),
            reset: Some(r as i64),
        },
        _ => Window {
            util: None,
            reset: None,
        },
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Held {
    pub util: f64,
    pub reset: i64,
    pub observed_at: i64,
}

impl Held {
    /// The window is spent and has not reset: nothing is free until `reset`, whatever the age.
    pub fn used_up(&self, now: i64) -> bool {
        self.util >= 1.0 && now < self.reset
    }

    pub fn to_json(self) -> Value {
        serde_json::json!({"util": self.util, "resets_at": self.reset, "observed_at": self.observed_at})
    }

    pub fn from_json(v: &Value) -> Option<Held> {
        Some(Held {
            util: v.get("util")?.as_f64()?,
            reset: v.get("resets_at")?.as_i64()?,
            observed_at: v.get("observed_at")?.as_i64()?,
        })
    }
}

/// An event's `(five_hour, seven_day)` windows.
pub type Windows = (Option<Value>, Option<Value>);

/// The `written_at` and the windows of one trace line that is a `rate_limit_event`.
pub fn event_windows(line: &[u8]) -> Option<(Option<String>, Windows)> {
    const MARK: &[u8] = b"\"rate_limit_event\"";
    if !line.windows(MARK.len()).any(|w| w == MARK) {
        return None;
    }
    let d: Value = serde_json::from_slice(line.trim_ascii()).ok()?;
    if d.get("type").and_then(Value::as_str) != Some("rate_limit_event") {
        return None;
    }
    let uw = d.get("rate_limit_info")?.get("unifiedWindows")?;
    let at = d
        .get("written_at")
        .and_then(Value::as_str)
        .map(String::from);
    Some((
        at,
        (uw.get("five_hour").cloned(), uw.get("seven_day").cloned()),
    ))
}

/// One file-name-safe key per config directory.
pub fn account_key(dir: &Path) -> String {
    dir.to_string_lossy().replace('/', "%")
}

/// The pause scope of a persona that runs its own agent program on the default sign-in: it takes
/// the place of a config directory in a pause file's name and second line, so that program's limit
/// is its own.
pub fn agent_scope(agent: &str) -> PathBuf {
    PathBuf::from(format!("agent:{agent}"))
}

/// The capacity-pause (or probe-last) file of `rune` signed in on `dir`: `<default>.d/<rune>@<key>`.
pub fn pause_file(default: &Path, rune: &str, dir: &Path) -> PathBuf {
    let mut d = default.as_os_str().to_owned();
    d.push(".d");
    PathBuf::from(d).join(format!("{rune}@{}", account_key(dir)))
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Reading {
    pub five_hour: Option<Held>,
    pub seven_day: Option<Held>,
    /// When a live session last saw this reading still current without a new event.
    pub held_at: Option<i64>,
}

impl Reading {
    /// The newest `observed_at` of either window.
    pub fn seen(&self) -> Option<i64> {
        [self.five_hour, self.seven_day]
            .into_iter()
            .flatten()
            .map(|h| h.observed_at)
            .max()
    }

    /// `held_at` when a live session held the reading after its newest event.
    pub fn held_after_seen(&self) -> Option<i64> {
        let seen = self.seen()?;
        self.held_at.filter(|&h| h > seen)
    }

    /// The stamp the reading's age counts from.
    pub fn age_stamp(&self) -> Option<i64> {
        self.held_after_seen().or_else(|| self.seen())
    }
}

/// Where `dir`'s reading is kept under `run`.
pub fn reading_path(run: &Path, dir: &Path) -> PathBuf {
    run.join("account-reading.d").join(account_key(dir))
}

/// The last reading recorded for `dir`; `None` when there is none or the file is unreadable.
pub fn read(run: &Path, dir: &Path) -> Option<Reading> {
    parse(&std::fs::read(reading_path(run, dir)).ok()?)
}

/// A reading file's bytes as a reading; `None` when they are not one.
pub fn parse(bytes: &[u8]) -> Option<Reading> {
    let v: Value = serde_json::from_slice(bytes).ok()?;
    Some(Reading {
        five_hour: v.get("five_hour").and_then(Held::from_json),
        seven_day: v.get("seven_day").and_then(Held::from_json),
        held_at: v.get("held_at").and_then(Value::as_i64),
    })
}

/// Events from several sessions arrive out of order: the newest by `at` wins, up or down.
fn offer(held: &mut Option<Held>, raw: &Value, at: i64, now: i64) -> bool {
    let Window {
        util: Some(util),
        reset: Some(reset),
    } = win_vals(raw, now)
    else {
        return false;
    };
    if held.is_some_and(|h| at < h.observed_at) {
        return false;
    }
    *held = Some(Held {
        util,
        reset,
        observed_at: at,
    });
    true
}

/// Merges the windows of one event written at `at` into `dir`'s reading and writes it
/// atomically. A window the event lacks keeps its stored value unless its reset has passed at
/// `now`. Nothing is written when the event changes no window.
pub fn record(run: &Path, dir: &Path, windows: &Windows, at: i64, now: i64) -> std::io::Result<()> {
    let mut cur = read(run, dir).unwrap_or_default();
    let mut found = false;
    for (held, raw) in [
        (&mut cur.five_hour, &windows.0),
        (&mut cur.seven_day, &windows.1),
    ] {
        held.take_if(|h| h.reset <= now);
        if let Some(raw) = raw {
            found |= offer(held, raw, at, now);
        }
    }
    if !found {
        return Ok(());
    }
    write(run, dir, &cur)
}

fn write(run: &Path, dir: &Path, r: &Reading) -> std::io::Result<()> {
    let path = reading_path(run, dir);
    let parent = path.parent().expect("reading file has a parent");
    std::fs::create_dir_all(parent)?;
    let body = serde_json::json!({
        "dir": dir.to_string_lossy(),
        "five_hour": r.five_hour.map(Held::to_json),
        "seven_day": r.seven_day.map(Held::to_json),
        "held_at": r.held_at,
    });
    let tmp = parent.join(format!(".{}.{}.tmp", account_key(dir), std::process::id()));
    std::fs::write(&tmp, serde_json::to_vec(&body).expect("json serialises"))?;
    std::fs::rename(&tmp, &path)
}

/// `r` with its five-hour window spent until `until`, as a provider's own message says; the
/// weekly window is kept while it is live.
pub fn spent_until(r: Reading, until: i64, now: i64) -> Reading {
    Reading {
        five_hour: Some(Held {
            util: 1.0,
            reset: until,
            observed_at: now,
        }),
        seven_day: r.seven_day.filter(|h| h.reset > now),
        held_at: None,
    }
}

/// Records that `dir`'s quota is used up until `until`.
pub fn record_used_up(run: &Path, dir: &Path, until: i64, now: i64) -> std::io::Result<()> {
    let cur = read(run, dir).unwrap_or_default();
    write(run, dir, &spent_until(cur, until, now))
}

/// Marks `dir`'s stored reading as still held at `now`; writes nothing when there is none.
pub fn hold(run: &Path, dir: &Path, now: i64) -> std::io::Result<()> {
    let Some(mut r) = read(run, dir) else {
        return Ok(());
    };
    r.held_at = Some(now);
    write(run, dir, &r)
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: i64 = 1_000;
    const FAR: i64 = 9_999_999_999;

    fn event(
        five: Option<(f64, i64)>,
        seven: Option<(f64, i64)>,
    ) -> (Option<Value>, Option<Value>) {
        let w = |x: Option<(f64, i64)>| {
            x.map(|(u, r)| serde_json::json!({"utilization": u, "resetsAt": r}))
        };
        (w(five), w(seven))
    }

    #[test_id(t0aokj2)]
    #[test]
    fn a_pause_file_is_one_per_rune_and_directory_beside_the_default() {
        let f = pause_file(
            Path::new("run/capacity-pause"),
            "builder",
            Path::new("acc/a"),
        );
        assert_eq!(f, Path::new("run/capacity-pause.d/builder@acc%a"));
        assert_ne!(
            f,
            pause_file(
                Path::new("run/capacity-pause"),
                "builder",
                Path::new("acc/b")
            )
        );
    }

    #[test_id(t1q4cb7)]
    #[test]
    fn recording_an_event_creates_only_that_directorys_file_with_both_windows() {
        let run = testkit::TempDir::new("usage");
        let (a, b) = (Path::new("acc/a"), Path::new("acc/b"));
        record(
            run.path(),
            a,
            &event(Some((0.34, FAR)), Some((0.61, FAR))),
            NOW,
            NOW,
        )
        .unwrap();
        let r = read(run.path(), a).unwrap();
        assert_eq!(
            r.five_hour,
            Some(Held {
                util: 0.34,
                reset: FAR,
                observed_at: NOW
            })
        );
        assert_eq!(
            r.seven_day,
            Some(Held {
                util: 0.61,
                reset: FAR,
                observed_at: NOW
            })
        );
        assert!(!reading_path(run.path(), b).exists());
    }

    #[test_id(txp5de6)]
    #[test]
    fn an_event_with_only_seven_day_keeps_the_stored_five_hour() {
        let run = testkit::TempDir::new("usage");
        let a = Path::new("acc/a");
        record(
            run.path(),
            a,
            &event(Some((0.34, FAR)), Some((0.61, FAR))),
            NOW,
            NOW,
        )
        .unwrap();
        record(
            run.path(),
            a,
            &event(None, Some((0.70, FAR))),
            NOW + 5,
            NOW + 5,
        )
        .unwrap();
        let r = read(run.path(), a).unwrap();
        assert_eq!(r.five_hour.unwrap().util, 0.34);
        assert_eq!(
            r.seven_day,
            Some(Held {
                util: 0.70,
                reset: FAR,
                observed_at: NOW + 5
            })
        );
    }

    #[test_id(tvl5d3x)]
    #[test]
    fn an_event_under_a_new_reset_replaces_the_stored_window() {
        let run = testkit::TempDir::new("usage");
        let a = Path::new("acc/a");
        record(run.path(), a, &event(Some((0.50, FAR)), None), NOW, NOW).unwrap();
        record(
            run.path(),
            a,
            &event(Some((0.05, FAR + 1)), None),
            NOW + 2,
            NOW + 2,
        )
        .unwrap();
        let h = read(run.path(), a).unwrap().five_hour.unwrap();
        assert_eq!((h.util, h.reset), (0.05, FAR + 1));
    }

    #[test_id(tkcsop5)]
    #[test]
    fn a_later_event_with_an_earlier_reset_replaces_the_stored_window() {
        let run = testkit::TempDir::new("usage");
        let a = Path::new("acc/a");
        record(run.path(), a, &event(None, Some((0.17, FAR + 1))), NOW, NOW).unwrap();
        record(
            run.path(),
            a,
            &event(None, Some((0.02, FAR))),
            NOW + 5,
            NOW + 5,
        )
        .unwrap();
        assert_eq!(
            read(run.path(), a).unwrap().seven_day,
            Some(Held {
                util: 0.02,
                reset: FAR,
                observed_at: NOW + 5
            })
        );
    }

    #[test_id(tzgsntj)]
    #[test]
    fn a_stored_window_whose_reset_has_passed_is_dropped_by_the_next_record() {
        let run = testkit::TempDir::new("usage");
        let a = Path::new("acc/a");
        record(
            run.path(),
            a,
            &event(Some((0.30, NOW + 10)), Some((0.20, FAR))),
            NOW,
            NOW,
        )
        .unwrap();
        record(
            run.path(),
            a,
            &event(None, Some((0.25, FAR))),
            NOW + 10,
            NOW + 10,
        )
        .unwrap();
        let r = read(run.path(), a).unwrap();
        assert_eq!(r.five_hour, None);
        assert_eq!(r.seven_day.unwrap().util, 0.25);
    }

    #[test_id(t1gg3ju)]
    #[test]
    fn a_corrupt_file_reads_as_none() {
        let run = testkit::TempDir::new("usage");
        let a = Path::new("acc/a");
        let f = reading_path(run.path(), a);
        std::fs::create_dir_all(f.parent().unwrap()).unwrap();
        std::fs::write(&f, b"{not json").unwrap();
        assert_eq!(read(run.path(), a), None);
    }

    #[test_id(t61kn0t)]
    #[test]
    fn hold_marks_an_existing_reading_and_record_carries_it_through() {
        let d = testkit::TempDir::new("claude-usage");
        let dir = Path::new("acc/a");
        hold(d.path(), dir, 500).unwrap();
        assert!(!reading_path(d.path(), dir).exists());
        record(d.path(), dir, &event(None, Some((0.2, FAR))), NOW, NOW).unwrap();
        assert_eq!(read(d.path(), dir).unwrap().held_at, None);
        hold(d.path(), dir, 1_500).unwrap();
        let held = read(d.path(), dir).unwrap();
        assert_eq!(
            (held.held_at, held.seven_day.unwrap().observed_at),
            (Some(1_500), NOW)
        );
        record(d.path(), dir, &event(None, Some((0.3, FAR))), 1_600, 1_600).unwrap();
        assert_eq!(read(d.path(), dir).unwrap().held_at, Some(1_500));
    }
}
