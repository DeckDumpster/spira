//! The workspace's own `[[bin]]` targets — the one reader. `release build` copies exactly
//! these into `bin/`; `queue`'s deploy checks a round's build against the same list.

use std::fs;
use std::path::Path;

/// Every binary name the workspace's own `[[bin]]` targets declare: each member's explicit
/// `[[bin]]` tables, or (when it has none) the package name when `src/main.rs` exists, as cargo
/// does. Read from the manifests, so it cannot drift from what cargo builds.
pub fn expected_bins(worktree: &Path) -> Result<Vec<String>, String> {
    let root_toml = worktree.join("Cargo.toml");
    let members = spira_config::reach::root_members(worktree)?
        .filter(|m| !m.is_empty())
        .ok_or_else(|| format!("{} names no workspace members", root_toml.display()))?;
    let mut names = Vec::new();
    for rel in members {
        let dir = worktree.join(rel);
        let manifest = dir.join("Cargo.toml");
        let doc = read_toml(&manifest)?;
        let bins = doc
            .get("bin")
            .and_then(|v| v.as_array())
            .cloned()
            .unwrap_or_default();
        if bins.is_empty() {
            if dir.join("src").join("main.rs").is_file() {
                let name = doc
                    .get("package")
                    .and_then(|p| p.get("name"))
                    .and_then(|n| n.as_str())
                    .ok_or_else(|| {
                        format!(
                            "{} has src/main.rs but no [package].name",
                            manifest.display()
                        )
                    })?;
                names.push(name.to_string());
            }
        } else {
            for b in &bins {
                let name = b
                    .get("name")
                    .and_then(|n| n.as_str())
                    .ok_or_else(|| format!("{} has a [[bin]] with no name", manifest.display()))?;
                names.push(name.to_string());
            }
        }
    }
    names.sort();
    names.dedup();
    Ok(names)
}

fn read_toml(path: &Path) -> Result<toml::Value, String> {
    let src =
        fs::read_to_string(path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    src.parse::<toml::Value>()
        .map_err(|e| format!("cannot parse {}: {e}", path.display()))
}
