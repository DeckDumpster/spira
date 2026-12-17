//! One session, from the handshake to the last turn.

use std::collections::BTreeMap;
use std::io::Write;
use std::time::Duration;

use agent_client_protocol_schema::v1::{
    ContentBlock, Implementation, InitializeRequest, InitializeResponse, NewSessionRequest,
    NewSessionResponse, PromptRequest, PromptResponse, RequestPermissionRequest,
    SetSessionModeRequest, SystemPrompt, TextContent,
};
use agent_client_protocol_schema::ProtocolVersion;
use saga::{Body, Busy, Call, Declares, Kind, Outcome, Speaker, Told, Told2Agent, Why, VERSION};
use serde::de::DeserializeOwned;
use serde::Serialize;
use serde_json::{json, Map, Value};

use crate::fences::{Fences, Verdict};
use crate::hook::{recognised, HookSocket};
use crate::inbox::{Inbox, Message};
use crate::translate::{described, Translator};
use crate::wire::{Recv, Wire};

const TICK: Duration = Duration::from_millis(200);

pub struct Setup {
    /// The tool's declared name; unset, the saga says what the tool calls itself.
    pub tool: Option<String>,
    pub task: String,
    /// The persona's instructions: ahead of the task, and the tool's session option for them.
    pub system: Option<String>,
    /// The id of the tool's session mode that asks before it edits or runs a command.
    pub ask_mode: Option<String>,
    /// The work tree as the tool sees it.
    pub cwd: String,
    /// The work tree as the fences see it.
    pub work_tree: String,
    /// The session's silence lease: a tool quiet for longer is not answering.
    pub silence: Duration,
}

/// How the session ended.
#[derive(Debug, PartialEq)]
pub enum End {
    Turns(Outcome),
    /// The tool died, fell silent or spoke nonsense.
    Harness(String),
}

/// Runs the session to its end, writing the saga to `saga` as it goes.
pub fn run(
    setup: &Setup,
    wire: &mut dyn Wire,
    fences: &dyn Fences,
    inbox: &mut dyn Inbox,
    hook: Option<HookSocket>,
    saga: &mut dyn Write,
) -> End {
    let mut s = Session {
        setup,
        wire,
        fences,
        inbox,
        hook,
        hooked: BTreeMap::new(),
        saga,
        t: Translator::default(),
        sent: 0,
        wrote_at: 0,
        opened: false,
        session: String::new(),
        tool: setup.tool.clone().unwrap_or_default(),
        resumes: false,
        refusals: Vec::new(),
    };
    match s.converse() {
        Ok(outcome) => End::Turns(outcome),
        Err(why) => {
            s.failed(&why);
            End::Harness(why)
        }
    }
}

struct Session<'a> {
    setup: &'a Setup,
    wire: &'a mut dyn Wire,
    fences: &'a dyn Fences,
    inbox: &'a mut dyn Inbox,
    /// The tool's own hook, where it has one.
    hook: Option<HookSocket>,
    /// Each call the hook asked about, by id: its arguments and the verdict.
    hooked: BTreeMap<String, (Map<String, Value>, Verdict)>,
    saga: &'a mut dyn Write,
    t: Translator,
    sent: u64,
    /// The time on the newest entry written.
    wrote_at: i64,
    opened: bool,
    session: String,
    tool: String,
    resumes: bool,
    /// Reasons the agent has not been told yet.
    refusals: Vec<String>,
}

fn params<T: Serialize>(of: &T) -> Result<Value, String> {
    serde_json::to_value(of).map_err(|e| e.to_string())
}

fn typed<T: DeserializeOwned>(what: &str, v: &Value) -> Result<T, String> {
    T::deserialize(v).map_err(|e| format!("the tool sent a {what} that is not ACP: {e}"))
}

fn block(text: &str) -> ContentBlock {
    ContentBlock::Text(TextContent::new(text))
}

impl Session<'_> {
    fn converse(&mut self) -> Result<Outcome, String> {
        self.handshake()?;
        let mut next = match &self.setup.system {
            Some(system) => format!("{system}\n\n{}", self.setup.task),
            None => self.setup.task.clone(),
        };
        let mut said = None;
        loop {
            let prompt = PromptRequest::new(self.session.clone(), vec![block(&next)]);
            let id = self.request("session/prompt", params(&prompt)?)?;
            self.t.put(match said.take() {
                None => Body::Message {
                    speaker: Speaker::Spira,
                    sort: Default::default(),
                    text: next.clone(),
                },
                Some(kind) => Body::FromSpira {
                    kind,
                    text: next.clone(),
                },
            });
            self.write()?;
            let result = self.answer("session/prompt", id)?;
            typed::<PromptResponse>("prompt response", &result)?;
            let reason = result["stopReason"].as_str().unwrap_or("").to_string();
            self.t.turn_ended(&reason, &result["usage"]);
            self.write()?;
            let outcome = match reason.as_str() {
                "end_turn" => Outcome::Done,
                "cancelled" => Outcome::Stopped,
                _ => return Ok(Outcome::Failed),
            };
            let Some((kind, text)) = self.due() else {
                return Ok(outcome);
            };
            (said, next) = (Some(kind), text);
        }
    }

    /// The message a finished turn leaves owing: the refusals' reasons, else what waits in the
    /// inbox.
    fn due(&mut self) -> Option<(Told2Agent, String)> {
        // What `work` printed during the turn is recorded, not said again. A saga that cannot
        // be written fails the next write.
        let _ = self.carry();
        let mut kind = None;
        let mut parts = Vec::new();
        for reason in std::mem::take(&mut self.refusals) {
            self.inbox.heard(&reason);
            if reason.starts_with("Amendment ") {
                kind.get_or_insert(Told2Agent::Amendment);
                parts.push(reason);
            } else {
                kind.get_or_insert(Told2Agent::Refusal);
                parts.push(format!(
                    "Your last command was refused: {reason} Carry on with the task from there."
                ));
            }
        }
        for Message { kind: k, text } in self.inbox.waiting() {
            kind.get_or_insert(k);
            parts.push(text);
        }
        Some((kind?, parts.join("\n\n---\n\n")))
    }

    fn handshake(&mut self) -> Result<(), String> {
        let hello = InitializeRequest::new(ProtocolVersion::V1)
            .client_info(Implementation::new("spira", env!("CARGO_PKG_VERSION")));
        let result = self.ask("initialize", params(&hello)?)?;
        let init: InitializeResponse = typed("initialize response", &result)?;
        self.resumes = init.agent_capabilities.load_session;
        self.tool = match &self.setup.tool {
            Some(name) => name.clone(),
            None => init.agent_info.map(|i| i.name).unwrap_or_default(),
        };

        let mut new = NewSessionRequest::new(self.setup.cwd.clone());
        if let (Some(text), Some(_)) = (
            &self.setup.system,
            &init.agent_capabilities.session_capabilities.system_prompt,
        ) {
            new = new.system_prompt(SystemPrompt::new(vec![block(text)]));
        }
        let result = self.ask("session/new", params(&new)?)?;
        typed::<NewSessionResponse>("session response", &result)?;
        let opened_at = self.t.at;
        self.session = result["sessionId"].as_str().unwrap_or("").to_string();

        let modes = &result["modes"];
        let asking = self.setup.ask_mode.as_deref().filter(|want| {
            modes["availableModes"]
                .as_array()
                .is_some_and(|a| a.iter().any(|m| m["id"].as_str() == Some(want)))
        });
        if let Some(mode) = asking.filter(|m| modes["currentModeId"].as_str() != Some(m)) {
            let set = SetSessionModeRequest::new(self.session.clone(), mode.to_string());
            self.ask("session/set_mode", params(&set)?)?;
        }
        let at = std::mem::replace(&mut self.t.at, opened_at);
        let model = result["models"]["currentModelId"].as_str();
        self.open(
            Told::of(model.map(str::to_string)),
            Told::Full(self.session.clone()),
            if asking.is_some() {
                vec![Kind::Edit, Kind::Execute]
            } else {
                Vec::new()
            },
        );
        self.t.at = at;
        self.write()
    }

    fn open(&mut self, model: Told<String>, session: Told<String>, asks_about: Vec<Kind>) {
        self.opened = true;
        self.t.put(Body::SessionOpened {
            version: VERSION,
            tool: self.tool.clone(),
            model,
            session,
            declares: Declares {
                asks_about,
                refusal_carries_reason: false,
                mid_session_messages: "the next prompt".to_string(),
                resumes: self.resumes,
                exit_codes: true,
                // ACP has no way for a tool to show it asks before every call.
                needs_box: true,
            },
        });
    }

    fn failed(&mut self, why: &str) {
        self.t.at = self.wire.now();
        if !self.opened {
            self.open(Told::Not, Told::Not, Vec::new());
        }
        self.t.put(Body::TurnEnded {
            outcome: Outcome::Failed,
            why: Why::Error,
            label: Told::Not,
            detail: Told::Full(why.to_string()),
            spent: None,
        });
        let _ = self.write();
    }

    fn write(&mut self) -> Result<(), String> {
        for e in self.t.drain() {
            self.wrote_at = e.at;
            self.saga
                .write_all(e.line().as_bytes())
                .map_err(|e| format!("the saga cannot be written: {e}"))?;
        }
        self.saga
            .flush()
            .map_err(|e| format!("the saga cannot be written: {e}"))
    }

    fn send(&mut self, message: Value) -> Result<(), String> {
        self.wire
            .send(&message.to_string())
            .map_err(|e| format!("the tool exited: {e}"))
    }

    fn request(&mut self, method: &str, params: Value) -> Result<u64, String> {
        self.sent += 1;
        let id = self.sent;
        self.send(json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}))?;
        self.t.at = self.wire.now();
        Ok(id)
    }

    fn ask(&mut self, method: &str, params: Value) -> Result<Value, String> {
        let id = self.request(method, params)?;
        self.answer(method, id)
    }

    /// Serves the tool until it answers request `id`.
    fn answer(&mut self, method: &str, id: u64) -> Result<Value, String> {
        loop {
            self.carry()?;
            self.hooked()?;
            let line = match self.wire.recv(TICK) {
                Recv::Line(l) => l,
                Recv::Closed => return Err(format!("the tool exited before answering {method}")),
                Recv::Quiet if self.wire.quiet_for() < self.setup.silence => continue,
                Recv::Quiet => {
                    return Err(format!(
                        "the tool stopped answering for {}s",
                        self.setup.silence.as_secs()
                    ))
                }
            };
            if line.trim().is_empty() {
                continue;
            }
            let not_acp = || {
                let head: String = line.trim().chars().take(200).collect();
                format!("the tool sent a line that is not ACP: {head}")
            };
            let m: Value = serde_json::from_str(line.trim()).map_err(|_| not_acp())?;
            if m["jsonrpc"].as_str() != Some("2.0") {
                return Err(not_acp());
            }
            self.t.at = self.wire.now();
            // Text that is still streaming writes nothing by itself, and a saga that stands
            // still reads as a silent session.
            if self.opened && self.t.at - self.wrote_at >= self.setup.silence.as_millis() as i64 / 6
            {
                self.t.put(Body::StillWorking {
                    busy: Busy::Model,
                    moved: true,
                    request: Told::Not,
                    context_tokens: Told::Not,
                });
            }
            match (m["method"].as_str(), m.get("id")) {
                (Some("session/update"), None) => {
                    let update = &m["params"]["update"];
                    if !update["sessionUpdate"].is_string() {
                        return Err(not_acp());
                    }
                    self.t.update(update);
                    self.judged_by_hook(update)?;
                }
                (Some("session/request_permission"), Some(asking)) => {
                    let answer = self.permission(&m["params"])?;
                    let reply = json!({"jsonrpc": "2.0", "id": asking,
                        "result": {"outcome": answer}});
                    self.send(reply)?;
                }
                (Some(_), Some(asking)) => {
                    // No file or terminal is offered, so the tool does those itself.
                    self.send(json!({"jsonrpc": "2.0", "id": asking,
                        "error": {"code": -32601, "message": "Method not found"}}))?;
                }
                (Some(_), None) => {}
                (None, Some(answered)) => {
                    if answered.as_u64() != Some(id) {
                        continue;
                    }
                    if let Some(error) = m.get("error") {
                        return Err(format!("the tool refused {method}: {error}"));
                    }
                    let result = m.get("result").cloned().ok_or_else(not_acp)?;
                    self.t.flush();
                    return Ok(result);
                }
                (None, None) => return Err(not_acp()),
            }
            self.write()?;
        }
    }

    fn carry(&mut self) -> Result<(), String> {
        let read = self.inbox.carry();
        if read.is_empty() {
            return Ok(());
        }
        self.t.at = self.wire.now();
        for Message { kind, text } in read {
            self.t.put(Body::FromSpira { kind, text });
        }
        self.write()
    }

    /// The outcome of one permission request.
    fn permission(&mut self, params: &Value) -> Result<Value, String> {
        typed::<RequestPermissionRequest>("permission request", params)?;
        let asked = &params["toolCall"];
        let id = asked["toolCallId"].as_str().unwrap_or("").to_string();
        self.t.started(asked);
        let call = described(asked, self.t.announced(&id));
        let mut by_hook = false;
        let verdict = match self.hooked.get(&id) {
            _ if asked["kind"].as_str() == Some("switch_mode") => {
                Verdict::Refuse("the session's mode is Spira's to choose.".into())
            }
            // The hook's verdict on these very arguments stands: one call is judged once.
            Some((input, verdict)) if *input == call.input => {
                by_hook = true;
                verdict.clone()
            }
            _ => self.judge(id.clone(), call.kind, call.name, call.input),
        };
        let option = |kinds: &[&str]| {
            let options = params["options"].as_array()?;
            kinds.iter().find_map(|k| {
                let found = options.iter().find(|o| o["kind"].as_str() == Some(k))?;
                found["optionId"].as_str()
            })
        };
        // Never `allow_always`: the next such call is judged too.
        let (verdict, chosen) = match (verdict, option(&["allow_once"])) {
            (Verdict::Allow, Some(o)) => (None, Some(o)),
            (Verdict::Allow, None) => (
                Some("the tool offered no way to allow this once.".to_string()),
                option(&["reject_once", "reject_always"]),
            ),
            (Verdict::Refuse(why), _) => (Some(why), option(&["reject_once", "reject_always"])),
        };
        if let Some(why) = verdict {
            self.t.refused.insert(id);
            if !by_hook {
                self.refusals.push(why);
            }
        }
        Ok(match chosen {
            Some(o) => json!({"outcome": "selected", "optionId": o}),
            None => json!({"outcome": "cancelled"}),
        })
    }

    fn judge(&self, id: String, kind: Kind, name: String, input: Map<String, Value>) -> Verdict {
        self.fences.judge(&Call {
            at: self.t.at,
            work_tree: Some(self.setup.work_tree.clone()),
            session: Some(self.session.clone()),
            id,
            kind,
            name,
            input: self.on_the_host(input),
            background: Told::Not,
            speaker: Speaker::Agent,
        })
    }

    /// Answers each call the tool's hook is waiting on.
    fn hooked(&mut self) -> Result<(), String> {
        // A saga begins with its session.
        if !self.opened {
            return Ok(());
        }
        let asks: Vec<_> = self.hook.iter().flat_map(|h| h.asks.try_iter()).collect();
        for ask in asks {
            self.t.at = self.wire.now();
            let said: Value = serde_json::from_str(&ask.line).unwrap_or_default();
            let call = &said["payload"]["toolCall"];
            let id = call["id"].as_str().unwrap_or_default().to_string();
            let name = call["name"].as_str().unwrap_or_default().to_string();
            let args = call["args"].as_object().cloned().unwrap_or_default();
            let read = if id.is_empty() {
                Err("unrecognised call: it has no id".to_string())
            } else {
                recognised(&name, &args, &said["resolved"], &self.setup.cwd)
            };
            let kind = read.as_ref().map_or(Kind::Other, |r| r.kind);
            // Every refused call is recorded, one with no id of its own too.
            let reused = self.t.announced(&id).is_some_and(|a| a.input != args);
            let entry = if id.is_empty() || reused {
                format!("{id}#{}", self.hooked.len())
            } else {
                id.clone()
            };
            self.t
                .started(&json!({"toolCallId": entry, "name": name, "kind": kind,
                "rawInput": args}));
            // On disk before the fences are asked, as for any call.
            self.write()?;
            let verdict = match read {
                Ok(read) => {
                    let mut verdict = self.judge(id.clone(), kind, name.clone(), args.clone());
                    // A link is judged by where it leads as well as by its name.
                    if let (Verdict::Allow, Some(led)) = (&verdict, read.led) {
                        verdict = self.judge(id.clone(), kind, name, led);
                    }
                    verdict
                }
                Err(why) => Verdict::Refuse(why),
            };
            let answer = match &verdict {
                Verdict::Allow => json!({"decision": "allow"}),
                Verdict::Refuse(why) => {
                    self.t.refused.insert(id.clone());
                    // The hook's answer delivers the reason: it is not said again.
                    self.inbox.heard(why);
                    let kind = if why.starts_with("Amendment ") {
                        Told2Agent::Amendment
                    } else {
                        Told2Agent::Refusal
                    };
                    self.t.put(Body::FromSpira {
                        kind,
                        text: why.clone(),
                    });
                    self.write()?;
                    json!({"decision": "deny", "reason": why})
                }
            };
            self.hooked.insert(id, (args, verdict));
            // A hook that has gone refused the call itself.
            let _ = ask.reply.send(answer.to_string());
        }
        Ok(())
    }

    /// A tool with a hook ran nothing the hook did not ask about and allow: a hook that is off or was
    /// skipped leaves the session unfenced, so it ends.
    fn judged_by_hook(&mut self, update: &Value) -> Result<(), String> {
        let id = update["toolCallId"].as_str().unwrap_or_default();
        // A call that failed with an exit code ran too.
        let ran = update["status"] == "completed"
            || update["status"] == "failed" && update["rawOutput"]["exit_code"].is_i64();
        if self.hook.is_none() || !ran {
            return Ok(());
        }
        let how = match self.hooked.get(id) {
            Some((_, Verdict::Allow)) => return Ok(()),
            Some(_) => "although its hook refused it",
            None => "without its hook asking the fences",
        };
        self.write()?;
        Err(format!("the tool ran call {id} {how}"))
    }

    /// The call's input with the tool's view of the work tree turned into the fences'.
    fn on_the_host(&self, input: Map<String, Value>) -> Map<String, Value> {
        if self.setup.cwd == self.setup.work_tree {
            return input;
        }
        input
            .into_iter()
            .map(|(k, v)| (k, moved(v, &self.setup.cwd, &self.setup.work_tree)))
            .collect()
    }
}

/// Every whole `from` path in `v`'s strings, as `to`.
fn moved(v: Value, from: &str, to: &str) -> Value {
    match v {
        Value::String(s) => {
            let mut out = String::new();
            let mut rest = s.as_str();
            while let Some(at) = rest.find(from) {
                let (head, tail) = rest.split_at(at);
                let after = &tail[from.len()..];
                let starts = head
                    .chars()
                    .next_back()
                    .is_none_or(|c| !(c.is_alphanumeric() || "._-/".contains(c)));
                let ends = after
                    .chars()
                    .next()
                    .is_none_or(|c| !(c.is_alphanumeric() || "._-".contains(c)));
                out.push_str(head);
                out.push_str(if starts && ends { to } else { from });
                rest = after;
            }
            out.push_str(rest);
            Value::String(out)
        }
        Value::Array(a) => Value::Array(a.into_iter().map(|v| moved(v, from, to)).collect()),
        Value::Object(o) => Value::Object(
            o.into_iter()
                .map(|(k, v)| (k, moved(v, from, to)))
                .collect(),
        ),
        other => other,
    }
}
