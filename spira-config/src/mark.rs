//! The keys nobody is recorded as having written whose live value differs from the shipped one,
//! and the operator's ruling on each: his, or stale.

use crate::registry::{literal_default, Registry};
use crate::writers::{self, Writer};
use std::path::{Path, PathBuf};

/// A key awaiting a ruling.
#[derive(Debug, Clone, PartialEq)]
pub struct Unmarked {
    pub key: String,
    pub live: toml::Value,
    pub shipped: toml::Value,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ruling {
    /// The operator's value: kept, and recorded as theirs.
    Mine,
    /// An old shipped value: replaced by the shipped one, which it then follows.
    Stale,
}

impl Ruling {
    pub fn parse(s: &str) -> Option<Ruling> {
        match s {
            "mine" => Some(Ruling::Mine),
            "stale" => Some(Ruling::Stale),
            _ => None,
        }
    }
}

/// Each `[spira]` key of `layers` (base first), with its live value and the layer holding it:
/// the last one that does. Any layer that cannot be read is an error.
fn live(
    layers: &[PathBuf],
) -> Result<std::collections::BTreeMap<String, (&Path, toml::Value)>, String> {
    let mut out = std::collections::BTreeMap::new();
    for layer in layers {
        let bad = |e: String| format!("cannot read the layer {}: {e}", layer.display());
        let text = std::fs::read_to_string(layer).map_err(|e| bad(e.to_string()))?;
        let doc: toml::Table = text
            .parse()
            .map_err(|e: toml::de::Error| bad(e.to_string()))?;
        if let Some(spira) = doc.get("spira").and_then(toml::Value::as_table) {
            for (field, value) in spira {
                out.insert(field.clone(), (layer.as_path(), value.clone()));
            }
        }
    }
    Ok(out)
}

/// Every key awaiting a ruling, in key order.
pub fn unmarked(layers: &[PathBuf], reg: &Registry) -> Result<Vec<Unmarked>, String> {
    let live = live(layers)?;
    let records = writers::in_force(layers)?;
    Ok(live
        .into_iter()
        .filter_map(|(field, (_, live))| {
            let key = format!("spira.{field}");
            let shipped = literal_default(reg.by_field(&field)?).ok()?;
            (!records.contains_key(&key) && live != shipped).then_some(Unmarked {
                key,
                live,
                shipped,
            })
        })
        .collect())
}

/// `value` as `set` takes it on a command line.
fn as_argument(value: &toml::Value) -> Result<String, String> {
    match value {
        toml::Value::String(s) => Ok(s.clone()),
        other => serde_json::to_string(other).map_err(|e| e.to_string()),
    }
}

/// Settles `path`, in the layer whose value is in force. A key with no literal shipped default,
/// no live value, or a record already is refused.
pub fn mark(layers: &[PathBuf], reg: &Registry, path: &str, ruling: Ruling) -> Result<(), String> {
    let no_default = |why: String| format!("{path}: has no literal shipped default: {why}");
    let key = path
        .strip_prefix("spira.")
        .and_then(|field| reg.by_field(field))
        .ok_or_else(|| no_default("the active release registers no such key".into()))?;
    let shipped = literal_default(key).map_err(no_default)?;
    let live = live(layers)?;
    let (layer, _) = live.get(&key.field).ok_or_else(|| {
        format!("{path}: not set in the config, so there is no live value to mark")
    })?;
    // Held over the check and the write, so no other writer's record lands between them.
    let lock = crate::lock_config(layer).map_err(|e| format!("{}: {e}", layer.display()))?;
    if let Some(by) = writers::in_force(layers)?.get(path) {
        return Err(format!(
            "{path}: already has a writer record: {}",
            by.as_str()
        ));
    }
    match ruling {
        Ruling::Mine => {
            let text =
                std::fs::read_to_string(layer).map_err(|e| format!("{}: {e}", layer.display()))?;
            writers::record(layer, &text, &[(path, Writer::Operator)])
        }
        Ruling::Stale => crate::edit_locked(
            &lock,
            layer,
            &[(path, &as_argument(&shipped)?)],
            &[],
            Writer::Program,
        ),
    }
}
