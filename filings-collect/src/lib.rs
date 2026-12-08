//! A product host writes findings as JSON filings under `<home>/filings/outbox`. Each filing
//! becomes one builder bead per (host, class): filed when none is open, appended to when one is.
//! This crate reads, parses and words filings; the scheduler's `intake.filings` task decides.

#[cfg(test)]
#[macro_use]
extern crate spira_test_id;
use serde_json::Value;

pub mod real;
#[cfg(test)]
mod tests;

#[derive(Debug, Clone, PartialEq)]
pub struct Host {
    pub name: String,
    pub ssh: String,
    pub home: String,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Action {
    Open,
    Append,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Filing {
    pub class: String,
    pub action: Action,
    pub repo: String,
    pub title: String,
    pub body: String,
}

fn safe(s: &str) -> bool {
    !s.is_empty()
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || "._-".contains(c))
}

/// `NAME=SSH_TARGET:HOME` entries, whitespace-separated.
pub fn parse_hosts(spec: &str) -> Result<Vec<Host>, String> {
    let mut out: Vec<Host> = Vec::new();
    for e in spec.split_whitespace() {
        let bad = || format!("SPIRA_FILINGS_HOSTS entry {e:?} is not NAME=SSH_TARGET:HOME");
        let (name, rest) = e.split_once('=').ok_or_else(bad)?;
        let (ssh, home) = rest.split_once(':').ok_or_else(bad)?;
        if !safe(name) || ssh.is_empty() || ssh.starts_with('-') || !home.starts_with('/') {
            return Err(bad());
        }
        if out.iter().any(|h| h.name == name) {
            return Err(format!("SPIRA_FILINGS_HOSTS names {name:?} twice"));
        }
        out.push(Host {
            name: name.into(),
            ssh: ssh.into(),
            home: home.into(),
        });
    }
    Ok(out)
}

pub fn parse_filing(json: &str) -> Result<Filing, String> {
    let doc: Value = serde_json::from_str(json).map_err(|e| format!("not JSON: {e}"))?;
    let field = |k: &str| -> Result<String, String> {
        doc.get(k)
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
            .map(str::to_string)
            .ok_or_else(|| format!("no `{k}`"))
    };
    let action = match field("action")?.as_str() {
        "open" => Action::Open,
        "append" => Action::Append,
        other => return Err(format!("unknown action {other:?}")),
    };
    let (class, repo) = (field("class")?, field("repo")?);
    if !safe(&class) || !safe(&repo) {
        return Err("`class` and `repo` must be plain names".into());
    }
    Ok(Filing {
        class,
        action,
        repo,
        title: field("title")?,
        body: field("body")?,
    })
}

pub fn new_bead_body(host: &Host, name: &str, f: &Filing) -> String {
    let build = if f.body.contains("## Build") {
        String::new()
    } else {
        "\n\n## Build\n\nAct on the findings listed above in this repo, then confirm the producing check reports none of them.".into()
    };
    format!(
        "{}{build}\n\nCollected from {}: {name}\n",
        f.body.trim_end(),
        host.name
    )
}

pub fn append_body(host: &Host, name: &str, f: &Filing) -> String {
    format!(
        "## Filing {name} from {}\n\n{}\n",
        host.name,
        f.body.trim_end()
    )
}

pub trait World {
    fn list(&self, h: &Host) -> Result<Vec<String>, String>;
    fn read(&self, h: &Host, name: &str) -> Result<String, String>;
    fn ack(&self, h: &Host, name: &str) -> Result<(), String>;
    /// True when `id` exists and is not in a terminal state.
    fn is_open(&self, id: &str) -> Result<bool, String>;
    fn file(&self, f: &Filing, body: &str) -> Result<String, String>;
    fn append(&self, id: &str, body: &str, note: &str) -> Result<(), String>;
}
