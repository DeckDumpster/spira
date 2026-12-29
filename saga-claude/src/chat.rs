//! A Claude Code Stop payload and the transcript it names: what the session just said in chat.

use serde_json::Value;

/// What a Stop hook is given.
#[derive(Debug, PartialEq)]
pub struct Stopping {
    pub session: String,
    pub transcript: String,
    /// The reply answers a stop hook, not him.
    pub again: bool,
}

pub fn hook_stop(payload: &str) -> Result<Stopping, String> {
    let session = crate::hook_session(payload)?;
    let v: Value =
        serde_json::from_str(payload).map_err(|e| format!("a payload that is not JSON: {e}"))?;
    Ok(Stopping {
        session,
        transcript: v
            .get("transcript_path")
            .and_then(Value::as_str)
            .filter(|p| !p.is_empty())
            .ok_or("a payload with no transcript_path")?
            .to_string(),
        again: v.get("stop_hook_active").and_then(Value::as_bool) == Some(true),
    })
}

/// The end of a transcript.
#[derive(Debug, Default, PartialEq)]
pub struct Turn {
    /// The text since the last tool result.
    pub reply: String,
    /// The transcript's id of the reply's last message.
    pub reply_id: String,
    /// What the turn's tools printed.
    pub results: Vec<String>,
}

pub fn last_turn(transcript: &str) -> Turn {
    let mut turn = Turn::default();
    let mut said: Vec<&str> = Vec::new();
    let mut replying = true;
    let lines: Vec<Value> = transcript
        .lines()
        .rev()
        .filter_map(|l| serde_json::from_str(l).ok())
        .take_while(|v: &Value| !ends_a_turn(v))
        .collect();
    for v in &lines {
        if v["isSidechain"].as_bool() == Some(true) {
            continue;
        }
        let content = &v["message"]["content"];
        match v["type"].as_str() {
            Some("user") => {
                replying = false;
                for block in content.as_array().into_iter().flatten() {
                    turn.results.push(text_of(&block["content"]));
                }
            }
            Some("assistant") if replying => {
                for block in content.as_array().into_iter().flatten().rev() {
                    if let Some(text) = block["text"].as_str() {
                        if turn.reply_id.is_empty() {
                            turn.reply_id = v["uuid"].as_str().unwrap_or_default().to_string();
                        }
                        said.push(text);
                    }
                }
            }
            _ => {}
        }
    }
    said.reverse();
    turn.reply = said.join("\n");
    turn
}

/// A prompt, or the mark an earlier stop left.
fn ends_a_turn(v: &Value) -> bool {
    match v["type"].as_str() {
        Some("system") => matches!(
            v["subtype"].as_str(),
            Some("stop_hook_summary" | "turn_duration")
        ),
        Some("user") => {
            v["isSidechain"].as_bool() != Some(true)
                && !v["message"]["content"]
                    .as_array()
                    .is_some_and(|c| c.iter().any(|b| b["type"] == "tool_result"))
        }
        _ => false,
    }
}

fn text_of(content: &Value) -> String {
    match content {
        Value::String(s) => s.clone(),
        Value::Array(blocks) => blocks
            .iter()
            .filter_map(|b| b["text"].as_str())
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use spira_test_id::test_id;

    #[test_id(tcj5k2p)]
    #[test]
    fn the_last_turn_is_the_text_after_its_last_tool_result_and_what_its_tools_printed() {
        let t = [
            r#"{"type":"assistant","uuid":"a0","message":{"content":[{"type":"text","text":"earlier"}]}}"#,
            r#"{"type":"user","message":{"content":"go on"}}"#,
            r#"{"type":"assistant","uuid":"a1","message":{"content":[{"type":"text","text":"looking"}]}}"#,
            r#"{"type":"user","message":{"content":[{"type":"tool_result","content":[{"type":"text","text":"printed"}]}]}}"#,
            r#"{"type":"assistant","uuid":"a2","message":{"content":[{"type":"text","text":"one"}]}}"#,
            r#"{"type":"assistant","isSidechain":true,"uuid":"s","message":{"content":[{"type":"text","text":"sub"}]}}"#,
            r#"{"type":"assistant","uuid":"a3","message":{"content":[{"type":"text","text":"two"}]}}"#,
        ]
        .join("\n");
        assert_eq!(
            last_turn(&t),
            Turn {
                reply: "one\ntwo".into(),
                reply_id: "a3".into(),
                results: vec!["printed".into()],
            }
        );
        let stopped = format!("{t}\n{}", r#"{"type":"system","subtype":"turn_duration"}"#);
        assert_eq!(last_turn(&stopped), Turn::default());
    }

    #[test_id(tq8m4wd)]
    #[test]
    fn a_stop_payload_names_its_session_and_transcript_or_says_what_is_missing() {
        let p = r#"{"session_id":"s","transcript_path":"t","stop_hook_active":true}"#;
        assert_eq!(
            hook_stop(p),
            Ok(Stopping {
                session: "s".into(),
                transcript: "t".into(),
                again: true
            })
        );
        assert!(hook_stop(r#"{"session_id":"s"}"#)
            .unwrap_err()
            .contains("transcript_path"));
    }
}
