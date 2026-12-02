//! Which of a rune's Claude config directories a session signs in on: the open one whose last
//! usage reading is lowest (`headroom`).

use spira_config::claude_usage::{Held, Reading};
use std::path::{Path, PathBuf};

/// A reading older than this says nothing about the account now (account-scheduling-2026-09-09 §2:
/// 15 minutes, per the Concierge's rule 3 for the headroom strategy).
pub const READING_MAX_AGE_SECS: i64 = 900;

#[derive(Clone, Debug, PartialEq)]
pub enum DirScore {
    /// Percent used: the higher of the two windows.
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
                DirScore::Score(p) => format!("{} {p:.0}%", d.display()),
                DirScore::Skipped(why) => format!("{} skipped ({why})", d.display()),
                DirScore::Sole => format!("{} only", d.display()),
            })
            .collect();
        format!("ACCOUNT: signing in on {} — {}", dirs[self.index].display(), each.join("; "))
    }
}

fn window(w: Option<Held>, held_at: Option<i64>, now: i64) -> f64 {
    w.filter(|h| now - h.observed_at.max(held_at.unwrap_or(i64::MIN)) <= READING_MAX_AGE_SECS && now < h.reset).map_or(0.0, |h| h.util * 100.0)
}

/// The lowest-scoring open directory; the first listed wins a tie. With none open, the first
/// listed, so the rune's own capacity check declines as it would for one directory.
pub fn pick(dirs: &[PathBuf], reading: &dyn Fn(&Path) -> Option<Reading>, open: &dyn Fn(&Path) -> bool, now: i64) -> Pick {
    if dirs.len() == 1 {
        return Pick { index: 0, scores: vec![DirScore::Sole] };
    }
    let scores: Vec<DirScore> = dirs
        .iter()
        .map(|d| {
            if !open(d) {
                return DirScore::Skipped("capacity paused or unreadable");
            }
            let r = reading(d).unwrap_or_default();
            DirScore::Score(window(r.five_hour, r.held_at, now).max(window(r.seven_day, r.held_at, now)))
        })
        .collect();
    let mut best: Option<(usize, f64)> = None;
    for (i, s) in scores.iter().enumerate() {
        if let DirScore::Score(p) = s {
            if best.is_none_or(|(_, b)| *p < b) {
                best = Some((i, *p));
            }
        }
    }
    Pick { index: best.map_or(0, |(i, _)| i), scores }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    const NOW: i64 = 1_000_000;
    const FAR: i64 = NOW + 100_000;

    fn dirs() -> Vec<PathBuf> {
        ["acc/a", "acc/b", "acc/c"].iter().map(PathBuf::from).collect()
    }

    fn held(util: f64, age: i64, reset: i64) -> Option<Held> {
        Some(Held { util, reset, observed_at: NOW - age })
    }

    fn reading(five: Option<Held>, seven: Option<Held>) -> Reading {
        Reading { five_hour: five, seven_day: seven, held_at: None }
    }

    fn pick_over(n: usize, readings: &[(&str, Reading)], open: &[&str]) -> Pick {
        let by: BTreeMap<PathBuf, Reading> = readings.iter().map(|(d, r)| (PathBuf::from(d), *r)).collect();
        pick(&dirs()[..n], &|d| by.get(d).copied(), &|d| open.iter().any(|o| Path::new(o) == d), NOW)
    }

    const ALL: [&str; 3] = ["acc/a", "acc/b", "acc/c"];

    #[test_id(tj8snjm)]
    #[test]
    fn the_lowest_max_of_the_two_windows_wins() {
        let p = pick_over(2, &[("acc/a", reading(held(0.2, 0, FAR), held(0.95, 0, FAR))), ("acc/b", reading(held(0.6, 0, FAR), held(0.4, 0, FAR)))], &ALL);
        assert_eq!(p.index, 1);
        assert_eq!(p.scores, [DirScore::Score(95.0), DirScore::Score(60.0)]);
    }

    #[test_id(txvhsog)]
    #[test]
    fn a_stale_missing_or_reset_reading_scores_zero_and_beats_ten_percent() {
        let ten = ("acc/a", reading(held(0.1, 0, FAR), None));
        for (what, other) in [
            ("stale", reading(held(0.9, 16 * 60, FAR), None)),
            ("reset", reading(held(0.9, 0, NOW - 1), None)),
            ("missing", Reading::default()),
        ] {
            let p = pick_over(2, &[ten, ("acc/b", other)], &ALL);
            assert_eq!((p.index, &p.scores[1]), (1, &DirScore::Score(0.0)), "{what}");
        }
        let p = pick_over(2, &[ten], &ALL);
        assert_eq!(p.index, 1, "no reading at all");
        let edge = pick_over(2, &[ten, ("acc/b", reading(held(0.9, 900, FAR), None))], &ALL);
        assert_eq!(edge.index, 0, "a reading exactly 15 minutes old still counts");
    }

    #[test_id(tsk4m2d)]
    #[test]
    fn a_reading_held_by_a_live_session_counts_though_its_event_is_old() {
        let r = Reading { held_at: Some(NOW - 30), ..reading(held(0.4, 20 * 60, FAR), None) };
        let p = pick_over(2, &[("acc/a", r)], &ALL);
        assert_eq!(p.scores[0], DirScore::Score(40.0));
    }

    #[test_id(t06pzi5)]
    #[test]
    fn a_paused_or_unknown_directory_is_never_chosen_even_at_zero() {
        let p = pick_over(2, &[("acc/b", reading(held(0.99, 0, FAR), None))], &["acc/b"]);
        assert_eq!(p.index, 1);
        assert!(matches!(p.scores[0], DirScore::Skipped(_)));
    }

    #[test_id(tlzohml)]
    #[test]
    fn equal_scores_go_to_list_order() {
        let r = reading(held(0.3, 0, FAR), None);
        let p = pick_over(3, &[("acc/a", r), ("acc/b", r), ("acc/c", r)], &ALL);
        assert_eq!(p.index, 0);
        let p = pick_over(3, &[("acc/a", r), ("acc/b", r), ("acc/c", r)], &["acc/b", "acc/c"]);
        assert_eq!(p.index, 1);
    }

    #[test_id(tudrpzw)]
    #[test]
    fn a_one_element_list_returns_it_and_reads_nothing() {
        let p = pick(&dirs()[..1], &|_| panic!("read a reading"), &|_| panic!("asked whether open"), NOW);
        assert_eq!(p, Pick { index: 0, scores: vec![DirScore::Sole] });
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
        let p = pick_over(2, &[("acc/a", reading(None, held(0.97, 0, FAR))), ("acc/b", reading(held(0.4, 0, FAR), None))], &ALL);
        let line = p.describe(&dirs()[..2]);
        assert!(line.contains("signing in on acc/b") && line.contains("acc/a 97%") && line.contains("acc/b 40%"), "{line}");
    }
}
