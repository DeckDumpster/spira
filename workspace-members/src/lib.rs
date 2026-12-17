//! A workspace's member directories, as cargo resolves the root manifest's `members` and
//! `exclude`, against the disk or against a list of file paths.

use std::path::Path;

/// The `members` and `exclude` patterns of the `[workspace]` table in `manifest`; `None` when
/// it has no `members` array.
pub fn workspace_patterns(manifest: &toml::Table) -> Option<(Vec<String>, Vec<String>)> {
    let list = |key: &str| -> Option<Vec<String>> {
        let items = manifest.get("workspace")?.get(key)?.as_array()?;
        Some(
            items
                .iter()
                .filter_map(|v| v.as_str())
                .map(|s| s.trim_end_matches('/').to_string())
                .collect(),
        )
    };
    Some((list("members")?, list("exclude").unwrap_or_default()))
}

/// The member directories `members` names, as cargo reads them: a literal entry is a member
/// as written; a pattern (`*`, `?`, `[…]`) is each matching directory that holds a `Cargo.toml`. `exclude`
/// removes any of them. `subdirs(dir)` names the directories directly in `dir` (`""` is the
/// root); `has_manifest(dir)` says whether `dir` holds a `Cargo.toml`.
pub fn resolve_members(
    members: &[String],
    exclude: &[String],
    subdirs: &dyn Fn(&str) -> Vec<String>,
    has_manifest: &dyn Fn(&str) -> bool,
) -> Vec<String> {
    let mut found: Vec<String> = Vec::new();
    for entry in members {
        let mut dirs = vec![String::new()];
        for part in entry.split('/').filter(|p| !p.is_empty() && *p != ".") {
            dirs = dirs
                .iter()
                .flat_map(|base| {
                    let join = |n: &str| match base.is_empty() {
                        true => n.to_string(),
                        false => format!("{base}/{n}"),
                    };
                    match part.contains(['*', '?', '[']) {
                        false => vec![join(part)],
                        true => {
                            let mut hits: Vec<String> = subdirs(base)
                                .iter()
                                .filter(|n| glob_match(part, n))
                                .map(|n| join(n))
                                .collect();
                            hits.sort();
                            hits
                        }
                    }
                })
                .collect();
        }
        let literal = !entry.contains(['*', '?', '[']);
        for dir in dirs {
            if exclude.contains(&dir) || found.contains(&dir) {
                continue;
            }
            if literal || has_manifest(&dir) {
                found.push(dir);
            }
        }
    }
    found
}

/// fnmatch: `*`, `?` and `[...]` classes (with `!` or `^` and ranges), as cargo's member
/// globs and systemd's unit patterns read them; an unclosed `[` is a literal.
pub fn glob_match(pat: &str, name: &str) -> bool {
    fn m(p: &[u8], n: &[u8]) -> bool {
        match p.split_first() {
            None => n.is_empty(),
            Some((b'*', rest)) => (0..=n.len()).any(|i| m(rest, &n[i..])),
            Some((b'?', rest)) => !n.is_empty() && m(rest, &n[1..]),
            Some((b'[', rest)) => {
                let Some(close) = rest.iter().skip(1).position(|c| *c == b']').map(|i| i + 1)
                else {
                    return n.first() == Some(&b'[') && m(rest, &n[1..]);
                };
                let Some((&c, n_rest)) = n.split_first() else {
                    return false;
                };
                let (neg, set) = match rest[..close].split_first() {
                    Some((b'!' | b'^', s)) if !s.is_empty() => (true, s),
                    _ => (false, &rest[..close]),
                };
                let mut hit = false;
                let mut i = 0;
                while i < set.len() {
                    if i + 2 < set.len() && set[i + 1] == b'-' {
                        hit |= set[i] <= c && c <= set[i + 2];
                        i += 3;
                    } else {
                        hit |= set[i] == c;
                        i += 1;
                    }
                }
                hit != neg && m(&rest[close + 1..], n_rest)
            }
            Some((c, rest)) => n.first() == Some(c) && m(rest, &n[1..]),
        }
    }
    m(pat.as_bytes(), name.as_bytes())
}

/// The member directories of the workspace manifest at `root`, resolved against the disk.
pub fn disk_members(root: &Path, manifest: &toml::Table) -> Option<Vec<String>> {
    let (members, exclude) = workspace_patterns(manifest)?;
    let subdirs = |dir: &str| -> Vec<String> {
        std::fs::read_dir(root.join(dir))
            .into_iter()
            .flatten()
            .flatten()
            .filter(|e| e.path().is_dir())
            .map(|e| e.file_name().to_string_lossy().to_string())
            .collect()
    };
    let has_manifest = |dir: &str| root.join(dir).join("Cargo.toml").is_file();
    Some(resolve_members(&members, &exclude, &subdirs, &has_manifest))
}

/// The member directories `manifest` names, resolved against `paths`, a flat list of the
/// tree's file paths; `has_file(path)` says whether the tree holds that file.
pub fn members_in_paths(
    manifest: &toml::Table,
    paths: &[&str],
    has_file: &dyn Fn(&str) -> bool,
) -> Option<Vec<String>> {
    let (members, exclude) = workspace_patterns(manifest)?;
    let subdirs = |dir: &str| -> Vec<String> {
        let prefix = match dir.is_empty() {
            true => String::new(),
            false => format!("{dir}/"),
        };
        let mut names: Vec<String> = paths
            .iter()
            .filter_map(|p| p.strip_prefix(prefix.as_str())?.split_once('/'))
            .map(|(d, _)| d.to_string())
            .collect();
        names.sort();
        names.dedup();
        names
    };
    let has_manifest = |dir: &str| match dir.is_empty() {
        true => has_file("Cargo.toml"),
        false => has_file(&format!("{dir}/Cargo.toml")),
    };
    Some(resolve_members(&members, &exclude, &subdirs, &has_manifest))
}

#[cfg(test)]
#[macro_use]
extern crate spira_test_id;

#[cfg(test)]
mod group_documents;
