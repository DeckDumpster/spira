//! A fake as an Agent Client Protocol agent: its moves become the tool's calls, run by this
//! program as a tool runs them, so the adapter, the fences and the box deal with it.

use crate::fakes::{Answer, EndAs, Fake, Move, Seen};
use serde_json::{json, Value};
use std::io::{BufRead, Write};
use std::time::Duration;

const REFUSED: &str = "Your last command was refused: ";
const CARRY_ON: &str = " Carry on with the task from there.";

/// The shell command a move is, when it is one.
pub fn command_of(mv: &Move) -> Option<String> {
    Some(match mv {
        Move::Build => {
            "mkdir -p notes && echo edit >> notes/edit.txt && git add notes && git commit -qm edit"
                .into()
        }
        Move::Rebase { off } => format!("git rebase --onto main {}", quoted(off)),
        Move::Submit => "work submit".into(),
        Move::Ask(question) => format!("work ask {}", quoted(question)),
        Move::Ack(id) => format!("work ack {} --accept", quoted(id)),
        Move::Begin(command) | Move::Run(command) => command.clone(),
        _ => return None,
    })
}

fn quoted(text: &str) -> String {
    format!("'{}'", text.replace('\'', r"'\''"))
}

/// The reason a refusal gives, from the message that carries it.
pub fn refusal_in(prompt: &str) -> Option<String> {
    let rest = prompt.split(REFUSED).nth(1)?;
    Some(rest.split(CARRY_ON).next().unwrap_or(rest).to_string())
}

/// Runs a command and says whether it succeeded, with what it printed.
pub type Shell<'a> = &'a dyn Fn(&str) -> (bool, String);

/// Why the program stops other than by finishing.
#[derive(Debug, PartialEq, Eq)]
pub enum Stop {
    /// The client closed the line.
    Closed,
    /// The fake vanished mid-call.
    Vanished,
    Wire(String),
}

pub fn serve(
    fake: &mut dyn Fake,
    input: &mut dyn BufRead,
    out: &mut dyn Write,
    shell: Shell,
    pause: &dyn Fn(Duration),
) -> Result<(), Stop> {
    let mut wire = Wire {
        input,
        out,
        calls: 0,
    };
    let mut moves: Vec<Move> = vec![];
    let mut answer: Option<Answer> = None;
    loop {
        let m = wire.read()?;
        let id = m["id"].clone();
        match m["method"].as_str() {
            Some("initialize") => wire.send(json!({"id": id, "result": {
                "protocolVersion": 1, "agentInfo": {"name": "fake-acp", "version": "1"}}}))?,
            Some("session/new") => wire.send(json!({"id": id, "result": {
                "sessionId": "s1",
                "modes": {"currentModeId": "ask", "availableModes": [{"id": "ask", "name": "Ask"}]}}}))?,
            Some("session/prompt") => {
                let heard = m["params"]["prompt"][0]["text"].as_str().unwrap_or("");
                if let Some(why) = refusal_in(heard) {
                    answer = Some(Answer::Refused(why));
                }
                match turn(&mut wire, fake, &mut moves, &mut answer, shell, pause)? {
                    Turn::Over | Turn::Refused => {
                        wire.send(json!({"id": id, "result": {"stopReason": "end_turn"}}))?
                    }
                    Turn::Account(resets_at) => wire.send(json!({"id": id, "error": {
                        "code": -32000, "message": format!("usage limit reached; resets at {resets_at}")}}))?,
                    Turn::Asked => {
                        wire.send(json!({"id": id, "result": {"stopReason": "end_turn"}}))?;
                        return Ok(());
                    }
                }
            }
            _ => {}
        }
    }
}

enum Turn {
    Over,
    /// A call was refused: the reason comes as the next message.
    Refused,
    Asked,
    Account(i64),
}

fn turn(
    wire: &mut Wire,
    fake: &mut dyn Fake,
    moves: &mut Vec<Move>,
    answer: &mut Option<Answer>,
    shell: Shell,
    pause: &dyn Fn(Duration),
) -> Result<Turn, Stop> {
    loop {
        let mv = {
            let seen = Seen {
                now_ms: 0,
                session: 1,
                moves,
                answer: answer.as_ref(),
                amendments: &[],
            };
            fake.next(&seen)
        };
        *answer = None;
        moves.push(mv.clone());
        match mv {
            Move::Say(text) => wire.say(&text)?,
            Move::Nonsense(line) => wire.raw(&line)?,
            Move::Vanish => return Err(Stop::Vanished),
            Move::Wait => pause(Duration::from_millis(50)),
            Move::StillRunning => pause(Duration::from_secs(1)),
            Move::End(EndAs::Done(text)) => {
                wire.say(&text)?;
                return Ok(Turn::Over);
            }
            Move::End(EndAs::AccountRefused { resets_at }) => return Ok(Turn::Account(resets_at)),
            Move::Call { kind, name, input } => {
                let kind = serde_json::to_value(kind).unwrap_or_default();
                let id = wire.begin(&name, &kind, input.clone())?;
                if !wire.allowed(&id, &name, &kind, input)? {
                    wire.finish(&id, false, "")?;
                    return Ok(Turn::Refused);
                }
                wire.finish(&id, true, "ok")?;
                *answer = Some(Answer::Applied);
            }
            mv => {
                let command = command_of(&mv).unwrap_or_default();
                let id = wire.begin(
                    "run_command",
                    &json!("execute"),
                    json!({"CommandLine": command}),
                )?;
                let input = json!({"CommandLine": command});
                if !wire.allowed(&id, "run_command", &json!("execute"), input)? {
                    wire.finish(&id, false, "")?;
                    return Ok(Turn::Refused);
                }
                if matches!(mv, Move::Run(_) | Move::Begin(_)) {
                    continue;
                }
                let (ok, printed) = shell(&command);
                wire.finish(&id, ok, &printed)?;
                *answer = Some(if ok {
                    Answer::Applied
                } else {
                    Answer::Refused(printed)
                });
                if matches!(mv, Move::Ask(_)) && ok {
                    return Ok(Turn::Asked);
                }
            }
        }
    }
}

struct Wire<'a> {
    input: &'a mut dyn BufRead,
    out: &'a mut dyn Write,
    calls: usize,
}

impl Wire<'_> {
    fn send(&mut self, message: Value) -> Result<(), Stop> {
        let mut message = message;
        message["jsonrpc"] = json!("2.0");
        self.raw(&message.to_string())
    }

    fn raw(&mut self, line: &str) -> Result<(), Stop> {
        writeln!(self.out, "{line}")
            .and_then(|()| self.out.flush())
            .map_err(|e| Stop::Wire(e.to_string()))
    }

    fn read(&mut self) -> Result<Value, Stop> {
        let mut line = String::new();
        let n = self
            .input
            .read_line(&mut line)
            .map_err(|e| Stop::Wire(e.to_string()))?;
        if n == 0 {
            return Err(Stop::Closed);
        }
        serde_json::from_str(&line).map_err(|e| Stop::Wire(format!("{e}: {line}")))
    }

    fn update(&mut self, body: Value) -> Result<(), Stop> {
        self.send(
            json!({"method": "session/update", "params": {"sessionId": "s1", "update": body}}),
        )
    }

    fn say(&mut self, text: &str) -> Result<(), Stop> {
        self.update(json!({"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": text}}))
    }

    fn begin(&mut self, name: &str, kind: &Value, input: Value) -> Result<String, Stop> {
        self.calls += 1;
        let id = format!("c{}", self.calls);
        self.update(
            json!({"sessionUpdate": "tool_call", "toolCallId": id, "name": name,
            "kind": kind, "status": "pending", "rawInput": input}),
        )?;
        Ok(id)
    }

    fn finish(&mut self, id: &str, ok: bool, output: &str) -> Result<(), Stop> {
        self.update(
            json!({"sessionUpdate": "tool_call_update", "toolCallId": id,
            "status": if ok { "completed" } else { "failed" }, "rawOutput": output}),
        )
    }

    /// Asks to run the call, and says whether it was allowed.
    fn allowed(&mut self, id: &str, name: &str, kind: &Value, input: Value) -> Result<bool, Stop> {
        let options = json!([{"optionId": "yes", "name": "Allow", "kind": "allow_once"},
                             {"optionId": "no", "name": "Deny", "kind": "reject_once"}]);
        self.send(
            json!({"id": format!("p-{id}"), "method": "session/request_permission", "params": {
            "sessionId": "s1", "toolCall": {"toolCallId": id, "name": name, "kind": kind,
            "status": "pending", "rawInput": input}, "options": options}}),
        )?;
        let said = self.read()?;
        Ok(said["result"]["outcome"]["optionId"].as_str() == Some("yes"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fakes::named;
    use spira_test_id::test_id;

    fn play(fake: &str, lines: &[&str], shell: Shell) -> (Result<(), Stop>, String) {
        let mut input = std::io::Cursor::new(lines.join("\n") + "\n");
        let mut out = vec![];
        let mut fake = named(fake).unwrap();
        let ended = serve(fake.as_mut(), &mut input, &mut out, shell, &|_| {});
        (ended, String::from_utf8(out).unwrap())
    }

    const PROMPT: &str =
        r#"{"id":1,"method":"session/prompt","params":{"prompt":[{"text":"go"}]}}"#;
    const ALLOW: &str =
        r#"{"id":"p","result":{"outcome":{"outcome":"selected","optionId":"yes"}}}"#;
    const DENY: &str = r#"{"id":"p","result":{"outcome":{"outcome":"selected","optionId":"no"}}}"#;

    #[test_id(t0dcdad)]
    #[test]
    fn a_vanishing_fake_stops_the_program_mid_call() {
        let ran = |_: &str| (true, String::new());
        let (ended, said) = play("dying", &[PROMPT, ALLOW, ALLOW], &ran);
        assert_eq!(ended, Err(Stop::Vanished));
        assert!(said.contains("cargo build"), "{said}");
    }

    #[test_id(tjs8gsp)]
    #[test]
    fn a_denied_command_does_not_run_and_ends_the_turn() {
        let ran = |_: &str| -> (bool, String) { panic!("ran a refused command") };
        let (ended, said) = play("good", &[PROMPT, DENY], &ran);
        assert_eq!(ended, Err(Stop::Closed));
        assert!(said.contains(r#""stopReason":"end_turn""#), "{said}");
    }

    #[test_id(t2a9pm4)]
    #[test]
    fn a_babblers_nonsense_is_written_where_a_line_should_be() {
        let ran = |_: &str| (true, String::new());
        let (_, said) = play("babbler", &[PROMPT, ALLOW], &ran);
        assert!(said.lines().any(|l| l == "}{ not an entry"), "{said}");
    }

    #[test_id(tb8p6nh)]
    #[test]
    fn the_reason_of_a_refusal_is_read_from_the_message_that_carries_it() {
        let said = "Your last command was refused: no, because. Carry on with the task from there.";
        assert_eq!(refusal_in(said).as_deref(), Some("no, because."));
        assert_eq!(refusal_in("go on"), None);
    }
}
