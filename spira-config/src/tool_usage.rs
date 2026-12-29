//! The remaining usage of a sign-in's account, read by the tool's own usage command at most once per
//! window across every process, and kept under `<run>/tool-usage.d/<sign-in key>`. The command runs
//! where the sign-in works, in the tool's box; the host only reads what the box kept.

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
/// The family of the default model, which sessions run on; a grouped answer names its groups by it.
const SESSION_GROUP: &str = "Gemini";

/// The last reading of a tool's account and whether the newest call failed.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ToolReading {
    pub reading: Reading,
    pub failed: Option<String>,
}

pub const DIR: &str = "tool-usage.d";

fn dir(run: &Path) -> PathBuf {
    run.join(DIR)
}

/// The name a sign-in's reading and lock are kept under.
pub fn key(entry: &crate::SignInEntry) -> String {
    entry.to_string().replace('/', "%")
}

pub fn read(run: &Path, key: &str) -> Option<ToolReading> {
    let v: Value = serde_json::from_slice(&std::fs::read(dir(run).join(key)).ok()?).ok()?;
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

fn write(run: &Path, key: &str, r: &ToolReading) -> std::io::Result<()> {
    let d = dir(run);
    std::fs::create_dir_all(&d)?;
    let body = serde_json::json!({
        "five_hour": r.reading.five_hour.map(Held::to_json),
        "seven_day": r.reading.seven_day.map(Held::to_json),
        "failed": r.failed,
    });
    let tmp = d.join(format!(".{key}.{}.tmp", std::process::id()));
    std::fs::write(&tmp, serde_json::to_vec(&body).expect("json serialises"))?;
    std::fs::rename(&tmp, d.join(key))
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

/// A window of a grouped answer. One nobody has used has no reset time: it starts when first used.
fn bucket(group: &Value, window: &str, length: i64, now: i64) -> Result<Held, String> {
    let missing = |what: &str| format!("no {what} in the {SESSION_GROUP} group's {window} window");
    let b = group["buckets"]
        .as_array()
        .and_then(|all| all.iter().find(|b| b["window"] == window))
        .ok_or_else(|| format!("no {window} window in the {SESSION_GROUP} group"))?;
    let left = b["remaining_fraction"]
        .as_f64()
        .filter(|r| (0.0..=1.0).contains(r))
        .ok_or_else(|| missing("remaining_fraction"))?;
    let reset = match b.get("reset_time") {
        None => (left == 1.0).then_some(now + length),
        Some(t) => t
            .as_str()
            .and_then(tsd::parse_ts)
            .map(|t| t as i64)
            .filter(|t| *t > now),
    };
    Ok(Held {
        util: 1.0 - left,
        reset: reset.ok_or_else(|| missing("coming reset_time"))?,
        observed_at: now,
    })
}

fn grouped(groups: &[Value], now: i64) -> Result<Reading, String> {
    let group = groups
        .iter()
        .find(|g| {
            g["name"]
                .as_str()
                .is_some_and(|n| n.starts_with(SESSION_GROUP))
        })
        .ok_or_else(|| format!("no {SESSION_GROUP} group"))?;
    Ok(Reading {
        five_hour: Some(bucket(group, "5h", 5 * 3600, now)?),
        seven_day: Some(bucket(group, "weekly", 7 * 86_400, now)?),
        held_at: None,
    })
}

fn flat(v: &Value, now: i64) -> Result<Reading, String> {
    let find = |keys: &[&str]| {
        let at = |root: &Value| {
            keys.iter()
                .find_map(|k| root.get(*k))
                .and_then(|w| fraction(w, now))
        };
        at(v).or_else(|| {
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
        .ok_or_else(|| "no command.data.groups, five-hour window or weekly window".to_string())
}

/// The five-hour and weekly windows of a usage answer. `Err` says what was missing.
pub fn parse(answer: &str, now: i64) -> Result<Reading, String> {
    serde_json::from_str::<Value>(answer)
        .map_err(|_| "not JSON".to_string())
        .and_then(|v| match v["command"]["data"]["groups"].as_array() {
            Some(groups) => grouped(groups, now),
            None => flat(&v, now),
        })
        .map_err(|why| format!("unreadable answer: {why}"))
}

/// What one call is made of.
#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
pub struct Source {
    pub key: String,
    pub command: Vec<String>,
    /// The environment the command runs in, the tool's own.
    #[serde(default)]
    pub env: std::collections::BTreeMap<String, String>,
    /// The sign-in as the process that makes the call sees it.
    pub home: PathBuf,
    pub window_secs: i64,
}

fn failure_line(stderr: &[u8], home: &Path) -> String {
    let text = String::from_utf8_lossy(stderr).replace(&home.display().to_string(), "~");
    let line = text.lines().map(str::trim).find(|l| !l.is_empty());
    line.map_or("call failed".to_string(), |l| {
        format!("call failed: {}", l.chars().take(200).collect::<String>())
    })
}

fn run_command(src: &Source) -> Result<String, String> {
    let (prog, args) = src.command.split_first().ok_or("no command")?;
    let prog = match prog.strip_prefix("~/") {
        Some(rest) => src.home.join(rest).display().to_string(),
        None => prog.clone(),
    };
    let mut child = Command::new(prog)
        .args(args)
        .env_clear()
        .envs(&src.env)
        .env("HOME", &src.home)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .counted()
        .spawn()
        .map_err(|_| "could not run")?;
    let mut out = child.stdout.take().ok_or("could not run")?;
    let mut err = child.stderr.take().ok_or("could not run")?;
    let reader = std::thread::spawn(move || {
        let mut s = String::new();
        std::io::Read::read_to_string(&mut out, &mut s).map(|_| s)
    });
    let errors = std::thread::spawn(move || {
        let mut s = Vec::new();
        let _ = std::io::Read::read_to_end(&mut err, &mut s);
        s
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
                return Err("timed out".into());
            }
        }
    };
    let text = reader
        .join()
        .ok()
        .and_then(Result::ok)
        .ok_or("unreadable answer")?;
    if status.success() {
        Ok(text)
    } else {
        Err(failure_line(&errors.join().unwrap_or_default(), &src.home))
    }
}

/// Records that the tool's quota is used up until `until`.
pub fn record_used_up(run: &Path, key: &str, until: i64, now: i64) -> std::io::Result<()> {
    let mut kept = read(run, key).unwrap_or_default();
    kept.reading = crate::claude_usage::spent_until(kept.reading, until, now);
    kept.failed = None;
    write(run, key, &kept)
}

/// Takes the window ending at `now` for the stamp file `name`: the file, locked, when nobody has
/// in the window; `None` when somebody has, or is doing so now.
fn claim(d: &Path, name: &str, window_secs: i64, now: i64) -> Option<std::fs::File> {
    let lock = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(d.join(name))
        .ok()?;
    // SAFETY: flock on a descriptor this function owns.
    if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        return None;
    }
    let mut stamp = String::new();
    let _ = std::io::Read::read_to_string(&mut &lock, &mut stamp);
    let last = stamp.trim().parse::<i64>().ok();
    if last.is_some_and(|l| now < l + window_secs && now >= l - window_secs) {
        return None;
    }
    let mut f = &lock;
    let marked = lock.set_len(0).is_ok()
        && std::io::Seek::rewind(&mut f).is_ok()
        && f.write_all(now.to_string().as_bytes()).is_ok()
        && f.flush().is_ok();
    marked.then_some(lock)
}

fn spent(key: &str, run: &Path, now: i64) -> bool {
    read(run, key).is_some_and(|t| {
        [t.reading.five_hour, t.reading.seven_day]
            .iter()
            .flatten()
            .any(|h| h.used_up(now))
    })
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
    call: impl FnOnce() -> Result<String, String>,
) -> bool {
    let d = dir(run);
    if std::fs::create_dir_all(&d).is_err() || spent(&src.key, run, now) {
        return false;
    }
    let Some(_lock) = claim(&d, &format!("{}.attempt", src.key), src.window_secs, now) else {
        return false;
    };
    let mut kept = read(run, &src.key).unwrap_or_default();
    match call().and_then(|a| parse(&a, now)) {
        Ok(reading) => {
            kept = ToolReading {
                reading,
                failed: None,
            }
        }
        Err(why) => kept.failed = Some(why),
    }
    let _ = write(run, &src.key, &kept);
    true
}

/// Whether a reading is owed for `src` now: none holds a window that has not reset, or the
/// newest call failed, and the window's call is still to be made. The host asks this of the
/// state the box keeps; it never makes the call.
pub fn owed(run: &Path, src: &Source, now: i64) -> bool {
    let current = read(run, &src.key).is_some_and(|t| {
        let held: Vec<Held> = [t.reading.five_hour, t.reading.seven_day]
            .into_iter()
            .flatten()
            .collect();
        t.failed.is_none() && !held.is_empty() && held.iter().all(|h| now < h.reset)
    });
    if current || spent(&src.key, run, now) {
        return false;
    }
    let stamp = std::fs::read_to_string(dir(run).join(format!("{}.attempt", src.key)))
        .ok()
        .and_then(|s| s.trim().parse::<i64>().ok());
    !stamp.is_some_and(|l| now < l + src.window_secs && now >= l - src.window_secs)
}

/// Takes the right to start the box that only reads `src`'s usage: one per window.
pub fn claim_reader(run: &Path, src: &Source, now: i64) -> bool {
    let d = dir(run);
    std::fs::create_dir_all(&d).is_ok()
        && claim(&d, &format!("{}.reader", src.key), src.window_secs, now).is_some()
}

/// What a session about to start on a sign-in may do, by its account's usage.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum Gate {
    Open,
    UsedUp { until: i64 },
    Unreadable(String),
}

/// The check a boxed session makes before it takes up its item: one call per window across every
/// box, and no start on a reading that failed, is missing or has run out.
pub fn gate(run: &Path, src: &Source, now: i64) -> Gate {
    refresh(run, src, now);
    let Some(kept) = read(run, &src.key) else {
        return Gate::Unreadable("no usage reading has been taken".to_string());
    };
    if let Some(why) = kept.failed {
        return Gate::Unreadable(why);
    }
    let held: Vec<Held> = [kept.reading.five_hour, kept.reading.seven_day]
        .into_iter()
        .flatten()
        .collect();
    let until = held
        .iter()
        .filter(|h| h.used_up(now))
        .map(|h| h.reset)
        .max();
    match until {
        Some(until) => Gate::UsedUp { until },
        None if !held.is_empty() && held.iter().all(|h| now < h.reset) => Gate::Open,
        None => Gate::Unreadable("the last usage reading has run out".to_string()),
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
            key: "t".into(),
            command: vec![script.display().to_string()],
            home: d.to_path_buf(),
            window_secs: 60,
            ..Default::default()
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
        let src = command(d.path(), &good(), 0, "0");
        assert!(refresh_with(&run, &src, T0, || Ok(good())));
        let before = read(&run, "t").unwrap();
        let home = d.path().display().to_string();
        let leaky = format!("boom at {home}/secret");
        for (at, answer, why) in [
            (T0 + 60, Err("call failed".to_string()), "call failed"),
            (
                T0 + 120,
                Ok("not json".to_string()),
                "unreadable answer: not JSON",
            ),
            (
                T0 + 180,
                Err(failure_line(leaky.as_bytes(), d.path())),
                "call failed: boom at ~/secret",
            ),
        ] {
            assert!(refresh_with(&run, &src, at, || answer));
            assert!(!refresh_with(&run, &src, at + 1, || panic!(
                "retried in the window"
            )));
            let now = read(&run, "t").unwrap();
            assert_eq!(now.reading, before.reading);
            assert_eq!(now.failed.as_deref(), Some(why));
            let kept = std::fs::read_to_string(dir(&run).join("t")).unwrap();
            assert!(!kept.contains(&home), "{kept}");
        }
        assert!(refresh_with(&run, &src, T0 + 240, || Ok(good())));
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

    /// The shape `agy usage --json` answers in, long texts left out.
    fn grouped_answer(name: &str, five_hour: &str, weekly: &str) -> String {
        format!(
            r#"{{"conversation_id":"","status":"SUCCESS","command":{{"name":"usage","data":{{"groups":[
            {{"name":"{name}","buckets":[
              {{"id":"gemini-weekly","window":"weekly",{weekly}}},
              {{"id":"gemini-5h","window":"5h",{five_hour}}}]}},
            {{"name":"Claude and GPT models","buckets":[
              {{"id":"3p-weekly","window":"weekly","remaining_fraction":1}},
              {{"id":"3p-5h","window":"5h","remaining_fraction":1}}]}}]}}}}}}"#
        )
    }

    #[test_id(tw8nr3c)]
    #[test]
    fn a_grouped_answer_is_read_from_the_default_models_group_and_an_unused_window_is_unused() {
        let now = tsd::parse_ts("2026-12-29T22:53:47Z").unwrap() as i64;
        let read = |five: &str, week: &str| {
            let r = parse(&grouped_answer("Gemini Models", five, week), now).unwrap();
            (r.five_hour.unwrap(), r.seven_day.unwrap())
        };
        let full = r#""remaining_fraction":1"#;
        let at = |left: &str, reset: &str| {
            format!(r#""remaining_fraction":{left},"reset_time":"{reset}""#)
        };
        let (five, week) = read(
            &at("1", "2026-12-30T03:53:47Z"),
            &at("0.25", "2027-01-05T22:53:47Z"),
        );
        assert_eq!((five.util, five.reset), (0.0, now + 5 * 3600));
        assert_eq!((week.util, week.reset), (0.75, now + 7 * 86_400));
        let (five, week) = read(full, full);
        assert_eq!((five.util, five.reset), (0.0, now + 5 * 3600));
        assert_eq!((week.util, week.reset), (0.0, now + 7 * 86_400));
        let (five, _) = read(&at("0", "2026-12-29T23:00:00Z"), full);
        assert!(five.used_up(now));

        let why = |name: &str, five: &str| parse(&grouped_answer(name, five, full), now);
        assert_eq!(
            why("Other models", full).unwrap_err(),
            "unreadable answer: no Gemini group"
        );
        assert_eq!(
            why("Gemini Models", r#""remaining_fraction":0.5"#).unwrap_err(),
            "unreadable answer: no coming reset_time in the Gemini group's 5h window"
        );
        assert!(why("Gemini Models", r#""disabled":true"#)
            .unwrap_err()
            .contains("no remaining_fraction"));
    }

    fn with_key(src: &Source, key: &str) -> Source {
        Source {
            key: key.into(),
            ..src.clone()
        }
    }

    #[test_id(tu5i001)]
    #[test]
    fn two_sign_ins_of_one_tool_keep_their_own_reading_and_their_own_window() {
        let d = testkit::TempDir::new("tool-usage-sign-ins");
        let run = d.path().join("run");
        let entry = |p: &str| crate::SignInEntry {
            tool: "agy".into(),
            path: p.into(),
        };
        let (a, b) = (key(&entry("agy-a")), key(&entry("agy-b")));
        let base = command(d.path(), &good(), 0, "0");
        assert!(refresh(&run, &with_key(&base, &a), T0));
        let spent = command(
            d.path(),
            &format!(
                r#"{{"five_hour":{{"utilization":1.0,"resets_at":{}}}}}"#,
                T0 + 600
            ),
            0,
            "0",
        );
        assert!(refresh(&run, &with_key(&spent, &b), T0 + 1));
        assert_eq!(
            read(&run, &a).unwrap().reading.five_hour.unwrap().util,
            0.25
        );
        assert_eq!(read(&run, &b).unwrap().reading.five_hour.unwrap().util, 1.0);
        assert_eq!(gate(&run, &with_key(&base, &a), T0 + 2), Gate::Open);
        assert_eq!(
            gate(&run, &with_key(&base, &b), T0 + 2),
            Gate::UsedUp { until: T0 + 600 }
        );
        assert_eq!(calls(d.path()), 2);
    }

    #[test_id(tu5i002)]
    #[test]
    fn a_start_on_a_used_up_sign_in_is_refused_until_its_reset_without_asking_again() {
        let d = testkit::TempDir::new("tool-usage-gate-used-up");
        let run = d.path().join("run");
        let body = format!(
            r#"{{"five_hour":{{"utilization":0.3,"resets_at":{}}},"weekly":{{"utilization":1.0,"resets_at":{}}}}}"#,
            T0 + 60,
            T0 + 7_200
        );
        let src = command(d.path(), &body, 0, "0");
        let until = Gate::UsedUp { until: T0 + 7_200 };
        assert_eq!(gate(&run, &src, T0), until);
        assert_eq!(gate(&run, &src, T0 + 3_000), until);
        assert_eq!(calls(d.path()), 1);
    }

    #[test_id(tu5i003)]
    #[test]
    fn a_start_whose_call_failed_is_refused_with_the_tools_own_line_and_so_is_the_next_in_the_window(
    ) {
        let d = testkit::TempDir::new("tool-usage-gate-failed");
        let run = d.path().join("run");
        let ok = command(d.path(), &good(), 0, "0");
        assert_eq!(gate(&run, &ok, T0), Gate::Open);
        let script = d.path().join("usage");
        testkit::write_exe(
            &script,
            &format!(
                "#!/bin/sh\necho x >> '{}'\necho 'Error: Please sign in' >&2\nexit 1\n",
                d.path().join("calls").display()
            ),
        );
        let failing = Source {
            home: d.path().join("signin-secret"),
            ..ok.clone()
        };
        let refused = Gate::Unreadable("call failed: Error: Please sign in".into());
        assert_eq!(gate(&run, &failing, T0 + 60), refused);
        assert_eq!(gate(&run, &failing, T0 + 61), refused);
        assert_eq!(calls(d.path()), 2);
        assert!(!std::fs::read_to_string(run.join("tool-usage.d/t"))
            .unwrap()
            .contains("signin-secret"));
    }

    #[test_id(tu5i004)]
    #[test]
    fn two_boxes_starting_in_one_window_make_one_call_and_the_first_reading_is_owed_until_taken() {
        let d = testkit::TempDir::new("tool-usage-first");
        let run = d.path().join("run");
        let src = command(d.path(), &good(), 0, "0");
        assert!(owed(&run, &src, T0));
        assert!(claim_reader(&run, &src, T0));
        assert!(!claim_reader(&run, &src, T0 + 1));
        assert_eq!(gate(&run, &src, T0 + 2), Gate::Open);
        assert_eq!(gate(&run, &src, T0 + 3), Gate::Open);
        assert_eq!(calls(d.path()), 1);
        assert!(!owed(&run, &src, T0 + 4));
        assert!(owed(&run, &src, T0 + 3_700));
    }
}
