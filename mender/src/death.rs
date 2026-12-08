//! A mender judging a gate that died twice: the evidence tools that answer without judgement,
//! and the one write, the verdict. The case, the ledgers and the answer are `spira_config::gate_death`'s.

use spira_config::gate_death::{self, Case, Death, Kind};
use std::path::Path;

/// How far outside a run's window another gate run or a sccache sample still counts as near it.
const NEAR_SECS: u64 = 300;

fn stamp(at: u64) -> String {
    format!("unix {at}")
}

fn window_line(n: usize, d: &Death) -> String {
    let (from, to) = d.window();
    format!(
        "death {} of {}: {}..{} (ran={}, reason={}, tip {})",
        n + 1,
        "{total}",
        stamp(from),
        stamp(to),
        d.ran,
        d.reason,
        d.tip
    )
}

fn headed(case: &Case, text: String) -> String {
    format!(
        "{} {} at {}, {} death(s)\n{text}",
        case.repo,
        case.branch,
        case.tip,
        case.deaths.len()
    )
}

/// Each death's `ran=` and `phases=` evidence and the gate log's tail.
pub fn log(case: &Case) -> String {
    let body = case
        .deaths
        .iter()
        .enumerate()
        .map(|(i, d)| {
            format!(
                "{}\nphases={}\n{}",
                window_line(i, d).replace("{total}", &case.deaths.len().to_string()),
                if d.phases.is_empty() { "-" } else { &d.phases },
                d.tail
            )
        })
        .collect::<Vec<_>>()
        .join("\n\n");
    headed(case, body)
}

/// The host's CPU, memory and IO pressure recorded with each death.
pub fn pressure(case: &Case) -> String {
    let body = case
        .deaths
        .iter()
        .enumerate()
        .map(|(i, d)| {
            format!(
                "{}\n{}",
                window_line(i, d).replace("{total}", &case.deaths.len().to_string()),
                if d.pressure.trim().is_empty() {
                    "(no pressure reading was taken)"
                } else {
                    d.pressure.trim()
                }
            )
        })
        .collect::<Vec<_>>()
        .join("\n\n");
    format!("Each reading was taken when the pass saw the death, up to one pass after the run ended; avg300 covers the five minutes before it.\n{}", headed(case, body))
}

fn near(at: u64, d: &Death) -> bool {
    let (from, to) = d.window();
    at + NEAR_SECS >= from && at <= to + NEAR_SECS
}

fn ledger_at(line: &str) -> Option<u64> {
    line.split('\t').next()?.parse().ok()
}

/// Every gate run the pass judged within `NEAR_SECS` of a death's window, this branch's own included and marked.
pub fn gates(case: &Case, ledger: &str) -> String {
    let body = case
        .deaths
        .iter()
        .enumerate()
        .map(|(i, d)| {
            let runs: Vec<String> = ledger
                .lines()
                .filter(|l| ledger_at(l).is_some_and(|at| near(at, d)))
                .map(|l| {
                    let f: Vec<&str> = l.split('\t').collect();
                    let own = if f.get(1) == Some(&case.branch.as_str()) {
                        " (this branch)"
                    } else {
                        ""
                    };
                    format!(
                        "  {} {} tip {} {} reason={} wall={}{own}",
                        stamp(ledger_at(l).unwrap_or(0)),
                        f.get(1).unwrap_or(&"?"),
                        f.get(2).unwrap_or(&"?"),
                        f.get(3).unwrap_or(&"?"),
                        f.get(4).unwrap_or(&"?"),
                        f.get(5).unwrap_or(&"?")
                    )
                })
                .collect();
            let shown = if runs.is_empty() {
                format!(
                    "  no gate run recorded near this window ({} run(s) in the ledger)",
                    ledger.lines().count()
                )
            } else {
                runs.join("\n")
            };
            format!(
                "{}\n{shown}",
                window_line(i, d).replace("{total}", &case.deaths.len().to_string())
            )
        })
        .collect::<Vec<_>>()
        .join("\n\n");
    headed(case, body)
}

/// What the sccache wedge check answered within `NEAR_SECS` of each death's window.
pub fn sccache(case: &Case, ledger: &str) -> String {
    let body = case
        .deaths
        .iter()
        .enumerate()
        .map(|(i, d)| {
            let seen: Vec<&str> = ledger
                .lines()
                .filter(|l| ledger_at(l).is_some_and(|at| near(at, d)))
                .collect();
            let answer = if seen.iter().any(|l| l.split('\t').nth(1) == Some("wedged")) {
                "WEDGED: the check found the cache server wedged"
            } else if seen.is_empty() {
                "NO SAMPLE: the check recorded no answer near this window"
            } else {
                "HEALTHY: the check found nothing wedged"
            };
            let lines = seen
                .iter()
                .map(|l| format!("  {}", l.replace('\t', " ")))
                .collect::<Vec<_>>()
                .join("\n");
            format!(
                "{}\n{answer}\n{lines}",
                window_line(i, d).replace("{total}", &case.deaths.len().to_string())
            )
        })
        .collect::<Vec<_>>()
        .join("\n\n");
    headed(case, body)
}

fn flag<'a>(flags: &[&'a str], name: &str) -> Result<Option<&'a str>, String> {
    let mut it = flags.iter();
    let mut found = None;
    while let Some(f) = it.next() {
        if *f != name {
            return Err(format!("death: unknown flag {f:?}; usage: death verdict <spec> <branch|host|unsure> [--evidence <text>] (diagnosis on stdin)"));
        }
        found = Some(
            *it.next()
                .ok_or_else(|| format!("death: {name} needs a value"))?,
        );
    }
    Ok(found)
}

/// `death <log|pressure|gates|sccache> <spec>` and `death verdict <spec> <branch|host|unsure> [--evidence <text>]`.
pub fn run(args: &[&str], now: u64, stdin: &str) -> Result<String, String> {
    let (sub, spec, rest) = match args {
        [sub, spec, rest @ ..] => (*sub, *spec, rest),
        _ => return Err("usage: death <log|pressure|gates|sccache> <spec> | death verdict <spec> <branch|host|unsure> [--evidence <text>]".into()),
    };
    let case = gate_death::read_case(Path::new(spec))?;
    let ledger = |path: &str| std::fs::read_to_string(path).unwrap_or_default();
    match (sub, rest) {
        ("log", []) => Ok(log(&case)),
        ("pressure", []) => Ok(pressure(&case)),
        ("gates", []) => Ok(gates(&case, &ledger(&case.gate_runs))),
        ("sccache", []) => Ok(sccache(&case, &ledger(&case.sccache))),
        ("verdict", [kind, flags @ ..]) => {
            let kind = Kind::parse(kind).ok_or_else(|| format!("death: {kind:?} is not an answer: branch | host | unsure"))?;
            let evidence = flag(flags, "--evidence")?.unwrap_or("");
            gate_death::write_answer(Path::new(spec), now, kind, stdin, evidence)?;
            Ok(format!("death: {} recorded for {} at {}", kind.word(), case.branch, case.tip))
        }
        _ => Err(format!("death: {sub:?} with those arguments is not a verb: log | pressure | gates | sccache | verdict")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn death(at: u64, ran: &str, phases: &str, pressure: &str) -> Death {
        Death {
            at,
            tip: "t1".into(),
            reason: "died".into(),
            ran: ran.into(),
            phases: phases.into(),
            pressure: pressure.into(),
            tail: "test:77-215 hung".into(),
        }
    }

    fn case(deaths: Vec<Death>) -> Case {
        Case {
            kind: gate_death::CASE_KIND.into(),
            repo: "spira".into(),
            branch: "spira/sp-a".into(),
            bead: "sp-a".into(),
            tip: "t1".into(),
            started: 2000,
            deadline: 2300,
            deaths,
            gate_runs: String::new(),
            sccache: String::new(),
        }
    }

    #[test_id(ty6jd3a)]
    #[test]
    fn the_log_tool_gives_each_deaths_phases_ran_and_tail() {
        let c = case(vec![
            death(1000, "300s", "build:68-129,test:77-215", ""),
            death(1900, "298s", "build:203", ""),
        ]);
        let out = log(&c);
        assert!(
            out.contains("death 1 of 2") && out.contains("phases=build:68-129,test:77-215"),
            "{out}"
        );
        assert!(
            out.contains("death 2 of 2")
                && out.contains("ran=298s")
                && out.contains("phases=build:203"),
            "{out}"
        );
        assert!(out.contains("test:77-215 hung"), "{out}");
    }

    #[test_id(tzhka7c)]
    #[test]
    fn the_pressure_tool_gives_the_reading_recorded_with_each_death_and_says_when_there_is_none() {
        let c = case(vec![
            death(
                1000,
                "300s",
                "",
                "cpu some avg10=1.00 avg60=2.00 avg300=63.50 total=9",
            ),
            death(1900, "298s", "", ""),
        ]);
        let out = pressure(&c);
        assert!(out.contains("avg300=63.50"), "{out}");
        assert!(out.contains("(no pressure reading was taken)"), "{out}");
    }

    #[test_id(tlmgmqy)]
    #[test]
    fn the_gates_tool_lists_the_runs_in_or_near_the_window_and_none_outside_it() {
        let c = case(vec![death(1000, "300s", "", "")]);
        let ledger = [
            gate_death::gate_run_line(650, "spira/sp-b", "t9", "PASS", "ok", "120s"),
            gate_death::gate_run_line(1010, "spira/sp-a", "t1", "NO_VERDICT", "died", "300s"),
            gate_death::gate_run_line(9000, "spira/sp-c", "t5", "FAIL", "branch-red", "60s"),
        ]
        .join("\n");
        let out = gates(&c, &ledger);
        assert!(
            out.contains("spira/sp-b tip t9 PASS reason=ok wall=120s"),
            "{out}"
        );
        assert!(
            out.contains("spira/sp-a") && out.contains("(this branch)"),
            "{out}"
        );
        assert!(
            !out.contains("spira/sp-c"),
            "a run hours later is not near: {out}"
        );
        assert!(gates(&c, "")
            .contains("no gate run recorded near this window (0 run(s) in the ledger)"));
    }

    #[test_id(tha4hph)]
    #[test]
    fn the_sccache_tool_tells_a_wedged_check_from_a_healthy_one_and_from_no_sample() {
        let c = case(vec![death(1000, "300s", "", "")]);
        let wedged = sccache(
            &c,
            &gate_death::sccache_line(800, true, "spira-gate.scope (12m flat)"),
        );
        assert!(
            wedged.contains("WEDGED") && wedged.contains("12m flat"),
            "{wedged}"
        );
        let healthy = sccache(&c, &gate_death::sccache_line(800, false, ""));
        assert!(
            healthy.contains("HEALTHY") && !healthy.contains("WEDGED"),
            "{healthy}"
        );
        assert!(
            sccache(&c, &gate_death::sccache_line(90000, true, "far later")).contains("NO SAMPLE")
        );
    }

    #[test_id(tvdixob)]
    #[test]
    fn the_verdict_verb_records_the_answer_and_refuses_one_without_evidence() {
        let t = testkit::TempDir::new("death-verb");
        let path = gate_death::case_path(t.path(), "spira/sp-a", "t1");
        gate_death::write_case(&path, &case(vec![death(1000, "300s", "", "")])).unwrap();
        let spec = path.display().to_string();
        assert!(run(&["verdict", &spec, "host"], 2100, "sccache wedged")
            .unwrap_err()
            .contains("evidence"));
        assert!(run(&["verdict", &spec, "maybe", "--evidence", "x"], 2100, "d").is_err());
        run(
            &["verdict", &spec, "host", "--evidence", "the wedge ledger"],
            2100,
            "sccache wedged",
        )
        .unwrap();
        let a = gate_death::read_answer(&path).unwrap();
        assert_eq!(
            (a.kind, a.evidence.as_str(), a.diagnosis.as_str()),
            (Kind::Host, "the wedge ledger", "sccache wedged")
        );
        assert!(run(&["log", &spec], 2100, "")
            .unwrap()
            .contains("spira/sp-a"));
    }
}
