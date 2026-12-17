//! A call as a fence is asked about it: a call-started entry, the saga version it was written in
//! and the work tree it happened in, on one line. Reading it is strict: what cannot be read is an
//! error naming it, and a fence refuses on it.

use crate::{Body, Entry, Kind, Speaker, Told, VERSION};
use serde_json::{Map, Value};
use std::path::{Component, Path, PathBuf};

#[derive(Debug, Clone, PartialEq)]
pub struct Call {
    pub at: i64,
    pub work_tree: Option<String>,
    /// The tool's own session id, where the asker knows it.
    pub session: Option<String>,
    pub id: String,
    pub kind: Kind,
    /// The tool's own name for the call.
    pub name: String,
    pub input: Map<String, Value>,
    pub background: Told<bool>,
    pub speaker: Speaker,
}

/// The keys under which the tools Spira runs name a command, a file, and a search.
const COMMAND_KEYS: [&str; 2] = ["command", "CommandLine"];
const PATH_KEYS: [&str; 6] = [
    "file_path",
    "notebook_path",
    "path",
    "Path",
    "AbsolutePath",
    "TargetFile",
];
const DESTINATION_KEYS: [&str; 3] = ["destination", "Destination", "new_path"];
const SEARCH_PATH_KEYS: [&str; 3] = ["SearchPath", "SearchDirectory", "search_path"];
const PATTERN_KEYS: [&str; 4] = ["pattern", "query", "Query", "Pattern"];

impl Call {
    pub fn read(text: &str) -> Result<Call, String> {
        let text = text.trim();
        if text.is_empty() {
            return Err("an empty input: no call to judge".into());
        }
        let v: Value =
            serde_json::from_str(text).map_err(|e| format!("a line that is not JSON: {e}"))?;
        let version = v.get("version").and_then(Value::as_u64);
        if version != Some(u64::from(VERSION)) {
            let got = version.map_or("no".to_string(), |v| v.to_string());
            return Err(format!(
                "saga version {got}, and this reader reads version {VERSION}"
            ));
        }
        if v.get("entry").and_then(Value::as_str) != Some("call_started") {
            return Err("not a call_started entry".into());
        }
        if !v.get("input").is_some_and(Value::is_object) {
            return Err("a call_started entry with no input".into());
        }
        let told = |k: &str| v.get(k).and_then(Value::as_str).map(str::to_string);
        let (work_tree, session) = (told("work_tree"), told("session"));
        let entry: Entry =
            serde_json::from_value(v).map_err(|e| format!("an unreadable call_started: {e}"))?;
        let Body::CallStarted {
            id,
            kind,
            name,
            input: Value::Object(input),
            background,
            speaker,
        } = entry.body
        else {
            return Err("not a call_started entry".into());
        };
        Ok(Call {
            at: entry.at,
            work_tree,
            session,
            id,
            kind,
            name,
            input,
            background,
            speaker,
        })
    }

    /// The call as a fence is asked about it, newline included.
    pub fn line(&self) -> String {
        let entry = Entry::new(
            self.at,
            Body::CallStarted {
                id: self.id.clone(),
                kind: self.kind,
                name: self.name.clone(),
                input: Value::Object(self.input.clone()),
                background: self.background.clone(),
                speaker: self.speaker,
            },
        );
        let mut v = serde_json::to_value(entry).expect("an entry is plain data");
        v["version"] = VERSION.into();
        if let Some(w) = &self.work_tree {
            v["work_tree"] = w.clone().into();
        }
        if let Some(s) = &self.session {
            v["session"] = s.clone().into();
        }
        format!("{v}\n")
    }

    fn text(&self, keys: &[&str]) -> Option<&str> {
        keys.iter()
            .find_map(|k| self.input.get(*k).and_then(Value::as_str))
    }

    /// Where the call runs: what it says itself, else the work tree.
    pub fn cwd(&self) -> Option<&str> {
        self.text(&["cwd", "Cwd"]).or(self.work_tree.as_deref())
    }

    /// The command the call runs, without the `bash -lc` a tool wraps it in. A call of another
    /// kind that carries a command is judged by it too.
    pub fn command(&self) -> Result<Option<String>, String> {
        if let Some(c) = self.text(&COMMAND_KEYS) {
            // Claude Code's `Bash` adds no wrapper: one there is the model's own words.
            return Ok(Some(if self.name == "Bash" {
                c.to_string()
            } else {
                unwrap_shell(c)
            }));
        }
        if self.kind == Kind::Execute || COMMAND_KEYS.iter().any(|k| self.input.contains_key(*k)) {
            return Err(self.unread("command"));
        }
        Ok(None)
    }

    /// The files the call names, absolute where the call says where it runs. A call that reads or
    /// changes a file must name one.
    pub fn paths(&self) -> Result<Vec<String>, String> {
        let mut out: Vec<String> = Vec::new();
        let keys = PATH_KEYS.iter().chain(&DESTINATION_KEYS);
        for k in keys {
            if let Some(p) = self.input.get(*k).and_then(Value::as_str) {
                out.push(p.to_string());
            }
        }
        if let Some(changes) = self.input.get("changes").and_then(Value::as_object) {
            out.extend(changes.keys().cloned());
        }
        out.retain(|p| !p.is_empty());
        let named = matches!(
            self.kind,
            Kind::Read | Kind::Edit | Kind::Delete | Kind::Move
        );
        if out.is_empty() && named && self.text(&COMMAND_KEYS).is_none() {
            return Err(self.unread("file path"));
        }
        Ok(out.into_iter().map(|p| self.absolute(&p)).collect())
    }

    /// The pattern and the root of a search; one of the two must be told.
    pub fn search(&self) -> Result<(Option<&str>, Option<&str>), String> {
        let pattern = self.text(&PATTERN_KEYS);
        let root = self.text(&SEARCH_PATH_KEYS).or_else(|| {
            self.text(&PATH_KEYS)
                .filter(|_| !self.input.contains_key("file_path"))
        });
        if pattern.is_none() && root.is_none() {
            return Err(self.unread("search pattern or path"));
        }
        Ok((pattern, root))
    }

    /// `..` is collapsed here: a fence matches the result by prefix.
    fn absolute(&self, p: &str) -> String {
        match self.cwd() {
            Some(cwd) if !p.starts_with('/') && !p.starts_with('~') && !p.starts_with('$') => {
                collapse(&format!("{cwd}/{p}"))
            }
            _ => collapse(p),
        }
    }

    fn unread(&self, what: &str) -> String {
        let keys: Vec<&str> = self.input.keys().map(String::as_str).collect();
        format!(
            "no {what} this reader knows in the {:?} call `{}` (input: {})",
            self.kind,
            self.name,
            keys.join(", ")
        )
    }
}

fn collapse(path: &str) -> String {
    let mut out = PathBuf::new();
    for c in Path::new(path).components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            c => out.push(c),
        }
    }
    out.display().to_string()
}

/// The system shell a tool wraps its command in, `bash -lc '<script>'`, is the script; anything
/// else is itself.
fn unwrap_shell(command: &str) -> String {
    let mut rest = command.trim();
    let Some((shell, after)) = rest.split_once(' ') else {
        return command.to_string();
    };
    let parts: Vec<&str> = shell.split('/').collect();
    if !matches!(parts[..], ["", "bin", "bash"] | ["", "usr", "bin", "bash"]) {
        return command.to_string();
    }
    let Some((flag, after)) = after.trim_start().split_once(' ') else {
        return command.to_string();
    };
    if flag != "-lc" {
        return command.to_string();
    }
    rest = after.trim();
    one_word(rest).unwrap_or_else(|| command.to_string())
}

/// `text` as one shell word, unquoted; `None` when it is more than one word or does not close.
fn one_word(text: &str) -> Option<String> {
    let mut out = String::new();
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        match c {
            '\'' => loop {
                match chars.next()? {
                    '\'' => break,
                    c => out.push(c),
                }
            },
            '"' => loop {
                match chars.next()? {
                    '"' => break,
                    '\\' => match chars.next()? {
                        e @ ('"' | '\\' | '$' | '`') => out.push(e),
                        '\n' => {}
                        e => {
                            out.push('\\');
                            out.push(e);
                        }
                    },
                    c => out.push(c),
                }
            },
            '\\' => out.push(chars.next()?),
            c if c.is_whitespace() || ";&|<>()".contains(c) => return None,
            c => out.push(c),
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use spira_test_id::test_id;

    fn call(kind: Kind, name: &str, input: Value) -> Call {
        Call {
            at: 1,
            work_tree: Some("w".into()),
            session: None,
            id: "c1".into(),
            kind,
            name: name.into(),
            input: input.as_object().unwrap().clone(),
            background: Told::Not,
            speaker: Speaker::Agent,
        }
    }

    #[test_id(t9pylpv)]
    #[test]
    fn a_call_reads_back_and_what_cannot_be_read_is_refused_by_name() {
        let c = call(Kind::Execute, "run_command", json!({"CommandLine": "ls"}));
        assert_eq!(Call::read(&c.line()), Ok(c.clone()));
        let other = c.line().replace("\"version\":1", "\"version\":2");
        let no_input = r#"{"version":1,"at":0,"entry":"call_started","id":"c","kind":"execute","name":"n","background":{"told":"not"},"speaker":"agent"}"#;
        for (text, why) in [
            ("", "empty input"),
            ("nonsense", "not JSON"),
            (other.as_str(), "saga version 2"),
            (no_input, "no input"),
            (&c.line().replace("execute", "frobnicate"), "unreadable"),
        ] {
            let e = Call::read(text).unwrap_err();
            assert!(e.contains(why), "{text:?}: {e}");
        }
    }

    #[test_id(txl7xyh)]
    #[test]
    fn every_tools_command_is_the_script_it_runs() {
        let shell = format!("{}bin/bash", std::path::MAIN_SEPARATOR);
        let wrapped = json!({"command": format!("{shell} -lc \"echo \\\"a\\\" > f\""), "cwd": "x"});
        let c = call(Kind::Execute, "exec_command", wrapped);
        assert_eq!(c.command(), Ok(Some("echo \"a\" > f".into())));
        assert_eq!(c.cwd(), Some("x"));
        for plain in [
            "bash -lc ls",
            "./bash -lc ls",
            "bash build.sh",
            "git status",
        ] {
            let c = call(Kind::Execute, "run", json!({ "command": plain }));
            assert_eq!(c.command(), Ok(Some(plain.into())));
        }
        let unread = call(Kind::Execute, "run", json!({"argv": ["rm"]}));
        assert!(unread.command().unwrap_err().contains("no command"));
    }

    #[test_id(ti8ptr1)]
    #[test]
    fn a_change_names_its_files_from_the_work_tree_or_is_refused() {
        let c = call(Kind::Edit, "edit_file", json!({"Path": "a/b"}));
        assert_eq!(c.paths(), Ok(vec!["w/a/b".to_string()]));
        let c = call(Kind::Edit, "edit_file", json!({"Path": "../v/./b"}));
        assert_eq!(c.paths(), Ok(vec!["v/b".to_string()]));
        let c = call(Kind::Edit, "apply_patch", json!({"changes": {"e": {}}}));
        assert_eq!(c.paths(), Ok(vec!["w/e".to_string()]));
        let c = call(Kind::Edit, "write_file", json!({"Content": "x"}));
        assert!(c.paths().unwrap_err().contains("write_file"));
    }
}
