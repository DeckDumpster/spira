//! A machine's config read as the tables a move carries and merges.

use std::path::{Path, PathBuf};

use spira_config::SpiraToml;

pub fn load(path: &Path) -> Result<SpiraToml, String> {
    spira_config::load_strict(path)
        .map(|(doc, _)| doc)
        .map_err(|e| format!("{}: {e}", path.display()))
}

pub fn table(doc: &SpiraToml) -> Result<toml::Table, String> {
    match toml::Value::try_from(doc).map_err(|e| e.to_string())? {
        toml::Value::Table(t) => Ok(t),
        _ => Err("the config is not a table".into()),
    }
}

/// `spira.<key>` as its readers see it; empty when unset.
pub fn value(doc: &SpiraToml, key: &str) -> String {
    spira_config::get_path(doc, &format!("spira.{key}")).unwrap_or_default()
}

/// [`value`] as a path that must be set.
pub fn path(doc: &SpiraToml, key: &str) -> Result<PathBuf, String> {
    match value(doc, key) {
        v if v.is_empty() => Err(format!("spira.{key} has no value")),
        v => Ok(PathBuf::from(v)),
    }
}

pub fn path_or(doc: &SpiraToml, key: &str, or: PathBuf) -> PathBuf {
    path(doc, key).unwrap_or(or)
}
