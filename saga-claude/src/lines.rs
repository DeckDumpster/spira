//! Claude Code output lines, for the tests of whatever runs a session on a stand-in.

use serde_json::{json, Value};

fn line(v: Value) -> String {
    v.to_string() + "\n"
}

pub fn init(model: &str) -> String {
    line(json!({"type": "system", "subtype": "init", "model": model, "session_id": "s1"}))
}

pub fn assistant_text(text: &str) -> String {
    line(json!({"type": "assistant", "message": {"content": [{"type": "text", "text": text}]}}))
}

pub fn assistant_call(id: &str, name: &str, input: Value) -> String {
    line(json!({"type": "assistant", "message": {"content":
        [{"type": "tool_use", "id": id, "name": name, "input": input}]}}))
}

pub fn call_result(id: &str, output: &str) -> String {
    line(json!({"type": "user", "message": {"content":
        [{"type": "tool_result", "tool_use_id": id, "content": output}]}}))
}

pub fn hook_response(stdout: &str) -> String {
    line(
        json!({"type": "system", "subtype": "hook_response", "stdout": stdout, "stderr": "",
        "exit_code": 0}),
    )
}

pub fn turn_end() -> String {
    line(
        json!({"type": "result", "subtype": "success", "is_error": false, "result": "done",
        "duration_ms": 100, "num_turns": 1, "total_cost_usd": 0}),
    )
}

/// A usage report written at `written_at`: `(utilization, resets_at)` of each window.
pub fn rate_limit(
    written_at: &str,
    five_hour: Option<(f64, i64)>,
    seven_day: (f64, i64),
) -> String {
    let window = |(u, r): (f64, i64)| json!({"utilization": u, "resetsAt": r});
    let mut windows = serde_json::Map::new();
    if let Some(f) = five_hour {
        windows.insert("five_hour".into(), window(f));
    }
    windows.insert("seven_day".into(), window(seven_day));
    line(json!({"type": "rate_limit_event", "written_at": written_at,
        "rate_limit_info": {"unifiedWindows": windows}}))
}
