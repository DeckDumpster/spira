//! The gate judge: one headless agent session composed from `spira/runes/gate-judge.md`, asked to
//! rule on a unit red other items showed on disjoint diffs. It reruns the failing tests through
//! request files the gate serves while the session runs, and the whole wait is bounded.

use crate::ports::{Call, JudgeAsk, Judged, Side};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use spira_config::bounded::bounded_for;
use std::process::Stdio;
use std::time::{Duration, Instant};

pub const PROMPT: &str = include_str!("../../spira/runes/gate-judge.md");
const EVIDENCE_MAX: usize = 6000;
/// Past the judge's deadline the bounded child is killed regardless; the loop kills it first.
const KILL_GRACE_SECS: u64 = 30;

/// The tools the judge may run: reads, and the touch and cat of its own rerun request files.
pub fn allowed_tools(dir: &Path) -> String {
    let d = dir.display();
    format!("Read,Grep,Glob,Bash(touch {d}/rerun-base),Bash(touch {d}/rerun-branch),Bash(cat {d}/rerun-base.out),Bash(cat {d}/rerun-branch.out),Bash(sleep *),Bash(git -C * show *),Bash(git -C * log *),Bash(git -C * diff *)")
}

pub fn argv(model: &str, dir: &Path) -> Vec<String> {
    let s = |v: &[&str]| v.iter().map(|x| x.to_string()).collect::<Vec<_>>();
    let mut a = s(&["-p", "--output-format", "json", "--model", model, "--system-prompt", PROMPT]);
    a.extend(s(&["--tools", "Read,Grep,Glob,Bash", "--allowedTools", &allowed_tools(dir)]));
    a
}

pub fn input(ask: &JudgeAsk, dir: &Path) -> String {
    let mut s = format!(
        "## The red\n\nbead {} at tip {}\n\n{}\n\n## Other items that showed it\n\n",
        ask.bead, ask.tip, ask.output
    );
    for o in ask.others {
        s.push_str(&format!("### {} — failed {}\nchanged paths: {}\n{}\n\n", o.bead, o.tests.join(", "), o.paths.join(" "), o.digest));
    }
    s.push_str(&format!(
        "## The base's result as the gate has it\n\n{}\n\n## Your tools\n\nDIR = {}\nrepo = {}\n",
        ask.base_result,
        dir.display(),
        ask.repo.display()
    ));
    s
}

/// The ruling in the agent's final text: the last `VERDICT:` line, and the evidence above it.
/// A word outside `branch`, `base`, `flaky`, or no evidence, is no ruling.
pub fn parse_answer(text: &str) -> Result<Judged, String> {
    let lines: Vec<&str> = text.lines().collect();
    let at = lines.iter().rposition(|l| l.trim().starts_with("VERDICT:")).ok_or("the judge's answer has no VERDICT line")?;
    let word = lines[at].trim().trim_start_matches("VERDICT:").trim().trim_matches('`');
    let call = Call::parse(word).ok_or_else(|| format!("the judge answered {word:?}, not branch, base or flaky"))?;
    let evidence = lines[..at].join("\n").trim().to_string();
    if evidence.is_empty() {
        return Err("the judge ruled without naming its evidence".into());
    }
    let evidence = if evidence.len() > EVIDENCE_MAX { format!("{}…", &evidence[..evidence.floor_char_boundary(EVIDENCE_MAX)]) } else { evidence };
    Ok(Judged { call, evidence })
}

/// The `result` of the agent's `--output-format json` output.
pub fn result_text(stdout: &str) -> Option<String> {
    let v: serde_json::Value = serde_json::from_str(stdout.trim()).ok()?;
    v["result"].as_str().map(str::to_string)
}

fn side_name(side: Side) -> &'static str {
    match side {
        Side::Branch => "branch",
        Side::Base => "base",
    }
}

/// Answers the rerun requests in `dir` until `done` says the session is over.
fn serve(dir: &Path, ask: &JudgeAsk, done: &mut dyn FnMut() -> bool) {
    while !done() {
        for side in [Side::Base, Side::Branch] {
            let req = dir.join(format!("rerun-{}", side_name(side)));
            if req.exists() {
                let _ = std::fs::remove_file(&req);
                let out = (ask.rerun)(side);
                let (tmp, to) = (dir.join(format!(".rerun-{}.tmp", side_name(side))), dir.join(format!("rerun-{}.out", side_name(side))));
                let _ = std::fs::write(&tmp, out).and_then(|()| std::fs::rename(&tmp, &to));
            }
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}

/// Runs the session in `agent` and answers its ruling. Err is no verdict.
pub fn ask(agent: &str, model: &str, scratch: &Path, ask: &JudgeAsk) -> Result<Judged, String> {
    let dir: PathBuf = scratch.join(format!("{}-{}", ask.bead, ask.tip.chars().take(12).collect::<String>()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let mut child = bounded_for(agent, &(ask.deadline_secs + KILL_GRACE_SECS).to_string())
        .args(argv(model, &dir))
        .current_dir(&dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("cannot launch {agent}: {e}"))?;
    let mut sin = child.stdin.take().expect("piped");
    let body = input(ask, &dir);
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
    let deadline = Instant::now() + Duration::from_secs(ask.deadline_secs);
    let mut status = None;
    serve(&dir, ask, &mut || match child.try_wait() {
        Ok(Some(st)) => {
            status = Some(st);
            true
        }
        _ if Instant::now() >= deadline => {
            let _ = child.kill();
            let _ = child.wait();
            true
        }
        _ => false,
    });
    let _ = feeder.join();
    let (out, err) = (out.join().unwrap_or_default(), err.join().unwrap_or_default());
    let _ = std::fs::remove_dir_all(&dir);
    let st = status.ok_or_else(|| format!("the judge missed its {}s deadline", ask.deadline_secs))?;
    if !st.success() {
        return Err(format!("the judge session failed ({st}): {}", err.trim()));
    }
    parse_answer(&result_text(&out).ok_or("the judge's output has no result")?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(tg5uf4d)]
    #[test]
    fn a_ruling_is_the_last_verdict_line_and_the_evidence_above_it() {
        let j = parse_answer("ran `touch DIR/rerun-base`: exit 0\nthe base is green\nVERDICT: branch").unwrap();
        assert_eq!(j.call, Call::Branch);
        assert!(j.evidence.contains("exit 0"), "{}", j.evidence);
    }

    #[test_id(txp55ko)]
    #[test]
    fn an_answer_outside_the_three_rulings_or_without_evidence_is_no_ruling() {
        assert!(parse_answer("evidence\nVERDICT: maybe").is_err());
        assert!(parse_answer("no verdict line at all").is_err());
        assert!(parse_answer("VERDICT: flaky").is_err());
    }

    #[test_id(tnawepq)]
    #[test]
    fn the_judge_may_write_only_its_own_two_request_files() {
        let a = argv("m", Path::new("/scratch/d"));
        let at = |f: &str| a.iter().position(|x| x == f).map(|i| a[i + 1].clone());
        assert_eq!(at("--system-prompt").as_deref(), Some(PROMPT));
        assert_eq!(
            at("--allowedTools").as_deref(),
            Some("Read,Grep,Glob,Bash(touch /scratch/d/rerun-base),Bash(touch /scratch/d/rerun-branch),Bash(cat /scratch/d/rerun-base.out),Bash(cat /scratch/d/rerun-branch.out),Bash(sleep *),Bash(git -C * show *),Bash(git -C * log *),Bash(git -C * diff *)")
        );
        assert!(!a.iter().any(|x| x.contains("Edit") || x.contains("Write") || x == "--dangerously-skip-permissions"));
    }

    fn ask_with<'a>(rerun: &'a dyn Fn(Side) -> String, deadline_secs: u64) -> JudgeAsk<'a> {
        JudgeAsk { bead: "sp-a", tip: "abcdef0123456789", repo: Path::new("r"), output: "FAIL t::x", others: &[], base_result: "fences pass", deadline_secs, rerun }
    }

    #[test_id(tmysj2t)]
    #[test]
    fn a_session_that_asks_for_a_rerun_gets_the_answer_and_its_ruling_is_read() {
        let dir = testkit::TempDir::new("gate-judge-roundtrip");
        let agent = dir.path().join("agent");
        testkit::write_exe(
            &agent,
            "#!/bin/sh\nd=$(sed -n 's/^DIR = //p')\ntouch \"$d/rerun-base\"\nuntil [ -f \"$d/rerun-base.out\" ]; do sleep 0.05; done\nprintf '{\"result\":\"ran the base: %s\\\\nVERDICT: base\"}' \"$(cat \"$d/rerun-base.out\")\"\n",
        );
        let reran = std::cell::RefCell::new(Vec::new());
        let rerun = |side: Side| {
            reran.borrow_mut().push(side);
            "exit-7".to_string()
        };
        let got = ask(agent.to_str().unwrap(), "m", &dir.path().join("scratch"), &ask_with(&rerun, 60)).unwrap();
        assert_eq!(got.call, Call::Base);
        assert!(got.evidence.contains("ran the base: exit-7"), "{}", got.evidence);
        assert_eq!(*reran.borrow(), [Side::Base]);
    }

    #[test_id(tlndj2q)]
    #[test]
    fn a_session_still_running_at_its_deadline_is_killed_and_gives_no_verdict() {
        let dir = testkit::TempDir::new("gate-judge-hang");
        let agent = dir.path().join("agent");
        let marker = dir.path().join("finished");
        testkit::write_exe(&agent, &format!("#!/bin/sh\nsleep 120\ntouch {}\n", marker.display()));
        let rerun = |_: Side| String::new();
        let e = ask(agent.to_str().unwrap(), "m", &dir.path().join("scratch"), &ask_with(&rerun, 1)).unwrap_err();
        assert!(e.contains("missed its 1s deadline"), "{e}");
        assert!(!marker.exists());
    }

    #[test_id(tunsakn)]
    #[test]
    fn a_session_that_exits_non_zero_gives_no_verdict() {
        let dir = testkit::TempDir::new("gate-judge-fail");
        let agent = dir.path().join("agent");
        testkit::write_exe(&agent, "#!/bin/sh\ncat >/dev/null\necho boom >&2\nexit 3\n");
        let rerun = |_: Side| String::new();
        let e = ask(agent.to_str().unwrap(), "m", &dir.path().join("scratch"), &ask_with(&rerun, 60)).unwrap_err();
        assert!(e.contains("failed") && e.contains("boom"), "{e}");
    }
}
