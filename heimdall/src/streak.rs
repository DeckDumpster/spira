//! The gate streak rules. A red streak: the newest N gates of one repo all failed branch-red, on
//! N different beads, at one unit and one line. That is a red the branches share, not N branches
//! each wrong. A cold streak: the newest N build directories of one repo were all cold.

use std::collections::BTreeMap;

use serde_json::Value;

use crate::classify::Firing;

pub const KEY_PREFIX: &str = "gate-red-streak/";
pub const NOVERDICT_PREFIX: &str = "gate-noverdict-streak/";
pub const COLD_PREFIX: &str = "gate-cold-streak/";
const COLD_FIX: &str = "What to fix is the build-directory lease and the warm pool (sp-id2lyk's design, gate/README.md \"Builds\"):\neach cold reason above is <why the builder's directory was not used>/<why the warm pool gave nothing>.";

#[derive(Debug, PartialEq, Eq)]
pub struct Streak {
    pub beads: Vec<String>,
    pub unit: String,
    pub line: String,
}

fn field<'a>(row: &'a Value, k: &str) -> &'a str {
    row.get(k).and_then(Value::as_str).unwrap_or("")
}

/// Whether `key` is one the gate rows decide, so unread rows say nothing about it.
pub fn is_streak(key: &str) -> bool {
    [KEY_PREFIX, NOVERDICT_PREFIX, COLD_PREFIX]
        .iter()
        .any(|p| key.starts_with(p))
}

/// `rows` newest first. A streak is `n` consecutive rows, since the repo's last PASS, that are
/// all branch-red FAILs on `n` different beads at one unit and one line: a NO_VERDICT or a
/// different red arriving after it does not end it, only a PASS does.
pub fn find(rows: &[Value], n: usize) -> Option<Streak> {
    let since_pass = rows
        .iter()
        .position(|r| field(r, "status") == "PASS")
        .unwrap_or(rows.len());
    rows[..since_pass]
        .windows(n.max(1))
        .filter(|_| n > 0)
        .find_map(|w| window_streak(w, n))
}

fn window_streak(window: &[Value], n: usize) -> Option<Streak> {
    if !window
        .iter()
        .all(|r| field(r, "status") == "FAIL" && field(r, "reason") == "branch-red")
    {
        return None;
    }
    let (unit, line) = (field(&window[0], "red_unit"), field(&window[0], "red_line"));
    if !window
        .iter()
        .all(|r| field(r, "red_unit") == unit && field(r, "red_line") == line)
    {
        return None;
    }
    let mut beads: Vec<String> = window
        .iter()
        .map(|r| field(r, "bead").to_string())
        .collect();
    beads.sort();
    beads.dedup();
    if beads.len() != n || beads.iter().any(String::is_empty) {
        return None;
    }
    Some(Streak {
        beads,
        unit: unit.to_string(),
        line: line.to_string(),
    })
}

/// The firing the streak raises, keyed per repo.
pub fn firing(repo: &str, s: &Streak) -> Firing {
    Firing {
        key: format!("{KEY_PREFIX}{repo}"),
        title: format!("Landing in {repo} is stopped by a red shared across branches: {} gates in a row failed the same way", s.beads.len()),
        evidence: format!(
            "BEADS     {}\nRED UNIT  {}\nLINE      {}\n\nThe last {} gates of {repo} failed branch-red on different beads at one unit and one line.\nBranches do not fail identically by coincidence: the red is in the base or the harness.\nIt clears itself at {repo}'s next gate PASS.",
            s.beads.join(", "), s.unit, s.line, s.beads.len()
        ),
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct NoVerdictStreak {
    pub beads: Vec<String>,
    pub reason: String,
}

/// `rows` newest first. Since the repo's last PASS, the NO_VERDICT rows newest first that share
/// the newest one's reason, until `n` distinct beads are seen. A FAIL proves the gate runs, not
/// that it passes, so it is skipped; a NO_VERDICT of another reason ends the walk.
pub fn find_noverdict(rows: &[Value], n: usize) -> Option<NoVerdictStreak> {
    if n == 0 {
        return None;
    }
    let since_pass = rows
        .iter()
        .position(|r| field(r, "status") == "PASS")
        .unwrap_or(rows.len());
    let mut verdictless = rows[..since_pass]
        .iter()
        .filter(|r| field(r, "status") == "NO_VERDICT")
        .peekable();
    let reason = field(verdictless.peek()?, "reason").to_string();
    let mut beads: Vec<String> = Vec::new();
    for r in verdictless.take_while(|r| field(r, "reason") == reason) {
        let bead = field(r, "bead");
        if !bead.is_empty() && !beads.iter().any(|b| b == bead) {
            beads.push(bead.to_string());
        }
        if beads.len() == n {
            beads.sort();
            return Some(NoVerdictStreak { beads, reason });
        }
    }
    None
}

pub fn firing_noverdict(repo: &str, s: &NoVerdictStreak) -> Firing {
    let n = s.beads.len();
    Firing {
        key: format!("{NOVERDICT_PREFIX}{repo}"),
        title: format!("Gate in {repo} has passed nothing: {n} gates in a row on different beads ended NO_VERDICT reason={}", s.reason),
        evidence: format!(
            "BEADS     {}\nREASON    {}\n\nThe last {n} judged gates of {repo} ended NO_VERDICT for one reason on different beads, with no PASS since.\nThe cause is on the landing ref or in the gate, not in the branches: look first at the last change landed before the first of these gates.\nIt clears at {repo}'s next gate PASS.",
            s.beads.join(", "), s.reason
        ),
    }
}

/// The rows that report a build directory: a gate that prepared none says nothing about it.
fn built(rows: &[Value]) -> impl Iterator<Item = &Value> {
    rows.iter().filter(|r| !field(r, "build_dir").is_empty())
}

fn is_cold(row: &Value) -> bool {
    field(row, "build_dir") == "cold"
}

/// `rows` newest first. The newest `n` that report a build directory, when every one is cold.
pub fn find_cold(rows: &[Value], n: usize) -> Option<Vec<&Value>> {
    let run: Vec<&Value> = built(rows).take(n).collect();
    (n > 0 && run.len() == n && run.iter().all(|r| is_cold(r))).then_some(run)
}

fn cold_evidence(run: &[&Value]) -> String {
    let mut gates = String::new();
    let mut counts: BTreeMap<&str, usize> = BTreeMap::new();
    for r in run {
        let why = field(r, "cold_reason");
        gates.push_str(&format!(
            "  {}  {}  {why}\n",
            field(r, "bead"),
            field(r, "ts")
        ));
        *counts.entry(why).or_default() += 1;
    }
    let counts: String = counts
        .iter()
        .map(|(why, n)| format!("  {n} x {why}\n"))
        .collect();
    format!("GATES (newest first: bead, time, cold reason)\n{gates}\nCOLD REASONS\n{counts}")
}

pub fn firing_cold(repo: &str, run: &[&Value]) -> Firing {
    Firing {
        key: format!("{COLD_PREFIX}{repo}"),
        title: format!(
            "Gates in {repo} are building cold: the newest {} build directories were all cold",
            run.len()
        ),
        evidence: format!(
            "{}\n{COLD_FIX}\nIt clears at {repo}'s next gate that builds builder or warm.",
            cold_evidence(run)
        ),
    }
}

/// A raised cold streak ends only at a gate that built `builder` or `warm`: rows ageing out of
/// the section's window leave the run short without ending it.
pub fn hold_cold(raised: &[String], runs: &[(String, Vec<Value>)], firing: &mut Vec<Firing>) {
    for key in raised {
        let Some(repo) = key.strip_prefix(COLD_PREFIX) else {
            continue;
        };
        let rows = runs
            .iter()
            .find(|(r, _)| r == repo)
            .map_or(&[][..], |(_, rows)| rows.as_slice());
        let run: Vec<&Value> = built(rows).collect();
        if firing.iter().any(|f| &f.key == key) || !run.iter().all(|r| is_cold(r)) {
            continue;
        }
        let (title, seen) = if run.is_empty() {
            (
                format!("Gates in {repo} were last seen building cold: 0 gates in the window report a build directory"),
                "No gate in the section's window reports a build directory.\n".to_string(),
            )
        } else {
            (
                format!(
                    "Gates in {repo} are still building cold: {} build directories in the window, all cold",
                    run.len()
                ),
                cold_evidence(&run),
            )
        };
        firing.push(Firing {
            key: key.clone(),
            title,
            evidence: format!(
                "{seen}\n{COLD_FIX}\nIt clears at {repo}'s next gate that builds builder or warm."
            ),
        });
    }
}

/// With the gate rows unreadable, a streak already raised is neither confirmed nor ended: keep
/// it firing rather than clear it on a read that failed.
pub fn hold(raised: &[String], firing: &mut Vec<Firing>) {
    for key in raised.iter().filter(|k| is_streak(k)) {
        if !firing.iter().any(|f| &f.key == key) {
            let (what, until) = if key.starts_with(COLD_PREFIX) {
                ("gates are building cold", "a builder or warm gate")
            } else if key.starts_with(NOVERDICT_PREFIX) {
                ("the gate has passed nothing", "a PASS")
            } else {
                (
                    "landing is stopped by a red shared across branches",
                    "a PASS",
                )
            };
            firing.push(Firing {
                key: key.clone(),
                title: format!("{key}: {what} (the gate rows are unreadable; holding)"),
                evidence: format!(
                    "The Gate section could not be read; this holds until {until} is seen."
                ),
            });
        }
    }
}

#[cfg(test)]
mod noverdict_tests {
    use super::*;
    use serde_json::json;

    fn nv(bead: &str, reason: &str) -> Value {
        json!({ "bead": bead, "status": "NO_VERDICT", "reason": reason })
    }
    fn st(bead: &str, status: &str) -> Value {
        json!({ "bead": bead, "status": status, "reason": "branch-red" })
    }

    #[test_id(tl7ft60)]
    #[test]
    fn four_beads_with_one_reason_are_a_streak() {
        let rows = [
            nv("d", "fence-silent"),
            nv("c", "fence-silent"),
            nv("b", "fence-silent"),
            nv("a", "fence-silent"),
        ];
        let s = find_noverdict(&rows, 4).unwrap();
        assert_eq!(
            (s.beads.join(","), s.reason.as_str()),
            ("a,b,c,d".into(), "fence-silent")
        );
    }

    #[test_id(tzrj4qp)]
    #[test]
    fn a_fail_between_no_verdicts_does_not_break_it() {
        let rows = [
            nv("d", "x"),
            st("e", "FAIL"),
            nv("c", "x"),
            nv("b", "x"),
            st("f", "FAIL"),
            nv("a", "x"),
        ];
        assert!(find_noverdict(&rows, 4).is_some());
    }

    #[test_id(thfdovk)]
    #[test]
    fn a_pass_ends_it_and_older_rows_do_not_count() {
        let rows = [
            nv("d", "x"),
            nv("c", "x"),
            st("p", "PASS"),
            nv("b", "x"),
            nv("a", "x"),
        ];
        assert_eq!(find_noverdict(&rows, 4), None);
    }

    #[test_id(tpcao6n)]
    #[test]
    fn another_reason_ends_the_walk() {
        let rows = [nv("d", "x"), nv("c", "x"), nv("b", "y"), nv("a", "x")];
        assert_eq!(find_noverdict(&rows, 4), None);
    }

    #[test_id(teqvzh3)]
    #[test]
    fn three_beads_or_one_bead_four_times_is_not_a_streak() {
        assert_eq!(
            find_noverdict(&[nv("a", "x"), nv("b", "x"), nv("c", "x")], 4),
            None
        );
        assert_eq!(
            find_noverdict(&[nv("a", "x"), nv("a", "x"), nv("a", "x"), nv("a", "x")], 4),
            None
        );
        assert_eq!(
            find_noverdict(&[nv("", "x"), nv("", "x"), nv("", "x"), nv("", "x")], 4),
            None
        );
    }

    #[test_id(t0mqxow)]
    #[test]
    fn zero_never_fires() {
        assert_eq!(find_noverdict(&[nv("a", "x")], 0), None);
    }
}

#[cfg(test)]
mod cold_hold_tests {
    use super::*;
    use serde_json::json;

    const KEY: &str = "gate-cold-streak/spira";

    fn held(rows: Vec<Value>) -> Vec<Firing> {
        let mut firing = Vec::new();
        hold_cold(&[KEY.into()], &[("spira".into(), rows)], &mut firing);
        firing
    }

    #[test_id(tpa548h)]
    #[test]
    fn a_raised_cold_streak_stands_while_no_builder_or_warm_gate_is_seen() {
        let cold = json!({ "bead": "sp-a", "build_dir": "cold", "cold_reason": "held/empty" });
        for (rows, in_title, in_evidence) in [
            (vec![], " 0 gates", "No gate in the section's window"),
            (
                vec![cold.clone()],
                " 1 build directories",
                "  1 x held/empty",
            ),
        ] {
            let f = held(rows.clone());
            assert_eq!(
                f.iter().map(|f| f.key.as_str()).collect::<Vec<_>>(),
                [KEY],
                "{rows:?}"
            );
            assert!(
                f[0].title.contains("spira") && f[0].title.contains(in_title),
                "{}",
                f[0].title
            );
            assert!(f[0].evidence.contains(in_evidence), "{}", f[0].evidence);
        }
        for built in ["builder", "warm from abc"] {
            let rows = vec![cold.clone(), json!({ "build_dir": built })];
            assert_eq!(held(rows), [], "{built}");
        }
    }
}
