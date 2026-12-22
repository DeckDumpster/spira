//! Which of a rune's sign-ins a session starts on: the open one whose remaining capacity is worth
//! most, valuing it more the nearer its window is to resetting unused.

use crate::builder_load::Costs;
use spira_config::claude_usage::{Held, Reading};
use std::path::{Path, PathBuf};

/// A reading older than this says nothing about the account now (account-scheduling-2026-09-09 §2:
/// 15 minutes, per the Concierge's rule 3).
pub const READING_MAX_AGE_SECS: i64 = 900;

/// Hours a session is taken to last: a 5h window that resets sooner is charged proportionally less.
const BEAD_HOURS: f64 = 0.75;
/// A window with less than this many hours to its reset counts as this many.
const MIN_HOURS: f64 = 0.25;

/// The numbers the rule is tuned by.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Params {
    /// Share of a week a session is taken to use until its account's average is known.
    pub week_cost: f64,
    /// Share of a 5h window likewise.
    pub five_cost: f64,
    /// Within this share of its 5h cap an account takes no second session, and room is valued
    /// as `1 - exp(-room/this)`.
    pub near_cap: f64,
    /// Samples an average is kept over.
    pub samples: f64,
}

impl Params {
    pub const WEEK_KEY: &'static str = "SPIRA_ACCOUNT_WEEK_COST_PCT";
    pub const FIVE_KEY: &'static str = "SPIRA_ACCOUNT_FIVE_COST_PCT";
    pub const NEAR_KEY: &'static str = "SPIRA_ACCOUNT_NEAR_CAP_PCT";
    pub const SAMPLES_KEY: &'static str = "SPIRA_ACCOUNT_AVG_SAMPLES";

    pub fn read(get: &dyn Fn(&str) -> Result<String, String>) -> Result<Params, String> {
        let num = |k: &str| -> Result<f64, String> {
            let v = get(k)?;
            v.trim()
                .parse::<f64>()
                .ok()
                .filter(|n| *n > 0.0)
                .ok_or_else(|| format!("{k} is {v:?}, not a positive number"))
        };
        Ok(Params {
            week_cost: num(Self::WEEK_KEY)? / 100.0,
            five_cost: num(Self::FIVE_KEY)? / 100.0,
            near_cap: num(Self::NEAR_KEY)? / 100.0,
            samples: num(Self::SAMPLES_KEY)?.max(1.0),
        })
    }
}

/// One account as the rule sees it: everything it needs, no clock.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Acct {
    /// Share of the week used; `None` when there is no current reading.
    pub week: Option<f64>,
    pub week_hours: f64,
    /// Share of the 5h window used; `None` when the account has no such window.
    pub five: Option<f64>,
    pub five_hours: f64,
    /// Sessions given out and not ended.
    pub running: usize,
    pub costs: Costs,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Scored {
    pub score: f64,
    pub running: usize,
    pub week_left: f64,
    pub week_cost: f64,
    pub week_hours: f64,
    /// Share left and cost per session of the 5h window, when the account has one.
    pub five: Option<(f64, f64)>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum DirScore {
    Scored(Scored),
    /// No current knowledge of the sign-in's quota: no session is started on it.
    Unmeasured {
        running: usize,
        why: &'static str,
    },
    Skipped(&'static str),
}

/// The account whose capacity is worth most, or `None`. Each account's value is its share of the
/// week left, after the sessions running on it, over the hours until the week resets, times
/// `1 - exp(-left/near_cap)` for its 5h window. An account is refused when it cannot pay for one
/// more session by its averages, or has one out and no average yet, or is within `near_cap` of its
/// 5h cap with one out.
pub fn choose(accts: &[Acct], p: &Params) -> (Option<usize>, Vec<Result<Scored, &'static str>>) {
    let verdicts: Vec<_> = accts.iter().map(|a| score(a, p)).collect();
    let mut best: Option<(f64, usize)> = None;
    for (i, v) in verdicts.iter().enumerate() {
        if let Ok(s) = v {
            if best.is_none_or(|(b, _)| s.score > b) {
                best = Some((s.score, i));
            }
        }
    }
    (best.map(|(_, i)| i), verdicts)
}

fn score(a: &Acct, p: &Params) -> Result<Scored, &'static str> {
    let week = a.week.ok_or("no current reading")?;
    let r = a.running as f64;
    let cw = a.costs.week.unwrap_or(p.week_cost);
    let left = 1.0 - week - r * cw;
    if left < cw {
        return Err("the week cannot pay for another session");
    }
    if a.costs.week.is_none() && a.running >= 1 {
        return Err("no cost seen yet and a session is out");
    }
    let mut value = left / a.week_hours.max(MIN_HOURS);
    let mut five = None;
    if let Some(used) = a.five {
        let ch = a.costs.five.unwrap_or(p.five_cost);
        if a.costs.five.is_none() && a.running >= 1 {
            return Err("no cost seen yet and a session is out");
        }
        if used >= 1.0 - p.near_cap && a.running >= 1 {
            return Err("within reach of its 5h cap with a session out");
        }
        let charge = ch * (a.five_hours / BEAD_HOURS).min(1.0);
        let h = 1.0 - used - r * charge;
        if h < charge {
            return Err("the 5h window cannot pay for another session");
        }
        value *= 1.0 - (-h / p.near_cap).exp();
        five = Some((h, ch));
    }
    Ok(Scored {
        score: value,
        running: a.running,
        week_left: left,
        week_cost: cw,
        week_hours: a.week_hours,
        five,
    })
}

#[derive(Clone, Debug, PartialEq)]
pub struct Pick {
    /// `None` when no listed sign-in can carry a session.
    pub index: Option<usize>,
    pub scores: Vec<DirScore>,
}

impl Pick {
    /// The one log line: the chosen sign-in, then every sign-in's score with the figures it came
    /// from, or why it was skipped.
    pub fn describe(&self, dirs: &[PathBuf]) -> String {
        let each: Vec<String> = dirs
            .iter()
            .zip(&self.scores)
            .map(|(d, s)| match s {
                DirScore::Scored(s) => {
                    let five = s.five.map_or(String::new(), |(h, c)| {
                        format!(", 5h {:.0}% left at {:.1}% a session", h * 100.0, c * 100.0)
                    });
                    format!(
                        "{} score {:.4} (week {:.0}% left at {:.1}% a session, resets in {:.1}h{five}; {} running)",
                        d.display(),
                        s.score,
                        s.week_left * 100.0,
                        s.week_cost * 100.0,
                        s.week_hours,
                        s.running
                    )
                }
                DirScore::Unmeasured { running, why } => {
                    format!(
                        "{} usage unknown, not used ({why}), {running} running",
                        d.display()
                    )
                }
                DirScore::Skipped(why) => format!("{} skipped ({why})", d.display()),
            })
            .collect();
        let head = match self.index {
            Some(i) => format!("signing in on {} (the highest score)", dirs[i].display()),
            None => "no sign-in has room to carry a session".to_string(),
        };
        format!("ACCOUNT: {head} — {}", each.join("; "))
    }
}

/// Picks shown to the operator after each activation.
pub const SHOWN_AFTER_ACTIVATION: usize = 10;

/// Records `line` among the picks made under the activation `release`; the tenth returns all ten.
pub fn record_pick(run: &Path, release: &str, line: &str) -> Option<String> {
    let dir = run.join("account-picks.d");
    let file = dir.join(release.replace('/', "%"));
    let mut lines = std::fs::read_to_string(&file).unwrap_or_default();
    if lines.lines().count() >= SHOWN_AFTER_ACTIVATION {
        return None;
    }
    lines.push_str(&line.replace('\n', " "));
    lines.push('\n');
    let _ = std::fs::create_dir_all(&dir);
    let _ = std::fs::write(&file, &lines);
    (lines.lines().count() == SHOWN_AFTER_ACTIVATION).then_some(lines)
}

fn live(h: Option<Held>, lasting: bool, held_at: Option<i64>, now: i64) -> Option<Held> {
    h.filter(|h| {
        h.used_up(now)
            || (now < h.reset
                && (lasting
                    || now - h.observed_at.max(held_at.unwrap_or(i64::MIN))
                        <= READING_MAX_AGE_SECS))
    })
}

pub struct Basis<'a> {
    pub reading: &'a dyn Fn(&Path) -> Option<Reading>,
    pub open: &'a dyn Fn(&Path) -> bool,
    /// A directory whose reading is used at any age until its window resets.
    pub lasting: &'a dyn Fn(&Path) -> bool,
    /// A directory whose own sessions are the only source of its reading: with none yet it may
    /// start one session, which makes the first.
    pub first_by_session: &'a dyn Fn(&Path) -> bool,
    /// Why a directory has no current reading.
    pub why_unknown: &'a dyn Fn(&Path) -> &'static str,
    pub running: &'a dyn Fn(&Path) -> usize,
    pub costs: &'a dyn Fn(&Path) -> Costs,
    pub params: Params,
}

fn hours(h: Held, now: i64) -> f64 {
    ((h.reset - now) as f64 / 3600.0).max(0.0)
}

/// [`choose`] over the directories as the readings stand now. A sign-in with no current reading
/// is never picked; a week with no live 5h window is an account with none.
pub fn pick_with(dirs: &[PathBuf], b: &Basis, now: i64) -> Pick {
    let mut accts: Vec<Acct> = vec![];
    let mut skipped: Vec<Option<DirScore>> = vec![];
    for d in dirs {
        let running = (b.running)(d);
        skipped.push(if !(b.open)(d) {
            Some(DirScore::Skipped("capacity paused or unreadable"))
        } else {
            None
        });
        let lasting = (b.lasting)(d);
        let r = (b.reading)(d).unwrap_or_default();
        let week = live(r.seven_day, lasting, r.held_at, now);
        let five = live(r.five_hour, lasting, r.held_at, now);
        let costs = (b.costs)(d);
        accts.push(match (week, five) {
            (Some(w), _) => Acct {
                week: Some(w.util),
                week_hours: hours(w, now),
                five: five.map(|h| h.util),
                five_hours: five.map_or(0.0, |h| hours(h, now)),
                running,
                costs,
            },
            (None, Some(f)) => Acct {
                week: Some(0.0),
                week_hours: 168.0,
                five: Some(f.util),
                five_hours: hours(f, now),
                running,
                costs,
            },
            (None, None) if (b.first_by_session)(d) => Acct {
                week: Some(0.0),
                week_hours: 168.0,
                five: None,
                five_hours: 0.0,
                running,
                costs: Costs::default(),
            },
            (None, None) => Acct {
                week: None,
                week_hours: 0.0,
                five: None,
                five_hours: 0.0,
                running,
                costs,
            },
        });
    }
    for (a, c) in accts.iter_mut().zip(&skipped) {
        if c.is_some() {
            a.week = None;
        }
    }
    let (index, verdicts) = choose(&accts, &b.params);
    let scores: Vec<DirScore> = dirs
        .iter()
        .zip(verdicts)
        .zip(skipped)
        .zip(&accts)
        .map(|(((d, v), closed), a)| match (closed, v) {
            (Some(c), _) => c,
            (None, Ok(s)) => DirScore::Scored(s),
            (None, Err("no current reading")) => DirScore::Unmeasured {
                running: a.running,
                why: (b.why_unknown)(d),
            },
            (None, Err(why)) => DirScore::Skipped(why),
        })
        .collect();
    Pick { index, scores }
}

#[cfg(test)]
pub const TEST_PARAMS: Params = Params {
    week_cost: 0.01,
    five_cost: 0.07,
    near_cap: 0.10,
    samples: 20.0,
};

#[cfg(test)]
pub fn pick(
    dirs: &[PathBuf],
    reading: &dyn Fn(&Path) -> Option<Reading>,
    open: &dyn Fn(&Path) -> bool,
    now: i64,
) -> Pick {
    pick_with(
        dirs,
        &Basis {
            reading,
            open,
            lasting: &|_| false,
            first_by_session: &|_| true,
            why_unknown: &|_| "test",
            running: &|_| 0,
            costs: &|_| Costs::default(),
            params: TEST_PARAMS,
        },
        now,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use spira_test_id::test_id;

    const P: Params = TEST_PARAMS;

    fn acct(week: f64, week_hours: f64, five: Option<(f64, f64)>, running: usize) -> Acct {
        Acct {
            week: Some(week),
            week_hours,
            five: five.map(|f| f.0),
            five_hours: five.map_or(0.0, |f| f.1),
            running,
            costs: Costs {
                five: Some(0.07),
                week: Some(0.01),
                ..Costs::default()
            },
        }
    }

    fn unseen(mut a: Acct) -> Acct {
        a.costs = Costs::default();
        a
    }

    #[test_id(tap0001)]
    #[test]
    fn the_account_that_resets_sooner_is_picked_when_the_two_are_alike() {
        let late = acct(0.5, 100.0, Some((0.3, 3.0)), 0);
        let soon = acct(0.5, 20.0, Some((0.3, 3.0)), 0);
        assert_eq!(choose(&[late, soon], &P).0, Some(1));
        let late5 = acct(0.5, 100.0, Some((0.3, 4.0)), 1);
        let soon5 = acct(0.5, 100.0, Some((0.3, 0.5)), 1);
        assert_eq!(choose(&[late5, soon5], &P).0, Some(1));
    }

    #[test_id(tap0002)]
    #[test]
    fn a_second_session_never_goes_to_an_account_within_the_near_cap_of_its_5h_cap() {
        let near = acct(0.1, 100.0, Some((0.91, 3.0)), 1);
        assert_eq!(choose(&[near], &P).0, None);
        let first = acct(0.1, 100.0, Some((0.91, 3.0)), 0);
        assert_eq!(choose(&[first], &P).0, Some(0), "the first one still goes");
    }

    #[test_id(tap0003)]
    #[test]
    fn an_account_with_no_cost_seen_gets_one_session_until_it_has_one() {
        let a = unseen(acct(0.1, 100.0, Some((0.1, 3.0)), 0));
        assert_eq!(choose(&[a], &P).0, Some(0));
        assert_eq!(choose(&[unseen(acct(0.1, 100.0, None, 1))], &P).0, None);
        assert_eq!(
            choose(&[unseen(acct(0.1, 100.0, Some((0.1, 3.0)), 1))], &P).0,
            None
        );
    }

    #[test_id(tap0004)]
    #[test]
    fn an_account_that_cannot_pay_for_a_session_by_its_averages_is_refused() {
        let mut a = acct(0.9, 100.0, None, 0);
        a.costs.week = Some(0.2);
        assert_eq!(choose(&[a], &P).0, None);
        let mut b = acct(0.1, 100.0, Some((0.8, 3.0)), 0);
        b.costs.five = Some(0.3);
        assert_eq!(choose(&[b], &P).0, None);
    }

    #[test_id(tap0005)]
    #[test]
    fn an_account_with_a_week_and_no_5h_window_is_scored_on_the_week_alone_and_no_reading_gets_nothing(
    ) {
        let (idx, v) = choose(
            &[
                Acct {
                    week: None,
                    ..acct(0.0, 1.0, None, 0)
                },
                acct(0.2, 50.0, None, 0),
            ],
            &P,
        );
        assert_eq!(idx, Some(1));
        assert_eq!(v[0], Err("no current reading"));
        assert_eq!(v[1].clone().unwrap().five, None);
    }

    #[test_id(tap0006)]
    #[test]
    fn the_log_line_names_the_winner_and_every_accounts_score_with_its_figures() {
        let dirs: Vec<PathBuf> = ["acc/a", "acc/b", "acc/c"]
            .iter()
            .map(PathBuf::from)
            .collect();
        let by = |d: &Path| {
            let held = |util, hours: i64| Held {
                util,
                reset: NOW + hours * 3600,
                observed_at: NOW,
            };
            (d != Path::new("acc/c")).then(|| Reading {
                five_hour: Some(held(0.2, 2)),
                seven_day: Some(held(0.5, 24)),
                held_at: None,
            })
        };
        let p = pick_with(
            &dirs,
            &Basis {
                reading: &by,
                open: &|d| d != Path::new("acc/b"),
                lasting: &|_| false,
                first_by_session: &|_| false,
                why_unknown: &|_| "test",
                running: &|_| 0,
                costs: &|_| Costs::default(),
                params: P,
            },
            NOW,
        );
        let line = p.describe(&dirs);
        assert!(line.starts_with("ACCOUNT: signing in on acc/a"), "{line}");
        assert!(line.contains("acc/a score "), "{line}");
        assert!(line.contains("week 50% left at 1.0% a session"), "{line}");
        assert!(line.contains("5h 80% left at 7.0% a session"), "{line}");
        assert!(line.contains("acc/b skipped"), "{line}");
        assert!(
            line.contains("acc/c usage unknown, not used (test)"),
            "{line}"
        );
    }

    const NOW: i64 = 1_000_000;

    #[test_id(tap0008)]
    #[test]
    fn the_tenth_pick_of_an_activation_returns_all_ten_and_a_later_one_nothing() {
        let d = testkit::TempDir::new("picks");
        let said: Vec<_> = (0..12)
            .map(|i| record_pick(d.path(), "rel-a", &format!("pick {i}")))
            .collect();
        assert!(said[..9].iter().all(Option::is_none));
        assert_eq!(said[9].as_deref().unwrap().lines().count(), 10);
        assert!(said[10..].iter().all(Option::is_none));
        assert!(record_pick(d.path(), "rel-b", "first").is_none());
    }

    #[test_id(tap0007)]
    #[test]
    fn a_stale_or_used_up_reading_is_no_reading_and_a_paused_account_is_never_chosen() {
        let dirs: Vec<PathBuf> = ["acc/a", "acc/b"].iter().map(PathBuf::from).collect();
        let held = |util, age: i64| Held {
            util,
            reset: NOW + 99_000,
            observed_at: NOW - age,
        };
        let r = |util, age| Reading {
            five_hour: None,
            seven_day: Some(held(util, age)),
            held_at: None,
        };
        let stale = pick(&dirs[..1], &|_| Some(r(0.5, 901)), &|_| true, NOW);
        assert_eq!(
            stale.index,
            Some(0),
            "a stale week reading is none, and an unseen account may start one"
        );
        let used = pick(&dirs[..1], &|_| Some(r(1.0, 0)), &|_| true, NOW);
        assert_eq!(used.index, None);
        let paused = pick(
            &dirs,
            &|_| Some(r(0.0, 0)),
            &|d| d == Path::new("acc/b"),
            NOW,
        );
        assert_eq!(paused.index, Some(1));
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
        assert_eq!(p.index, Some(0));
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
        assert!(matches!(
            p.scores[0],
            crate::account_pick::DirScore::Scored(_)
        ));
        assert_eq!(p.index, Some(1));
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
        assert!(matches!(
            &p.scores[0],
            crate::account_pick::DirScore::Scored(s) if s.week_left == 1.0
        ));
    }
}
