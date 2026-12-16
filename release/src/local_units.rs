//! The operator's local-units manifest (`SPIRA_LOCAL_UNITS`): the one reader the drift check and a deployment activation share, so a path is declared for both or for neither.

use runtime::units::glob_match;
use std::collections::BTreeMap;

/// The declarations of the local-units manifest, each with its bead: `-` is permanent, `?` names no bead.
#[derive(Debug, Default)]
pub struct LocalUnits {
    paths: BTreeMap<String, String>,
    patterns: Vec<(String, String)>,
}

impl LocalUnits {
    /// An exact path, else the first pattern. A pattern names a file in the unit directory itself, never a drop-in.
    pub fn bead(&self, rel: &str) -> Option<&str> {
        let pattern = || {
            self.patterns
                .iter()
                .find(|(p, _)| !rel.contains('/') && glob_match(p, rel))
                .map(|(_, b)| b)
        };
        self.paths.get(rel).or_else(pattern).map(String::as_str)
    }
}

/// Each `[[unit]]` table that has a `path` or a `pattern`. One with both declares nothing, as does
/// a pattern using any wildcard but `*`.
pub fn local_units(manifest: &str) -> LocalUnits {
    #[derive(Default)]
    struct Table {
        path: String,
        pattern: String,
        bead: String,
        permanent: bool,
    }
    fn flush(t: Table, out: &mut LocalUnits) {
        let bead = match (t.permanent, t.bead.is_empty()) {
            (true, _) => "-".to_string(),
            (false, true) => "?".to_string(),
            (false, false) => t.bead,
        };
        match (t.path.is_empty(), t.pattern.is_empty()) {
            (false, true) => {
                out.paths.insert(t.path, bead);
            }
            (true, false) if !t.pattern.contains(['?', '[']) => {
                out.patterns.push((t.pattern, bead))
            }
            _ => {}
        }
    }
    let mut out = LocalUnits::default();
    let mut table = Table::default();
    for line in manifest.lines() {
        let t = line.trim_start();
        if t.starts_with("[[unit]]") {
            flush(std::mem::take(&mut table), &mut out);
        } else if let Some(v) = quoted_value(t, "path") {
            table.path = v;
        } else if let Some(v) = quoted_value(t, "pattern") {
            table.pattern = v;
        } else if let Some(v) = quoted_value(t, "bead") {
            table.bead = v;
        } else if t.strip_prefix("permanent").is_some_and(|r| {
            r.trim_start()
                .strip_prefix('=')
                .is_some_and(|r| r.trim_start().starts_with("true"))
        }) {
            table.permanent = true;
        }
    }
    flush(table, &mut out);
    out
}

fn quoted_value(line: &str, key: &str) -> Option<String> {
    let rest = line
        .strip_prefix(key)?
        .trim_start()
        .strip_prefix('=')?
        .trim_start()
        .strip_prefix('"')?;
    Some(rest[..rest.find('"')?].to_string())
}

impl LocalUnits {
    /// Whether the manifest declares exactly `rel`, a path under the unit directory.
    pub fn declares_exact(&self, rel: &str) -> bool {
        self.paths.contains_key(rel)
    }
}

/// The manifest's text: empty when no path is set or the file is absent; an error when it exists and cannot be read.
pub fn read(path: &str) -> Result<String, String> {
    if path.is_empty() {
        return Ok(String::new());
    }
    match std::fs::read_to_string(path) {
        Ok(t) => Ok(t),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
        Err(e) => Err(format!("cannot read the local-units manifest {path}: {e}")),
    }
}
