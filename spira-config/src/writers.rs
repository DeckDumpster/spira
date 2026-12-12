//! Who last wrote each config key. The record sits beside its layer, so a rewrite of the
//! layer by any writer keeps it, and holds only keys the layer holds.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Writer {
    /// A command the operator runs.
    Operator,
    /// Install or deploy writing this host's identity.
    Install,
    /// Any other caller.
    Program,
}

impl Writer {
    pub fn as_str(self) -> &'static str {
        match self {
            Writer::Operator => "operator",
            Writer::Install => "install",
            Writer::Program => "program",
        }
    }

    pub fn parse(s: &str) -> Result<Writer, String> {
        [Writer::Operator, Writer::Install, Writer::Program]
            .into_iter()
            .find(|w| w.as_str() == s)
            .ok_or_else(|| format!("{s:?} is not operator, install or program"))
    }
}

/// Dotted key path to the class that last wrote it.
pub type Records = BTreeMap<String, Writer>;

pub fn record_path(layer: &Path) -> PathBuf {
    let mut name = layer.as_os_str().to_owned();
    name.push(".writers");
    PathBuf::from(name)
}

/// `layer`'s record. A layer never written through here has none; a record that cannot be
/// read or understood is an error, never an empty one.
pub fn read(layer: &Path) -> Result<Records, String> {
    let path = record_path(layer);
    let bad = |e: String| format!("cannot read the writer record {}: {e}", path.display());
    match std::fs::read_to_string(&path) {
        Ok(text) => serde_json::from_str(&text).map_err(|e| bad(e.to_string())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Records::new()),
        Err(e) => Err(bad(e.to_string())),
    }
}

/// The value at `path`, matching whole keys, since a repository's name may hold dots.
fn value_at<'a>(table: &'a toml::Table, path: &str) -> Option<&'a toml::Value> {
    table.iter().find_map(|(k, v)| {
        if path == k {
            return Some(v);
        }
        let rest = path.strip_prefix(k.as_str())?.strip_prefix('.')?;
        value_at(v.as_table()?, rest)
    })
}

/// The keys a write of `path` wrote: itself, or every key under the table it names.
fn keys_written(doc: &toml::Table, path: &str) -> Vec<String> {
    match value_at(doc, path) {
        Some(toml::Value::Table(t)) => crate::leaf_paths(t)
            .into_iter()
            .map(|(k, _)| format!("{path}.{k}"))
            .collect(),
        _ => vec![path.to_string()],
    }
}

fn table_of(layer: &Path, text: &str) -> Result<toml::Table, String> {
    text.parse()
        .map_err(|e| format!("{}: {e}", layer.display()))
}

/// Brings `layer`'s record up to `text`, what the layer now holds: `wrote` takes its class,
/// `carried` fills a key with no record, and a key `text` lacks loses its record. The caller
/// holds the layer's lock.
fn update(
    layer: &Path,
    text: &str,
    wrote: &[(&str, Writer)],
    carried: &Records,
) -> Result<(), String> {
    let doc = table_of(layer, text)?;
    let before = read(layer)?;
    let mut records = before.clone();
    for (path, by) in wrote {
        let path = crate::alias_repo_land(path);
        for key in keys_written(&doc, &path) {
            records.insert(key, *by);
        }
    }
    for (key, by) in carried {
        records.entry(key.clone()).or_insert(*by);
    }
    records.retain(|key, _| value_at(&doc, key).is_some());
    if records == before {
        return Ok(());
    }
    let path = record_path(layer);
    let fail = |e: String| format!("cannot write the writer record {}: {e}", path.display());
    let json = serde_json::to_string_pretty(&records).map_err(|e| fail(e.to_string()))?;
    crate::pending_write(&path, json.as_bytes(), layer)
        .and_then(crate::atomic_write_commit)
        .map_err(|e| fail(e.to_string()))
}

/// Records `wrote` over `layer`, which now holds `text`. The caller holds the layer's lock.
pub fn record(layer: &Path, text: &str, wrote: &[(&str, Writer)]) -> Result<(), String> {
    update(layer, text, wrote, &Records::new())
}

/// For a writer that rewrote `layer` without [`crate::set_paths_in_file`]: drops the records
/// of the keys it removed, gives `moved` to the keys it moved a value to, and `carried` to
/// those of its keys that have no record.
pub fn follow(layer: &Path, moved: &Records, carried: &Records) -> Result<(), String> {
    let _held = crate::lock_config(layer).map_err(|e| format!("{}: {e}", layer.display()))?;
    let text = std::fs::read_to_string(layer).map_err(|e| format!("{}: {e}", layer.display()))?;
    let wrote: Vec<_> = moved.iter().map(|(k, by)| (k.as_str(), *by)).collect();
    update(layer, &text, &wrote, carried)
}

/// The record in force for each key of `layers` (base first): that of the last layer holding
/// the key.
pub fn in_force(layers: &[PathBuf]) -> Result<Records, String> {
    let mut out = Records::new();
    for layer in layers {
        let text =
            std::fs::read_to_string(layer).map_err(|e| format!("{}: {e}", layer.display()))?;
        let doc = table_of(layer, &text)?;
        out.retain(|key, _| value_at(&doc, key).is_none());
        let records = read(layer)?;
        out.extend(
            records
                .into_iter()
                .filter(|(key, _)| value_at(&doc, key).is_some()),
        );
    }
    Ok(out)
}

/// The class that last wrote `path`, or `None` when no write of the value in force is recorded.
pub fn writer_of(layers: &[PathBuf], path: &str) -> Result<Option<Writer>, String> {
    Ok(in_force(layers)?
        .get(&crate::alias_repo_land(path))
        .copied())
}
