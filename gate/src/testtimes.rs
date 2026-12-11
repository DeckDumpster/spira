//! The reviewer's judgement of the run times of the tests a unit gate executed: this run's, each
//! beside its time on the landing ref. The machinery gathers and applies the answer; the reviewer
//! decides, and no number here says what is slow.

use crate::compose::Targets;
use spira_config::bounded::{bounded_for, EXIT_DEADLINE};
use spira_otel::testresult::{landing_key, Outcome};
use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

pub const PROMPT: &str = include_str!("../../spira/runes/gate-test-times.md");
pub const TEST_SPEED: &str = include_str!("../../spira/runes/test-speed.md");
/// The statutes the reviewer's prompt quotes, read from the book when the session runs.
pub const STATUTES: [&str; 2] = [
    "law-unit-tests-run-under-a-second",
    "law-a-unit-test-calls-no-binary",
];
/// The key naming how many days the log store keeps its records: a round's record stands for a
/// test's landing-ref time for as long as the store holds it.
pub const KEEP_DAYS_KEY: &str = "SPIRA_OTEL_KEEP_DAYS";

/// Each test's time in the newest round that passed it, read from the log store at `url`, which
/// keeps `days` days of records.
pub fn read_landing(url: &str, days: &str) -> Result<BTreeMap<String, u64>, String> {
    let secs = days
        .trim()
        .parse::<u64>()
        .ok()
        .and_then(|d| d.checked_mul(24 * 3600))
        .filter(|s| *s > 0)
        .ok_or_else(|| format!("{KEEP_DAYS_KEY} is not a positive number of days: {days:?}"))?;
    spira_otel::vlogs::Logs::new(url)
        .and_then(|l| l.landing_times(secs))
        .map_err(|e| format!("the log store at {url:?}: {e}"))
}

/// One test the gate's run executed.
#[derive(Clone, Debug, PartialEq)]
pub struct Row {
    pub id: String,
    pub crate_name: String,
    pub name: String,
    pub secs: f64,
}

impl Row {
    fn key(&self) -> String {
        landing_key(&self.id, &self.crate_name, &self.name)
    }
}

/// Every test the steps' output shows executed, once each; a skipped test did not run.
pub fn rows(steps: &[String], targets: Targets) -> Vec<Row> {
    let mut by_key: BTreeMap<String, Row> = BTreeMap::new();
    for out in steps {
        for (_, t) in crate::testevents::by_tier(out, targets) {
            if t.outcome == Outcome::Skipped {
                continue;
            }
            let row = Row {
                id: t.test_id().to_string(),
                crate_name: t.crate_name().to_string(),
                name: t.name.clone(),
                secs: t.secs,
            };
            by_key.insert(row.key(), row);
        }
    }
    by_key.into_values().collect()
}

/// What the reviewer may and may not conclude when the landing ref's times are unreadable.
const UNREADABLE_RULE: &str = "Without the landing ref's times, no finding may rest on a comparison with the landing ref or with other tests in this run: not that a test got slower, and not that a test is slow next to the others.\nA finding that stands on the test's code alone may still be raised, such as a unit test that starts a program (law-a-unit-test-calls-no-binary) or waits on the clock.\nWrite such a finding in this form, with the landing-ref time as the words `landing ref unreadable`, never a number:\n\n    - <test id, or crate and name> — <seconds in this run>s here, landing ref unreadable: <what in the test's code breaks the law, and the change to make>\n\nIf no test breaks the law on its code alone, answer `No findings.`\n";

/// What the reviewer is handed: each test with both its times, or why the landing ref's are absent.
pub fn input(
    bead: &str,
    tip: &str,
    rows: &[Row],
    landing: &Result<BTreeMap<String, u64>, String>,
) -> String {
    let mut s = format!("bead {bead} at tip {tip}\n\n## Landing-ref times\n\n");
    match landing {
        Ok(times) => s.push_str(&format!(
            "each test's time in the newest round that passed it (the rounds test the tree that lands): {} test(s) have one; a test with none is `new`.\n",
            times.len()
        )),
        Err(why) => s.push_str(&format!(
            "UNREADABLE: {why}\nNo test below has a landing-ref time to show; this is not a time of zero.\n\n{UNREADABLE_RULE}"
        )),
    }
    s.push_str(&format!(
        "\n## The {} test(s) this run executed\n\n",
        rows.len()
    ));
    for r in rows {
        let there = match landing {
            Ok(times) => match times.get(&r.key()) {
                Some(ms) => format!("{:.3}s on the landing ref", *ms as f64 / 1000.0),
                None => "new".to_string(),
            },
            Err(_) => "landing ref unreadable".to_string(),
        };
        let who = if r.id.is_empty() { "-" } else { &r.id };
        s.push_str(&format!(
            "{who}\t{} {}\t{:.3}s in this run\t{there}\n",
            r.crate_name, r.name, r.secs
        ));
    }
    s
}

/// A first line of `No findings.` is a pass whatever follows; otherwise the `- ` lines are the findings.
pub fn parse_answer(text: &str) -> Result<Option<String>, String> {
    let answer = text.trim();
    if answer.lines().next().map(str::trim_end) == Some("No findings.") {
        return Ok(None);
    }
    let findings: Vec<&str> = answer
        .lines()
        .map(str::trim_end)
        .filter(|l| l.starts_with("- "))
        .collect();
    if findings.is_empty() {
        return Err(format!(
            "the reviewer's answer is neither findings nor `No findings.`: {:?}",
            answer.chars().take(200).collect::<String>()
        ));
    }
    Ok(Some(findings.join("\n")))
}

/// The reviewer's system prompt with the craft and the statutes, as read, in it.
pub fn prompt(laws: &[String]) -> String {
    PROMPT
        .replace("{{TEST_SPEED}}", TEST_SPEED.trim_end())
        .replace("{{LAW}}", laws.join("\n\n").trim_end())
}

pub fn argv(model: &str, prompt: &str) -> Vec<String> {
    let s = |v: &[&str]| v.iter().map(|x| x.to_string()).collect::<Vec<_>>();
    let mut a = s(&[
        "-p",
        "--output-format",
        "json",
        "--model",
        model,
        "--system-prompt",
        prompt,
    ]);
    a.extend(s(&[
        "--tools",
        "Read,Grep,Glob,Bash",
        "--allowedTools",
        "Read,Grep,Glob,Bash(git -C * show *),Bash(git -C * log *),Bash(git -C * diff *)",
    ]));
    a
}

/// One reviewer session in `cwd` under `deadline`: Err when it cannot answer.
pub fn ask(
    agent: &str,
    model: &str,
    prompt: &str,
    cwd: &Path,
    input: &str,
    deadline: Duration,
) -> Result<Option<String>, String> {
    let secs = deadline.as_secs_f64();
    let call_ms = deadline.as_millis().to_string();
    let mut child = bounded_for(agent, &secs.to_string())
        .kill_tree()
        .env("BASH_DEFAULT_TIMEOUT_MS", &call_ms)
        .env("BASH_MAX_TIMEOUT_MS", &call_ms)
        .env("CLAUDE_CODE_DISABLE_BACKGROUND_TASKS", "1")
        .args(argv(model, prompt))
        .current_dir(cwd)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("cannot launch {agent}: {e}"))?;
    let mut sin = child.stdin.take().expect("piped");
    let body = input.to_string();
    let feeder = std::thread::spawn(move || {
        let _ = sin.write_all(body.as_bytes());
    });
    let (mut so, mut se) = (
        child.stdout.take().expect("piped"),
        child.stderr.take().expect("piped"),
    );
    let out = std::thread::spawn(move || {
        let mut s = String::new();
        let _ = so.read_to_string(&mut s);
        s
    });
    let err = std::thread::spawn(move || {
        let mut s = String::new();
        let _ = se.read_to_string(&mut s);
        s
    });
    let status = child.wait();
    let _ = feeder.join();
    let (out, err) = (
        out.join().unwrap_or_default(),
        err.join().unwrap_or_default(),
    );
    let st = status.map_err(|e| format!("the reviewer session could not be waited for: {e}"))?;
    if st.code() == Some(EXIT_DEADLINE) {
        return Err(format!("the reviewer missed its {secs}s deadline"));
    }
    if !st.success() {
        return Err(format!(
            "the reviewer session failed ({st}): {}",
            err.trim()
        ));
    }
    let text = crate::judge::result_text(&out)
        .ok_or_else(|| "the reviewer's output has no result".to_string())?;
    parse_answer(&text)
}

#[cfg(test)]
mod tests {
    use super::*;

    const STEP: &str = "        PASS [   0.250s] ( 1/3) spira-config a::t0aaaaa\n        PASS [  10.600s] ( 2/3) spira-sim b::tct5vdc\n        SKIP [   0.000s] ( 3/3) spira-sim b::t0skipp\n     Summary [  10.9s] 3 tests run\ngate-substep unit secs=11\n";
    const UNIT: Targets = Targets {
        lib: true,
        bin: false,
        test: false,
    };

    #[test_id(td67hos)]
    #[test]
    fn the_rows_are_every_test_the_run_executed_and_not_a_skipped_one() {
        let got = rows(&[STEP.to_string()], UNIT);
        let names: Vec<_> = got.iter().map(|r| (r.id.as_str(), r.secs)).collect();
        assert_eq!(names, [("t0aaaaa", 0.25), ("tct5vdc", 10.6)]);
    }

    #[test_id(tblwn84)]
    #[test]
    fn the_input_sets_each_tests_time_beside_its_landing_time_and_marks_an_absent_one_new() {
        let landing = Ok(BTreeMap::from([("tct5vdc".to_string(), 2000u64)]));
        let text = input("sp-a", "abc", &rows(&[STEP.to_string()], UNIT), &landing);
        assert!(
            text.contains(
                "tct5vdc\tspira-sim b::tct5vdc\t10.600s in this run\t2.000s on the landing ref"
            ),
            "{text}"
        );
        assert!(
            text.contains("t0aaaaa\tspira-config a::t0aaaaa\t0.250s in this run\tnew"),
            "{text}"
        );
    }

    #[test_id(tn4k94g)]
    #[test]
    fn an_unreadable_landing_source_is_said_with_its_cause_and_shows_no_time() {
        let landing = Err("the log store refused: 503".to_string());
        let text = input("sp-a", "abc", &rows(&[STEP.to_string()], UNIT), &landing);
        assert!(
            text.contains("UNREADABLE: the log store refused: 503"),
            "{text}"
        );
        assert!(text.contains("landing ref unreadable"), "{text}");
        assert!(
            !text.contains("on the landing ref\n") && !text.contains(" 0.000s"),
            "{text}"
        );
    }

    #[test_id(tr4d7ue)]
    #[test]
    fn an_unreadable_landing_source_tells_the_reviewer_what_it_may_and_may_not_conclude() {
        let rs = rows(&[STEP.to_string()], UNIT);
        let bad = input("sp-a", "abc", &rs, &Err("down".to_string()));
        assert!(
            bad.contains("no finding may rest on a comparison with the landing ref or with other tests in this run"),
            "{bad}"
        );
        assert!(
            bad.contains("A finding that stands on the test's code alone may still be raised"),
            "{bad}"
        );
        assert!(bad.contains("s here, landing ref unreadable:"), "{bad}");
        let p = prompt(&["STATUTE-ONE".to_string()]);
        assert!(
            p.contains("unless the input says the landing-ref times are unreadable"),
            "{p}"
        );
        assert!(
            p.contains("s here, <seconds on the landing ref>s on the landing ref (or new)"),
            "{p}"
        );
        let good = input("sp-a", "abc", &rs, &Ok(BTreeMap::new()));
        assert!(
            !good.contains("no finding may rest")
                && !good.contains("may still be raised")
                && !good.contains("landing ref unreadable:"),
            "{good}"
        );
    }

    #[test_id(tgfqthq)]
    #[test]
    fn an_answer_is_its_finding_lines_or_no_findings_and_nothing_else() {
        assert_eq!(parse_answer("No findings.\n"), Ok(None));
        let f = parse_answer("- tct5vdc — 10.6s here, 2.0s on the landing ref: spawns git\n");
        assert_eq!(
            f,
            Ok(Some(
                "- tct5vdc — 10.6s here, 2.0s on the landing ref: spawns git".to_string()
            ))
        );
        assert!(parse_answer("it looks fine to me").is_err());
        assert!(parse_answer("").is_err());
    }

    #[test_id(tji9v8w)]
    #[test]
    fn no_findings_with_trailing_prose_is_a_judged_pass() {
        let said = "No findings.\n\nI couldn't read the landing-ref times (the log store didn't respond), so I judged the change on this run's times and the diff alone.";
        assert_eq!(parse_answer(said), Ok(None));
        assert_eq!(
            parse_answer("No findings.\n\n- the log store didn't respond"),
            Ok(None)
        );
    }

    #[test_id(t60m78p)]
    #[test]
    fn the_prompt_carries_the_craft_and_the_statutes_given_and_no_placeholder() {
        let p = prompt(&["STATUTE-ONE".to_string(), "STATUTE-TWO".to_string()]);
        assert!(
            p.contains(TEST_SPEED.trim_end())
                && p.contains("STATUTE-ONE")
                && p.contains("STATUTE-TWO")
        );
        assert!(!p.contains("{{"), "{p}");
    }

    #[test_id(tolku39)]
    #[test]
    fn the_builders_rune_takes_the_craft_from_the_file_the_reviewer_reads() {
        let builder = include_str!("../../spira/runes/builder.md");
        assert!(builder.contains("{{TEST_SPEED}}"));
    }

    fn stub(dir: &testkit::TempDir, body: &str) -> std::path::PathBuf {
        let agent = dir.path().join("agent");
        testkit::write_exe(&agent, &format!("#!/bin/sh\ncat >/dev/null\n{body}\n"));
        agent
    }

    fn session(agent: &Path, deadline: Duration) -> Result<Option<String>, String> {
        ask(
            agent.to_str().unwrap(),
            "m",
            "P",
            Path::new("."),
            "in",
            deadline,
        )
    }

    #[test_id(t1bsn9t)]
    #[test]
    fn a_session_answers_findings_or_none_and_each_way_it_cannot_names_its_cause() {
        let dir = testkit::TempDir::new("gate-test-times-session");
        let said = |text: &str| format!("printf '{{\"result\":\"{text}\"}}'");
        let finding = stub(
            &dir,
            &said("- tct5vdc — 10.6s here, 2.0s on the landing ref"),
        );
        assert_eq!(
            session(&finding, Duration::from_secs(30)),
            Ok(Some(
                "- tct5vdc — 10.6s here, 2.0s on the landing ref".to_string()
            ))
        );
        stub(&dir, &said("No findings."));
        assert_eq!(
            session(&dir.path().join("agent"), Duration::from_secs(30)),
            Ok(None)
        );
        stub(&dir, "echo boom >&2; exit 1");
        let failed = session(&dir.path().join("agent"), Duration::from_secs(30)).unwrap_err();
        assert!(
            failed.contains("failed") && failed.contains("boom"),
            "{failed}"
        );
        stub(&dir, "echo garbage");
        let garbled = session(&dir.path().join("agent"), Duration::from_secs(30)).unwrap_err();
        assert!(garbled.contains("no result"), "{garbled}");
        stub(&dir, "exec tail -f /dev/null");
        let late = session(&dir.path().join("agent"), Duration::from_millis(300)).unwrap_err();
        assert!(late.contains("missed its"), "{late}");
        let absent = session(&dir.path().join("none"), Duration::from_secs(30)).unwrap_err();
        assert!(absent.contains("cannot launch"), "{absent}");
    }

    fn fake_round(window: u64, body: &str) -> spira_otel::vlogs::fake::FakeLogs {
        use spira_otel::vlogs::fake::Script;
        let fake = spira_otel::vlogs::fake::FakeLogs::start();
        let script = |body: &str| Script {
            status: 200,
            body: body.into(),
            hang: false,
        };
        fake.answer(
            &spira_otel::testresult::newest_round_query(window),
            script(r#"{"round":"b3","_time":"2026-12-10T06:05:34Z"}"#),
        );
        fake.answer("round:=\"b3\"", script(body));
        fake
    }

    #[test_id(tj3m6ze)]
    #[test]
    fn the_landing_read_sends_the_same_queries_for_14_days_of_retention_and_for_365() {
        let sent = |days: &str| {
            let fake = fake_round(
                3600,
                r#"{"test_id":"tct5vdc","crate":"c","name":"n","newest":"{\"duration_ms\":\"2000\"}"}"#,
            );
            read_landing(&fake.url(), days).unwrap();
            fake.queries()
        };
        assert_eq!(sent("14"), sent("365"));
    }

    #[test_id(tv8d1ka)]
    #[test]
    fn a_round_three_days_old_gives_its_times_and_a_test_it_did_not_pass_is_new() {
        let fake = fake_round(
            921_600,
            r#"{"test_id":"tct5vdc","crate":"c","name":"n","newest":"{\"duration_ms\":\"2000\"}"}"#,
        );
        let landing = read_landing(&fake.url(), "14");
        let rows = rows(&[STEP.to_string()], UNIT);
        let text = input("sp-a", "abc", &rows, &landing);
        assert!(text.contains("2.000s on the landing ref"), "{text}");
        assert!(text.contains("0.250s in this run\tnew"), "{text}");
    }

    #[test_id(tz4k8vc)]
    #[test]
    fn a_log_store_that_refuses_the_newest_round_read_is_the_reads_error() {
        let fake = spira_otel::vlogs::fake::FakeLogs::start();
        fake.answer(
            "limit 1",
            spira_otel::vlogs::fake::Script {
                status: 503,
                body: "busy".into(),
                hang: false,
            },
        );
        let err = read_landing(&fake.url(), "14").unwrap_err();
        assert!(
            err.contains("the log store at") && err.contains("503"),
            "{err}"
        );
    }

    #[test_id(tr2h7pw)]
    #[test]
    fn a_newest_round_that_cannot_be_found_is_the_reads_error_naming_that() {
        let fake = spira_otel::vlogs::fake::FakeLogs::start();
        let err = read_landing(&fake.url(), "14").unwrap_err();
        assert!(err.contains("no round shipped"), "{err}");
    }
}
