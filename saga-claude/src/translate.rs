//! Claude Code's event stream, a line at a time, as saga entries.

use saga::{
    Body, Busy, Declares, Entry, Kind, Outcome, Sort, Speaker, Spent, Told, Told2Agent, Why,
    VERSION,
};
use serde_json::Value;
use std::path::Path;

pub const TOOL: &str = "claude-code";

/// A sign of life is written at most this often; a change of model request is always written.
const BUSY_EVERY_MS: i64 = 200;

/// The refusal texts Claude Code gives when the account, not the work, ended the turn.
const LIMIT_TEXT: [&str; 3] = ["hit your session limit", "usage limit", "rate limit"];

fn declares() -> Declares {
    Declares {
        asks_about: vec![Kind::Edit, Kind::Execute, Kind::Fetch],
        refusal_carries_reason: true,
        mid_session_messages: "a hook after each call".to_string(),
        resumes: true,
        exit_codes: false,
        needs_box: false,
    }
}

#[derive(Default)]
pub struct Translator {
    opened: bool,
    /// Decided by the first JSON line: a tool that writes its own saga is passed through.
    writes_saga: Option<bool>,
    /// The last time the output itself carried, or the clock's when it carried none.
    at: i64,
    busy: Option<(Busy, bool, i64)>,
    request: Option<(String, Option<i64>)>,
    resets_at: Option<i64>,
    /// A rejected `rate_limit_event` was read.
    rejected: bool,
}

fn str_at<'a>(v: &'a Value, k: &str) -> Option<&'a str> {
    v.get(k).and_then(Value::as_str)
}

fn number(v: Option<&Value>) -> Told<f64> {
    Told::of(v.and_then(Value::as_f64))
}

/// Python truthiness, which is how `run_in_background` has always been read.
pub(crate) fn truthy(v: Option<&Value>) -> bool {
    match v {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_f64().is_some_and(|f| f != 0.0),
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Array(a)) => !a.is_empty(),
        Some(Value::Object(o)) => !o.is_empty(),
    }
}

pub(crate) fn kind_of(name: &str) -> Kind {
    match name {
        "Read" => Kind::Read,
        "Edit" | "Write" | "MultiEdit" | "NotebookEdit" => Kind::Edit,
        "Bash" => Kind::Execute,
        "Grep" | "Glob" => Kind::Search,
        "WebFetch" | "WebSearch" => Kind::Fetch,
        _ => Kind::Other,
    }
}

fn output_text(content: Option<&Value>) -> String {
    match content {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Array(a)) => a
            .iter()
            .map(|b| str_at(b, "text").map_or_else(|| b.to_string(), str::to_string))
            .collect::<Vec<_>>()
            .join(" "),
        Some(Value::Null) | None => String::new(),
        Some(v) => v.to_string(),
    }
}

/// What a hook's answer told the agent, if it told it anything Spira records.
fn hook_said(e: &Value) -> Option<(Told2Agent, String)> {
    let refusal = |why: &str| {
        let kind = if why.starts_with("Amendment ") {
            Told2Agent::Amendment
        } else {
            Told2Agent::Refusal
        };
        (kind, why.to_string())
    };
    if e.get("exit_code").and_then(Value::as_i64) == Some(2) {
        return Some(refusal(str_at(e, "stderr")?.trim()));
    }
    let said: Value = serde_json::from_str(str_at(e, "stdout")?.trim()).ok()?;
    if str_at(&said, "decision") == Some("block") {
        return Some(refusal(str_at(&said, "reason").unwrap_or("")));
    }
    let out = said.get("hookSpecificOutput")?;
    if str_at(out, "permissionDecision") == Some("deny") {
        return Some(refusal(
            str_at(out, "permissionDecisionReason").unwrap_or(""),
        ));
    }
    str_at(out, "additionalContext")
        .filter(|c| c.starts_with("Message from "))
        .map(|c| (Told2Agent::Mail, c.to_string()))
}

impl Translator {
    /// The header of a saga whose tool has not yet said anything about itself.
    pub fn open(&mut self, now: i64) -> Vec<Entry> {
        if self.opened {
            return Vec::new();
        }
        self.opened = true;
        self.at = self.at.max(now);
        vec![self.entry(Body::SessionOpened {
            version: VERSION,
            tool: TOOL.to_string(),
            model: Told::Not,
            session: Told::Not,
            declares: declares(),
        })]
    }

    fn writes_saga(&mut self, first: &Value) -> bool {
        *self
            .writes_saga
            .get_or_insert_with(|| str_at(first, "entry") == Some("session_opened"))
    }

    /// What one line of output adds to the saga file. From a tool that writes its own saga an
    /// object is kept as it came, so that what cannot be read is refused by the reader naming it.
    pub fn written(&mut self, line: &str, now: i64) -> String {
        let text = line.trim();
        if text.starts_with('{') {
            let first = serde_json::from_str::<Value>(text).unwrap_or(Value::Null);
            if self.writes_saga(&first) {
                self.opened = true;
                return format!("{text}\n");
            }
        }
        self.line(line, now).iter().map(Entry::line).collect()
    }

    fn entry(&self, body: Body) -> Entry {
        Entry::new(self.at, body)
    }

    /// The entries one line of output makes. `now` stamps what the output does not.
    pub fn line(&mut self, line: &str, now: i64) -> Vec<Entry> {
        let line = line.trim();
        if line.is_empty() {
            return Vec::new();
        }
        let json = line
            .starts_with('{')
            .then(|| serde_json::from_str::<Value>(line).ok())
            .flatten();
        let Some(e) = json else {
            self.at = self.at.max(now);
            return self.busy(Busy::Model, true);
        };
        if self.writes_saga(&e) {
            self.opened = true;
            self.at = self.at.max(now);
            return match Entry::parse(line) {
                Ok(entry) => vec![entry],
                Err(_) => self.busy(Busy::Model, true),
            };
        }
        let stamp = str_at(&e, "written_at")
            .or_else(|| str_at(&e, "timestamp"))
            .and_then(saga::time::parse_ms);
        self.at = stamp.unwrap_or_else(|| self.at.max(now));
        match str_at(&e, "type") {
            Some("system") if str_at(&e, "subtype") == Some("init") => self.init(&e),
            Some("system") if str_at(&e, "subtype") == Some("hook_response") => {
                match hook_said(&e) {
                    Some((kind, text)) => self.after_header(Body::FromSpira { kind, text }),
                    None => self.busy(Busy::Model, true),
                }
            }
            Some("assistant") => self.assistant(&e),
            Some("user") => self.user(&e),
            Some("result") => self.result(&e),
            Some("rate_limit_event") => self.rate_limit(&e),
            Some("tool_progress") => {
                let beat = e.get("heartbeat") == Some(&Value::Bool(true));
                self.busy(Busy::Command, !beat)
            }
            _ => self.busy(Busy::Model, true),
        }
    }

    fn after_header(&mut self, body: Body) -> Vec<Entry> {
        let mut out = self.open(self.at);
        out.push(self.entry(body));
        out
    }

    fn busy(&mut self, busy: Busy, moved: bool) -> Vec<Entry> {
        let mut out = self.open(self.at);
        let recent = self
            .busy
            .is_some_and(|(b, m, at)| b == busy && m == moved && self.at - at < BUSY_EVERY_MS);
        if !recent {
            self.busy = Some((busy, moved, self.at));
            out.push(self.entry(Body::StillWorking {
                busy,
                moved,
                request: Told::Not,
                context_tokens: Told::Not,
            }));
        }
        out
    }

    fn init(&mut self, e: &Value) -> Vec<Entry> {
        self.opened = true;
        let model =
            str_at(e, "model").or_else(|| e.get("message").and_then(|m| str_at(m, "model")));
        vec![self.entry(Body::SessionOpened {
            version: VERSION,
            tool: TOOL.to_string(),
            model: Told::of(model.map(str::to_string)),
            session: Told::of(str_at(e, "session_id").map(str::to_string)),
            declares: declares(),
        })]
    }

    fn assistant(&mut self, e: &Value) -> Vec<Entry> {
        let mut out = self.open(self.at);
        let msg = e.get("message");
        let speaker = speaker_of(e);
        let id = msg.and_then(|m| str_at(m, "id")).unwrap_or("").to_string();
        let context = msg
            .and_then(|m| m.get("usage"))
            .filter(|u| u.is_object())
            .map(|u| {
                let n = |k: &str| u.get(k).and_then(Value::as_f64).unwrap_or(0.0);
                (n("input_tokens")
                    + n("cache_creation_input_tokens")
                    + n("cache_read_input_tokens")) as i64
            });
        let request = (id, context);
        if self.request.as_ref() != Some(&request) {
            out.push(self.entry(Body::StillWorking {
                busy: Busy::Model,
                moved: true,
                request: Told::of(Some(request.0.clone()).filter(|i| !i.is_empty())),
                context_tokens: Told::of(context),
            }));
            self.request = Some(request);
        }
        let content = content_of(e);
        for c in content {
            match str_at(c, "type") {
                Some("text") => {
                    let text = str_at(c, "text").unwrap_or("").to_string();
                    if !text.trim().is_empty() {
                        out.push(self.entry(Body::Message {
                            speaker,
                            sort: Sort::Said,
                            text,
                        }));
                    }
                }
                Some("thinking") => {
                    let text = str_at(c, "thinking").unwrap_or("").to_string();
                    if !text.trim().is_empty() {
                        out.push(self.entry(Body::Message {
                            speaker,
                            sort: Sort::Thinking,
                            text,
                        }));
                    }
                }
                Some("tool_use") => {
                    let input = c.get("input").cloned().unwrap_or(Value::Null);
                    let name = str_at(c, "name").unwrap_or("?").to_string();
                    out.push(self.entry(Body::CallStarted {
                        id: str_at(c, "id").unwrap_or("").to_string(),
                        kind: kind_of(&name),
                        background: Told::Full(truthy(input.get("run_in_background"))),
                        name,
                        input,
                        speaker,
                    }));
                }
                _ => {}
            }
        }
        out
    }

    fn user(&mut self, e: &Value) -> Vec<Entry> {
        let mut out = self.open(self.at);
        let meta = e.get("tool_result_meta").and_then(Value::as_array);
        for c in content_of(e) {
            if str_at(c, "type") != Some("tool_result") {
                continue;
            }
            let id = str_at(c, "tool_use_id").unwrap_or("").to_string();
            let refused = meta.into_iter().flatten().any(|m| {
                str_at(m, "id") == Some(&id)
                    && (m.get("refused_by").is_some()
                        || m.pointer("/permission_decision/decision")
                            .and_then(Value::as_str)
                            == Some("reject"))
            });
            let outcome = if refused {
                Outcome::Refused
            } else if c.get("is_error") == Some(&Value::Bool(true)) {
                Outcome::Failed
            } else {
                Outcome::Done
            };
            out.push(self.entry(Body::CallEnded {
                id,
                outcome,
                exit: Told::Not,
                output: Told::Full(output_text(c.get("content"))),
            }));
        }
        if out.is_empty() {
            return self.busy(Busy::Model, true);
        }
        out
    }

    fn rate_limit(&mut self, e: &Value) -> Vec<Entry> {
        let info = e.get("rate_limit_info");
        if info.and_then(|i| str_at(i, "status")) != Some("rejected") {
            return self.busy(Busy::Model, true);
        }
        let resets = info.and_then(|i| i.get("resetsAt")).and_then(Value::as_i64);
        self.resets_at = self.resets_at.max(resets);
        self.rejected = true;
        self.after_header(Body::TurnEnded {
            outcome: Outcome::Refused,
            why: Why::AccountRefused {
                resets_at: Told::of(resets),
            },
            label: Told::Not,
            detail: Told::Not,
            spent: None,
        })
    }

    fn result(&mut self, e: &Value) -> Vec<Entry> {
        let is_error = e.get("is_error") == Some(&Value::Bool(true));
        let detail = str_at(e, "result");
        let status = e.get("api_error_status");
        let api_refused = match status {
            Some(Value::Null) => false,
            Some(_) => true,
            None => str_at(e, "error") == Some("rate_limit"),
        };
        let limited = is_error
            && detail.is_some_and(|d| {
                let d = d.to_lowercase();
                LIMIT_TEXT.iter().any(|t| d.contains(t))
            });
        let status = status.and_then(Value::as_i64);
        let why = if limited || (self.rejected && status == Some(429)) {
            Why::AccountRefused {
                resets_at: Told::of(self.resets_at),
            }
        } else if api_refused {
            Why::ApiError {
                status: Told::of(status),
            }
        } else if str_at(e, "subtype") == Some("error_max_turns") {
            Why::Limit
        } else if is_error {
            Why::Error
        } else {
            Why::Finished
        };
        let outcome = if api_refused {
            Outcome::Refused
        } else if is_error {
            Outcome::Failed
        } else {
            Outcome::Done
        };
        let usage = e.get("usage").filter(|u| u.is_object());
        let used = |k: &str| number(usage.and_then(|u| u.get(k)));
        let spent = Spent {
            duration_ms: number(e.get("duration_ms")),
            api_ms_total: number(e.get("duration_api_ms")),
            model_turns: number(e.get("num_turns")),
            input_tokens: used("input_tokens"),
            cache_read_tokens: used("cache_read_input_tokens"),
            output_tokens: used("output_tokens"),
            thinking_tokens: number(
                usage.and_then(|u| u.pointer("/output_tokens_details/thinking_tokens")),
            ),
            cost_usd_total: number(e.get("total_cost_usd")),
        };
        self.after_header(Body::TurnEnded {
            outcome,
            why,
            label: Told::of(str_at(e, "subtype").map(str::to_string)),
            detail: Told::of(detail.map(str::to_string)),
            spent: Some(spent),
        })
    }
}

fn content_of(e: &Value) -> &[Value] {
    e.get("message")
        .and_then(|m| m.get("content"))
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default()
}

fn speaker_of(e: &Value) -> Speaker {
    match e.get("parent_tool_use_id") {
        None | Some(Value::Null) => Speaker::Agent,
        Some(_) => Speaker::SubAgent,
    }
}

/// A whole file of Claude Code's output, or of a session file it keeps, as saga entries.
pub fn translate_file(path: &Path) -> std::io::Result<Vec<Entry>> {
    Ok(translate(&String::from_utf8_lossy(&std::fs::read(path)?)))
}

/// The entries of a whole output; what carries no time of its own is stamped 0.
pub fn translate(text: &str) -> Vec<Entry> {
    let mut t = Translator::default();
    text.lines().flat_map(|l| t.line(l, 0)).collect()
}

#[cfg(test)]
mod recorded {
    use super::translate;
    use spira_test_id::test_id;

    macro_rules! session {
        ($name:literal) => {
            (
                $name,
                include_str!(concat!("../tests/fixtures/claude/", $name, ".stream")),
                include_str!(concat!("../tests/fixtures/claude/", $name, ".saga")),
            )
        };
    }

    #[test_id(tw9jekd)]
    #[test]
    fn each_recorded_session_translates_to_the_saga_committed_beside_it() {
        for (name, stream, saga) in [
            session!("done"),
            session!("fence-refused"),
            session!("stopped"),
            session!("silent"),
            session!("unfinished"),
            session!("account-refused"),
        ] {
            let written: String = translate(stream).iter().map(saga::Entry::line).collect();
            assert_eq!(written, saga, "{name}");
        }
    }
}

#[cfg(test)]
mod judged {
    use super::*;
    use spira_test_id::test_id;

    fn whys(line: &str) -> Vec<Why> {
        translate(line)
            .into_iter()
            .filter_map(|e| match e.body {
                Body::TurnEnded { why, .. } => Some(why),
                _ => None,
            })
            .collect()
    }

    #[test_id(t6bhgb3)]
    #[test]
    fn a_429_that_names_no_limit_does_not_pause_the_account() {
        let line =
            r#"{"type":"result","subtype":"success","is_error":true,"api_error_status":429}"#;
        assert_eq!(
            whys(line),
            [Why::ApiError {
                status: Told::Full(429)
            }]
        );
    }

    #[test_id(tnpxwjz)]
    #[test]
    fn a_tools_own_saga_is_kept_as_it_wrote_it_for_the_readers_to_refuse() {
        for first in [
            saga::make::opened(),
            saga::make::opened().replace("\"version\":1", "\"version\":2"),
        ] {
            let mut t = Translator::default();
            let lines = [first.trim_end(), "{\"entry\":\"not one\"}"];
            let written: String = lines.iter().map(|l| t.written(l, 7)).collect();
            assert_eq!(written, format!("{}\n{}\n", lines[0], lines[1]));
        }
    }
}
