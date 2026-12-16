//! The session's own transcript, read as a saga. A phrase is looked for in what the agent said,
//! never anywhere in the file: the session's own call output carries this program's text.

use std::path::Path;

use saga::{Body, Speaker};

pub const CONFIRMED: &str = "Handoff confirmed:";

/// The new session's confirmation line, once a message of its own opens with it.
pub fn confirmation(path: &Path) -> Option<String> {
    saga_claude::translate_file(path)
        .ok()?
        .into_iter()
        .filter_map(|e| match e.body {
            Body::Message {
                speaker: Speaker::Agent | Speaker::SubAgent,
                text,
                ..
            } => Some(text),
            _ => None,
        })
        .find(|t| t.trim_start().starts_with(CONFIRMED))
        .map(|t| t.trim().chars().take(600).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(dir: &testkit::TempDir, rows: &[String]) -> std::path::PathBuf {
        let p = dir.join("t.jsonl");
        std::fs::write(&p, rows.concat()).unwrap();
        p
    }

    // covers: UC-operator-launchers-11
    #[test_id(tuw6ag0)]
    #[test]
    fn only_an_assistant_turn_that_opens_with_the_phrase_confirms() {
        let dir = testkit::TempDir::new("transcript");
        use saga_claude::lines::{assistant_call, assistant_text, call_result};
        let quoted = write(
            &dir,
            &[
                call_result("t", "Handoff confirmed: reading"),
                assistant_text("I saw `Handoff confirmed:` in the file"),
                assistant_call(
                    "t",
                    "Bash",
                    serde_json::json!({"command": "grep 'Handoff confirmed:'"}),
                ),
            ],
        );
        assert_eq!(confirmation(&quoted), None);
        let real = write(
            &dir,
            &[assistant_text("  Handoff confirmed: new session up")],
        );
        assert_eq!(
            confirmation(&real).as_deref(),
            Some("Handoff confirmed: new session up")
        );
    }
}
