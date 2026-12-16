//! What reads the output file while the session appends to it: the saga, written beside it, and
//! the sign-in's usage lines, handed on.

use crate::Translator;
use saga::Entry;
use spira_config::claude_usage;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

/// The whole lines appended to `path` since `offset`, moving `offset` past them. A line not yet
/// ended waits, unless this is the `last` read.
fn appended(path: &Path, offset: &mut u64, last: bool) -> Vec<u8> {
    let Ok(mut f) = std::fs::File::open(path) else {
        return Vec::new();
    };
    let len = f.metadata().map_or(0, |m| m.len());
    if len < *offset {
        *offset = 0;
    }
    let mut buf = Vec::new();
    if f.seek(SeekFrom::Start(*offset)).is_err()
        || f.take(len - *offset).read_to_end(&mut buf).is_err()
    {
        return Vec::new();
    }
    let end = match buf.iter().rposition(|&b| b == b'\n') {
        _ if last => buf.len(),
        Some(i) => i + 1,
        None => return Vec::new(),
    };
    *offset += end as u64;
    buf.truncate(end);
    buf
}

/// The saga of a session whose output is appended to a file.
pub struct Pump {
    raw: PathBuf,
    saga: PathBuf,
    offset: u64,
    translator: Translator,
}

impl Pump {
    /// Reads what `raw` gains from here on: the attempt starts at its end.
    pub fn new(raw: PathBuf, saga: PathBuf) -> Pump {
        let offset = std::fs::metadata(&raw).map_or(0, |m| m.len());
        Pump {
            raw,
            saga,
            offset,
            translator: Translator::default(),
        }
    }

    /// Appends the entries of every line written since the last step, at `now_ms`.
    pub fn step(&mut self, now_ms: i64, last: bool) -> std::io::Result<()> {
        let got = appended(&self.raw, &mut self.offset, last);
        let lines: String = String::from_utf8_lossy(&got)
            .lines()
            .flat_map(|l| self.translator.line(l, now_ms))
            .map(|e| Entry::line(&e))
            .collect();
        if lines.is_empty() {
            return Ok(());
        }
        std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.saga)?
            .write_all(lines.as_bytes())
    }
}

/// A session's output read for its `rate_limit_event` lines, each recorded as its Claude config
/// directory's last usage reading.
pub struct UsageTail {
    pub trace: PathBuf,
    pub run: PathBuf,
    pub dir: PathBuf,
    pub offset: u64,
    pub recorded: bool,
}

impl UsageTail {
    /// The tail of an attempt that starts at the end of `trace` as it now stands.
    pub fn from_end(dir: &Path, trace: PathBuf, run: PathBuf) -> UsageTail {
        let offset = std::fs::metadata(&trace).map_or(0, |m| m.len());
        UsageTail {
            trace,
            run,
            dir: dir.to_path_buf(),
            offset,
            recorded: false,
        }
    }

    /// Records every event line appended since the last step. Between events a live session with
    /// a recorded reading holds it current; the `last` step does not, so the reading ages from
    /// the session's end.
    pub fn step(&mut self, now: i64, last: bool) {
        let before = self.recorded;
        let mut saw = false;
        for line in appended(&self.trace, &mut self.offset, last).split(|&b| b == b'\n') {
            if let Some(w) = claude_usage::event_windows(line) {
                let _ = claude_usage::record(&self.run, &self.dir, &w, now);
                saw = true;
            }
        }
        self.recorded |= saw;
        if before && !saw && !last {
            let _ = claude_usage::hold(&self.run, &self.dir, now);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lines;
    use spira_test_id::test_id;
    use std::path::Path;

    const FAR: i64 = 9_999_999_999;

    fn line(five: f64, seven: f64) -> String {
        lines::rate_limit(Some((five, FAR)), (seven, FAR))
    }

    fn tail(d: &testkit::TempDir, dir: &str) -> (UsageTail, PathBuf) {
        let trace = d.path().join("trace.log");
        std::fs::write(&trace, "").unwrap();
        let t = UsageTail::from_end(Path::new(dir), trace.clone(), d.path().to_path_buf());
        (t, trace)
    }

    fn read(d: &testkit::TempDir) -> claude_usage::Reading {
        claude_usage::read(d.path(), Path::new("acc/builder")).unwrap()
    }

    #[test_id(tkqo6zw)]
    #[test]
    fn an_unterminated_last_line_is_recorded_only_on_the_last_step() {
        let d = testkit::TempDir::new("usage-tail");
        let (mut t, trace) = tail(&d, "acc/builder");
        std::fs::write(&trace, line(0.2, 0.3).trim_end()).unwrap();
        t.step(1_000, false);
        assert!(claude_usage::read(d.path(), Path::new("acc/builder")).is_none());
        t.step(1_001, true);
        assert_eq!(read(&d).five_hour.unwrap().util, 0.2);
    }

    #[test_id(tye8t9p)]
    #[test]
    fn two_events_between_beats_leave_the_newest_reading_in_the_directorys_file() {
        let d = testkit::TempDir::new("usage-tail");
        let (mut t, trace) = tail(&d, "acc/builder");
        let mut f = std::fs::OpenOptions::new()
            .append(true)
            .open(&trace)
            .unwrap();
        f.write_all((line(0.2, 0.3) + &line(0.4, 0.5) + &lines::assistant_text("hi")).as_bytes())
            .unwrap();
        t.step(1_000, false);
        let r = read(&d);
        assert_eq!(
            (r.five_hour.unwrap().util, r.seven_day.unwrap().util),
            (0.4, 0.5)
        );
        assert_eq!(r.five_hour.unwrap().observed_at, 1_000);
        f.write_all(line(0.6, 0.7).as_bytes()).unwrap();
        t.step(1_030, false);
        assert_eq!(read(&d).five_hour.unwrap().util, 0.6);
    }

    #[test_id(t786kpm)]
    #[test]
    fn a_re_attempt_records_only_its_own_events_and_its_earlier_window_replaces_the_stored_one() {
        let d = testkit::TempDir::new("usage-tail");
        let trace = d.path().join("trace.log");
        std::fs::write(
            &trace,
            "=== spira attempt 1\n".to_string()
                + &lines::rate_limit(Some((1.0, FAR)), (0.17, FAR + 400_000)),
        )
        .unwrap();
        let mut t = UsageTail::from_end(
            Path::new("acc/builder"),
            trace.clone(),
            d.path().to_path_buf(),
        );
        let mut f = std::fs::OpenOptions::new()
            .append(true)
            .open(&trace)
            .unwrap();
        f.write_all(lines::rate_limit(None, (0.02, FAR)).as_bytes())
            .unwrap();
        t.step(1_000, false);
        let r = read(&d);
        assert_eq!(r.five_hour, None);
        let h = r.seven_day.unwrap();
        assert_eq!((h.util, h.reset, h.observed_at), (0.02, FAR, 1_000));
    }

    #[test_id(tsk4m2c)]
    #[test]
    fn a_tail_that_has_recorded_no_event_writes_no_file_on_steps() {
        let d = testkit::TempDir::new("usage-tail");
        let (mut t, _) = tail(&d, "acc/builder");
        t.step(1_000, false);
        t.step(1_600, false);
        assert!(!d.path().join("account-reading.d").exists());
    }
}
