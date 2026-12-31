//! The sessions running on each sign-in, and what a session has been seen to use of the
//! account's windows: kept per account, beside its reading.

use spira_config::claude_usage::{Held, Reading};
use std::path::{Path, PathBuf};

/// What a session on an account has been seen to use of each window; `None` until seen.
#[derive(Clone, Copy, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Costs {
    pub five: Option<f64>,
    pub week: Option<f64>,
    #[serde(default)]
    pub(crate) n_five: f64,
    #[serde(default)]
    pub(crate) n_week: f64,
}

/// One window as last read: its use and the reset it was counting towards.
type Mark = Option<(f64, i64)>;

#[derive(Clone, Copy, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct State {
    pub costs: Costs,
    five_mark: Mark,
    week_mark: Mark,
    /// Sessions that ended since the last sample was taken.
    ended: usize,
}

/// The mean after one more sample: an even average of the first `samples`, then an exponential
/// one that moves by 1/`samples`.
fn learn(mean: Option<f64>, n: f64, sample: f64, samples: f64) -> (Option<f64>, f64) {
    let kept = n.min(samples - 1.0).max(0.0);
    let m = mean.map_or(sample, |m| (m * kept + sample) / (kept + 1.0));
    (Some(m), (n + 1.0).min(samples))
}

/// A window's new mark and, when its use rose with sessions ended, the rise per session. With
/// none ended the mark stays, so the rise waits for the session that ends it.
fn step(mark: Mark, now: Option<Held>, ended: usize) -> (Mark, Option<f64>) {
    let fresh = now.map(|h| (h.util, h.reset));
    match (mark, now) {
        (Some((u, reset)), Some(h)) if h.reset == reset && h.util > u => {
            if ended == 0 {
                (mark, None)
            } else {
                (fresh, Some((h.util - u) / ended as f64))
            }
        }
        _ => (fresh, None),
    }
}

/// Folds a new reading into the account's state: what each window rose by, shared among the
/// sessions that ended meanwhile, is a sample of what a session uses.
pub fn observe(st: &mut State, r: &Reading, samples: f64) {
    let (five, f) = step(st.five_mark, r.five_hour, st.ended);
    let (week, w) = step(st.week_mark, r.seven_day, st.ended);
    (st.five_mark, st.week_mark) = (five, week);
    if let Some(s) = f {
        (st.costs.five, st.costs.n_five) = learn(st.costs.five, st.costs.n_five, s, samples);
    }
    if let Some(s) = w {
        (st.costs.week, st.costs.n_week) = learn(st.costs.week, st.costs.n_week, s, samples);
    }
    if f.or(w).is_some() {
        st.ended = 0;
    }
}

/// A session has ended: counted among those the next rise is shared by.
pub fn ended(st: &mut State) {
    st.ended += 1;
}

fn key(entry: &str) -> String {
    entry.replace('/', "%")
}

fn running_dir(run: &Path, entry: &str) -> PathBuf {
    run.join("builders-running.d").join(key(entry))
}

pub(crate) fn alive(pid: &str) -> bool {
    pid.parse::<i32>().is_ok_and(|p| {
        // SAFETY: signal 0 only checks that the process exists.
        unsafe {
            libc::kill(p, 0) == 0
                || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
        }
    })
}

/// The pids of the live builders on `entry`.
pub(crate) fn live_pids(run: &Path, entry: &str) -> Vec<String> {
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

fn state_file(run: &Path, entry: &str) -> PathBuf {
    run.join("builder-use.d").join(key(entry))
}

pub fn state(run: &Path, entry: &str) -> State {
    std::fs::read(state_file(run, entry))
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

/// What a session on `entry` has been seen to use.
pub fn costs(run: &Path, entry: &str) -> Costs {
    state(run, entry).costs
}

fn update(run: &Path, entry: &str, f: impl FnOnce(&mut State)) {
    let mut st = state(run, entry);
    f(&mut st);
    let file = state_file(run, entry);
    let _ = std::fs::create_dir_all(file.parent().expect("has a parent"));
    let _ = std::fs::write(file, serde_json::to_string(&st).unwrap_or_default());
}

/// This process is a session on `entry`, started from `start`.
pub fn register(run: &Path, entry: &str, start: &Reading, samples: f64) {
    let dir = running_dir(run, entry);
    let _ = std::fs::create_dir_all(&dir);
    let _ = std::fs::write(dir.join(std::process::id().to_string()), "{}");
    update(run, entry, |st| observe(st, start, samples));
}

/// This process's session on `entry` has ended; `end` is the account's reading now.
pub fn finish(run: &Path, entry: &str, end: &Reading, samples: f64) {
    let mine = running_dir(run, entry).join(std::process::id().to_string());
    if std::fs::remove_file(&mine).is_err() {
        return;
    }
    update(run, entry, |st| {
        ended(st);
        observe(st, end, samples);
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use spira_test_id::test_id;

    fn at(five: f64, week: f64) -> Reading {
        let held = |util| Held {
            util,
            reset: 9_000,
            observed_at: 1,
        };
        Reading {
            five_hour: Some(held(five)),
            seven_day: Some(held(week)),
            ..Reading::default()
        }
    }

    #[test_id(tbl0001)]
    #[test]
    fn the_rise_between_readings_is_shared_by_the_sessions_that_ended_and_averaged_per_account() {
        let d = testkit::TempDir::new("builder-load");
        let run = d.path();
        assert_eq!(
            costs(run, "agy:home"),
            Costs::default(),
            "before any sample"
        );
        register(run, "agy:home", &at(0.10, 0.01), 20.0);
        assert_eq!(running(run, "agy:home"), 1);
        finish(run, "agy:home", &at(0.30, 0.03), 20.0);
        assert_eq!(running(run, "agy:home"), 0);
        let c = costs(run, "agy:home");
        assert!((c.five.unwrap() - 0.20).abs() < 1e-9);
        assert!((c.week.unwrap() - 0.02).abs() < 1e-9);
        assert_eq!(
            costs(run, "agy:other"),
            Costs::default(),
            "another account is its own"
        );
    }

    #[test_id(tbl0002)]
    #[test]
    fn two_sessions_that_ended_together_share_the_rise_and_a_reset_makes_no_sample() {
        let mut st = State::default();
        observe(&mut st, &at(0.0, 0.0), 20.0);
        ended(&mut st);
        ended(&mut st);
        observe(&mut st, &at(0.2, 0.04), 20.0);
        assert!((st.costs.five.unwrap() - 0.1).abs() < 1e-9);
        ended(&mut st);
        let mut reset = at(0.05, 0.05);
        reset.five_hour.as_mut().unwrap().reset = 99_000;
        observe(&mut st, &reset, 20.0);
        assert!(
            (st.costs.five.unwrap() - 0.1).abs() < 1e-9,
            "no sample across a reset"
        );
        assert!((st.costs.week.unwrap() - 0.0150).abs() < 1e-9);
    }

    #[test_id(tbl0003)]
    #[test]
    fn the_average_moves_by_one_over_the_samples_kept_once_that_many_are_in() {
        let (mut m, mut n) = (None, 0.0);
        for _ in 0..40 {
            (m, n) = learn(m, n, 0.1, 4.0);
        }
        (m, _) = learn(m, n, 0.5, 4.0);
        assert!((m.unwrap() - 0.2).abs() < 1e-9);
    }
}
