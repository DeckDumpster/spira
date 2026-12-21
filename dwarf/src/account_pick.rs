//! Which of a rune's sign-ins a session starts on: the open one with the most room, counted in
//! builder sessions, once the builders already running on it are taken off.

use spira_config::claude_usage::{Held, Reading};
use std::path::{Path, PathBuf};

/// A reading older than this says nothing about the account now (account-scheduling-2026-09-09 §2:
/// 15 minutes, per the Concierge's rule 3).
pub const READING_MAX_AGE_SECS: i64 = 900;

/// A sign-in needs this many sessions of room, after the builders running on it, to start one.
const ROOM_TO_CARRY: f64 = 1.0;

/// The share of each window one builder session of a kind is expected to use.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Use {
    pub five_hour: f64,
    pub seven_day: f64,
}

#[derive(Clone, Debug, PartialEq)]
pub enum DirScore {
    /// Sessions of room in the window that binds, and the builders already running on it.
    Room {
        room: f64,
        running: usize,
    },
    /// No current knowledge of the sign-in's quota: no builder is started on it.
    Unmeasured {
        running: usize,
        why: &'static str,
    },
    Skipped(&'static str),
}

impl DirScore {
    fn free(&self) -> Option<f64> {
        match self {
            DirScore::Room { room, running } => Some(room - *running as f64),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Pick {
    /// `None` when no listed sign-in can carry a builder.
    pub index: Option<usize>,
    pub scores: Vec<DirScore>,
}

impl Pick {
    /// The one log line: the chosen sign-in and why, then every sign-in's room, builders running
    /// or why it was skipped.
    pub fn describe(&self, dirs: &[PathBuf]) -> String {
        let each: Vec<String> = dirs
            .iter()
            .zip(&self.scores)
            .map(|(d, s)| match s {
                DirScore::Room { room, running } => {
                    format!(
                        "{} {room:.1} sessions of room, {running} running",
                        d.display()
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
            Some(i) => {
                let why = match &self.scores[i] {
                    DirScore::Room { room, running } => {
                        format!(
                            "{:.1} sessions free of {room:.1} less {running} running, the most",
                            room - *running as f64
                        )
                    }
                    _ => unreachable!("only a sign-in with room is picked"),
                };
                format!("signing in on {} ({why})", dirs[i].display())
            }
            None => "no sign-in has room to carry a builder".to_string(),
        };
        format!("ACCOUNT: {head} — {}", each.join("; "))
    }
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

/// Sessions of room in the tighter live window; `None` when no window is live.
fn room(r: &Reading, use_of: Use, lasting: bool, now: i64) -> Option<f64> {
    [
        (live(r.five_hour, lasting, r.held_at, now), use_of.five_hour),
        (live(r.seven_day, lasting, r.held_at, now), use_of.seven_day),
    ]
    .into_iter()
    .filter_map(|(h, used)| Some((1.0 - h?.util).max(0.0) / used))
    .min_by(f64::total_cmp)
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
    pub use_of: &'a dyn Fn(&Path) -> Use,
}

/// The open sign-in with the most room left after its running builders; the first listed wins a
/// tie. One with less than a session of room is not picked, so with none able to carry a builder
/// the pick names none. A sign-in with no current reading is never picked.
pub fn pick_with(dirs: &[PathBuf], b: &Basis, now: i64) -> Pick {
    let scores: Vec<DirScore> = dirs
        .iter()
        .map(|d| {
            if !(b.open)(d) {
                return DirScore::Skipped("capacity paused or unreadable");
            }
            let running = (b.running)(d);
            let lasting = (b.lasting)(d);
            let r = (b.reading)(d).unwrap_or_default();
            match room(&r, (b.use_of)(d), lasting, now) {
                Some(room) => DirScore::Room { room, running },
                None if (b.first_by_session)(d) => DirScore::Room {
                    room: 1.0 / (b.use_of)(d).five_hour,
                    running,
                },
                None => DirScore::Unmeasured {
                    running,
                    why: (b.why_unknown)(d),
                },
            }
        })
        .collect();
    let mut best: Option<(usize, f64)> = None;
    for (i, s) in scores.iter().enumerate() {
        if let Some(free) = s.free().filter(|f| *f >= ROOM_TO_CARRY) {
            if best.is_none_or(|(_, b)| free > b) {
                best = Some((i, free));
            }
        }
    }
    Pick {
        index: best.map(|(i, _)| i),
        scores,
    }
}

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
            use_of: &|_| Use {
                five_hour: 0.1,
                seven_day: 0.01,
            },
        },
        now,
    )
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

    fn rooms(p: &Pick) -> Vec<Option<f64>> {
        p.scores
            .iter()
            .map(|s| match s {
                DirScore::Room { room, .. } => Some((room * 100.0).round() / 100.0),
                _ => None,
            })
            .collect()
    }

    fn pick_on(
        readings: &[(&str, Option<Reading>)],
        running: &[(&str, usize)],
        lasting: &[&str],
        cost: &[(&str, f64)],
    ) -> Pick {
        let by: BTreeMap<PathBuf, Option<Reading>> = readings
            .iter()
            .map(|(d, r)| (PathBuf::from(d), *r))
            .collect();
        let named = |d: &Path, of: &[&str]| of.iter().any(|o| Path::new(o) == d);
        pick_with(
            &dirs()[..readings.len()],
            &Basis {
                reading: &|d| by.get(d).copied().flatten(),
                open: &|_| true,
                lasting: &|d| named(d, lasting),
                first_by_session: &|d| !named(d, lasting),
                why_unknown: &|_| "test",
                running: &|d| {
                    running
                        .iter()
                        .find(|(n, _)| Path::new(n) == d)
                        .map_or(0, |(_, k)| *k)
                },
                use_of: &|d| {
                    let five = cost
                        .iter()
                        .find(|(n, _)| Path::new(n) == d)
                        .map_or(0.1, |(_, c)| *c);
                    Use {
                        five_hour: five,
                        seven_day: five / 10.0,
                    }
                },
            },
            NOW,
        )
    }

    #[test_id(ttvr6s9)]
    #[test]
    fn room_is_counted_in_sessions_so_a_small_account_does_not_outscore_a_large_one_on_percent() {
        let small = reading(ending(0.1, 4), None);
        let large = reading(ending(0.5, 4), ending(0.1, 168));
        let p = pick_on(
            &[("acc/a", Some(small)), ("acc/b", Some(large))],
            &[],
            &[],
            &[("acc/a", 0.5), ("acc/b", 0.05)],
        );
        assert_eq!(p.index, Some(1));
        assert_eq!(rooms(&p), [Some(1.8), Some(10.0)]);
    }

    #[test_id(tj8snjm)]
    #[test]
    fn the_tighter_of_the_two_windows_binds() {
        let r = reading(ending(0.2, 4), ending(0.95, 100));
        let p = pick_on(&[("acc/a", Some(r)), ("acc/b", None)], &[], &[], &[]);
        assert_eq!(rooms(&p)[0], Some(5.0));
    }

    #[test_id(txvhsog)]
    #[test]
    fn a_stale_missing_or_reset_window_puts_no_limit_on_the_account() {
        let fresh = reading(ending(0.5, 1), None);
        let free = Some(10.0);
        for (what, other) in [
            ("stale", reading(held(0.9, 16 * 60, FAR), None)),
            ("reset", reading(held(0.9, 0, NOW - 1), None)),
            ("missing", Reading::default()),
        ] {
            let p = pick_on(
                &[("acc/a", Some(fresh)), ("acc/b", Some(other))],
                &[],
                &[],
                &[],
            );
            assert_eq!((p.index, rooms(&p)[1]), (Some(1), free), "{what}");
        }
        let edge = reading(held(0.9, 900, NOW + 3600), None);
        let p = pick_on(
            &[("acc/a", Some(fresh)), ("acc/b", Some(edge))],
            &[],
            &[],
            &[],
        );
        assert_eq!(
            rooms(&p)[1],
            Some(1.0),
            "a reading exactly 15 minutes old still counts"
        );
    }

    #[test_id(tsk4m2d)]
    #[test]
    fn a_reading_held_by_a_live_session_counts_though_its_event_is_old() {
        let r = Reading {
            held_at: Some(NOW - 30),
            ..reading(held(0.4, 20 * 60, NOW + 2 * 3600), None)
        };
        let p = pick_on(&[("acc/a", Some(r)), ("acc/b", None)], &[], &[], &[]);
        assert_eq!(rooms(&p)[0], Some(6.0));
    }

    #[test_id(ttkzph3)]
    #[test]
    fn a_window_with_less_than_a_session_left_is_not_picked_even_when_it_is_all_that_is_listed() {
        let nearly = reading(ending(0.95, 1), None);
        let p = pick_on(
            &[("acc/a", Some(nearly)), ("acc/b", Some(nearly))],
            &[],
            &[],
            &[],
        );
        assert_eq!(p.index, None);
        assert!(p.describe(&dirs()[..2]).contains("no sign-in has room"));
        let p = pick_on(
            &[
                ("acc/a", Some(nearly)),
                ("acc/b", Some(reading(ending(0.8, 1), None))),
            ],
            &[],
            &[],
            &[],
        );
        assert_eq!(p.index, Some(1));
    }

    #[test_id(tbp0001)]
    #[test]
    fn builders_already_running_are_taken_off_the_room_and_spread_across_the_sign_ins() {
        let r = Some(reading(ending(0.0, 4), None));
        let all = [("acc/a", r), ("acc/b", r), ("acc/c", r)];
        let mut running: Vec<(&str, usize)> = vec![];
        let mut chosen = vec![];
        for _ in 0..6 {
            let i = pick_on(&all, &running, &[], &[]).index.unwrap();
            chosen.push(i);
            match running.iter_mut().find(|(n, _)| *n == ALL[i]) {
                Some((_, k)) => *k += 1,
                None => running.push((ALL[i], 1)),
            }
        }
        assert_eq!(chosen, [0, 1, 2, 0, 1, 2]);
        let p = pick_on(&all, &[("acc/a", 10)], &[], &[]);
        assert!(matches!(p.scores[0], DirScore::Room { running: 10, .. }));
        assert_eq!(p.index, Some(1));
        let few = [("acc/a", Some(reading(ending(0.7, 4), None))), ("acc/b", r)];
        assert_eq!(
            pick_on(&few, &[("acc/b", 8)], &[], &[]).index,
            Some(0),
            "a sign-in with less room wins once the other is carrying more"
        );
    }

    #[test_id(tuu0001)]
    #[test]
    fn a_used_up_sign_in_has_no_room_at_any_age_until_its_reset_and_is_open_to_a_probe_after() {
        let reset = NOW + 3 * 3600;
        let spent = spira_config::claude_usage::spent_until(Reading::default(), reset, NOW - 7200);
        let claude = Some(reading(ending(0.9, 4), None));
        let run = |at: i64, lasting: &[&str]| {
            let by = [("acc/a", Some(spent)), ("acc/b", claude)];
            let mut p = pick_on(&by, &[], lasting, &[]);
            if at != NOW {
                let rd = |d: &Path| (d == Path::new("acc/a")).then_some(spent);
                p = pick_with(
                    &dirs()[..2],
                    &Basis {
                        reading: &rd,
                        open: &|_| true,
                        lasting: &|_| true,
                        first_by_session: &|d| d == Path::new("acc/b"),
                        why_unknown: &|_| "test",
                        running: &|_| 0,
                        use_of: &|_| Use {
                            five_hour: 0.1,
                            seven_day: 0.01,
                        },
                    },
                    at,
                );
            }
            p
        };
        for lasting in [&[][..], &["acc/a"][..]] {
            let p = run(NOW, lasting);
            assert_eq!(
                (rooms(&p)[0], p.index),
                (Some(0.0), None),
                "before the reset"
            );
        }
        let after = run(reset, &[]);
        assert_eq!(
            after.index,
            Some(1),
            "its reset has come but a tool's room is not known until the probe answers"
        );
        assert!(matches!(after.scores[0], DirScore::Unmeasured { .. }));
    }

    #[test_id(tlr0001)]
    #[test]
    fn a_lasting_reading_is_scored_at_any_age_until_its_window_resets_and_none_ranks_last() {
        let run = |b: Option<Reading>| {
            pick_on(
                &[
                    ("acc/a", Some(reading(held(0.8, 0, FAR), None))),
                    ("acc/b", b),
                ],
                &[],
                &["acc/b"],
                &[],
            )
        };
        let old = reading(held(0.1, 100_000, NOW + 3_600), None);
        let p = run(Some(old));
        assert_eq!((p.index, rooms(&p)[1]), (Some(1), Some(9.0)));
        let passed = reading(held(0.1, 100_000, NOW - 1), held(0.1, 100_000, NOW));
        assert_eq!(run(Some(passed)).index, Some(0));
    }

    #[test_id(tnu0001)]
    #[test]
    fn a_tool_with_no_usage_reading_is_not_used_and_is_not_infinite() {
        let none = [
            ("acc/a", Some(reading(ending(0.95, 1), None))),
            ("acc/b", None),
        ];
        let p = pick_on(&none, &[], &["acc/b"], &[]);
        assert!(matches!(
            p.scores[1],
            DirScore::Unmeasured { running: 0, .. }
        ));
        assert_eq!(
            p.index, None,
            "never the fallback when nothing else is open"
        );
        let room = [
            ("acc/a", Some(reading(ending(0.8, 1), None))),
            ("acc/b", None),
        ];
        assert_eq!(pick_on(&room, &[], &["acc/b"], &[]).index, Some(0));
    }

    #[test_id(t06pzi5)]
    #[test]
    fn a_paused_or_unknown_directory_is_never_chosen_even_at_zero() {
        let p = pick_over(
            2,
            &[("acc/b", reading(held(0.5, 0, FAR), None))],
            &["acc/b"],
        );
        assert_eq!(p.index, Some(1));
        assert!(matches!(p.scores[0], DirScore::Skipped(_)));
    }

    #[test_id(tlzohml)]
    #[test]
    fn equal_room_goes_to_list_order() {
        let r = reading(held(0.3, 0, FAR), None);
        let p = pick_over(3, &[("acc/a", r), ("acc/b", r), ("acc/c", r)], &ALL);
        assert_eq!(p.index, Some(0));
        let p = pick_over(
            3,
            &[("acc/a", r), ("acc/b", r), ("acc/c", r)],
            &["acc/b", "acc/c"],
        );
        assert_eq!(p.index, Some(1));
    }

    #[test_id(t4sole7)]
    #[test]
    fn a_sole_tool_with_no_usage_reading_is_not_picked_but_a_sole_idle_claude_sign_in_is() {
        let tool = pick_on(&[("acc/a", None)], &[], &["acc/a"], &[]);
        assert_eq!(tool.index, None);
        assert!(matches!(tool.scores[0], DirScore::Unmeasured { .. }));
        assert!(tool
            .describe(&dirs()[..1])
            .contains("usage unknown, not used (test)"));
        let idle = reading(ending(0.3, 4), None);
        let by: BTreeMap<PathBuf, Reading> = [(PathBuf::from("acc/a"), idle)].into();
        let p = pick_with(
            &dirs()[..1],
            &Basis {
                reading: &|d| by.get(d).copied(),
                open: &|_| true,
                lasting: &|_| true,
                first_by_session: &|_| true,
                why_unknown: &|_| "test",
                running: &|_| 0,
                use_of: &|_| Use {
                    five_hour: 0.1,
                    seven_day: 0.01,
                },
            },
            NOW + 3600,
        );
        assert_eq!(p.index, Some(0), "an idle reading holds until its reset");
    }

    #[test_id(t2wwbxb)]
    #[test]
    fn with_every_directory_paused_none_is_picked() {
        let p = pick_over(3, &[], &[]);
        assert_eq!(p.index, None);
        assert!(p.scores.iter().all(|s| matches!(s, DirScore::Skipped(_))));
    }

    #[test_id(twt3fb6)]
    #[test]
    fn the_log_line_names_the_choice_why_and_every_sign_ins_room_and_builders() {
        let p = pick_on(
            &[
                ("acc/a", Some(reading(ending(0.5, 4), None))),
                ("acc/b", Some(reading(ending(0.2, 4), None))),
                ("acc/c", None),
            ],
            &[("acc/b", 2)],
            &["acc/c"],
            &[],
        );
        assert_eq!(
            p.describe(&dirs()),
            "ACCOUNT: signing in on acc/b (6.0 sessions free of 8.0 less 2 running, the most) — acc/a 5.0 sessions of room, 0 running; acc/b 8.0 sessions of room, 2 running; acc/c usage unknown, not used (test), 0 running"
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
        assert_eq!(
            p.scores[0],
            crate::account_pick::DirScore::Room {
                room: 5.0,
                running: 0
            }
        );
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
        assert_eq!(
            p.scores[0],
            crate::account_pick::DirScore::Room {
                room: 10.0,
                running: 0
            }
        );
    }
}
