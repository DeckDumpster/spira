//! The session transcript, read as JSON records. A phrase is looked for in an assistant text
//! block, never anywhere in the file: the session's own tool output carries this program's text.

use std::path::Path;

pub const CONFIRMED: &str = "Handoff confirmed:";

fn texts(row: &serde_json::Value) -> Vec<String> {
    let Some(content) = row.get("message").and_then(|m| m.get("content")) else {
        return Vec::new();
    };
    match content {
        serde_json::Value::String(s) => vec![s.clone()],
        serde_json::Value::Array(blocks) => blocks
            .iter()
            .filter(|b| b.get("type").and_then(|t| t.as_str()) == Some("text"))
            .filter_map(|b| b.get("text").and_then(|t| t.as_str()).map(str::to_string))
            .collect(),
        _ => Vec::new(),
    }
}

/// The new session's confirmation line, once an assistant turn opens with it.
pub fn confirmation(path: &Path) -> Option<String> {
    let text = std::fs::read_to_string(path).ok()?;
    text.lines()
        .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
        .filter(|row| row.get("type").and_then(|t| t.as_str()) == Some("assistant"))
        .flat_map(|row| texts(&row))
        .find(|t| t.trim_start().starts_with(CONFIRMED))
        .map(|t| t.trim().chars().take(600).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(dir: &testkit::TempDir, rows: &[serde_json::Value]) -> std::path::PathBuf {
        let p = dir.join("t.jsonl");
        let body: Vec<String> = rows.iter().map(|r| r.to_string()).collect();
        std::fs::write(&p, body.join("\n")).unwrap();
        p
    }

    // covers: UC-operator-launchers-11
    #[test_id(tuw6ag0)]
    #[test]
    fn only_an_assistant_turn_that_opens_with_the_phrase_confirms() {
        let dir = testkit::TempDir::new("transcript");
        let said = |role: &str, t: &str| serde_json::json!({"type": role, "message": {"content": [{"type": "text", "text": t}]}});
        let quoted = write(
            &dir,
            &[
                said("user", "Handoff confirmed: reading"),
                said("assistant", "I saw `Handoff confirmed:` in the file"),
                serde_json::json!({"type": "assistant", "message": {"content": [{"type": "tool_use", "input": {"command": "grep 'Handoff confirmed:'"}}]}}),
            ],
        );
        assert_eq!(confirmation(&quoted), None);
        let real = write(
            &dir,
            &[said("assistant", "  Handoff confirmed: new session up")],
        );
        assert_eq!(
            confirmation(&real).as_deref(),
            Some("Handoff confirmed: new session up")
        );
    }
}
