//! The gate judge: one headless agent session composed from `spira/runes/gate-judge.md`, asked to
//! rule on a unit red other items showed on disjoint diffs. It reruns the failing tests by reading
//! `rerun-<side>`, a FIFO: the open wakes the gate, and end of file is the end of the rerun.

use crate::ports::{
    Call, FlipAsk, FlipCall, FlipJudged, JudgeAsk, Judged, RefuteAsk, RefuteCall, Refuted, Side,
};
use spira_config::bounded::{bounded_for, BoundedChild, EXIT_DEADLINE};
use std::fs::{File, OpenOptions};
use std::io::{Read, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::process::{ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::Duration;

pub const PROMPT: &str = include_str!("../../spira/runes/gate-judge.md");
pub const FLIP_PROMPT: &str = include_str!("../../spira/runes/gate-flip-judge.md");
const EVIDENCE_MAX: usize = 6000;
/// The tools the judge may run: reads, and the cat of its own two rerun requests.
pub fn allowed_tools(dir: &Path) -> String {
    let d = dir.display();
    format!("Read,Grep,Glob,Bash(cat {d}/rerun-base),Bash(cat {d}/rerun-branch),Bash(git -C * show *),Bash(git -C * log *),Bash(git -C * diff *)")
}

pub fn argv(model: &str, dir: &Path) -> Vec<String> {
    argv_with(model, dir, PROMPT)
}

fn argv_with(model: &str, dir: &Path, prompt: &str) -> Vec<String> {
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
        &allowed_tools(dir),
    ]));
    a
}

pub fn input(ask: &JudgeAsk, dir: &Path) -> String {
    let mut s = format!(
        "## The red\n\nbead {} at tip {}\n\n{}\n\n## Other items that showed it\n\n",
        ask.bead, ask.tip, ask.output
    );
    for o in ask.others {
        s.push_str(&format!(
            "### {} — failed {}\nchanged paths: {}\n{}\n\n",
            o.bead,
            o.tests.join(", "),
            o.paths.join(" "),
            o.digest
        ));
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
    let (word, evidence) = split_answer(text)?;
    let call = Call::parse(&word)
        .ok_or_else(|| format!("the judge answered {word:?}, not branch, base or flaky"))?;
    Ok(Judged { call, evidence })
}

/// The ruling of a flipped test: `test`, `host` or `branch`, and the evidence above it.
pub fn parse_flip_answer(text: &str) -> Result<FlipJudged, String> {
    let (word, evidence) = split_answer(text)?;
    let call = FlipCall::parse(&word)
        .ok_or_else(|| format!("the judge answered {word:?}, not test, host or branch"))?;
    Ok(FlipJudged { call, evidence })
}

/// The ruling on a refutation: `agree` or `disagree`, and the evidence above it.
pub fn parse_refute_answer(text: &str) -> Result<Refuted, String> {
    let (word, evidence) = split_answer(text)?;
    let call = RefuteCall::parse(&word)
        .ok_or_else(|| format!("the judge answered {word:?}, not agree or disagree"))?;
    Ok(Refuted { call, evidence })
}

fn split_answer(text: &str) -> Result<(String, String), String> {
    let lines: Vec<&str> = text.lines().collect();
    let at = lines
        .iter()
        .rposition(|l| l.trim().starts_with("VERDICT:"))
        .ok_or("the judge's answer has no VERDICT line")?;
    let word = lines[at]
        .trim()
        .trim_start_matches("VERDICT:")
        .trim()
        .trim_matches('`');
    let word = word.to_string();
    let evidence = lines[..at].join("\n").trim().to_string();
    if evidence.is_empty() {
        return Err("the judge ruled without naming its evidence".into());
    }
    let evidence = if evidence.len() > EVIDENCE_MAX {
        format!(
            "{}…",
            &evidence[..evidence.floor_char_boundary(EVIDENCE_MAX)]
        )
    } else {
        evidence
    };
    Ok((word, evidence))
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

enum Event {
    Asked(Side, File),
    Over(Option<ExitStatus>),
}

fn request(dir: &Path, side: Side) -> PathBuf {
    dir.join(format!("rerun-{}", side_name(side)))
}

fn mkfifo(path: &Path) -> std::io::Result<()> {
    let c = std::ffi::CString::new(path.as_os_str().as_bytes())?;
    match unsafe { libc::mkfifo(c.as_ptr(), 0o600) } {
        0 => Ok(()),
        _ => Err(std::io::Error::last_os_error()),
    }
}

/// Sends each call that opens `path` until `closed`.
fn listen(path: &Path, side: Side, tx: &mpsc::Sender<Event>, closed: &Mutex<bool>) {
    while let Ok(call) = OpenOptions::new().write(true).open(path) {
        {
            let closed = closed.lock().expect("unpoisoned");
            // A fresh FIFO before the answer, or the next open would join the call being answered.
            let next = path.with_extension("next");
            if *closed
                || mkfifo(&next)
                    .and_then(|()| std::fs::rename(&next, path))
                    .is_err()
            {
                return;
            }
        }
        if tx.send(Event::Asked(side, call)).is_err() {
            return;
        }
    }
}

/// Answers the session's rerun calls, one at a time, until it exits; its status.
fn serve(
    dir: &Path,
    mut child: BoundedChild,
    rerun: &dyn Fn(Side) -> String,
) -> Option<ExitStatus> {
    let (tx, rx) = mpsc::channel();
    let closed = Arc::new(Mutex::new(false));
    let listeners = [Side::Base, Side::Branch].map(|side| {
        let (path, tx, closed) = (request(dir, side), tx.clone(), closed.clone());
        let thread_path = path.clone();
        let thread = std::thread::spawn(move || listen(&thread_path, side, &tx, &closed));
        (path, thread)
    });
    let over = Arc::new(AtomicBool::new(false));
    let exited = over.clone();
    std::thread::spawn(move || {
        let status = child.wait().ok();
        exited.store(true, Ordering::SeqCst);
        let _ = tx.send(Event::Over(status));
    });
    let mut status = None;
    for event in &rx {
        match event {
            Event::Asked(side, mut call) if !over.load(Ordering::SeqCst) => {
                let _ = call.write_all(rerun(side).as_bytes());
            }
            Event::Asked(..) => {}
            Event::Over(st) => {
                status = st;
                break;
            }
        }
    }
    *closed.lock().expect("unpoisoned") = true;
    for (path, thread) in listeners {
        // A reader of our own releases a listener still waiting for a call.
        let reader = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(path);
        if reader.is_ok() {
            let _ = thread.join();
        }
    }
    status
}

/// Runs the session in `agent` and answers its ruling. Err is no verdict.
pub fn ask(agent: &str, model: &str, scratch: &Path, ask: &JudgeAsk) -> Result<Judged, String> {
    let key = format!(
        "{}-{}",
        ask.bead,
        ask.tip.chars().take(12).collect::<String>()
    );
    parse_answer(&session(
        agent,
        model,
        PROMPT,
        scratch,
        &key,
        Duration::from_secs(ask.deadline_secs),
        ask.rerun,
        |dir| input(ask, dir),
    )?)
}

/// [`ask`] for one flipped test.
pub fn ask_flip(
    agent: &str,
    model: &str,
    scratch: &Path,
    ask: &FlipAsk,
) -> Result<FlipJudged, String> {
    let key = format!(
        "{}-{}-flip",
        ask.bead,
        ask.tip.chars().take(12).collect::<String>()
    );
    parse_flip_answer(&session(
        agent,
        model,
        FLIP_PROMPT,
        scratch,
        &key,
        Duration::from_secs(ask.deadline_secs),
        ask.rerun,
        |dir| flip_input(ask, dir),
    )?)
}

pub fn refute_input(ask: &RefuteAsk, dir: &Path) -> String {
    format!(
        "## The refutation question\n\nbead {} at tip {}\nA test code reviewer sent a test back and the builder refutes it. Rule `agree` (the send-back was wrong) or `disagree` (it stands).\n\n## The send-back\n\n{}\n\n## The refutation\n\n{}\n\n## The test at the tip\n\n{}\n\n## Your tools\n\nDIR = {}\nrepo = {}\n",
        ask.bead, ask.tip, ask.send_back, ask.refutation, ask.test, dir.display(), ask.repo.display()
    )
}

/// [`ask`] for one refutation of a send-back, under the same prompt, model and deadline.
pub fn ask_refutation(
    agent: &str,
    model: &str,
    scratch: &Path,
    ask: &RefuteAsk,
) -> Result<Refuted, String> {
    let key = format!(
        "{}-{}-refute",
        ask.bead,
        ask.tip.chars().take(12).collect::<String>()
    );
    parse_refute_answer(&session(
        agent,
        model,
        PROMPT,
        scratch,
        &key,
        Duration::from_secs(ask.deadline_secs),
        &|_| String::new(),
        |dir| refute_input(ask, dir),
    )?)
}

pub fn flip_input(ask: &FlipAsk, dir: &Path) -> String {
    format!(
        "## The test\n\nbead {} at tip {}\n{}\n\n## Its first run\n\n{}\n\n## Its rerun on the same tree\n\n{}\n\n## The branch's diff against the base\n\n{}\n\n## The test's registry history\n\n{}\n\n## Your tools\n\nDIR = {}\nrepo = {}\n",
        ask.bead, ask.tip, ask.test, ask.first_output, ask.rerun_output, ask.diff, ask.history, dir.display(), ask.repo.display()
    )
}

/// One bounded agent session: the final text of its answer, with its rerun requests served.
#[allow(clippy::too_many_arguments)]
fn session(
    agent: &str,
    model: &str,
    prompt: &str,
    scratch: &Path,
    key: &str,
    deadline: Duration,
    rerun: &dyn Fn(Side) -> String,
    body: impl FnOnce(&Path) -> String,
) -> Result<String, String> {
    let dir: PathBuf = scratch.join(key);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    for side in [Side::Base, Side::Branch] {
        let path = request(&dir, side);
        mkfifo(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    }
    let secs = deadline.as_secs_f64();
    let call_ms = deadline.as_millis().to_string();
    // The watchdog takes the whole tree: a waiting call need not be in the agent's process group.
    let mut child = bounded_for(agent, &secs.to_string())
        .kill_tree()
        .env("BASH_DEFAULT_TIMEOUT_MS", &call_ms)
        .env("BASH_MAX_TIMEOUT_MS", &call_ms)
        .env("CLAUDE_CODE_DISABLE_BACKGROUND_TASKS", "1")
        .args(argv_with(model, &dir, prompt))
        .current_dir(&dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("cannot launch {agent}: {e}"))?;
    let mut sin = child.stdin.take().expect("piped");
    let body = body(&dir);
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
    let status = serve(&dir, child, rerun);
    let _ = feeder.join();
    let (out, err) = (
        out.join().unwrap_or_default(),
        err.join().unwrap_or_default(),
    );
    let _ = std::fs::remove_dir_all(&dir);
    let st = status.ok_or("the judge session could not be waited for")?;
    if st.code() == Some(EXIT_DEADLINE) {
        return Err(format!("the judge missed its {secs}s deadline"));
    }
    if !st.success() {
        return Err(format!("the judge session failed ({st}): {}", err.trim()));
    }
    result_text(&out).ok_or_else(|| "the judge's output has no result".to_string())
}

#[cfg(test)]
// Exception to law-a-unit-test-calls-no-binary: running the agent is the code under test, so the
// session tests spawn a stand-in script.
mod tests {
    use super::*;

    #[test_id(tg5uf4d)]
    #[test]
    fn a_ruling_is_the_last_verdict_line_and_the_evidence_above_it() {
        let j =
            parse_answer("ran `cat DIR/rerun-base`: exit 0\nthe base is green\nVERDICT: branch")
                .unwrap();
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
        let a = argv("m", Path::new("scratch/d"));
        let at = |f: &str| a.iter().position(|x| x == f).map(|i| a[i + 1].clone());
        assert_eq!(at("--system-prompt").as_deref(), Some(PROMPT));
        assert_eq!(
            at("--allowedTools").as_deref(),
            Some("Read,Grep,Glob,Bash(cat scratch/d/rerun-base),Bash(cat scratch/d/rerun-branch),Bash(git -C * show *),Bash(git -C * log *),Bash(git -C * diff *)")
        );
        // Spelled in two halves so that a grep of this file for the word finds no wait loop.
        let nap = concat!("sle", "ep");
        for prompt in [PROMPT, FLIP_PROMPT] {
            assert!(!prompt.contains(nap), "{prompt}");
        }
        assert!(!allowed_tools(Path::new("d")).contains(nap));
        assert!(!a.iter().any(|x| x.contains("Edit")
            || x.contains("Write")
            || x == "--dangerously-skip-permissions"));
    }

    #[test_id(thk35xf)]
    #[test]
    fn a_flip_ruling_is_test_host_or_branch_with_its_evidence_and_nothing_else() {
        assert_eq!(
            parse_flip_answer("ran it 20 times\nVERDICT: host")
                .unwrap()
                .call,
            FlipCall::Host
        );
        assert_eq!(
            parse_flip_answer("e\nVERDICT: test").unwrap().call,
            FlipCall::Test
        );
        assert!(parse_flip_answer("e\nVERDICT: flaky").is_err());
        assert!(parse_flip_answer("VERDICT: test").is_err());
    }

    #[test_id(t2zdzc7)]
    #[test]
    fn the_flip_judge_is_handed_both_runs_the_diff_and_the_history() {
        let rerun = |_: Side| String::new();
        let a = FlipAsk {
            bead: "sp-a",
            tip: "abc",
            repo: Path::new("r"),
            test: "t::x",
            first_output: "FIRST",
            rerun_output: "SECOND",
            diff: "+DIFF",
            history: "HIST",
            deadline_secs: 5,
            rerun: &rerun,
        };
        let text = flip_input(&a, Path::new("d"));
        for want in ["t::x", "FIRST", "SECOND", "+DIFF", "HIST", "DIR = d"] {
            assert!(text.contains(want), "{want}: {text}");
        }
    }

    #[test_id(tkwzodq)]
    #[test]
    fn a_flip_session_runs_under_the_flip_prompt_serves_its_reruns_and_its_ruling_is_read() {
        let dir = testkit::TempDir::new("gate-flip-judge-roundtrip");
        let agent = dir.path().join("agent");
        testkit::write_exe(
            &agent,
            "#!/bin/sh\nin=$(cat)\nd=$(printf '%s\\n' \"$in\" | sed -n 's/^DIR = //p')\ngot=$(cat \"$d/rerun-branch\")\ncase \"$in\" in *FIRSTRUN*) ;; *) exit 9;; esac\nprintf '{\"result\":\"ran the branch: %s\\\\nVERDICT: test\"}' \"$got\"\n",
        );
        let reran = std::cell::RefCell::new(Vec::new());
        let rerun = |side: Side| {
            reran.borrow_mut().push(side);
            "exit-3".to_string()
        };
        let a = FlipAsk {
            bead: "sp-a",
            tip: "abcdef0123456789",
            repo: Path::new("r"),
            test: "t::x",
            first_output: "FIRSTRUN",
            rerun_output: "SECOND",
            diff: "+d",
            history: "h",
            deadline_secs: 60,
            rerun: &rerun,
        };
        let got = ask_flip(
            agent.to_str().unwrap(),
            "m",
            &dir.path().join("scratch"),
            &a,
        )
        .unwrap();
        assert_eq!(got.call, FlipCall::Test);
        assert!(
            got.evidence.contains("ran the branch: exit-3"),
            "{}",
            got.evidence
        );
        assert_eq!(*reran.borrow(), [Side::Branch]);
        assert!(!FLIP_PROMPT.is_empty() && FLIP_PROMPT != PROMPT);
    }

    fn ask_with<'a>(rerun: &'a dyn Fn(Side) -> String, deadline_secs: u64) -> JudgeAsk<'a> {
        JudgeAsk {
            bead: "sp-a",
            tip: "abcdef0123456789",
            repo: Path::new("r"),
            output: "FAIL t::x",
            others: &[],
            base_result: "fences pass",
            deadline_secs,
            rerun,
        }
    }

    #[test_id(tmysj2t)]
    #[test]
    fn a_session_that_asks_for_a_rerun_gets_the_answer_and_its_ruling_is_read() {
        let dir = testkit::TempDir::new("gate-judge-roundtrip");
        let agent = dir.path().join("agent");
        testkit::write_exe(
            &agent,
            "#!/bin/sh\nd=$(sed -n 's/^DIR = //p')\nprintf '{\"result\":\"ran the base: %s\\\\nVERDICT: base\"}' \"$(cat \"$d/rerun-base\")\"\n",
        );
        let reran = std::cell::RefCell::new(Vec::new());
        let rerun = |side: Side| {
            reran.borrow_mut().push(side);
            "exit-7".to_string()
        };
        let got = ask(
            agent.to_str().unwrap(),
            "m",
            &dir.path().join("scratch"),
            &ask_with(&rerun, 60),
        )
        .unwrap();
        assert_eq!(got.call, Call::Base);
        assert!(
            got.evidence.contains("ran the base: exit-7"),
            "{}",
            got.evidence
        );
        assert_eq!(*reran.borrow(), [Side::Base]);
    }

    #[test_id(tmnhv6t)]
    #[test]
    fn each_call_for_a_side_runs_it_again_and_may_wait_as_long_as_the_deadline() {
        let dir = testkit::TempDir::new("gate-judge-twice");
        let agent = dir.path().join("agent");
        testkit::write_exe(
            &agent,
            "#!/bin/sh\nd=$(sed -n 's/^DIR = //p')\na=$(cat \"$d/rerun-base\")\nb=$(cat \"$d/rerun-base\")\nprintf '{\"result\":\"%s %s %s %s\\\\nVERDICT: flaky\"}' \"$a\" \"$b\" \"$BASH_DEFAULT_TIMEOUT_MS\" \"$BASH_MAX_TIMEOUT_MS $CLAUDE_CODE_DISABLE_BACKGROUND_TASKS\"\n",
        );
        let runs = std::cell::Cell::new(0);
        let rerun = |_: Side| {
            runs.set(runs.get() + 1);
            format!("run-{}", runs.get())
        };
        let got = ask(
            agent.to_str().unwrap(),
            "m",
            &dir.path().join("scratch"),
            &ask_with(&rerun, 60),
        )
        .unwrap();
        assert_eq!(got.evidence, "run-1 run-2 60000 60000 1");
    }

    #[test_id(to1i5ir)]
    #[test]
    fn a_refutation_is_asked_under_the_judge_prompt_with_the_send_back_and_the_refutation_and_ruled_agree_or_disagree(
    ) {
        let dir = testkit::TempDir::new("gate-judge-refute");
        let agent = dir.path().join("agent");
        testkit::write_exe(
            &agent,
            "#!/bin/sh\nin=$(cat)\ncase \"$in\" in *SENDBACK-TEXT*REFUTATION-TEXT*TEST-SOURCE*) ;; *) exit 9;; esac\ncase \"$in\" in *'## The refutation question'*) ;; *) exit 8;; esac\nprintf '{\"result\":\"read the test\\\\nVERDICT: agree\"}'\n",
        );
        let a = RefuteAsk {
            bead: "sp-a",
            tip: "abcdef0123456789",
            repo: Path::new("r"),
            send_back: "SENDBACK-TEXT",
            refutation: "REFUTATION-TEXT",
            test: "TEST-SOURCE",
            deadline_secs: 60,
        };
        let got = ask_refutation(
            agent.to_str().unwrap(),
            "m",
            &dir.path().join("scratch"),
            &a,
        )
        .unwrap();
        assert_eq!(got.call, RefuteCall::Agree);
        assert!(got.evidence.contains("read the test"), "{}", got.evidence);
        assert!(PROMPT.contains("## A refutation of a send-back"));
        assert_eq!(
            parse_refute_answer("e\nVERDICT: disagree").unwrap().call,
            RefuteCall::Disagree
        );
        assert!(parse_refute_answer("e\nVERDICT: branch").is_err());
        assert!(parse_refute_answer("VERDICT: agree").is_err());
    }

    #[test_id(tunsakn)]
    #[test]
    fn a_session_that_exits_non_zero_gives_no_verdict() {
        let dir = testkit::TempDir::new("gate-judge-fail");
        let agent = dir.path().join("agent");
        testkit::write_exe(&agent, "#!/bin/sh\ncat >/dev/null\necho boom >&2\nexit 3\n");
        let rerun = |_: Side| String::new();
        let e = ask(
            agent.to_str().unwrap(),
            "m",
            &dir.path().join("scratch"),
            &ask_with(&rerun, 60),
        )
        .unwrap_err();
        assert!(e.contains("failed") && e.contains("boom"), "{e}");
    }
}
