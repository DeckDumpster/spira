//! Which of a rune's Claude config directories a session signs in on: the open one with the most
//! capacity left per hour until its reset.

use spira_config::claude_usage::{Held, Reading};
use std::path::{Path, PathBuf};

/// A reading older than this says nothing about the account now (account-scheduling-2026-09-09 §2:
/// 15 minutes, per the Concierge's rule 3).
pub const READING_MAX_AGE_SECS: i64 = 900;

#[derive(Clone, Debug, PartialEq)]
pub enum DirScore {
    /// Percent remaining per hour until reset: the lower of the two windows. A window with no
    /// current reading puts no limit, so with neither current this is infinite.
    Score(f64),
    Skipped(&'static str),
    /// The only directory listed; nothing was read.
    Sole,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Pick {
    pub index: usize,
    pub scores: Vec<DirScore>,
}

impl Pick {
    /// The one log line: the chosen directory, then every directory's score or why it was skipped.
    pub fn describe(&self, dirs: &[PathBuf]) -> String {
        let each: Vec<String> = dirs
            .iter()
            .zip(&self.scores)
            .map(|(d, s)| match s {
                DirScore::Score(r) if *r == f64::NEG_INFINITY => {
                    format!("{} no reading", d.display())
                }
                DirScore::Score(r) if r.is_infinite() => {
                    format!("{} no current window", d.display())
                }
                DirScore::Score(r) => format!("{} {r:.2}%/h", d.display()),
                DirScore::Skipped(why) => format!("{} skipped ({why})", d.display()),
                DirScore::Sole => format!("{} only", d.display()),
            })
            .collect();
        format!(
            "ACCOUNT: signing in on {} — {}",
            dirs[self.index].display(),
            each.join("; ")
        )
    }
}

fn rate(w: Option<Held>, held_at: Option<i64>, now: i64) -> f64 {
    w.filter(|h| {
        now - h.observed_at.max(held_at.unwrap_or(i64::MIN)) <= READING_MAX_AGE_SECS
            && now < h.reset
    })
    .map_or(f64::INFINITY, |h| {
        (1.0 - h.util).max(0.0) * 100.0 / ((h.reset - now) as f64 / 3600.0)
    })
}

/// A reading that stays in use at any age until its window resets: a window past its reset
/// counts for nothing, and with none left the account ranks below every scored one.
fn lasting_rate(r: &Reading, now: i64) -> f64 {
    let live = |w: Option<Held>| w.filter(|h| now < h.reset);
    [live(r.five_hour), live(r.seven_day)]
        .into_iter()
        .flatten()
        .map(|h| (1.0 - h.util).max(0.0) * 100.0 / ((h.reset - now) as f64 / 3600.0))
        .fold(f64::NEG_INFINITY, |lo, x| {
            if lo == f64::NEG_INFINITY {
                x
            } else {
                lo.min(x)
            }
        })
}

/// The highest-scoring open directory; the first listed wins a tie. With none open, the first
/// listed, so the rune's own capacity check declines as it would for one directory.
pub fn pick(
    dirs: &[PathBuf],
    reading: &dyn Fn(&Path) -> Option<Reading>,
    open: &dyn Fn(&Path) -> bool,
    now: i64,
) -> Pick {
    pick_with(dirs, reading, open, &|_| false, now)
}

/// [`pick`], where a directory `lasting` names is scored on its reading at any age.
pub fn pick_with(
    dirs: &[PathBuf],
    reading: &dyn Fn(&Path) -> Option<Reading>,
    open: &dyn Fn(&Path) -> bool,
    lasting: &dyn Fn(&Path) -> bool,
    now: i64,
) -> Pick {
    if dirs.len() == 1 {
        return Pick {
            index: 0,
            scores: vec![DirScore::Sole],
        };
    }
    let scores: Vec<DirScore> = dirs
        .iter()
        .map(|d| {
            if !open(d) {
                return DirScore::Skipped("capacity paused or unreadable");
            }
            let r = reading(d).unwrap_or_default();
            if lasting(d) {
                return DirScore::Score(lasting_rate(&r, now));
            }
            DirScore::Score(rate(r.five_hour, r.held_at, now).min(rate(
                r.seven_day,
                r.held_at,
                now,
            )))
        })
        .collect();
    let mut best: Option<(usize, f64)> = None;
    for (i, s) in scores.iter().enumerate() {
        if let DirScore::Score(p) = s {
            if best.is_none_or(|(_, b)| *p > b) {
                best = Some((i, *p));
            }
        }
    }
    Pick {
        index: best.map_or(0, |(i, _)| i),
        scores,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    const NOW: i64 = 1_000_000;
    const FAR: i64 = NOW + 100_000;

    fn dirs() -> Vec<PathBuf> {
        ["acc/a", "acc/b", "acc/c"]
            .iter()
            .map(PathBuf::from)
            .collect()
    }

    fn held(util: f64, age: i64, reset: i64) -> Option<Held> {
        Some(Held {
            util,
            reset,
            observed_at: NOW - age,
        })
    }

    fn reading(five: Option<Held>, seven: Option<Held>) -> Reading {
        Reading {
            five_hour: five,
            seven_day: seven,
            held_at: None,
        }
    }

    fn pick_over(n: usize, readings: &[(&str, Reading)], open: &[&str]) -> Pick {
        let by: BTreeMap<PathBuf, Reading> = readings
            .iter()
            .map(|(d, r)| (PathBuf::from(d), *r))
            .collect();
        pick(
            &dirs()[..n],
            &|d| by.get(d).copied(),
            &|d| open.iter().any(|o| Path::new(o) == d),
            NOW,
        )
    }

    const ALL: [&str; 3] = ["acc/a", "acc/b", "acc/c"];

    fn ending(util: f64, hours: i64) -> Option<Held> {
        held(util, 0, NOW + hours * 3600)
    }

    fn assert_scores(p: &Pick, want: &[f64]) {
        let near = |(s, w): (&DirScore, &f64)| matches!(s, DirScore::Score(got) if got == w || (got - w).abs() < 0.01);
        assert!(
            p.scores.len() == want.len() && p.scores.iter().zip(want).all(near),
            "{:?} != {want:?}",
            p.scores
        );
    }

    #[test_id(ttvr6s9)]
    #[test]
    fn the_time_to_reset_decides_over_the_percent_used() {
        let a = reading(ending(0.40, 1), ending(0.05, 168));
        let b = reading(ending(0.20, 4), ending(0.70, 12));
        let p = pick_over(2, &[("acc/a", a), ("acc/b", b)], &ALL);
        assert_eq!(p.index, 1);
        assert_scores(&p, &[95.0 / 168.0, 2.5]);
    }

    #[test_id(tj8snjm)]
    #[test]
    fn the_lower_of_the_two_window_rates_binds() {
        let a = reading(ending(0.6, 4), ending(0.2, 4));
        let b = reading(ending(0.85, 1), ending(0.75, 2));
        let p = pick_over(2, &[("acc/a", a), ("acc/b", b)], &ALL);
        assert_eq!(p.index, 1);
        assert_scores(&p, &[10.0, 12.5]);
    }

    #[test_id(txvhsog)]
    #[test]
    fn a_stale_missing_or_reset_window_puts_no_limit_on_the_account() {
        let fresh = ("acc/a", reading(ending(0.1, 1), ending(0.1, 1)));
        for (what, other) in [
            ("stale", reading(held(0.9, 16 * 60, FAR), None)),
            ("reset", reading(held(0.9, 0, NOW - 1), None)),
            ("resetting now", reading(held(0.9, 0, NOW), None)),
            ("missing", Reading::default()),
        ] {
            let p = pick_over(2, &[fresh, ("acc/b", other)], &ALL);
            assert_eq!(
                (p.index, &p.scores[1]),
                (1, &DirScore::Score(f64::INFINITY)),
                "{what}"
            );
        }
        let p = pick_over(2, &[fresh], &ALL);
        assert_eq!(p.index, 1, "no reading at all");
        let p = pick_over(3, &[fresh], &ALL);
        assert_eq!(
            p.index, 1,
            "list order among accounts with no current window"
        );
        let one = pick_over(
            2,
            &[
                fresh,
                ("acc/b", reading(held(0.9, 16 * 60, FAR), ending(0.5, 10))),
            ],
            &ALL,
        );
        assert_scores(&one, &[90.0, 5.0]);
        let edge = pick_over(
            2,
            &[fresh, ("acc/b", reading(held(0.9, 900, NOW + 3600), None))],
            &ALL,
        );
        assert_eq!(
            edge.index, 0,
            "a reading exactly 15 minutes old still counts"
        );
        assert_scores(&edge, &[90.0, 10.0]);
    }

    #[test_id(tsk4m2d)]
    #[test]
    fn a_reading_held_by_a_live_session_counts_though_its_event_is_old() {
        let r = Reading {
            held_at: Some(NOW - 30),
            ..reading(held(0.4, 20 * 60, NOW + 2 * 3600), None)
        };
        let p = pick_over(2, &[("acc/a", r)], &ALL);
        assert_eq!(p.scores[0], DirScore::Score(30.0));
    }

    #[test_id(ttkzph3)]
    #[test]
    fn a_fully_used_window_scores_zero_and_loses_to_any_capacity_left() {
        for used in [1.0, 1.2] {
            let full = reading(ending(used, 1), ending(0.0, 1));
            let p = pick_over(
                2,
                &[("acc/a", full), ("acc/b", reading(None, ending(0.99, 168)))],
                &ALL,
            );
            assert_eq!(
                (p.index, &p.scores[0]),
                (1, &DirScore::Score(0.0)),
                "{used}"
            );
        }
    }

    #[test_id(tvpblah)]
    #[test]
    fn a_lasting_reading_is_scored_at_any_age_until_its_window_resets_and_none_ranks_last() {
        let dirs = dirs();
        let lasting = |d: &Path| d == Path::new("acc/b");
        let run = |b: Option<Reading>, open: &[&str]| {
            pick_with(
                &dirs[..2],
                &|d| match d == Path::new("acc/b") {
                    true => b,
                    false => Some(reading(held(0.9, 0, FAR), None)),
                },
                &|d| open.iter().any(|o| Path::new(o) == d),
                &lasting,
                NOW,
            )
        };
        let old = reading(held(0.1, 100_000, NOW + 3_600), None);
        let p = run(Some(old), &ALL);
        assert_eq!((p.index, &p.scores[1]), (1, &DirScore::Score(90.0)));
        let passed = reading(held(0.1, 100_000, NOW - 1), held(0.1, 100_000, NOW));
        assert_eq!(run(Some(passed), &ALL).index, 0);
        assert_eq!(run(None, &ALL).index, 0);
        assert_eq!(
            run(None, &ALL).scores[1],
            DirScore::Score(f64::NEG_INFINITY)
        );
        assert_eq!(run(None, &["acc/b"]).index, 1);
    }

    #[test_id(t06pzi5)]
    #[test]
    fn a_paused_or_unknown_directory_is_never_chosen_even_at_zero() {
        let p = pick_over(
            2,
            &[("acc/b", reading(held(0.99, 0, FAR), None))],
            &["acc/b"],
        );
        assert_eq!(p.index, 1);
        assert!(matches!(p.scores[0], DirScore::Skipped(_)));
    }

    #[test_id(tlzohml)]
    #[test]
    fn equal_scores_go_to_list_order() {
        let r = reading(held(0.3, 0, FAR), None);
        let p = pick_over(3, &[("acc/a", r), ("acc/b", r), ("acc/c", r)], &ALL);
        assert_eq!(p.index, 0);
        let p = pick_over(
            3,
            &[("acc/a", r), ("acc/b", r), ("acc/c", r)],
            &["acc/b", "acc/c"],
        );
        assert_eq!(p.index, 1);
    }

    #[test_id(tudrpzw)]
    #[test]
    fn a_one_element_list_returns_it_and_reads_nothing() {
        let p = pick(
            &dirs()[..1],
            &|_| panic!("read a reading"),
            &|_| panic!("asked whether open"),
            NOW,
        );
        assert_eq!(
            p,
            Pick {
                index: 0,
                scores: vec![DirScore::Sole]
            }
        );
    }

    #[test_id(t2wwbxb)]
    #[test]
    fn with_every_directory_paused_the_first_listed_is_returned() {
        let p = pick_over(3, &[], &[]);
        assert_eq!(p.index, 0);
        assert!(p.scores.iter().all(|s| matches!(s, DirScore::Skipped(_))));
    }

    #[test_id(twt3fb6)]
    #[test]
    fn the_log_line_names_the_choice_and_every_score() {
        let p = pick_over(
            3,
            &[
                ("acc/a", reading(None, ending(0.05, 168))),
                ("acc/b", reading(ending(0.7, 12), None)),
            ],
            &["acc/a", "acc/b"],
        );
        assert_eq!(p.describe(&dirs()), "ACCOUNT: signing in on acc/b — acc/a 0.57%/h; acc/b 2.50%/h; acc/c skipped (capacity paused or unreadable)");
        let p = pick_over(2, &[("acc/a", reading(ending(0.5, 1), None))], &ALL);
        assert_eq!(
            p.describe(&dirs()[..2]),
            "ACCOUNT: signing in on acc/b — acc/a 50.00%/h; acc/b no current window"
        );
    }
}

#[cfg(test)]
mod usage_tests {
    use spira_config::claude_usage;
    use spira_test_id::test_id;
    use std::path::{Path, PathBuf};

    const FAR: i64 = 9_999_999_999;
    /// 1970-01-01T00:16:40Z is epoch second 1_000.
    const AT_1000: &str = "1970-01-01T00:16:40.000Z";

    fn tail(d: &testkit::TempDir) -> (saga_claude::UsageTail, PathBuf) {
        let trace = d.path().join("trace.log");
        std::fs::write(&trace, "").unwrap();
        let t = saga_claude::UsageTail::from_end(
            Path::new("acc/builder"),
            trace.clone(),
            d.path().to_path_buf(),
        );
        (t, trace)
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
        claude_usage::record(d.path(), Path::new("acc/other"), &w(0.30), 2_100, 2_100).unwrap();
        (dirs, move |p: &Path| claude_usage::read(d.path(), p))
    }

    #[test_id(tl8cyok)]
    #[test]
    fn an_account_whose_usage_fell_within_the_week_is_chosen_on_the_lower_figure() {
        let d = testkit::TempDir::new("usage-fall");
        let (dirs, rd) = builder_and_other(&d);
        let w = |u: f64| {
            (
                None,
                Some(serde_json::json!({"utilization": u, "resetsAt": FAR})),
            )
        };
        for (u, at) in [(0.62, 2_000), (0.0, 2_200)] {
            claude_usage::record(d.path(), &dirs[0], &w(u), at, at).unwrap();
        }
        let p = crate::account_pick::pick(&dirs, &rd, &|_| true, 2_200);
        assert_eq!(p.index, 0);
    }

    #[test_id(tsk4m2a)]
    #[test]
    fn a_session_with_no_new_event_keeps_its_accounts_reading_current() {
        let d = testkit::TempDir::new("usage-tail");
        let (mut t, trace) = tail(&d);
        std::fs::write(
            &trace,
            saga_claude::lines::rate_limit(AT_1000, Some((0.5, FAR)), (0.5, FAR)),
        )
        .unwrap();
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
        let (mut t, trace) = tail(&d);
        std::fs::write(
            &trace,
            saga_claude::lines::rate_limit(AT_1000, Some((0.5, FAR)), (0.5, FAR)),
        )
        .unwrap();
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
}
