//! Heimdall's checks, for `spira-heimdall`: each cause is read from what owns the fact — a
//! sibling task's `scheduler status`, the run directory, the store, the broker. Pure: `now` and the
//! readings in, the firing set out; no clock read, no child, no file.

use std::collections::{BTreeMap, BTreeSet};

use crate::classify::Firing;
use crate::reconcile::{step_keys, Step, Trigger};
use crate::state::KeyState;

/// The readings, each from the component that owns it. Times are epoch seconds.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Readings {
    pub now: i64,
    /// The sentinel task is armed in the scheduler.
    pub sentinel_armed: bool,
    /// When the sentinel task's earliest owed wake falls due; none when it owes none.
    pub sentinel_next_due: Option<i64>,
    pub world_halted: bool,
    pub world_draining: bool,
    /// Per repo, its newest gate-run rows first.
    pub gate_runs: Vec<(String, Vec<serde_json::Value>)>,
    /// Each live builder whose command tree has stopped moving.
    pub stills: Vec<Still>,
    /// Each scheduler task whose latest turns all lacked facts, from `scheduler status`.
    pub facts_runs: Vec<FactsRun>,
}

/// A task's unbroken run of turns without facts, as its `scheduler status` row reports it.
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct FactsRun {
    pub task: String,
    /// When the run's first turn happened, epoch seconds.
    pub since: i64,
    /// When its latest turn happened, epoch seconds; none when the status row does not say.
    pub at: Option<i64>,
    pub turns: u64,
    /// The latest turn's reason: the read or carried pointer.
    pub why: String,
}

pub const FACTS_PREFIX: &str = "facts-unavailable/";

/// The scheduler's facts runs, or none when `scheduler status` could not be read: that is
/// "cannot tell", never "no task is without facts".
pub fn facts_runs(status: Option<&serde_json::Value>) -> Option<Vec<FactsRun>> {
    let rows = status?["tasks"].as_array()?;
    Some(
        rows.iter()
            .filter_map(|t| {
                let run = t.get("facts_unavailable").filter(|r| r.is_object())?;
                Some(FactsRun {
                    task: t["name"].as_str()?.to_string(),
                    since: (run["since"].as_u64()? / 1000) as i64,
                    at: run["at"].as_u64().map(|ms| (ms / 1000) as i64),
                    turns: run["turns"].as_u64().unwrap_or(0),
                    why: run["why"].as_str().unwrap_or_default().to_string(),
                })
            })
            .collect(),
    )
}

/// With `scheduler status` unread, a facts alert already raised neither confirms nor ends.
pub fn hold_facts(raised: &[String], firing: &mut Vec<Firing>) {
    for key in raised.iter().filter(|k| k.starts_with(FACTS_PREFIX)) {
        if !firing.iter().any(|f| &f.key == key) {
            firing.push(Firing {
                key: key.clone(),
                title: format!("{key}: the task is stopped without facts (scheduler status unreadable; holding)"),
                evidence: "`scheduler status` could not be read; this holds until a turn of the task gets its facts.".into(),
            });
        }
    }
}

/// A builder's `<bead>.still` file.
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct Still {
    pub bead: String,
    /// The command line of the tree's newest process.
    pub command: String,
    /// When the tree last stopped moving, epoch seconds.
    pub since: i64,
    /// How long `command` had run when the file was last written.
    pub command_secs: i64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Thresholds {
    pub pass_stale: i64,
    pub red_streak: i64,
    pub noverdict_streak: i64,
    pub cold_streak: i64,
    pub still_secs: i64,
    pub facts_secs: i64,
}

fn age(sec: i64) -> String {
    if sec < 120 {
        format!("{sec}s")
    } else if sec < 7200 {
        format!("{}m", sec.div_euclid(60))
    } else {
        format!("{:.1}h", sec as f64 / 3600.0)
    }
}

/// The firing causes, sorted by key.
pub fn classify(r: &Readings, th: &Thresholds) -> Vec<Firing> {
    let mut out = Vec::new();
    let mut alert = |key: String, title: String, evidence: String| {
        out.push(Firing {
            key,
            title,
            evidence,
        })
    };
    if !r.world_halted && !r.world_draining {
        if !r.sentinel_armed {
            alert("sentinel-stale".into(), "The sentinel task is not armed in the scheduler — the loop is not being run".into(), "ARMED     no\n\nNothing is being claimed, landed, reaped or reclaimed while this holds.".into());
        } else if let Some(at) = r.sentinel_next_due.filter(|at| r.now - at > th.pass_stale) {
            alert(
                "sentinel-stale".into(),
                format!("The Spira sentinel is {} late for a wake it is owed", age(r.now - at)),
                format!("OVERDUE   {}\nTHRESHOLD {}s\nARMED     yes\n\nNothing is being claimed, landed, reaped or reclaimed while this holds.\nDwarves already running are unaffected and will finish.", age(r.now - at), th.pass_stale),
            );
        }
    }
    if !r.world_halted && !r.world_draining {
        for FactsRun {
            task,
            since,
            at,
            turns,
            why,
        } in &r.facts_runs
        {
            if r.now - since > th.facts_secs {
                let silent = age(r.now - since);
                let plural = if *turns == 1 { "" } else { "s" };
                let last = at.map_or("unknown".into(), |at| format!("{} ago", age(r.now - at)));
                out.push(Firing {
                    key: format!("{FACTS_PREFIX}{task}"),
                    title: format!("{task}: stopped — {turns} turn{plural} without facts, no good turn for {silent}"),
                    evidence: format!("TASK      {task}\nNO FACTS  {silent}\nTURNS     {turns}\nLAST FAIL {last}\nREASON    {why}\nTHRESHOLD {}s\n\nThe task decides nothing while its facts are unavailable. It resumes on the first turn that gets them.", th.facts_secs),
                });
            }
        }
    }
    for (repo, rows) in &r.gate_runs {
        if let Some(s) = crate::streak::find(rows, th.red_streak.max(0) as usize) {
            out.push(crate::streak::firing(repo, &s));
        }
        if let Some(s) = crate::streak::find_noverdict(rows, th.noverdict_streak.max(0) as usize) {
            out.push(crate::streak::firing_noverdict(repo, &s));
        }
        if let Some(run) = crate::streak::find_cold(rows, th.cold_streak.max(0) as usize) {
            out.push(crate::streak::firing_cold(repo, &run));
        }
    }
    for Still {
        bead,
        command,
        since,
        command_secs,
    } in &r.stills
    {
        if r.now - since > th.still_secs {
            let (running, silent) = (age(*command_secs), age(r.now - since));
            out.push(Firing {
                key: format!("builder-still:{bead}"),
                title: format!("{bead}: `{command}` has run {running} and its command tree has written nothing for {silent}"),
                evidence: format!("BEAD      {bead}\nCOMMAND   {command}\nRUNNING   {running}\nNO OUTPUT {silent}\nTHRESHOLD {}s\n\nThe lease renews while this holds, so only this alert says the session is not moving.", th.still_secs),
            });
        }
    }
    out.sort_by(|a, b| a.key.cmp(&b.key));
    out
}

/// One pass of the debounce machine over `firing`, with the counters saturated at their
/// thresholds: only `seen >= confirm` and `unseen >= clear` are ever read, so a steady key
/// leaves its state unchanged pass after pass instead of counting forever.
pub fn step(
    now: i64,
    confirm: i64,
    clear_n: i64,
    refresh: i64,
    db_reachable: bool,
    firing: &[Firing],
    prior: &BTreeMap<String, KeyState>,
) -> Vec<Step> {
    let keys: BTreeSet<String> = firing.iter().map(|f| f.key.clone()).collect();
    let mut steps = step_keys(now, confirm, clear_n, refresh, db_reachable, &keys, prior);
    for s in &mut steps {
        s.counters.seen = s.counters.seen.min(confirm.max(1));
        s.counters.unseen = s.counters.unseen.min(clear_n.max(1));
    }
    steps
}

/// Whether any step raises: what a pass with an unreachable store must not attempt.
pub fn raises(steps: &[Step]) -> Vec<String> {
    steps
        .iter()
        .filter(|s| s.trigger == Trigger::ConfirmRaise)
        .map(|s| s.key.clone())
        .collect()
}

/// An alert's description with its first-seen time already rendered (`when`), so no clock or
/// zone library is needed to write it.
pub fn body_at(key: &str, when: &str, flaps: i64, evidence: &str) -> String {
    crate::alerts::body_with(key, when, flaps, evidence)
}

#[cfg(test)]
mod tests {
    use super::*;

    // covers: UC-ops-detection-remediation-18
    #[test_id(tzteh3r)]
    #[test]
    fn a_no_verdict_streak_fires_at_the_configured_count() {
        let row = |b: &str| serde_json::json!({ "bead": b, "status": "NO_VERDICT", "reason": "x" });
        let rows = vec![row("a"), row("b"), row("c")];
        let keys = |n: i64| {
            let th = Thresholds {
                noverdict_streak: n,
                ..TH
            };
            let r = Readings {
                gate_runs: vec![("spira".into(), rows.clone())],
                ..Readings::default()
            };
            classify(&r, &th)
                .into_iter()
                .map(|f| f.key)
                .filter(|k| k.starts_with("gate-"))
                .collect::<Vec<_>>()
        };
        assert_eq!(keys(3), vec!["gate-noverdict-streak/spira".to_string()]);
        assert!(keys(4).is_empty());
    }

    fn still(bead: &str, command: &str, since: i64, command_secs: i64) -> Still {
        Still {
            bead: bead.into(),
            command: command.into(),
            since,
            command_secs,
        }
    }

    // covers: UC-ops-detection-remediation-18
    #[test_id(tcu8d3n)]
    #[test]
    fn a_silent_builder_past_the_threshold_fires_naming_the_command_and_both_ages() {
        let binary = "target/debug/deps/spira_runtime-0123456789abcdef --lib";
        let r = Readings {
            now: 10_000,
            sentinel_armed: true,
            stills: vec![
                still("sp-a", binary, 10_000 - 960, 1_860),
                still("sp-b", "x", 9_900, 100),
            ],
            ..Readings::default()
        };
        let f = classify(
            &r,
            &Thresholds {
                still_secs: 900,
                ..TH
            },
        );
        assert_eq!(
            f.iter().map(|f| f.key.as_str()).collect::<Vec<_>>(),
            ["builder-still:sp-a"]
        );
        assert_eq!(
            f[0].title,
            format!(
                "sp-a: `{binary}` has run 31m and its command tree has written nothing for 16m"
            )
        );
        for line in [
            "BEAD      sp-a",
            &format!("COMMAND   {binary}"),
            "RUNNING   31m",
            "NO OUTPUT 16m",
            "THRESHOLD 900s",
        ] {
            assert!(f[0].evidence.lines().any(|l| l == line), "{line}: {f:?}");
        }
    }

    // covers: UC-ops-detection-remediation-18
    #[test_id(tl11iup)]
    #[test]
    fn the_threshold_measures_the_silence_not_the_commands_age() {
        let r = Readings {
            now: 10_000,
            sentinel_armed: true,
            stills: vec![still("sp-a", "cargo test", 10_000 - 600, 3_000)],
            ..Readings::default()
        };
        assert_eq!(
            classify(
                &r,
                &Thresholds {
                    still_secs: 900,
                    ..TH
                }
            ),
            []
        );
    }

    const TH: Thresholds = Thresholds {
        pass_stale: 900,
        red_streak: 4,
        noverdict_streak: 4,
        cold_streak: 8,
        still_secs: 180,
        facts_secs: 900,
    };

    /// The episode's rows, newest first: every gate cold, with each miss pair it reported.
    fn cold_episode() -> Vec<serde_json::Value> {
        [
            "taken/discarded",
            "taken/empty",
            "unusable/discarded",
            "unusable/empty",
            "held/discarded",
            "held/empty",
            "none/discarded",
            "none/empty",
        ]
        .iter()
        .enumerate()
        .map(|(i, why)| {
            serde_json::json!({
                "bead": format!("sp-cold{i}"),
                "ts": format!("2026-12-05T22:{:02}:00Z", 40 - i),
                "status": "PASS",
                "build_dir": "cold",
                "cold_reason": why,
            })
        })
        .collect()
    }

    fn cold_firings(rows: Vec<serde_json::Value>, n: i64) -> Vec<Firing> {
        let r = Readings {
            sentinel_armed: true,
            gate_runs: vec![("spira".into(), rows)],
            ..Readings::default()
        };
        classify(
            &r,
            &Thresholds {
                cold_streak: n,
                ..TH
            },
        )
    }

    #[test_id(tm2d5kc)]
    #[test]
    fn a_run_of_cold_gates_fires_naming_each_gate_and_the_count_of_each_cold_reason() {
        let f = cold_firings(cold_episode(), 8);
        assert_eq!(
            f.iter().map(|f| f.key.as_str()).collect::<Vec<_>>(),
            ["gate-cold-streak/spira"]
        );
        assert!(
            f[0].title.contains("spira") && f[0].title.contains(" 8 "),
            "{}",
            f[0].title
        );
        let lines: Vec<&str> = f[0].evidence.lines().collect();
        for row in cold_episode() {
            let want = [&row["bead"], &row["ts"], &row["cold_reason"]].map(|v| v.as_str().unwrap());
            assert!(
                lines.iter().any(|l| want.iter().all(|w| l.contains(w))),
                "{want:?}: {}",
                f[0].evidence
            );
        }
        for (why, count) in [
            ("taken/discarded", 1),
            ("taken/empty", 1),
            ("unusable/discarded", 1),
            ("unusable/empty", 1),
            ("held/discarded", 1),
            ("held/empty", 1),
            ("none/discarded", 1),
            ("none/empty", 1),
        ] {
            let want = format!("  {count} x {why}");
            assert!(lines.contains(&want.as_str()), "{want}: {}", f[0].evidence);
        }
        let mut repeated = cold_episode();
        repeated[7]["cold_reason"] = "taken/discarded".into();
        assert!(cold_firings(repeated, 8)[0]
            .evidence
            .lines()
            .any(|l| l == "  2 x taken/discarded"));
        for named in ["build-directory lease", "warm pool", "sp-id2lyk"] {
            assert!(f[0].evidence.contains(named), "{named}: {}", f[0].evidence);
        }
    }

    #[test_id(tyjnddx)]
    #[test]
    fn a_builder_or_warm_gate_among_the_newest_ends_the_cold_run() {
        for built in ["builder", "warm from 0123abc"] {
            for at in [0, 7] {
                let mut rows = cold_episode();
                rows[at]["build_dir"] = built.into();
                rows.push(cold_episode().remove(0));
                assert_eq!(cold_firings(rows, 8), [], "{built} at {at}");
            }
        }
    }

    #[test_id(tv28lsg)]
    #[test]
    fn seven_cold_gates_or_a_threshold_of_zero_fire_nothing() {
        assert_eq!(cold_firings(cold_episode()[..7].to_vec(), 8), []);
        assert_eq!(cold_firings(cold_episode(), 0), []);
    }

    #[test_id(tf8206x)]
    #[test]
    fn a_gate_that_prepared_no_build_directory_neither_counts_nor_ends_the_run() {
        let mut rows = cold_episode();
        rows.insert(
            3,
            serde_json::json!({ "bead": "sp-nodir", "status": "NO_VERDICT", "build_dir": "" }),
        );
        let f = cold_firings(rows, 8);
        assert_eq!(f.len(), 1, "{f:?}");
        assert!(!f[0].evidence.contains("sp-nodir"), "{}", f[0].evidence);
    }

    // covers: UC-ops-detection-remediation-18
    #[test_id(tg86ckg)]
    #[test]
    fn a_stale_sentinel_fires_unless_the_world_is_halted() {
        let r = Readings {
            now: 10_000,
            sentinel_armed: true,
            sentinel_next_due: Some(1_000),
            ..Readings::default()
        };
        assert_eq!(
            classify(&r, &TH)
                .iter()
                .map(|f| f.key.as_str())
                .collect::<Vec<_>>(),
            ["sentinel-stale"]
        );
        assert!(classify(
            &Readings {
                world_halted: true,
                ..r.clone()
            },
            &TH
        )
        .is_empty());
        assert!(classify(
            &Readings {
                sentinel_next_due: Some(9_500),
                ..r
            },
            &TH
        )
        .is_empty());
    }

    #[test_id(txdjjs1)]
    #[test]
    fn a_sentinel_owed_no_wake_raises_nothing_and_one_overdue_past_pass_stale_raises() {
        let idle = Readings {
            now: 10_000,
            sentinel_armed: true,
            sentinel_next_due: None,
            ..Readings::default()
        };
        assert_eq!(classify(&idle, &TH), []);
        let late = |by: i64| {
            classify(
                &Readings {
                    sentinel_next_due: Some(10_000 - by),
                    ..idle.clone()
                },
                &TH,
            )
            .iter()
            .map(|f| f.key.clone())
            .collect::<Vec<_>>()
        };
        assert_eq!(late(TH.pass_stale + 1), ["sentinel-stale"]);
        assert!(late(TH.pass_stale).is_empty());
    }

    fn run(task: &str, since: i64, turns: u64, why: &str) -> FactsRun {
        FactsRun {
            task: task.into(),
            since,
            at: Some(since),
            turns,
            why: why.into(),
        }
    }

    fn facts_firings(runs: Vec<FactsRun>) -> Vec<Firing> {
        classify(
            &Readings {
                now: 10_000,
                sentinel_armed: true,
                facts_runs: runs,
                ..Readings::default()
            },
            &TH,
        )
    }

    #[test_id(tfk3w8n)]
    #[test]
    fn a_task_without_facts_past_the_threshold_fires_naming_the_task_age_turns_and_reason() {
        let f = facts_firings(vec![
            run(
                "batcher.local",
                10_000 - 1_260,
                42,
                "seq: store unavailable",
            ),
            run("other", 10_000 - 100, 3, "x"),
        ]);
        assert_eq!(
            f.iter().map(|f| f.key.as_str()).collect::<Vec<_>>(),
            ["facts-unavailable/batcher.local"]
        );
        let first = f[0].title.lines().next().unwrap();
        assert!(first.contains("stopped"), "{first}");
        for line in [
            "TASK      batcher.local",
            "NO FACTS  21m",
            "TURNS     42",
            "REASON    seq: store unavailable",
        ] {
            assert!(f[0].evidence.lines().any(|l| l == line), "{line}: {f:?}");
        }
    }

    #[test_id(t7cq2me)]
    #[test]
    fn a_facts_run_exactly_at_the_threshold_or_none_fires_nothing() {
        assert_eq!(
            facts_firings(vec![run("t", 10_000 - TH.facts_secs, 5, "w")]),
            []
        );
        assert_eq!(facts_firings(vec![]), []);
        let halted = Readings {
            now: 10_000,
            sentinel_armed: true,
            world_halted: true,
            facts_runs: vec![run("t", 0, 5, "w")],
            ..Readings::default()
        };
        assert_eq!(classify(&halted, &TH), []);
        let draining = Readings {
            world_halted: false,
            world_draining: true,
            ..halted
        };
        assert_eq!(classify(&draining, &TH), []);
    }

    #[test_id(tn6y1ld)]
    #[test]
    fn the_facts_runs_come_from_the_status_rows_that_carry_one_and_an_unread_status_is_no_answer() {
        let doc = serde_json::json!({"tasks":[
            {"name":"batcher.local","facts_unavailable":{"since":8_000_000,"at":9_000_000,"turns":7,"why":"seq: gone"}},
            {"name":"healthy"}
        ]});
        assert_eq!(
            facts_runs(Some(&doc)),
            Some(vec![FactsRun {
                at: Some(9_000),
                ..run("batcher.local", 8_000, 7, "seq: gone")
            }])
        );
        assert_eq!(
            facts_runs(Some(&serde_json::json!({"tasks":[]}))),
            Some(vec![])
        );
        assert_eq!(facts_runs(None), None);
        assert_eq!(facts_runs(Some(&serde_json::json!({"x":1}))), None);
    }

    fn status_firing(since: i64, at: i64, turns: u64) -> Firing {
        let doc = serde_json::json!({"tasks":[{"name":"bead-sweep","facts_unavailable":
            {"since": since * 1000, "at": at * 1000, "turns": turns, "why": "seq: gone"}}]});
        let mut f = facts_firings(facts_runs(Some(&doc)).unwrap());
        assert_eq!(f.len(), 1, "{f:?}");
        let f = f.remove(0);
        assert!(!f.title.contains("every turn"), "{}", f.title);
        assert!(!f.evidence.contains("every turn"), "{}", f.evidence);
        f
    }

    #[test_id(t9i3du3)]
    #[test]
    fn one_failed_turn_then_quiet_past_the_bound_says_one_turn_and_how_long_ago_it_failed() {
        let f = status_firing(10_000 - 960, 10_000 - 960, 1);
        assert_eq!(
            f.title,
            "bead-sweep: stopped — 1 turn without facts, no good turn for 16m"
        );
        for line in ["NO FACTS  16m", "TURNS     1", "LAST FAIL 16m ago"] {
            assert!(f.evidence.lines().any(|l| l == line), "{line}: {f:?}");
        }
    }

    #[test_id(tpfgmxx)]
    #[test]
    fn many_failed_turns_say_the_count_and_show_the_recent_one_beside_the_longer_silence() {
        let f = status_firing(10_000 - 1_260, 10_000 - 30, 42);
        assert_eq!(
            f.title,
            "bead-sweep: stopped — 42 turns without facts, no good turn for 21m"
        );
        for line in ["NO FACTS  21m", "TURNS     42", "LAST FAIL 30s ago"] {
            assert!(f.evidence.lines().any(|l| l == line), "{line}: {f:?}");
        }
    }

    #[test_id(tnk5fnw)]
    #[test]
    fn a_steady_firing_key_stops_counting_at_its_threshold() {
        let f = vec![Firing {
            key: "k".into(),
            title: "t".into(),
            evidence: String::new(),
        }];
        let mut prior = BTreeMap::new();
        for _ in 0..5 {
            let s = step(100, 2, 2, 3600, true, &f, &prior);
            prior.insert("k".into(), s[0].on_success(100));
        }
        assert_eq!(prior["k"].seen, 2);
        assert_eq!(prior["k"].state, "firing");
    }
}
