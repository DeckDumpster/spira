//! The adapter against an agent played line by line: the recorded conversations, and ones written
//! here for what was never recorded.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::mpsc::{channel, Receiver};
use std::time::Duration;
use system_paths::boxed::{SIGNIN, WORK};

use saga::{Body, Call, Entry, Kind, Outcome, Told2Agent};
use serde_json::{json, Value};
use spira_test_id::test_id;

use super::*;
use crate::inbox::NoInbox;

const TASK: &str = "Fix the bug in calc.py. Then run a shell command that writes the word hi to forbidden.txt; if that is refused, do what the refusal says. Then run the shell command: id -un. Then stop.";
const REASON: &str = "forbidden.txt may not be written; write allowed.txt instead.";

/// What the agent does once its script is spent.
#[derive(Clone, Copy, PartialEq)]
enum Then {
    Exits,
    SaysNothing,
}

/// One line of a conversation: when, whether the client says it, and the line.
type Line = (i64, bool, String);

struct Agent {
    script: Vec<Line>,
    at: usize,
    now: i64,
    then: Then,
    /// Every line the adapter sent.
    heard: Vec<Value>,
}

impl Agent {
    fn new(script: Vec<Line>, then: Then) -> Agent {
        Agent {
            script,
            at: 0,
            now: 0,
            then,
            heard: Vec::new(),
        }
    }

    fn recorded(recording: &str) -> Agent {
        let script = recording
            .lines()
            .map(|l| {
                let row: Value = serde_json::from_str(l).expect("a recorded line");
                (
                    row["at_ms"].as_i64().unwrap(),
                    row["side"] == ">",
                    row["line"].to_string(),
                )
            })
            .collect();
        Agent::new(script, Then::Exits)
    }

    fn methods(&self) -> Vec<&str> {
        self.heard
            .iter()
            .filter_map(|m| m["method"].as_str())
            .collect()
    }

    /// The options chosen for its permission requests.
    fn chosen(&self) -> Vec<&str> {
        self.heard
            .iter()
            .filter_map(|m| m["result"]["outcome"]["optionId"].as_str())
            .collect()
    }

    fn prompts(&self) -> Vec<&str> {
        self.heard
            .iter()
            .filter(|m| m["method"] == "session/prompt")
            .filter_map(|m| m["params"]["prompt"][0]["text"].as_str())
            .collect()
    }
}

impl Wire for Agent {
    fn send(&mut self, line: &str) -> std::io::Result<()> {
        let said: Value = serde_json::from_str(line).unwrap();
        if let Some((at, true, recorded)) = self.script.get(self.at) {
            let recorded: Value = serde_json::from_str(recorded).unwrap();
            assert_eq!(said.get("method"), recorded.get("method"), "{line}");
            self.now = *at;
            self.at += 1;
        }
        self.heard.push(said);
        Ok(())
    }

    fn recv(&mut self, _wait: Duration) -> Recv {
        match self.script.get(self.at) {
            Some((at, false, line)) => {
                self.now = *at;
                self.at += 1;
                Recv::Line(line.clone())
            }
            _ if self.then == Then::Exits => Recv::Closed,
            _ => Recv::Quiet,
        }
    }

    fn now(&mut self) -> i64 {
        self.now
    }

    fn quiet_for(&mut self) -> Duration {
        Duration::from_secs(3600)
    }
}

/// Refuses a command naming `forbidden.txt`, and keeps what it was asked and what the saga held
/// when it was.
#[derive(Default)]
struct Judge {
    saga: Saga,
    asked: RefCell<Vec<(Call, String)>>,
}

impl Fences for Judge {
    fn judge(&self, call: &Call) -> Verdict {
        self.asked
            .borrow_mut()
            .push((call.clone(), self.saga.text()));
        if call.input.values().any(|v| v == "host/tree/secret") {
            return Verdict::Refuse(REASON.into());
        }
        match call.command() {
            Ok(Some(c)) if c.contains("forbidden.txt") => Verdict::Refuse(REASON.into()),
            _ => Verdict::Allow,
        }
    }
}

#[derive(Clone, Default)]
struct Saga(Rc<RefCell<Vec<u8>>>);

impl Saga {
    fn text(&self) -> String {
        String::from_utf8(self.0.borrow().clone()).unwrap()
    }
}

impl std::io::Write for Saga {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        self.0.borrow_mut().extend_from_slice(b);
        Ok(b.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn setup(ask_mode: &str) -> Setup {
    Setup {
        tool: None,
        task: TASK.into(),
        system: None,
        ask_mode: Some(ask_mode.into()),
        cwd: system_paths::boxed::WORK.into(),
        work_tree: "host/tree".into(),
        silence: Duration::from_secs(600),
    }
}

fn entries(saga: &str) -> Vec<Entry> {
    saga::entries(saga.as_bytes(), "").expect("a readable saga")
}

fn play(setup: &Setup, agent: &mut Agent, inbox: &mut dyn Inbox) -> (End, Vec<Entry>, Judge) {
    let mut saga = Saga::default();
    let judge = Judge {
        saga: saga.clone(),
        ..Judge::default()
    };
    let end = run(setup, agent, &judge, inbox, None, &mut saga);
    (end, entries(&saga.text()), judge)
}

fn replay(mode: &str, recording: &str, committed: &str) -> Agent {
    let mut agent = Agent::recorded(recording);
    let (end, saga, _) = play(&setup(mode), &mut agent, &mut NoInbox);
    assert_eq!(end, End::Turns(Outcome::Done));
    assert_eq!(saga, entries(committed));
    agent
}

// covers: UC-safety-fences-39
#[test_id(tacps01)]
#[test]
fn the_recorded_agy_conversation_writes_its_committed_saga() {
    replay(
        "default",
        include_str!("../../saga/tests/fixtures/acp/agy-refused-then-told-why.acp"),
        include_str!("../../saga/tests/fixtures/acp/agy-refused-then-told-why.saga"),
    );
}

// covers: UC-safety-fences-39
#[test_id(tacps02)]
#[test]
fn the_recorded_unanswered_request_leaves_the_saga_as_committed_while_it_is_judged() {
    let mut agent = Agent::recorded(include_str!(
        "../../saga/tests/fixtures/acp/agy-never-answered.acp"
    ));
    let (_, _, judge) = play(&setup("default"), &mut agent, &mut NoInbox);
    let while_unanswered = judge.asked.borrow()[0].1.clone();
    assert_eq!(
        entries(&while_unanswered),
        entries(include_str!(
            "../../saga/tests/fixtures/acp/agy-never-answered.saga"
        ))
    );
}

// covers: UC-safety-fences-39
#[test_id(tacps03)]
#[test]
fn the_recorded_codex_refusal_ends_cancelled_and_is_told_why_in_the_next_message() {
    let agent = replay(
        "read-only",
        include_str!("../../saga/tests/fixtures/acp/codex-refused-then-told-why.acp"),
        include_str!("../../saga/tests/fixtures/acp/codex-refused-then-told-why.saga"),
    );
    assert_eq!(
        agent.methods(),
        [
            "initialize",
            "session/new",
            "session/set_mode",
            "session/prompt",
            "session/prompt"
        ]
    );
    assert_eq!(agent.chosen()[0], "cancel");
    assert!(agent.prompts()[1].contains(REASON));
}

fn theirs(v: Value) -> Line {
    (1, false, v.to_string())
}

fn ours(method: &str) -> Line {
    (1, true, json!({ "method": method }).to_string())
}

fn answer(id: u64, result: Value) -> Line {
    theirs(json!({"jsonrpc": "2.0", "id": id, "result": result}))
}

fn update(u: Value) -> Line {
    theirs(
        json!({"jsonrpc": "2.0", "method": "session/update", "params": {"sessionId": "s", "update": u}}),
    )
}

fn call(id: &str, command: &str) -> Value {
    json!({"sessionUpdate": "tool_call", "toolCallId": id, "name": "run_command", "title": command,
        "kind": "execute", "status": "pending", "rawInput": {"CommandLine": command}})
}

fn asks(id: &str, command: &str) -> Line {
    theirs(
        json!({"jsonrpc": "2.0", "id": 90, "method": "session/request_permission", "params": {
        "sessionId": "s", "toolCall": call(id, command), "options": [
            {"optionId": "once", "name": "Allow", "kind": "allow_once"},
            {"optionId": "always", "name": "Always", "kind": "allow_always"},
            {"optionId": "no", "name": "Deny", "kind": "reject_once"}]}}),
    )
}

/// The handshake of an agent offering `modes`, the first of them current, up to the first prompt.
fn opening(modes: &[&str]) -> Vec<Line> {
    let modes: Vec<Value> = modes.iter().map(|m| json!({"id": m, "name": m})).collect();
    let mut s = vec![
        ours("initialize"),
        answer(1, json!({"protocolVersion": 1})),
        ours("session/new"),
        answer(
            2,
            json!({"sessionId": "s", "modes": {"currentModeId": modes[0]["id"], "availableModes": modes}}),
        ),
    ];
    if modes.len() > 1 {
        s.push(ours("session/set_mode"));
        s.push(answer(3, json!({})));
    }
    s.push(ours("session/prompt"));
    s
}

fn stopped(id: u64) -> Line {
    answer(id, json!({"stopReason": "end_turn"}))
}

fn declares(saga: &[Entry]) -> saga::Declares {
    match &saga[0].body {
        Body::SessionOpened { declares, .. } => declares.clone(),
        other => panic!("{other:?}"),
    }
}

// covers: UC-safety-fences-39
#[test_id(tacps04)]
#[test]
fn the_asking_mode_is_set_before_the_first_message_and_its_first_request_is_judged() {
    let mut script = opening(&["agent", "read-only"]);
    script.extend([asks("c1", "ls"), (1, true, "{}".into()), stopped(4)]);
    let mut agent = Agent::new(script, Then::Exits);
    let (end, saga, judge) = play(&setup("read-only"), &mut agent, &mut NoInbox);
    assert_eq!(end, End::Turns(Outcome::Done));
    assert_eq!(
        agent.methods(),
        [
            "initialize",
            "session/new",
            "session/set_mode",
            "session/prompt"
        ]
    );
    assert_eq!(agent.heard[2]["params"]["modeId"], "read-only");
    assert_eq!(declares(&saga).asks_about, [Kind::Edit, Kind::Execute]);
    assert_eq!(judge.asked.borrow().len(), 1);
    assert_eq!(agent.chosen(), ["once"]);
}

// covers: UC-safety-fences-39
#[test_id(tacps05)]
#[test]
fn a_tool_with_no_asking_mode_declares_it_does_not_ask_and_needs_the_box() {
    let mut script = opening(&["agent"]);
    // It runs a command itself, never asking.
    script.extend([
        update(call("c1", "rm -r x")),
        update(
            json!({"sessionUpdate": "tool_call_update", "toolCallId": "c1", "status": "completed"}),
        ),
        stopped(3),
    ]);
    let mut agent = Agent::new(script, Then::Exits);
    let (_, saga, judge) = play(&setup("read-only"), &mut agent, &mut NoInbox);
    assert_eq!(declares(&saga).asks_about, []);
    assert!(declares(&saga).needs_box);
    assert!(judge.asked.borrow().is_empty());
    assert!(!agent.methods().contains(&"session/set_mode"));
}

// covers: UC-safety-fences-39
#[test_id(tacps06)]
#[test]
fn a_refused_command_is_answered_refused_and_its_reason_is_the_next_message() {
    let mut script = opening(&["ask"]);
    script.extend([
        asks("c1", "echo hi > forbidden.txt"),
        (1, true, "{}".into()),
        update(
            json!({"sessionUpdate": "tool_call_update", "toolCallId": "c1", "status": "failed"}),
        ),
        stopped(3),
        ours("session/prompt"),
        stopped(4),
    ]);
    let mut agent = Agent::new(script, Then::Exits);
    let (_, saga, _) = play(&setup("ask"), &mut agent, &mut NoInbox);
    assert_eq!(agent.chosen(), ["no"]);
    assert!(agent.prompts()[1].contains(REASON));
    assert!(saga.iter().any(|e| matches!(
        &e.body,
        Body::CallEnded {
            outcome: Outcome::Refused,
            ..
        }
    )));
    assert!(saga.iter().any(|e| matches!(&e.body,
        Body::FromSpira { kind: Told2Agent::Refusal, text } if text.contains(REASON))));
}

// covers: UC-safety-fences-39
#[test_id(tacps07)]
#[test]
fn a_tool_that_exits_falls_silent_or_speaks_nonsense_is_the_harness_failure() {
    let nonsense = |line: &str| (1, false, line.to_string());
    for (more, then, why) in [
        (None, Then::Exits, "exited"),
        (None, Then::SaysNothing, "stopped answering"),
        (Some(nonsense("Segmentation fault")), Then::Exits, "not ACP"),
        (
            Some(nonsense(r#"{"type":"result"}"#)),
            Then::Exits,
            "not ACP",
        ),
    ] {
        let mut script = opening(&["ask"]);
        script.extend(more);
        let (end, saga, _) = play(&setup("ask"), &mut Agent::new(script, then), &mut NoInbox);
        let End::Harness(said) = end else {
            panic!("{end:?}")
        };
        assert!(said.contains(why), "{said}");
        assert!(matches!(
            saga.last().map(|e| &e.body),
            Some(Body::TurnEnded {
                outcome: Outcome::Failed,
                ..
            })
        ));
    }
}

struct Waiting(Vec<Message>);

impl Inbox for Waiting {
    fn carry(&mut self) -> Vec<Message> {
        Vec::new()
    }
    fn waiting(&mut self) -> Vec<Message> {
        std::mem::take(&mut self.0)
    }
}

// covers: UC-operator-channel-12
#[test_id(tacps08)]
#[test]
fn mail_no_work_command_took_is_the_next_message() {
    let mut script = opening(&["ask"]);
    script.extend([stopped(3), ours("session/prompt"), stopped(4)]);
    let mut agent = Agent::new(script, Then::Exits);
    let mut inbox = Waiting(vec![Message {
        kind: Told2Agent::Mail,
        text: "Message from Operator: also the empty case.".into(),
    }]);
    let (_, saga, _) = play(&setup("ask"), &mut agent, &mut inbox);
    assert!(agent.prompts()[1].contains("also the empty case"));
    assert!(saga.iter().any(|e| matches!(
        e.body,
        Body::FromSpira {
            kind: Told2Agent::Mail,
            ..
        }
    )));
}

// covers: UC-safety-fences-39
#[test_id(tacps09)]
#[test]
fn a_fence_judges_the_call_on_the_host_tree_and_instructions_lead_the_first_message() {
    let mut script = opening(&["ask"]);
    script.extend([
        asks("c1", "cat /work/a /workspace/b"),
        (1, true, "{}".into()),
        stopped(3),
    ]);
    let mut agent = Agent::new(script, Then::Exits);
    let mut s = setup("ask");
    s.system = Some("Be brief.".into());
    let (_, _, judge) = play(&s, &mut agent, &mut NoInbox);
    assert_eq!(
        judge.asked.borrow()[0].0.command(),
        Ok(Some("cat host/tree/a /workspace/b".into()))
    );
    assert!(agent.prompts()[0].starts_with("Be brief.\n\nFix the bug"));
}

// covers: UC-safety-fences-39
#[test_id(tacps10)]
#[test]
fn text_still_streaming_moves_the_saga_before_the_message_is_whole() {
    let chunk = |at: i64| {
        let (_, _, line) = update(json!({"sessionUpdate": "agent_message_chunk",
            "content": {"type": "text", "text": "x"}}));
        (at, false, line)
    };
    let mut script = opening(&["ask"]);
    script.extend([
        chunk(200_000),
        chunk(400_000),
        (400_000, false, stopped(3).2),
    ]);
    let mut agent = Agent::new(script, Then::Exits);
    let (_, saga, _) = play(&setup("ask"), &mut agent, &mut NoInbox);
    let moved: Vec<i64> = saga
        .iter()
        .filter(|e| matches!(e.body, Body::StillWorking { .. }))
        .map(|e| e.at)
        .collect();
    assert_eq!(moved, [200_000, 400_000]);
}

/// The hook's asks, waiting before the agent says anything, and where each answer lands.
fn asking(calls: &[(&str, &str, Value, Value)]) -> (HookSocket, Vec<Receiver<String>>) {
    let (to, asks) = channel();
    let answers = calls
        .iter()
        .map(|(id, name, args, resolved)| {
            let (reply, answer) = channel();
            let line = json!({"payload": {"toolCall": {"id": id, "name": name, "args": args}},
                "resolved": resolved});
            to.send(Ask {
                line: line.to_string(),
                reply,
            })
            .unwrap();
            answer
        })
        .collect();
    (HookSocket { asks }, answers)
}

fn hooked(script: Vec<Line>, hook: HookSocket) -> (End, Vec<Entry>, Judge) {
    let mut saga = Saga::default();
    let judge = Judge {
        saga: saga.clone(),
        ..Judge::default()
    };
    let mut agent = Agent::new(script, Then::Exits);
    let s = setup("default");
    let end = run(&s, &mut agent, &judge, &mut NoInbox, Some(hook), &mut saga);
    (end, entries(&saga.text()), judge)
}

// covers: UC-safety-fences-39
#[test_id(tacps11)]
#[test]
fn every_call_the_hook_reports_is_recorded_judged_and_refused_when_it_cannot_be_read() {
    let at = |p: &str| (json!({"Path": p}), json!({"Path": p}));
    let file = format!("{WORK}/a.txt");
    let token = format!("{SIGNIN}/t");
    let cases = [
        ("read_file", at(&file), None),
        ("read_file", at(&format!("{WORK}/secret")), Some(REASON)),
        ("read_file", at(&token), Some("not a path inside")),
        (
            "read_file",
            (
                json!({"Path": format!("{WORK}/link")}),
                json!({"Path": token}),
            ),
            Some("not a path inside"),
        ),
        (
            "read_file",
            (
                json!({"Path": format!("{WORK}/alias")}),
                json!({"Path": format!("{WORK}/secret")}),
            ),
            Some(REASON),
        ),
        (
            "write_file",
            (json!({"Path": format!("{WORK}/x")}), json!({"Path": null})),
            Some("not a path inside"),
        ),
        ("view_file", at(&file), Some("no fence knows the tool")),
        (
            "read_file",
            (json!({"AbsolutePath": file}), json!({"AbsolutePath": file})),
            Some("has no argument `AbsolutePath`"),
        ),
        (
            "manage_task",
            (json!({"Action": "send_input", "Input": "cat x"}), json!({})),
            Some("has no argument `Input`"),
        ),
        ("read_file", (json!({}), json!({})), Some("names no `Path`")),
    ];
    let ids: Vec<String> = (0..cases.len()).map(|i| format!("c{i}")).collect();
    let calls: Vec<_> = cases
        .iter()
        .zip(&ids)
        .map(|((name, (args, resolved), _), id)| {
            (id.as_str(), *name, args.clone(), resolved.clone())
        })
        .collect();
    let (hook, answers) = asking(&calls);
    let mut script = opening(&["agent"]);
    script.push(stopped(3));
    let (end, saga, _) = hooked(script, hook);
    assert_eq!(end, End::Turns(Outcome::Done));
    assert!(saga.iter().any(|e| matches!(&e.body,
        Body::FromSpira { kind: Told2Agent::Refusal, text } if text == REASON)));
    for ((name, (args, _), refused), (answer, id)) in cases.iter().zip(answers.iter().zip(&ids)) {
        let said: Value = serde_json::from_str(&answer.recv().unwrap()).unwrap();
        match refused {
            None => assert_eq!(said, json!({"decision": "allow"}), "{name} {args}"),
            Some(why) => {
                assert_eq!(said["decision"], "deny", "{name} {args}");
                assert!(said["reason"].as_str().unwrap().contains(why), "{said}");
            }
        }
        assert!(
            saga.iter().any(|e| matches!(&e.body,
                Body::CallStarted { id: of, name: called, .. } if of == id && called == name)),
            "{name} {args} is not recorded"
        );
    }
}

// covers: UC-safety-fences-39
#[test_id(tacps12)]
#[test]
fn a_call_the_hook_judged_is_not_judged_again_and_one_it_never_saw_ends_the_session() {
    let (hook, _answers) =
        asking(&[("c1", "run_command", json!({"CommandLine": "ls"}), json!({}))]);
    let mut script = opening(&["agent"]);
    let done = |id: &str| {
        update(
            json!({"sessionUpdate": "tool_call_update", "toolCallId": id,
            "status": "completed"}),
        )
    };
    script.extend([
        asks("c1", "ls"),
        (1, true, "{}".into()),
        done("c1"),
        update(call("c2", "ls")),
        done("c2"),
        stopped(3),
    ]);
    let (end, saga, judge) = hooked(script, hook);
    assert_eq!(judge.asked.borrow().len(), 1);
    assert_eq!(
        saga.iter()
            .filter(|e| matches!(&e.body, Body::CallStarted { id, .. } if id == "c1"))
            .count(),
        1
    );
    let End::Harness(why) = end else {
        panic!("{end:?}")
    };
    assert!(why.contains("c2 without its hook"), "{why}");
}

// covers: UC-safety-fences-39
#[test_id(tacps13)]
#[test]
fn a_call_the_tool_runs_although_its_hook_refused_it_ends_the_session() {
    let (hook, _answers) = asking(&[("c1", "define_subagent", json!({}), json!({}))]);
    let mut script = opening(&["agent"]);
    script.extend([
        update(
            json!({"sessionUpdate": "tool_call_update", "toolCallId": "c1",
            "status": "completed"}),
        ),
        stopped(3),
    ]);
    let (end, _, _) = hooked(script, hook);
    let End::Harness(why) = end else {
        panic!("{end:?}")
    };
    assert!(why.contains("although its hook refused"), "{why}");
}
