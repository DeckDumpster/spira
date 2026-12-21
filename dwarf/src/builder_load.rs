//! The builders running on each sign-in, and what a builder session of each kind has been
//! measured to use of the account's windows.

use crate::account_pick::Use;
use spira_config::claude_usage::Reading;
use std::path::{Path, PathBuf};

/// What a session is taken to use of each window before any of its kind has been measured; the
/// first measured sessions replace it.
const SEED: Use = Use {
    five_hour: 0.1,
    seven_day: 0.01,
};
/// Samples averaged evenly before a new one only moves the mean by 1/this.
const SAMPLES_KEPT: f64 = 20.0;

fn key(entry: &str) -> String {
    entry.replace('/', "%")
}

fn running_dir(run: &Path, entry: &str) -> PathBuf {
    run.join("builders-running.d").join(key(entry))
}

fn alive(pid: &str) -> bool {
    pid.parse::<i32>().is_ok_and(|p| {
        // SAFETY: signal 0 only checks that the process exists.
        unsafe { libc::kill(p, 0) == 0 || *libc::__errno_location() == libc::EPERM }
    })
}

/// The pids of the live builders on `entry`.
fn live_pids(run: &Path, entry: &str) -> Vec<String> {
    let dir = running_dir(run, entry);
    let Ok(rd) = std::fs::read_dir(&dir) else {
        return vec![];
    };
    rd.flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|pid| {
            let up = alive(pid);
            if !up {
                let _ = std::fs::remove_file(dir.join(pid));
            }
            up
        })
        .collect()
}

pub fn running(run: &Path, entry: &str) -> usize {
    live_pids(run, entry).len()
}

fn windows(r: &Reading) -> serde_json::Value {
    serde_json::json!({
        "five_hour": r.five_hour.map(|h| (h.util, h.reset)),
        "seven_day": r.seven_day.map(|h| (h.util, h.reset)),
    })
}

/// Notes that this process is a builder on `entry`, with the reading it started from. Alone on
/// the sign-in, its use can be measured when it ends.
pub fn register(run: &Path, entry: &str, start: &Reading) {
    let alone = running(run, entry) == 0;
    let dir = running_dir(run, entry);
    let _ = std::fs::create_dir_all(&dir);
    let body = serde_json::json!({"alone": alone, "start": windows(start)});
    let _ = std::fs::write(dir.join(std::process::id().to_string()), body.to_string());
}

fn use_file(run: &Path, kind: &str) -> PathBuf {
    run.join("builder-use.d").join(kind)
}

/// The mean share of each window a session of `kind` has used.
pub fn use_of(run: &Path, kind: &str) -> Use {
    let v: Option<serde_json::Value> = std::fs::read(use_file(run, kind))
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok());
    let mean = |k: &str, seed: f64| {
        v.as_ref()
            .and_then(|v| v.get(k)?.as_f64())
            .filter(|m| *m > 0.0)
            .unwrap_or(seed)
    };
    Use {
        five_hour: mean("five_hour", SEED.five_hour),
        seven_day: mean("seven_day", SEED.seven_day),
    }
}

/// This process's session on `entry` has ended: when it ran alone and neither window reset, the
/// rise in each is a sample of what a session of `kind` uses.
pub fn finish(run: &Path, entry: &str, kind: &str, end: &Reading) {
    let mine = running_dir(run, entry).join(std::process::id().to_string());
    let Some(started) = std::fs::read(&mine)
        .ok()
        .and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok())
    else {
        return;
    };
    let _ = std::fs::remove_file(&mine);
    if started["alone"] != true || running(run, entry) > 0 {
        return;
    }
    let sample = |k: &str, now: Option<spira_config::claude_usage::Held>| {
        let (u0, r0): (f64, i64) = serde_json::from_value(started["start"][k].clone()).ok()?;
        let now = now.filter(|h| h.reset == r0)?;
        Some(now.util - u0).filter(|d| *d > 0.0)
    };
    let new = [
        ("five_hour", sample("five_hour", end.five_hour)),
        ("seven_day", sample("seven_day", end.seven_day)),
    ];
    if new.iter().all(|(_, s)| s.is_none()) {
        return;
    }
    let file = use_file(run, kind);
    let old: serde_json::Value = std::fs::read(&file)
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default();
    let n = old["n"].as_f64().unwrap_or(0.0);
    let mut body = serde_json::json!({"n": (n + 1.0).min(SAMPLES_KEPT)});
    for (k, s) in new {
        let was = old[k].as_f64();
        body[k] = match (was, s) {
            (Some(m), Some(s)) => {
                ((m * n.min(SAMPLES_KEPT - 1.0) + s) / (n.min(SAMPLES_KEPT - 1.0) + 1.0)).into()
            }
            (None, Some(s)) => s.into(),
            (m, None) => m.into(),
        };
    }
    let _ = std::fs::create_dir_all(file.parent().expect("has a parent"));
    let _ = std::fs::write(file, body.to_string());
}

#[cfg(test)]
mod tests {
    use super::*;
    use spira_config::claude_usage::Held;
    use spira_test_id::test_id;

    fn at(util: f64) -> Reading {
        Reading {
            five_hour: Some(Held {
                util,
                reset: 9_000,
                observed_at: 1,
            }),
            ..Reading::default()
        }
    }

    #[test_id(tbl0001)]
    #[test]
    fn a_session_that_ran_alone_measures_its_kind_and_a_second_does_not() {
        let d = testkit::TempDir::new("builder-load");
        let run = d.path();
        assert_eq!(use_of(run, "agy"), SEED, "before any sample");
        register(run, "agy:home", &at(0.10));
        assert_eq!(running(run, "agy:home"), 1);
        finish(run, "agy:home", "agy", &at(0.30));
        assert_eq!(running(run, "agy:home"), 0);
        assert!((use_of(run, "agy").five_hour - 0.20).abs() < 1e-9);
        assert_eq!(use_of(run, "claude"), SEED, "another kind is its own");
        let other = running_dir(run, "agy:home").join("1");
        std::fs::write(&other, "{}").unwrap();
        register(run, "agy:home", &at(0.0));
        finish(run, "agy:home", "agy", &at(0.9));
        assert!(
            (use_of(run, "agy").five_hour - 0.20).abs() < 1e-9,
            "not alone"
        );
    }
}
