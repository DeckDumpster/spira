//! Connecting a project: cloned if absent, and holding the ref its work lands on.

use std::path::Path;

use crate::carry::{without_userinfo, Project};
use crate::host::{Host, LONG};

/// The remote a checkout is cloned from: the one it publishes to, else the one its landing ref
/// names, else `origin`, else the first.
fn chief<'a>(p: &'a Project) -> Option<&'a (String, String)> {
    let published = p
        .publish
        .as_ref()
        .and_then(|t| t.get("remote"))
        .and_then(|v| v.as_str());
    let named = p.base.split_once('/').map(|(r, _)| r);
    [published, named, Some("origin")]
        .into_iter()
        .flatten()
        .find_map(|n| p.remotes.iter().find(|(r, _)| r == n))
        .or_else(|| p.remotes.first())
}

fn has(host: &dyn Host, dir: &Path, rev: &str) -> bool {
    let at = format!("{rev}^{{commit}}");
    host.git(dir, &["rev-parse", "--verify", "-q", &at]).code == 0
}

/// Brings `p` up at `dir`; returns what it has to name.
pub fn connect(host: &dyn Host, p: &Project, dir: &Path) -> Result<Vec<String>, String> {
    let mut named = Vec::new();
    let at = dir.display().to_string();
    let Some((remote, url)) = chief(p) else {
        if !dir.exists() {
            named.push(format!(
                "{}: the old machine had no remote to clone {at} from",
                p.name
            ));
        }
        return Ok(named);
    };
    if !dir.exists() {
        if let Some(parent) = dir.parent() {
            if let Err(e) = std::fs::create_dir_all(parent) {
                named.push(format!("{}: {at} cannot be made here: {e}", p.name));
                return Ok(named);
            }
        }
        host.must(&["git", "clone", "-q", "-o", remote, url, &at], None, LONG)
            .map_err(|e| format!("{}: {e}", p.name))?;
    }
    let held: Vec<String> = host
        .git(dir, &["remote"])
        .out
        .lines()
        .map(String::from)
        .collect();
    for (name, url) in &p.remotes {
        if !held.contains(name) {
            host.must(&["git", "remote", "add", name, url], Some(dir), LONG)?;
            continue;
        }
        // A checkout made here keeps its remotes; a difference decides where work is sent.
        let here = host.git(dir, &["remote", "get-url", name]).out;
        if without_userinfo(here.trim()) != *url {
            named.push(format!(
                "{}: {at} has {name} at {}, the old machine at {url}",
                p.name,
                without_userinfo(here.trim())
            ));
        }
    }
    if p.base.is_empty() {
        return Ok(named);
    }
    if !has(host, dir, &p.base) {
        match p.base.split_once('/') {
            Some((r, _)) if p.remotes.iter().any(|(n, _)| n == r) => {
                host.must(&["git", "fetch", "-q", r], Some(dir), LONG)?;
            }
            _ => {
                let branch = p
                    .publish
                    .as_ref()
                    .and_then(|t| t.get("branch"))
                    .and_then(|v| v.as_str())
                    .or_else(|| p.base.rsplit('/').next())
                    .unwrap_or_default();
                host.must(&["git", "fetch", "-q", remote], Some(dir), LONG)?;
                let from = format!("{remote}/{branch}");
                if has(host, dir, &from) {
                    host.must(
                        &["git", "branch", "--no-track", &p.base, &from],
                        Some(dir),
                        LONG,
                    )?;
                }
            }
        }
    }
    if !has(host, dir, &p.base) {
        named.push(format!("{}: {at} has no {}", p.name, p.base));
    } else if let Some(tip) = &p.tip {
        let behind = host.git(dir, &["merge-base", "--is-ancestor", tip, &p.base]);
        if behind.code != 0 {
            named.push(format!(
                "{}: the old machine's {} was at {tip}, which {} here does not hold",
                p.name, p.base, p.base
            ));
        }
    }
    Ok(named)
}
