//! A session's trace read for `rate_limit_event` lines, each recorded as its Claude config
//! directory's last usage reading.

use spira_config::claude_usage;
use std::io::{Read, Seek, SeekFrom};
use std::path::PathBuf;

pub struct UsageTail {
    pub trace: PathBuf,
    pub run: PathBuf,
    pub dir: PathBuf,
    pub offset: u64,
    pub recorded: bool,
}

impl UsageTail {
    /// Records every event line appended since the last step. A line not yet ended waits,
    /// unless this is the `last` step, when the session has ended and nothing more will end it.
    /// Between events a live session with a recorded reading holds it current; the `last` step
    /// does not, so the reading ages from the session's end.
    pub fn step(&mut self, now: i64, last: bool) {
        let before = self.recorded;
        let saw = self.ingest(now, last);
        self.recorded |= saw;
        if before && !saw && !last {
            let _ = claude_usage::hold(&self.run, &self.dir, now);
        }
    }

    fn ingest(&mut self, now: i64, last: bool) -> bool {
        let mut saw = false;
        let Ok(mut f) = std::fs::File::open(&self.trace) else {
            return false;
        };
        let len = f.metadata().map_or(0, |m| m.len());
        if len < self.offset {
            self.offset = 0;
        }
        if f.seek(SeekFrom::Start(self.offset)).is_err() {
            return false;
        }
        let mut buf = Vec::new();
        if f.take(len - self.offset).read_to_end(&mut buf).is_err() {
            return false;
        }
        let end = match buf.iter().rposition(|&b| b == b'\n') {
            _ if last => buf.len(),
            Some(i) => i + 1,
            None => return false,
        };
        self.offset += end as u64;
        for line in buf[..end].split(|&b| b == b'\n') {
            if let Some(w) = claude_usage::event_windows(line) {
                let _ = claude_usage::record(&self.run, &self.dir, &w, now);
                saw = true;
            }
        }
        saw
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::path::Path;

    const FAR: i64 = 9_999_999_999;

    fn line(five: f64, seven: f64) -> String {
        format!(
            r#"{{"type":"rate_limit_event","rate_limit_info":{{"unifiedWindows":{{"five_hour":{{"utilization":{five},"resetsAt":{FAR}}},"seven_day":{{"utilization":{seven},"resetsAt":{FAR}}}}}}}}}"#
        ) + "\n"
    }

    fn tail(d: &testkit::TempDir, dir: Option<&str>) -> (UsageTail, PathBuf) {
        let trace = d.path().join("trace.log");
        std::fs::write(&trace, "").unwrap();
        let t = UsageTail {
            trace: trace.clone(),
            run: d.path().to_path_buf(),
            dir: PathBuf::from(dir.unwrap_or("acc/none")),
            offset: 0,
            recorded: false,
        };
        (t, trace)
    }

    #[test_id(tkqo6zw)]
    #[test]
    fn an_unterminated_last_line_is_recorded_only_on_the_last_step() {
        let d = testkit::TempDir::new("usage-tail");
        let (mut t, trace) = tail(&d, Some("acc/builder"));
        std::fs::write(&trace, line(0.2, 0.3).trim_end()).unwrap();
        t.step(1_000, false);
        assert!(claude_usage::read(d.path(), Path::new("acc/builder")).is_none());
        t.step(1_001, true);
        assert_eq!(
            claude_usage::read(d.path(), Path::new("acc/builder"))
                .unwrap()
                .five_hour
                .unwrap()
                .util,
            0.2
        );
    }

    #[test_id(tye8t9p)]
    #[test]
    fn two_events_between_beats_leave_the_newest_reading_in_the_directorys_file() {
        let d = testkit::TempDir::new("usage-tail");
        let (mut t, trace) = tail(&d, Some("acc/builder"));
        let mut f = std::fs::OpenOptions::new()
            .append(true)
            .open(&trace)
            .unwrap();
        f.write_all((line(0.2, 0.3) + &line(0.4, 0.5) + "{\"type\":\"assistant\"}\n").as_bytes())
            .unwrap();
        t.step(1_000, false);
        let r = claude_usage::read(d.path(), Path::new("acc/builder")).unwrap();
        assert_eq!(
            (r.five_hour.unwrap().util, r.seven_day.unwrap().util),
            (0.4, 0.5)
        );
        assert_eq!(r.five_hour.unwrap().observed_at, 1_000);
        f.write_all(line(0.6, 0.7).as_bytes()).unwrap();
        t.step(1_030, false);
        assert_eq!(
            claude_usage::read(d.path(), Path::new("acc/builder"))
                .unwrap()
                .five_hour
                .unwrap()
                .util,
            0.6
        );
    }

    #[test_id(t786kpm)]
    #[test]
    fn a_re_attempt_records_only_its_own_events_and_its_earlier_window_replaces_the_stored_one() {
        let d = testkit::TempDir::new("usage-tail");
        let ev = |five: Option<(f64, i64)>, seven: (f64, i64)| {
            let f = five.map_or(String::new(), |(u, r)| {
                format!(r#""five_hour":{{"utilization":{u},"resetsAt":{r}}},"#)
            });
            format!(
                r#"{{"type":"rate_limit_event","rate_limit_info":{{"unifiedWindows":{{{f}"seven_day":{{"utilization":{},"resetsAt":{}}}}}}}}}"#,
                seven.0, seven.1
            ) + "\n"
        };
        let trace = d.path().join("trace.log");
        std::fs::write(
            &trace,
            "=== spira attempt 1\n".to_string() + &ev(Some((1.0, FAR)), (0.17, FAR + 400_000)),
        )
        .unwrap();
        let mut t = crate::run::usage_tail_for(
            Some(Path::new("acc/builder")),
            trace.clone(),
            d.path().to_path_buf(),
        )
        .unwrap();
        let mut f = std::fs::OpenOptions::new()
            .append(true)
            .open(&trace)
            .unwrap();
        f.write_all(ev(None, (0.02, FAR)).as_bytes()).unwrap();
        t.step(1_000, false);
        let r = claude_usage::read(d.path(), Path::new("acc/builder")).unwrap();
        assert_eq!(r.five_hour, None);
        let h = r.seven_day.unwrap();
        assert_eq!((h.util, h.reset, h.observed_at), (0.02, FAR, 1_000));
    }

    #[test_id(tublch7)]
    #[test]
    fn a_session_on_no_account_directory_writes_nothing_under_account_reading() {
        let d = testkit::TempDir::new("usage-tail");
        let beat =
            crate::run::usage_tail_for(None, d.path().join("trace.log"), d.path().to_path_buf());
        assert!(beat.is_none());
        assert!(!d.path().join("account-reading.d").exists());
    }

    fn builder_and_other(
        d: &testkit::TempDir,
    ) -> (
        Vec<PathBuf>,
        impl Fn(&Path) -> Option<claude_usage::Reading> + '_,
    ) {
        let dirs = vec![PathBuf::from("acc/builder"), PathBuf::from("acc/other")];
        let w = |u: f64| {
            (
                None,
                Some(serde_json::json!({"utilization": u, "resetsAt": FAR})),
            )
        };
        claude_usage::record(d.path(), Path::new("acc/other"), &w(0.30), 2_100).unwrap();
        (dirs, move |p: &Path| claude_usage::read(d.path(), p))
    }

    #[test_id(tsk4m2a)]
    #[test]
    fn a_session_with_no_new_event_keeps_its_accounts_reading_current() {
        let d = testkit::TempDir::new("usage-tail");
        let (mut t, trace) = tail(&d, Some("acc/builder"));
        std::fs::write(&trace, line(0.5, 0.5)).unwrap();
        t.step(1_000, false);
        t.step(1_600, false);
        t.step(2_200, false);
        let (dirs, rd) = builder_and_other(&d);
        let p = crate::account_pick::pick(&dirs, &rd, &|_| true, 2_200);
        assert_eq!(
            p.scores[0],
            crate::account_pick::DirScore::Score(50.0 / ((FAR - 2_200) as f64 / 3600.0))
        );
        assert_eq!(p.index, 1);
        let r = claude_usage::read(d.path(), Path::new("acc/builder")).unwrap();
        assert_eq!(
            (r.held_at, r.seven_day.unwrap().observed_at),
            (Some(2_200), 1_000)
        );
    }

    #[test_id(tsk4m2b)]
    #[test]
    fn a_reading_goes_stale_once_the_last_step_has_passed() {
        let d = testkit::TempDir::new("usage-tail");
        let (mut t, trace) = tail(&d, Some("acc/builder"));
        std::fs::write(&trace, line(0.5, 0.5)).unwrap();
        t.step(1_000, false);
        t.step(2_000, false);
        t.step(3_000, true);
        let dirs = vec![PathBuf::from("acc/builder"), PathBuf::from("acc/other")];
        let rd = |p: &Path| claude_usage::read(d.path(), p);
        let p = crate::account_pick::pick(&dirs, &rd, &|_| true, 3_000 + 901);
        assert_eq!(
            p.scores[0],
            crate::account_pick::DirScore::Score(f64::INFINITY)
        );
    }

    #[test_id(tsk4m2c)]
    #[test]
    fn a_tail_that_has_recorded_no_event_writes_no_file_on_steps() {
        let d = testkit::TempDir::new("usage-tail");
        let (mut t, _) = tail(&d, Some("acc/builder"));
        t.step(1_000, false);
        t.step(1_600, false);
        assert!(!d.path().join("account-reading.d").exists());
    }
}
