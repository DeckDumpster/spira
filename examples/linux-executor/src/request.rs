//! The request file dwarf hands every verb, read as the JSON it is.

use std::path::{Path, PathBuf};

use serde_json::Value;
use spira_provider_sdk::ids;

pub struct Request(Value);

impl Request {
    pub fn read(path: &Path) -> Result<Request, String> {
        let text = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
        let value: Value =
            serde_json::from_str(&text).map_err(|e| format!("{}: {e}", path.display()))?;
        value
            .is_object()
            .then_some(Request(value))
            .ok_or_else(|| format!("{} is not a JSON object", path.display()))
    }

    pub fn text(&self, key: &str) -> Result<&str, String> {
        self.0
            .get(key)
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| format!("the request has no `{key}`"))
    }

    pub fn path(&self, key: &str) -> Result<PathBuf, String> {
        self.text(key).map(PathBuf::from)
    }

    pub fn optional_path(&self, key: &str) -> Option<PathBuf> {
        self.text(key).ok().map(PathBuf::from)
    }

    /// The attempt this invocation is keyed by; a session with none is keyed by its item.
    pub fn attempt_key(&self) -> Result<String, String> {
        let key = match self.text("attempt") {
            Ok(a) => format!("attempt-{a}"),
            Err(_) => format!("bead-{}", self.text("bead")?),
        };
        if key.contains('/') || key.contains("..") {
            return Err(format!("{key:?} is not a usable name"));
        }
        Ok(key)
    }

    pub fn args(&self) -> Vec<String> {
        self.list("args")
    }

    /// What the shipped adapter program takes ahead of `prog`.
    pub fn adapter(&self) -> Vec<String> {
        self.list("adapter")
    }

    pub fn wants_box(&self) -> bool {
        self.0.get("box").is_some_and(|b| !b.is_null())
    }

    fn list(&self, key: &str) -> Vec<String> {
        self.0
            .get(key)
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(|v| v.as_str().map(String::from))
                    .collect()
            })
            .unwrap_or_default()
    }

    pub fn env(&self) -> Vec<(String, String)> {
        self.0
            .get("env")
            .and_then(Value::as_object)
            .map(|o| {
                o.iter()
                    .filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_string())))
                    .collect()
            })
            .unwrap_or_default()
    }

    /// The prefix of the item id, which must be one the harness could have issued.
    pub fn item_prefix(&self) -> Result<String, String> {
        let bead = self.text("bead")?;
        let (prefix, _) = bead
            .split_once('-')
            .ok_or_else(|| format!("{bead:?} is no item id"))?;
        ids::valid_id_prefix(prefix)
            .then(|| prefix.to_string())
            .ok_or_else(|| format!("{bead:?} is no item id"))
    }
}
