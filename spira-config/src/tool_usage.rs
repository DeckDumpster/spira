//! The remaining usage of a tool's account, read by the tool's own usage command at most once per
//! window across every process, and kept under `<run>/tool-usage.d/<tool>`.

use crate::bounded::Counted as _;
use crate::claude_usage::{Held, Reading};
use serde_json::Value;
use std::io::Write;
use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

pub const DEFAULT_WINDOW_SECS: i64 = 60;
/// How long a used-up quota lasts when the provider gives no reset time and the tool declares none.
pub const DEFAULT_QUOTA_WINDOW_SECS: i64 = 5 * 3600;
const CALL_LIMIT: Duration = Duration::from_secs(20);

/// The last reading of a tool's account and whether the newest call failed.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ToolReading {
    pub reading: Reading,
    pub failed: Option<String>,
}

fn dir(run: &Path) -> PathBuf {
    run.join("tool-usage.d")
}

pub fn read(run: &Path, tool: &str) -> Option<ToolReading> {
    let v: Value = serde_json::from_slice(&std::fs::read(dir(run).join(tool)).ok()?).ok()?;
    let held = |k: &str| v.get(k).and_then(Held::from_json);
    Some(ToolReading {
        reading: Reading {
            five_hour: held("five_hour"),
            seven_day: held("seven_day"),
            held_at: None,
        },
        failed: v.get("failed").and_then(Value::as_str).map(String::from),
    })
}

fn write(run: &Path, tool: &str, r: &ToolReading) -> std::io::Result<()> {
    let d = dir(run);
    std::fs::create_dir_all(&d)?;
    let body = serde_json::json!({
        "five_hour": r.reading.five_hour.map(Held::to_json),
        "seven_day": r.reading.seven_day.map(Held::to_json),
        "failed": r.failed,
    });
    let tmp = d.join(format!(".{tool}.{}.tmp", std::process::id()));
    std::fs::write(&tmp, serde_json::to_vec(&body).expect("json serialises"))?;
    std::fs::rename(&tmp, d.join(tool))
}

fn fraction(w: &Value, now: i64) -> Option<Held> {
    let num = |ks: &[&str]| ks.iter().find_map(|k| w.get(*k).and_then(Value::as_f64));
    let pct = |x: f64| if x > 1.0 { x / 100.0 } else { x };
    let util = num(&["utilization", "used_fraction"])
        .or_else(|| num(&["used_percent", "percent_used"]).map(|p| p / 100.0))
        .or_else(|| num(&["remaining_fraction", "remaining"]).map(|r| 1.0 - pct(r)))
        .or_else(|| num(&["remaining_percent"]).map(|p| 1.0 - p / 100.0))?;
    let reset = num(&["resets_at", "reset_at", "resetsAt", "reset"])?;
    let reset = if reset > 1e11 { reset / 1000.0 } else { reset } as i64;
    ((0.0..=1.0).contains(&util) && reset > now).then_some(Held {
        util,
        reset,
        observed_at: now,
    })
}

/// The five-hour and weekly windows of a usage answer. `Err` when neither can be read.
pub fn parse(answer: &str, now: i64) -> Result<Reading, &'static str> {
    let v: Value = serde_json::from_str(answer).map_err(|_| "unreadable answer")?;
    let find = |keys: &[&str]| {
        let at = |root: &Value| {
            keys.iter()
                .find_map(|k| root.get(*k))
                .and_then(|w| fraction(w, now))
        };
        at(&v).or_else(|| {
            ["usage", "windows"]
                .iter()
                .find_map(|k| v.get(*k))
                .and_then(at)
        })
    };
    let r = Reading {
        five_hour: find(&["five_hour", "fiveHour", "5h"]),
        seven_day: find(&["weekly", "seven_day", "sevenDay", "week", "7d"]),
        held_at: None,
    };
    (r.five_hour.is_some() || r.seven_day.is_some())
        .then_some(r)
        .ok_or("unreadable answer")
}

/// What one call is made of.
#[derive(Clone, Debug)]
pub struct Source {
    pub tool: String,
    pub command: Vec<String>,
    pub home: PathBuf,
    pub window_secs: i64,
}

fn run_command(src: &Source) -> Result<String, &'static str> {
    let (prog, args) = src.command.split_first().ok_or("no command")?;
    let home = if src.home.is_absolute() {
        src.home.clone()
    } else {
        let found = Command::new("podman")
            .args(["volume", "inspect", "--format", "{{.Mountpoint}}"])
            .arg(&src.home)
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .counted()
            .output()
            .map_err(|_| "could not run")?;
        PathBuf::from(String::from_utf8_lossy(&found.stdout).trim())
    };
    if !home.is_absolute() {
        return Err("could not run");
    }
    let prog = match prog.strip_prefix("~/") {
        Some(rest) => home.join(rest).display().to_string(),
        None => prog.clone(),
    };
    let mut child = Command::new(prog)
        .args(args)
        .env("HOME", &home)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .counted()
        .spawn()
        .map_err(|_| "could not run")?;
    let mut out = child.stdout.take().ok_or("could not run")?;
    let reader = std::thread::spawn(move || {
        let mut s = String::new();
        std::io::Read::read_to_string(&mut out, &mut s).map(|_| s)
    });
    let start = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(s)) => break s,
            Ok(None) if start.elapsed() < CALL_LIMIT => {
                std::thread::sleep(Duration::from_millis(20))
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return Err("timed out");
            }
        }
    };
    let text = reader
        .join()
        .ok()
        .and_then(Result::ok)
        .ok_or("unreadable answer")?;
    status.success().then_some(text).ok_or("call failed")
}

/// Records that the tool's quota is used up until `until`.
pub fn record_used_up(run: &Path, tool: &str, until: i64, now: i64) -> std::io::Result<()> {
    let mut kept = read(run, tool).unwrap_or_default();
    kept.reading = crate::claude_usage::spent_until(kept.reading, until, now);
    kept.failed = None;
    write(run, tool, &kept)
}

/// Makes the call when no attempt was made in the window ending at `now`, else leaves the last
/// reading. An attempt in flight in another process is left to finish. Returns whether it called.
pub fn refresh(run: &Path, src: &Source, now: i64) -> bool {
    refresh_with(run, src, now, || run_command(src))
}

pub fn refresh_with(
    run: &Path,
    src: &Source,
    now: i64,
    call: impl FnOnce() -> Result<String, &'static str>,
) -> bool {
    let d = dir(run);
    if std::fs::create_dir_all(&d).is_err() {
        return false;
    }
    if read(run, &src.tool).is_some_and(|t| {
        [t.reading.five_hour, t.reading.seven_day]
            .iter()
            .flatten()
            .any(|h| h.used_up(now))
    }) {
        return false;
    }
    let Ok(lock) = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(d.join(format!("{}.attempt", src.tool)))
    else {
        return false;
    };
    // SAFETY: flock on a descriptor this function owns.
    if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        return false;
    }
    let mut stamp = String::new();
    let _ = std::io::Read::read_to_string(&mut &lock, &mut stamp);
    let last = stamp.trim().parse::<i64>().ok();
    if last.is_some_and(|l| now < l + src.window_secs && now >= l - src.window_secs) {
        return false;
    }
    let mut f = &lock;
    let marked = lock.set_len(0).is_ok()
        && std::io::Seek::rewind(&mut f).is_ok()
        && f.write_all(now.to_string().as_bytes()).is_ok()
        && f.flush().is_ok();
    if !marked {
        return false;
    }
    let mut kept = read(run, &src.tool).unwrap_or_default();
    match call().and_then(|a| parse(&a, now)) {
        Ok(reading) => {
            kept = ToolReading {
                reading,
                failed: None,
            }
        }
        Err(why) => kept.failed = Some(why.to_string()),
    }
    let _ = write(run, &src.tool, &kept);
    true
}

/// Starts a refresh that nothing waits on, so allocating never waits on the call.
pub fn refresh_detached(run: &Path, src: Source, now: i64) -> std::thread::JoinHandle<bool> {
    let run = run.to_path_buf();
    std::thread::spawn(move || refresh(&run, &src, now))
}

/// Waits for `handle` at most `limit`; the call it runs is bounded already.
pub fn wait(handle: std::thread::JoinHandle<bool>, limit: Duration) {
    let start = Instant::now();
    while !handle.is_finished() && start.elapsed() < limit {
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use spira_test_id::test_id;
    use std::sync::Arc;

    const T0: i64 = 1_000_000;

    /// A usage command that counts its calls in `calls` and prints `body` after `pause` seconds.
    fn command(d: &Path, body: &str, exit: i32, pause: &str) -> Source {
        let script = d.join("usage");
        testkit::write_exe(
            &script,
            &format!(
                "#!/bin/sh\necho x >> '{}'\nsleep {pause}\ncat <<'EOF'\n{body}\nEOF\nexit {exit}\n",
                d.join("calls").display()
            ),
        );
        Source {
            tool: "t".into(),
            command: vec![script.display().to_string()],
            home: d.to_path_buf(),
            window_secs: 60,
        }
    }

    fn calls(d: &Path) -> usize {
        std::fs::read_to_string(d.join("calls")).map_or(0, |s| s.lines().count())
    }

    fn good() -> String {
        format!(
            r#"{{"five_hour":{{"utilization":0.25,"resets_at":{}}},"weekly":{{"remaining_percent":60,"resets_at":{}}}}}"#,
            T0 + 3_600,
            T0 + 86_400
        )
    }

    #[test_id(taeuxiw)]
    #[test]
    fn a_hundred_attempts_in_a_window_make_one_call_and_the_next_window_one_more() {
        let d = testkit::TempDir::new("tool-usage-window");
        let src = command(d.path(), &good(), 0, "0");
        let run = d.path().join("run");
        let made = (0..100).filter(|i| refresh(&run, &src, T0 + i / 2)).count();
        assert_eq!((made, calls(d.path())), (1, 1));
        let r = read(&run, "t").unwrap();
        assert_eq!(r.reading.five_hour.unwrap().util, 0.25);
        assert!((r.reading.seven_day.unwrap().util - 0.4).abs() < 1e-9);
        assert!(refresh(&run, &src, T0 + 60));
        assert!(!refresh(&run, &src, T0 + 61));
        assert_eq!(calls(d.path()), 2);
    }

    #[test_id(tuq0003)]
    #[test]
    fn a_used_up_quota_is_not_asked_about_until_its_reset_and_then_one_call_replaces_it() {
        let d = testkit::TempDir::new("tool-usage-used-up");
        let later = format!(
            r#"{{"five_hour":{{"utilization":0.25,"resets_at":{}}}}}"#,
            T0 + 10_800
        );
        let src = command(d.path(), &later, 0, "0");
        let run = d.path().join("run");
        record_used_up(&run, "t", T0 + 7_200, T0).unwrap();
        assert!((0..50).all(|i| !refresh(&run, &src, T0 + i * 100)));
        assert_eq!(calls(d.path()), 0);
        assert!(refresh(&run, &src, T0 + 7_200));
        assert_eq!(calls(d.path()), 1);
        assert_eq!(
            read(&run, "t").unwrap().reading.five_hour.unwrap().util,
            0.25
        );
    }

    #[test_id(t0b55sz)]
    #[test]
    fn another_process_or_a_restart_inside_the_window_makes_no_second_call() {
        let d = testkit::TempDir::new("tool-usage-restart");
        let src = command(d.path(), &good(), 0, "0");
        let run = d.path().join("run");
        assert!(refresh(&run, &src, T0));
        assert!(!refresh(&run, &src.clone(), T0 + 59));
        let src = Arc::new(command(d.path(), &good(), 0, "0.3"));
        let run = Arc::new(run);
        let made: usize = (0..8)
            .map(|_| {
                let (src, run) = (src.clone(), run.clone());
                std::thread::spawn(move || refresh(&run, &src, T0 + 600))
            })
            .collect::<Vec<_>>()
            .into_iter()
            .map(|h| usize::from(h.join().unwrap()))
            .sum();
        assert_eq!((made, calls(d.path())), (1, 2));
    }

    #[test_id(tkuj66l)]
    #[test]
    fn a_failed_or_unreadable_call_keeps_the_last_reading_and_is_not_retried_in_the_window() {
        let d = testkit::TempDir::new("tool-usage-fail");
        let run = d.path().join("run");
        let ok = command(d.path(), &good(), 0, "0");
        assert!(refresh(&run, &ok, T0));
        let before = read(&run, "t").unwrap();
        for (at, body, exit, why) in [
            (T0 + 60, "{}", 1, "call failed"),
            (T0 + 120, "not json", 0, "unreadable answer"),
        ] {
            let bad = command(d.path(), body, exit, "0");
            assert!(refresh(&run, &bad, at));
            assert!(!refresh(&run, &bad, at + 1));
            let now = read(&run, "t").unwrap();
            assert_eq!(now.reading, before.reading);
            assert_eq!(now.failed.as_deref(), Some(why));
        }
        let ok = command(d.path(), &good(), 0, "0");
        assert!(refresh(&run, &ok, T0 + 180));
        assert_eq!(read(&run, "t").unwrap().failed, None);
    }

    #[test_id(tev6flw)]
    #[test]
    fn an_answer_with_a_window_past_its_reset_or_out_of_range_reads_only_the_other() {
        let at = T0;
        let r = parse(
            &format!(r#"{{"five_hour":{{"utilization":1.5,"resets_at":{}}},"weekly":{{"used_percent":10,"resets_at":{}}}}}"#, at + 5, at + 9),
            at,
        )
        .unwrap();
        assert_eq!((r.five_hour, r.seven_day.unwrap().util), (None, 0.1));
        assert!(parse(r#"{"five_hour":{"utilization":0.1,"resets_at":1}}"#, at).is_err());
    }
}
