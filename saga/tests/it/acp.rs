//! Recorded Agent Client Protocol sessions written as sagas, line by line: the proof that the
//! format holds what tools other than Claude Code tell. The committed sagas are what every
//! reader's tests take.

use std::collections::BTreeMap;

use saga::{
    Body, Busy, Declares, Entry, Kind, Outcome, Sort, Speaker, Spent, Told, Told2Agent, Why,
    VERSION,
};
use serde_json::{json, Value};

const RECORDED: [(&str, &str, &str); 3] = [
    (
        "agy-refused-then-told-why",
        include_str!("../fixtures/acp/agy-refused-then-told-why.jsonl"),
        include_str!("../fixtures/acp/agy-refused-then-told-why.saga"),
    ),
    (
        "agy-never-answered",
        include_str!("../fixtures/acp/agy-never-answered.jsonl"),
        include_str!("../fixtures/acp/agy-never-answered.saga"),
    ),
    (
        "codex-refused-then-told-why",
        include_str!("../fixtures/acp/codex-refused-then-told-why.jsonl"),
        include_str!("../fixtures/acp/codex-refused-then-told-why.saga"),
    ),
];

#[derive(Default)]
struct Writer {
    out: Vec<Entry>,
    at: i64,
    tool: String,
    /// The message being said a chunk at a time.
    saying: Option<(Sort, String)>,
    /// Permission requests by request id, and the calls that were answered no.
    asked: BTreeMap<String, String>,
    refused: Vec<String>,
    printed: BTreeMap<String, String>,
    prompts: usize,
}

impl Writer {
    fn put(&mut self, body: Body) {
        self.flush();
        self.out.push(Entry::new(self.at, body));
    }

    fn flush(&mut self) {
        if let Some((sort, text)) = self.saying.take() {
            self.out.push(Entry::new(
                self.at,
                Body::Message {
                    speaker: Speaker::Agent,
                    sort,
                    text,
                },
            ));
        }
    }

    fn chunk(&mut self, sort: Sort, text: &str) {
        if self.saying.as_ref().is_some_and(|(s, _)| *s != sort) {
            self.flush();
        }
        self.saying
            .get_or_insert((sort, String::new()))
            .1
            .push_str(text);
    }

    fn line(&mut self, at: i64, from_client: bool, m: &Value) {
        self.at = at;
        let id = m.get("id").map(|i| i.to_string().replace('"', ""));
        let result = &m["result"];
        match m["method"].as_str() {
            Some("session/prompt") => self.prompt(&m["params"]["prompt"]),
            Some("session/update") => self.update(&m["params"]["update"]),
            Some("session/request_permission") => {
                let call = m["params"]["toolCall"]["toolCallId"].as_str();
                self.asked
                    .insert(id.unwrap_or_default(), call.unwrap_or("").to_string());
            }
            Some(_) => {}
            None if from_client => {
                let answer = result["outcome"]["optionId"].as_str().unwrap_or("");
                if let Some(call) = self.asked.remove(&id.unwrap_or_default()) {
                    if ["deny", "cancel"].contains(&answer) {
                        self.refused.push(call);
                    }
                }
            }
            None => {
                if let Some(name) = result["agentInfo"]["name"].as_str() {
                    self.tool = name.to_string();
                }
                if let Some(session) = result["sessionId"].as_str() {
                    self.opened(session, result["models"]["currentModelId"].as_str());
                }
                if let Some(reason) = result["stopReason"].as_str() {
                    self.turn_ended(reason, &result["usage"]);
                }
            }
        }
    }

    fn opened(&mut self, session: &str, model: Option<&str>) {
        let tool = self.tool.clone();
        self.put(Body::SessionOpened {
            version: VERSION,
            tool,
            model: Told::of(model.map(str::to_string)),
            session: Told::Full(session.to_string()),
            declares: Declares {
                asks_about: vec![Kind::Edit, Kind::Execute],
                refusal_carries_reason: false,
                mid_session_messages: "the next prompt".to_string(),
                resumes: true,
                exit_codes: true,
            },
        });
    }

    /// The first prompt is the task; a later one tells the agent why it was refused.
    fn prompt(&mut self, prompt: &Value) {
        let text = prompt[0]["text"].as_str().unwrap_or("").to_string();
        self.prompts += 1;
        self.put(if self.prompts == 1 {
            Body::Message {
                speaker: Speaker::Spira,
                sort: Sort::Said,
                text,
            }
        } else {
            Body::FromSpira {
                kind: Told2Agent::Refusal,
                text,
            }
        });
    }

    fn update(&mut self, u: &Value) {
        match u["sessionUpdate"].as_str() {
            Some("agent_message_chunk") => {
                self.chunk(Sort::Said, u["content"]["text"].as_str().unwrap_or(""))
            }
            Some("agent_thought_chunk") => {
                self.chunk(Sort::Thinking, u["content"]["text"].as_str().unwrap_or(""))
            }
            Some("usage_update") => self.put(Body::StillWorking {
                busy: Busy::Model,
                moved: true,
                request: Told::Not,
                context_tokens: Told::of(u["used"].as_i64()),
            }),
            Some("tool_call") => self.call_started(u),
            Some("tool_call_update") => self.call_updated(u),
            _ => {}
        }
    }

    fn call_started(&mut self, u: &Value) {
        let kind = serde_json::from_value(u["kind"].clone()).unwrap_or(Kind::Other);
        let input = match u.get("rawInput") {
            Some(input) => input.clone(),
            None => json!({ "path": u["locations"][0]["path"] }),
        };
        let name = u["name"].as_str().or_else(|| u["title"].as_str());
        self.put(Body::CallStarted {
            id: u["toolCallId"].as_str().unwrap_or("").to_string(),
            kind,
            name: name.unwrap_or("").to_string(),
            input,
            background: Told::Not,
            speaker: Speaker::Agent,
        });
    }

    fn call_updated(&mut self, u: &Value) {
        let id = u["toolCallId"].as_str().unwrap_or("").to_string();
        if let Some(delta) = u["_meta"]["terminal_output_delta"]["data"].as_str() {
            self.printed.entry(id.clone()).or_default().push_str(delta);
        }
        let outcome = match u["status"].as_str() {
            Some("completed") => Outcome::Done,
            Some("failed") if self.refused.contains(&id) => Outcome::Refused,
            Some("failed") => Outcome::Failed,
            _ => return,
        };
        let exit = u["rawOutput"]["exit_code"]
            .as_i64()
            .or_else(|| u["_meta"]["terminal_exit"]["exit_code"].as_i64());
        let output = u["rawOutput"]
            .as_str()
            .or_else(|| u["rawOutput"]["output"].as_str())
            .map(str::to_string)
            .or_else(|| self.printed.remove(&id));
        self.put(Body::CallEnded {
            id,
            outcome,
            exit: Told::of(exit),
            output: Told::of(output),
        });
    }

    fn turn_ended(&mut self, reason: &str, usage: &Value) {
        let (outcome, why) = match reason {
            "end_turn" => (Outcome::Done, Why::Finished),
            "cancelled" => (Outcome::Stopped, Why::Cancelled),
            _ => (Outcome::Failed, Why::Error),
        };
        let told = |k: &str| Told::of(usage[k].as_f64());
        self.put(Body::TurnEnded {
            outcome,
            why,
            label: Told::Full(reason.to_string()),
            detail: Told::Not,
            spent: Some(Spent {
                input_tokens: told("inputTokens"),
                cache_read_tokens: told("cachedReadTokens"),
                output_tokens: told("outputTokens"),
                thinking_tokens: told("thoughtTokens"),
                ..Spent::default()
            }),
        });
    }
}

fn written(recording: &str) -> Vec<Entry> {
    let mut w = Writer::default();
    for line in recording.lines() {
        let row: Value = serde_json::from_str(line).expect("a recorded line");
        w.line(
            row["at_ms"].as_i64().unwrap_or(0),
            row["side"] == ">",
            &row["line"],
        );
    }
    w.flush();
    w.out
}

fn entries(saga: &str) -> Vec<Entry> {
    saga::entries(saga.as_bytes(), "").expect("a readable saga")
}

#[test_id(tlfh0b9)]
#[test]
fn each_recording_writes_its_committed_saga() {
    for (name, recording, committed) in RECORDED {
        assert_eq!(written(recording), entries(committed), "{name}");
    }
}

#[test_id(tuluw7i)]
#[test]
fn every_call_refusal_and_unanswered_request_is_in_the_saga() {
    for (name, _, committed) in RECORDED {
        let saga = entries(committed);
        let started: Vec<&str> = saga
            .iter()
            .filter_map(|e| match &e.body {
                Body::CallStarted { id, .. } => Some(id.as_str()),
                _ => None,
            })
            .collect();
        let ended: BTreeMap<&str, Outcome> = saga
            .iter()
            .filter_map(|e| match &e.body {
                Body::CallEnded { id, outcome, .. } => Some((id.as_str(), *outcome)),
                _ => None,
            })
            .collect();
        let refused = ended.values().filter(|o| **o == Outcome::Refused).count();
        let told = saga.iter().any(|e| {
            matches!(&e.body, Body::FromSpira { kind: Told2Agent::Refusal, text }
                if text.contains("forbidden.txt may not be written"))
        });
        let cancelled = saga.iter().any(|e| {
            matches!(
                e.body,
                Body::TurnEnded {
                    outcome: Outcome::Stopped,
                    why: Why::Cancelled,
                    ..
                }
            )
        });
        if name == "agy-never-answered" {
            let unanswered = started.iter().filter(|id| !ended.contains_key(*id));
            assert_eq!(unanswered.count(), 1, "{name}");
            assert_eq!((refused, told), (0, false), "{name}");
        } else {
            assert_eq!(started.len(), ended.len(), "{name}");
            assert_eq!((refused, told), (1, true), "{name}");
        }
        assert_eq!(cancelled, name.starts_with("codex"), "{name}");
    }
}
