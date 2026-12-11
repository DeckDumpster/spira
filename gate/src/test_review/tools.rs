//! The reviewer's four tools, served over MCP on stdio. Each reads git objects of one commit; none
//! writes, builds or runs anything.

use super::git::Git;
use super::pack;
use serde_json::{json, Value};
use std::io::{BufRead, Write};

pub const SERVER: &str = "testreview";
pub const READ_FILE: &str = "read_file";
pub const FIND_DEFINITION: &str = "find_definition";
pub const LIST_PORTS_AND_FAKES: &str = "list_ports_and_fakes";
pub const SEARCH_TREE: &str = "search_tree";
pub const TOOLS: [&str; 4] = [
    READ_FILE,
    FIND_DEFINITION,
    LIST_PORTS_AND_FAKES,
    SEARCH_TREE,
];

const OUTPUT_CAP: usize = 60_000;
const SEARCH_CAP: usize = 200;

pub fn allowed_tools() -> String {
    TOOLS
        .iter()
        .map(|t| format!("mcp__{SERVER}__{t}"))
        .collect::<Vec<_>>()
        .join(",")
}

fn cap(mut s: String) -> String {
    if s.len() > OUTPUT_CAP {
        let mut end = OUTPUT_CAP;
        while !s.is_char_boundary(end) {
            end -= 1;
        }
        s.truncate(end);
        s.push_str("\n[cut]");
    }
    s
}

fn safe_path(p: &str) -> bool {
    !p.is_empty()
        && !p.starts_with(['-', ':', '/'])
        && !p.contains(['\n', '\0'])
        && !p.split('/').any(|c| c == "..")
}

/// The answer of one tool at `rev`; `Err` is an answer for the model, not a failure of the server.
pub fn call(git: &Git, rev: &str, tool: &str, args: &Value) -> Result<String, String> {
    let arg = |k: &str| {
        args.get(k)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .ok_or_else(|| format!("{tool} needs `{k}`"))
    };
    let out = match tool {
        READ_FILE => {
            let path = arg("path")?;
            if !safe_path(path) {
                return Err(format!("{path:?} is not a path in the repository"));
            }
            git.show(rev, path)
                .ok_or_else(|| format!("{path} is not a file at the submitted tip"))?
        }
        FIND_DEFINITION => {
            let name = arg("name")?;
            let found = pack::definitions_of(git, rev, name);
            if found.is_empty() {
                return Err(format!("no definition named {name} at the submitted tip"));
            }
            found
                .into_iter()
                .map(|(at, text)| format!("{at}\n{text}\n"))
                .collect()
        }
        LIST_PORTS_AND_FAKES => {
            let dir = arg("crate_dir")?;
            if !safe_path(dir) && dir != "." {
                return Err(format!("{dir:?} is not a directory in the repository"));
            }
            let dir = if dir == "." { "" } else { dir };
            let found = pack::ports_and_fakes_in(git, rev, dir)
                .ok_or_else(|| format!("{dir} holds no Cargo.toml at the submitted tip"))?;
            if found.is_empty() {
                format!("{dir} offers no port or fake")
            } else {
                found
                    .into_iter()
                    .map(|(at, text)| format!("{at}\n{text}\n"))
                    .collect()
            }
        }
        SEARCH_TREE => {
            let name = arg("name")?;
            let mut lines = git.grep_lines(rev, name);
            lines.truncate(SEARCH_CAP);
            if lines.is_empty() {
                return Err(format!("{name} does not occur at the submitted tip"));
            }
            lines.join("\n")
        }
        other => return Err(format!("no tool named {other}")),
    };
    Ok(cap(out))
}

fn schema(prop: &str, what: &str) -> Value {
    json!({"type": "object", "properties": {prop: {"type": "string", "description": what}}, "required": [prop]})
}

pub fn listing() -> Value {
    json!({"tools": [
        {"name": READ_FILE, "description": "Read a file at the submitted tip.", "inputSchema": schema("path", "repository-relative path")},
        {"name": FIND_DEFINITION, "description": "Find a function, struct, enum or trait definition by name at the submitted tip.", "inputSchema": schema("name", "the item's name")},
        {"name": LIST_PORTS_AND_FAKES, "description": "List a crate's port traits and fakes at the submitted tip.", "inputSchema": schema("crate_dir", "the crate's directory, `.` for the root")},
        {"name": SEARCH_TREE, "description": "Search every file of the submitted tip for a name (fixed string); lines as path:line:text.", "inputSchema": schema("name", "the text to find")},
    ]})
}

/// The reply to one JSON-RPC line, or none for a notification.
pub fn handle(git: &Git, rev: &str, line: &str) -> Option<Value> {
    let req: Value = serde_json::from_str(line).ok()?;
    let id = req.get("id")?.clone();
    let method = req.get("method").and_then(Value::as_str).unwrap_or("");
    let result = match method {
        "initialize" => json!({
            "protocolVersion": req["params"]["protocolVersion"].as_str().unwrap_or("2024-11-05"),
            "capabilities": {"tools": {}},
            "serverInfo": {"name": SERVER, "version": "1"},
        }),
        "tools/list" => listing(),
        "tools/call" => {
            let name = req["params"]["name"].as_str().unwrap_or("");
            let (text, is_error) = match call(git, rev, name, &req["params"]["arguments"]) {
                Ok(t) => (t, false),
                Err(e) => (e, true),
            };
            json!({"content": [{"type": "text", "text": text}], "isError": is_error})
        }
        "ping" => json!({}),
        _ => {
            return Some(
                json!({"jsonrpc": "2.0", "id": id, "error": {"code": -32601, "message": "method not found"}}),
            )
        }
    };
    Some(json!({"jsonrpc": "2.0", "id": id, "result": result}))
}

pub fn serve(git: &Git, rev: &str, input: &mut dyn BufRead, out: &mut dyn Write) {
    let mut line = String::new();
    while input.read_line(&mut line).is_ok_and(|n| n > 0) {
        if let Some(reply) = handle(git, rev, &line) {
            let _ = writeln!(out, "{reply}");
            let _ = out.flush();
        }
        line.clear();
    }
}
