//! `work review`: one read-only reviewer session over the bound work item and the branch diff.

use saga::{Body, Entry};
use std::io::{Read, Write};
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

pub const REVIEWER_PROMPT: &str = include_str!("../../spira/runes/reviewer.md");
// batch-job: a reviewer session reads a whole diff and codebase; the caller may lower it with --timeout
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(600);
pub const TIMED_OUT: i32 = 124;

pub struct Args {
    pub timeout: Duration,
    pub base: String,
}

pub fn parse_args(args: &[String]) -> Result<Args, String> {
    let mut out = Args {
        timeout: DEFAULT_TIMEOUT,
        base: "local/main".to_string(),
    };
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--timeout" => {
                let v = it.next().ok_or("--timeout wants a number of seconds")?;
                let n: u64 = v
                    .parse()
                    .map_err(|_| format!("--timeout {v:?} is not a number of seconds"))?;
                if n == 0 {
                    return Err("--timeout must be at least 1 second".to_string());
                }
                out.timeout = Duration::from_secs(n);
            }
            "--base" => out.base = it.next().ok_or("--base wants a ref")?.clone(),
            other => return Err(format!("unknown argument {other:?}")),
        }
    }
    Ok(out)
}

/// `plan` is the service's `show --plan` answer: empty for an item that is part of nothing larger.
pub fn input(item: &str, plan: &str, diff: &str) -> String {
    let plan = match plan.trim() {
        "" => String::new(),
        plan => format!("{plan}\n\n"),
    };
    format!(
        "## Work item\n\n{}\n\n{plan}## Diff\n\n{}\n",
        item.trim(),
        if diff.trim().is_empty() {
            "(the branch has no diff against the base)"
        } else {
            diff.trim_end()
        }
    )
}

pub fn agent_argv(model: &str) -> Vec<String> {
    let s = |v: &[&str]| v.iter().map(|x| x.to_string()).collect::<Vec<_>>();
    let mut a = s(&["-p"]);
    a.extend(saga_claude::launch_flags(false));
    a.extend(s(&["--model", model, "--system-prompt", REVIEWER_PROMPT]));
    a.extend(s(&[
        "--tools",
        "Read,Grep,Glob,Bash",
        "--allowedTools",
        "Read,Grep,Glob,Bash(work law:*)",
    ]));
    a
}

pub fn persona_model(persona: &str, spec: &str) -> Result<String, String> {
    if spec.is_empty() {
        return Err("SPIRA_TOML is not set — it names the one source of config".into());
    }
    spira_config::load(Path::new(spec))?
        .persona
        .get(persona)
        .map(|p| p.model.clone())
        .filter(|m| !m.is_empty())
        .ok_or_else(|| format!("persona.{persona}.model is not declared in {spec}"))
}

#[derive(Debug)]
pub enum AgentErr {
    Unset,
    Config(String),
}

/// The program `work review` runs for `persona`: the persona's own `agent`, which must resolve in
/// `dirs` and is never replaced by the installation's; else the installation's `SPIRA_AGENT`.
pub fn reviewer_agent(
    persona: &str,
    spec: &str,
    installation: Result<String, String>,
    dirs: &[std::path::PathBuf],
) -> Result<String, AgentErr> {
    use crate::trusted::resolve;
    match spira_config::persona_agent(spec, persona).map_err(AgentErr::Config)? {
        Some(own) => resolve(&own, dirs)
            .map(|p| p.display().to_string())
            .ok_or_else(|| {
                AgentErr::Config(format!(
                    "persona.{persona}.agent {own:?} does not resolve to a program"
                ))
            }),
        None => match installation.map_err(AgentErr::Config)? {
            a if a.is_empty() => Err(AgentErr::Unset),
            a => Ok(resolve(&a, dirs)
                .map(|p| p.display().to_string())
                .unwrap_or(a)),
        },
    }
}

pub enum Outcome {
    Findings(String),
    TimedOut,
    Failed(String),
}

/// What the reviewer did, read from its saga.
#[derive(Debug, Default, PartialEq)]
pub struct Summary {
    pub tool_calls: std::collections::BTreeMap<String, u64>,
    pub law_calls: Vec<String>,
    pub findings: usize,
}

/// The reviewer's final text: what its last ended turn said.
pub fn verdict_text(saga: &[Entry]) -> Option<String> {
    saga.iter().rev().find_map(|e| match &e.body {
        Body::TurnEnded { detail, .. } => detail.value().cloned(),
        _ => None,
    })
}

/// `work law <arg>` when a Bash command is a `work law` call; the arg is empty for the table of contents.
fn law_arg(command: &str) -> Option<String> {
    let rest = command.trim().strip_prefix("work law")?;
    (rest.is_empty() || rest.starts_with(char::is_whitespace)).then(|| rest.trim().to_string())
}

pub fn summarize(saga: &[Entry], verdict: &str) -> Summary {
    let mut out = Summary {
        findings: verdict.lines().filter(|l| l.starts_with("- ")).count(),
        ..Summary::default()
    };
    for e in saga {
        let Body::CallStarted { name, input, .. } = &e.body else {
            continue;
        };
        *out.tool_calls.entry(name.clone()).or_default() += 1;
        if name == "Bash" {
            out.law_calls
                .extend(input["command"].as_str().and_then(law_arg));
        }
    }
    out
}

/// Keeps the transcript at `<run>/<work-id>.review-<n>.jsonl` (n counts this session's reviews),
/// its saga beside it, and appends one summary line to `<run>/review-summary.jsonl`.
pub fn keep(
    run_dir: &Path,
    work_id: &str,
    transcript: &str,
    verdict: &str,
) -> Result<std::path::PathBuf, String> {
    let io = |e: std::io::Error| {
        format!(
            "cannot keep the review transcript under {}: {e}",
            run_dir.display()
        )
    };
    std::fs::create_dir_all(run_dir).map_err(io)?;
    let prefix = format!("{work_id}.review-");
    let taken = std::fs::read_dir(run_dir)
        .map_err(io)?
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.starts_with(&prefix) && n.ends_with(".jsonl"))
        .count();
    let path = run_dir.join(format!("{prefix}{}.jsonl", taken + 1));
    std::fs::write(&path, transcript).map_err(io)?;
    let saga = saga_claude::translate(transcript);
    let text: String = saga.iter().map(Entry::line).collect();
    std::fs::write(path.with_extension("saga"), text).map_err(io)?;
    let s = summarize(&saga, verdict);
    let line = serde_json::json!({"work": work_id, "review": taken + 1, "transcript": path, "tool_calls": s.tool_calls, "law_calls": s.law_calls.len(), "law_args": s.law_calls, "findings": s.findings});
    let mut f = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(run_dir.join("review-summary.jsonl"))
        .map_err(io)?;
    writeln!(f, "{line}").map_err(io)?;
    Ok(path)
}

pub fn run(
    agent: &str,
    argv: &[String],
    stdin: &str,
    cwd: &Path,
    timeout: Duration,
) -> Result<(Outcome, String), String> {
    let mut child = Command::new(agent)
        .args(argv)
        .current_dir(cwd)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("cannot launch {agent}: {e}"))?;
    let mut sin = child.stdin.take().expect("piped");
    let body = stdin.to_string();
    let feeder = std::thread::spawn(move || {
        let _ = sin.write_all(body.as_bytes());
    });
    let mut so = child.stdout.take().expect("piped");
    let mut se = child.stderr.take().expect("piped");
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
    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait().map_err(|e| e.to_string())? {
            Some(st) => break Some(st),
            None if Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
            None => std::thread::sleep(Duration::from_millis(20)),
        }
    };
    let _ = feeder.join();
    let (out, err) = (
        out.join().unwrap_or_default(),
        err.join().unwrap_or_default(),
    );
    match status {
        None => Ok((Outcome::TimedOut, out)),
        Some(st) => {
            match verdict_text(&saga_claude::translate(&out)).filter(|v| !v.trim().is_empty()) {
                Some(v) if st.success() => Ok((Outcome::Findings(v), out)),
                _ => Ok((
                    Outcome::Failed(format!(
                        "the reviewer session failed ({st}): {}",
                        err.trim()
                    )),
                    out,
                )),
            }
        }
    }
}

#[cfg(test)]
mod rune_tests {
    use super::*;

    fn says(rune: &str, passages: &[&str]) {
        let rune = rune.split_whitespace().collect::<Vec<_>>().join(" ");
        for passage in passages {
            assert!(rune.contains(passage), "{passage:?} is not said");
        }
    }

    const BOTH_DIRECTIONS: &str =
        "What the plan specifies is there, and what nothing asked for is not.";

    #[test_id(ta10ybz)]
    #[test]
    fn the_reviewer_is_told_to_report_what_nothing_asked_for_and_what_the_plan_wants_unbuilt() {
        says(
            REVIEWER_PROMPT,
            &[
                BOTH_DIRECTIONS,
                "each thing the diff builds that neither the plan, the item nor the operator's issue asks for",
                "whether the item's notes name it with a reason",
                "each thing the plan specifies for this item that the diff does not build",
                "that no item of the plan carries",
            ],
        );
    }

    #[test_id(tgzn1ft)]
    #[test]
    fn the_builder_is_told_to_name_its_additions_and_to_raise_a_conflict_or_an_uncarried_thing() {
        says(
            include_str!("../../spira/runes/builder.md"),
            &[
                BOTH_DIRECTIONS,
                "Before you submit, leave one note on your item that names each thing your change adds that neither the plan, the item nor the operator's issue asks for, each with its reason, or says there is none.",
                "the plan and your item in conflict, or something the plan specifies that no sibling item carries, say it at once",
                "`work ask`",
                "naming the plan's line and the item's",
            ],
        );
    }
}

#[cfg(test)]
mod agent_tests {
    use super::*;

    fn spec_with(dir: &testkit::TempDir, body: &str) -> String {
        let f = dir.join("conf.toml");
        std::fs::write(&f, format!("[spira]\nid_prefix = \"sp\"\n{body}")).unwrap();
        f.display().to_string()
    }

    fn program(dir: &testkit::TempDir, name: &str) {
        testkit::write_exe(dir.join(name), "#!/bin/sh\n");
    }

    #[test_id(tm34oey)]
    #[test]
    fn a_persona_that_names_an_agent_reviews_with_it_and_one_that_does_not_uses_the_installations()
    {
        let t = testkit::TempDir::new("review-agent");
        program(&t, "own-agent");
        program(&t, "installed-agent");
        let spec = spec_with(
            &t,
            "[persona.builder]\nmodel = \"m\"\nagent = \"own-agent\"\n[persona.ops]\nmodel = \"m\"\n",
        );
        let dirs = [t.path().to_path_buf()];
        let own = reviewer_agent("builder", &spec, Ok("installed-agent".into()), &dirs).unwrap();
        assert_eq!(own, t.join("own-agent").display().to_string());
        let other = reviewer_agent("ops", &spec, Ok("installed-agent".into()), &dirs).unwrap();
        assert_eq!(other, t.join("installed-agent").display().to_string());
    }

    #[test_id(tdg249a)]
    #[test]
    fn a_persona_agent_that_does_not_resolve_is_refused_by_name_and_never_replaced() {
        let t = testkit::TempDir::new("review-agent-missing");
        program(&t, "installed-agent");
        let spec = spec_with(
            &t,
            "[persona.builder]\nmodel = \"m\"\nagent = \"absent-agent\"\n",
        );
        let dirs = [t.path().to_path_buf()];
        match reviewer_agent("builder", &spec, Ok("installed-agent".into()), &dirs) {
            Err(AgentErr::Config(e)) => assert!(e.contains("absent-agent"), "{e}"),
            _ => panic!("a missing persona agent must be refused"),
        }
    }
}

#[cfg(test)]
mod saga_tests {
    use super::*;

    #[test_id(t665hli)]
    #[test]
    fn another_tools_saga_is_summarized_and_its_untold_verdict_is_none() {
        macro_rules! acp {
            ($($name:literal),*) => {[$((
                $name,
                include_str!(concat!("../../saga/tests/fixtures/acp/", $name, ".saga")),
            )),*]};
        }
        for (name, text) in acp!(
            "agy-never-answered",
            "agy-refused-then-told-why",
            "codex-refused-then-told-why"
        ) {
            let saga = saga::entries(text.as_bytes(), "").unwrap();
            assert_eq!(verdict_text(&saga), None, "{name}");
            let calls: u64 = summarize(&saga, "").tool_calls.values().sum();
            let started = saga
                .iter()
                .filter(|e| matches!(e.body, Body::CallStarted { .. }))
                .count();
            assert_eq!(calls, started as u64, "{name}");
            assert!(calls > 0, "{name}");
        }
    }

    #[test_id(t5knz0x)]
    #[test]
    fn a_recorded_sessions_saga_gives_the_verdict_and_calls_its_stream_gave() {
        macro_rules! recorded {
            ($($name:literal),*) => {[$((
                $name,
                include_str!(concat!("../../saga-claude/tests/fixtures/claude/", $name, ".stream")),
                include_str!(concat!("../../saga-claude/tests/fixtures/claude/", $name, ".review.json")),
            )),*]};
        }
        for (name, stream, want) in recorded!(
            "done",
            "fence-refused",
            "stopped",
            "silent",
            "unfinished",
            "account-refused"
        ) {
            let saga = saga_claude::translate(stream);
            let verdict = verdict_text(&saga);
            let got = summarize(&saga, verdict.as_deref().unwrap_or(""));
            assert_eq!(
                serde_json::json!({
                    "verdict": verdict,
                    "tool_calls": got.tool_calls,
                    "law_calls": got.law_calls,
                    "findings": got.findings,
                }),
                serde_json::from_str::<serde_json::Value>(want).unwrap(),
                "{name}"
            );
        }
    }
}
