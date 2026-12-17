//! The tool's session updates as saga entries. A message said a chunk at a time is one entry,
//! written when something else happens.

use std::collections::{BTreeMap, BTreeSet};

use saga::{Body, Busy, Entry, Kind, Outcome, Sort, Speaker, Spent, Told, Why};
use serde_json::{json, Map, Value};

#[derive(Default)]
pub(crate) struct Translator {
    out: Vec<Entry>,
    saying: Option<(Sort, String)>,
    pub at: i64,
    /// Every call announced, by id.
    calls: BTreeMap<String, Announced>,
    pub refused: BTreeSet<String>,
    printed: BTreeMap<String, String>,
}

#[derive(Clone)]
pub(crate) struct Announced {
    pub kind: Kind,
    pub name: String,
    pub input: Map<String, Value>,
}

/// The call a `tool_call` or a permission request describes; what it leaves out is taken from
/// what was announced before.
pub(crate) fn described(u: &Value, before: Option<&Announced>) -> Announced {
    let kind = serde_json::from_value(u["kind"].clone())
        .ok()
        .or(before.map(|b| b.kind))
        .unwrap_or(Kind::Other);
    let name = u["name"]
        .as_str()
        .map(str::to_string)
        .or_else(|| before.map(|b| b.name.clone()))
        .or_else(|| u["title"].as_str().map(str::to_string))
        .unwrap_or_default();
    let input = u["rawInput"]
        .as_object()
        .cloned()
        .or_else(|| located(&u["locations"]))
        .or_else(|| before.map(|b| b.input.clone()))
        .unwrap_or_default();
    Announced { kind, name, input }
}

/// The input of a call told only by the files it touches; every one of them is named.
fn located(locations: &Value) -> Option<Map<String, Value>> {
    let mut paths = locations.as_array()?.iter().map(|l| l["path"].clone());
    let mut input = Map::new();
    input.insert("path".into(), paths.next()?);
    let rest: Map<String, Value> = paths
        .filter_map(|p| Some((p.as_str()?.to_string(), json!({}))))
        .collect();
    if !rest.is_empty() {
        input.insert("changes".into(), rest.into());
    }
    Some(input)
}

impl Translator {
    pub fn put(&mut self, body: Body) {
        self.flush();
        self.out.push(Entry::new(self.at, body));
    }

    pub fn flush(&mut self) {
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

    pub fn drain(&mut self) -> Vec<Entry> {
        std::mem::take(&mut self.out)
    }

    pub fn announced(&self, id: &str) -> Option<&Announced> {
        self.calls.get(id)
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

    pub fn update(&mut self, u: &Value) {
        let said = u["content"]["text"].as_str().unwrap_or("");
        match u["sessionUpdate"].as_str() {
            Some("agent_message_chunk") => self.chunk(Sort::Said, said),
            Some("agent_thought_chunk") => self.chunk(Sort::Thinking, said),
            Some("plan") => self.put(Body::Message {
                speaker: Speaker::Agent,
                sort: Sort::Plan,
                text: u["entries"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|e| e["content"].as_str())
                    .collect::<Vec<_>>()
                    .join("\n"),
            }),
            Some("usage_update") => self.put(Body::StillWorking {
                busy: Busy::Model,
                moved: true,
                request: Told::Not,
                context_tokens: Told::of(u["used"].as_i64()),
            }),
            Some("tool_call") => {
                self.started(u);
                self.ended(u);
            }
            Some("tool_call_update") => self.ended(u),
            _ => {}
        }
    }

    /// Writes the call-started entry, once.
    pub fn started(&mut self, u: &Value) {
        let id = u["toolCallId"].as_str().unwrap_or("").to_string();
        if self.calls.contains_key(&id) {
            return;
        }
        let call = described(u, None);
        self.calls.insert(id.clone(), call.clone());
        self.put(Body::CallStarted {
            id,
            kind: call.kind,
            name: call.name,
            input: Value::Object(call.input),
            background: Told::Not,
            speaker: Speaker::Agent,
        });
    }

    fn ended(&mut self, u: &Value) {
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

    pub fn turn_ended(&mut self, reason: &str, usage: &Value) {
        let (outcome, why) = match reason {
            "end_turn" => (Outcome::Done, Why::Finished),
            "cancelled" => (Outcome::Stopped, Why::Cancelled),
            "max_tokens" | "max_turn_requests" => (Outcome::Failed, Why::Limit),
            "refusal" => (Outcome::Refused, Why::Error),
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
