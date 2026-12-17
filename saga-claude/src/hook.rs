//! Claude Code's PreToolUse payload as the call a fence judges.

use crate::translate::{kind_of, truthy};
use saga::{Call, Speaker, Told};
use serde_json::Value;

/// The call in a hook's stdin; `Err` names what of it cannot be read.
pub fn hook_call(payload: &str) -> Result<Call, String> {
    if payload.trim().is_empty() {
        return Err("an empty input: no call to judge".into());
    }
    let v: Value =
        serde_json::from_str(payload).map_err(|e| format!("a payload that is not JSON: {e}"))?;
    let text = |k: &str| v.get(k).and_then(Value::as_str).map(str::to_string);
    let name = text("tool_name")
        .filter(|n| !n.is_empty())
        .ok_or("a payload with no tool_name")?;
    let input = v
        .get("tool_input")
        .and_then(Value::as_object)
        .ok_or_else(|| format!("a `{name}` call with no tool_input"))?;
    Ok(Call {
        at: 0,
        work_tree: text("cwd"),
        session: text("session_id"),
        id: text("tool_use_id").unwrap_or_default(),
        kind: kind_of(&name),
        background: Told::Full(truthy(input.get("run_in_background"))),
        name,
        input: input.clone(),
        speaker: Speaker::Agent,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use saga::Kind;
    use spira_test_id::test_id;

    #[test_id(t0i5ijy)]
    #[test]
    fn a_payload_is_the_call_it_holds_and_a_broken_one_is_refused_by_name() {
        let c = hook_call(
            r#"{"tool_name":"Bash","cwd":"/w","tool_input":{"command":"ls","run_in_background":true}}"#,
        )
        .unwrap();
        assert_eq!((c.kind, &c.background), (Kind::Execute, &Told::Full(true)));
        assert_eq!(Call::read(&c.line()), Ok(c));
        for (payload, why) in [
            ("", "empty"),
            ("{", "not JSON"),
            (r#"{"tool_input":{}}"#, "tool_name"),
            (r#"{"tool_name":"Bash"}"#, "tool_input"),
        ] {
            let e = hook_call(payload).unwrap_err();
            assert!(e.contains(why), "{payload}: {e}");
        }
    }
}
