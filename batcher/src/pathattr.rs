//! Which members' diffs hold the paths a red's output names: deterministic and pure, evidence
//! text and each member's changed paths in, a reading out. The reading is evidence for the mender.

use std::collections::{BTreeMap, BTreeSet};

use source_reads::Reads;

use crate::core::Id;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Red {
    pub suite: String,
    pub evidence: String,
    /// Path globs (`*` matches anything, a trailing `/` is a prefix) the suite itself covers.
    pub own: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MemberPaths {
    pub id: Id,
    pub paths: Vec<String>,
    /// The conflict resolution the member entered the round at: what the merge itself wrote.
    pub resolution: Option<ResolutionPaths>,
}

/// A resolution commit and the paths where it differs from both its parents.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResolutionPaths {
    pub sha: String,
    pub onto_label: String,
    pub paths: Vec<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fault {
    Resolution,
    Member,
}

/// Whose lines a red's evidence implicates: the resolution's alone, else the member's own
/// commits. A red naming nothing the member or its resolution changed is the member's.
pub fn fault(evidence: &str, resolution: &ResolutionPaths, member_paths: &[String]) -> Fault {
    let (in_resolution, in_member) =
        crate::evidence::resolution_split(evidence, &resolution.paths, member_paths);
    if !in_resolution.is_empty() && in_member.is_empty() {
        Fault::Resolution
    } else {
        Fault::Member
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Row {
    pub suite: String,
    /// Member -> the paths that implicate it for this red.
    pub candidates: BTreeMap<Id, Vec<String>>,
    /// The compiler's errors at the candidates' paths, when the red is the workspace build.
    pub quoted: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Verdict {
    /// Every red has exactly one owner; each owner with the evidence line that names it.
    Eject(Vec<(Id, String)>),
    Ambiguous(Vec<Row>),
}

const GENERIC: [&str; 7] = [
    "mod.rs",
    "main.rs",
    "lib.rs",
    "tests.rs",
    "Cargo.toml",
    "Cargo.lock",
    "README.md",
];

fn trim_token(raw: &str) -> Option<String> {
    let mut t = raw.trim_matches(':');
    while let Some((head, tail)) = t.rsplit_once(':') {
        if !tail.is_empty() && tail.chars().all(|c| c.is_ascii_digit()) {
            t = head;
        } else {
            break;
        }
    }
    let t = t
        .trim_end_matches(['.', ':'])
        .trim_start_matches('.')
        .trim_start_matches('/');
    let t = t.trim_start_matches("./");
    if t.is_empty() {
        return None;
    }
    let base = t.rsplit('/').next().unwrap_or(t);
    let ext_ok = base.rsplit_once('.').is_some_and(|(stem, ext)| {
        !stem.is_empty()
            && (2..=10).contains(&ext.len())
            && ext.starts_with(|c: char| c.is_ascii_alphabetic())
            && ext.chars().all(|c| c.is_ascii_alphanumeric())
    });
    if !ext_ok && !t.contains('/') {
        return None;
    }
    if !ext_ok && base.is_empty() {
        return None;
    }
    Some(t.to_string())
}

/// Every path-looking token in `text`: contains a `/`, or a basename with an extension.
pub fn named_paths(text: &str) -> BTreeSet<String> {
    text.split(|c: char| c.is_whitespace() || "\"'()[]<>,;=`{}|".contains(c))
        .filter_map(trim_token)
        .collect()
}

/// Whether `token` identifies the workspace file `path`. A suffix that starts inside a crate
/// (`src/lib.rs`) is every crate's file, and a scratch crate's too, so it identifies none.
pub fn names(token: &str, path: &str) -> bool {
    if path == token || token.ends_with(&format!("/{path}")) {
        return true;
    }
    if !token.contains('/') {
        let base = path.rsplit('/').next().unwrap_or(path);
        return token == base && !GENERIC.contains(&token);
    }
    path.strip_suffix(token)
        .and_then(|head| head.strip_suffix('/'))
        .is_some_and(|head| {
            !head
                .split('/')
                .chain(token.split('/').take(1))
                .any(|part| CRATE_SUBDIRS.contains(&part))
        })
}

/// The paths among `paths` that `evidence` names, as the attributor matches them.
pub fn named_among<'a>(evidence: &str, paths: &'a [String]) -> Vec<&'a String> {
    let tokens = named_paths(evidence);
    paths
        .iter()
        .filter(|p| tokens.iter().any(|t| names(t, p)))
        .collect()
}

fn in_dir(token: &str, dir: &str) -> bool {
    token.starts_with(&format!("{dir}/")) || token.contains(&format!("/{dir}/"))
}

const CRATE_SUBDIRS: [&str; 4] = ["src", "tests", "benches", "examples"];

/// The crate directory a token inside a crate names: the component before its first `src/` or `tests/`.
fn crate_dir(token: &str) -> Option<&str> {
    let parts: Vec<&str> = token.split('/').collect();
    let at = parts.iter().position(|p| CRATE_SUBDIRS.contains(p))?;
    (at >= 1 && at + 1 < parts.len()).then(|| parts[at - 1])
}

fn glob(pat: &str, s: &str) -> bool {
    if let Some(dir) = pat.strip_suffix('/') {
        return s.starts_with(&format!("{dir}/"));
    }
    let parts: Vec<&str> = pat.split('*').collect();
    if parts.len() == 1 {
        return pat == s;
    }
    let mut rest = s;
    for (i, p) in parts.iter().enumerate() {
        if i == 0 {
            match rest.strip_prefix(p) {
                Some(r) => rest = r,
                None => return false,
            }
        } else if i == parts.len() - 1 {
            return rest.ends_with(p);
        } else {
            match rest.find(p) {
                Some(at) => rest = &rest[at + p.len()..],
                None => return false,
            }
        }
    }
    true
}

fn row(red: &Red, members: &[MemberPaths], reads: &Reads, named_only: bool) -> Row {
    let tokens = named_paths(&red.evidence);
    let mut candidates: BTreeMap<Id, Vec<String>> = BTreeMap::new();
    for m in members {
        let hit: BTreeSet<&String> = m
            .paths
            .iter()
            .chain(m.resolution.iter().flat_map(|r| &r.paths))
            .filter(|p| tokens.iter().any(|t| names(t, p)))
            .collect();
        if !hit.is_empty() {
            candidates.insert(m.id.clone(), hit.into_iter().cloned().collect());
        }
    }
    if candidates.is_empty() && !named_only {
        let crates: BTreeSet<&str> = tokens.iter().filter_map(|t| crate_dir(t)).collect();
        for m in members {
            let hit: BTreeSet<&String> = m
                .paths
                .iter()
                .filter(|p| crates.iter().any(|c| p.starts_with(&format!("{c}/"))))
                .collect();
            if !hit.is_empty() {
                candidates.insert(m.id.clone(), hit.into_iter().cloned().collect());
            }
        }
    }
    if candidates.is_empty() && !named_only {
        for m in members {
            let hit: BTreeSet<&String> = m
                .paths
                .iter()
                .filter(|p| {
                    reads
                        .reader_dirs_of(p)
                        .iter()
                        .any(|d| tokens.iter().any(|t| in_dir(t, d)))
                })
                .collect();
            if !hit.is_empty() {
                candidates.insert(m.id.clone(), hit.into_iter().cloned().collect());
            }
        }
    }
    if candidates.is_empty() && !named_only {
        for m in members {
            let hit: BTreeSet<&String> = m
                .paths
                .iter()
                .filter(|p| red.own.iter().any(|g| glob(g, p)))
                .collect();
            if !hit.is_empty() {
                candidates.insert(m.id.clone(), hit.into_iter().cloned().collect());
            }
        }
    }
    let quoted = if red.suite == crate::drive::WORKSPACE_BUILD {
        let paths: Vec<&String> = candidates.values().flatten().collect();
        crate::buildattr::compile_errors(&red.evidence)
            .into_iter()
            .filter(|e| paths.iter().any(|p| names(&e.file, p)))
            .map(|e| format!("{}: {} --> {}:{}", e.head, e.message, e.file, e.line))
            .collect()
    } else {
        Vec::new()
    };
    Row {
        suite: red.suite.clone(),
        candidates,
        quoted,
    }
}

pub fn attribute(reds: &[Red], members: &[MemberPaths]) -> Verdict {
    attribute_reading(reds, members, &Reads::default())
}

/// [`attribute`], where a red naming a file of a crate also implicates a member that changed a
/// path that crate's sources read.
pub fn attribute_reading(reds: &[Red], members: &[MemberPaths], reads: &Reads) -> Verdict {
    verdict(reds.iter().map(|r| row(r, members, reads, false)).collect())
}

fn verdict(rows: Vec<Row>) -> Verdict {
    if rows.is_empty() || rows.iter().any(|r| r.candidates.len() != 1) {
        return Verdict::Ambiguous(rows);
    }
    let mut owners: BTreeMap<Id, String> = BTreeMap::new();
    for r in &rows {
        let (id, paths) = r.candidates.iter().next().expect("one candidate");
        let mut line = format!("{}: names {}", r.suite, paths.join(", "));
        for q in &r.quoted {
            line.push_str(&format!(" ({q})"));
        }
        owners
            .entry(id.clone())
            .and_modify(|e| *e = format!("{e}; {line}"))
            .or_insert(line);
    }
    Verdict::Eject(owners.into_iter().collect())
}

/// Reds file: `@@ <suite> [own=<glob>,<glob>]` opens a block; its following lines are evidence.
pub fn parse_reds(text: &str) -> Result<Vec<Red>, String> {
    let mut out: Vec<Red> = Vec::new();
    for line in text.lines() {
        if let Some(head) = line.strip_prefix("@@ ") {
            let mut w = head.split_whitespace();
            let suite = w
                .next()
                .ok_or("reds: '@@' block with no suite name")?
                .to_string();
            let own = w
                .filter_map(|a| a.strip_prefix("own="))
                .flat_map(|o| o.split(','))
                .filter(|g| !g.is_empty())
                .map(str::to_string)
                .collect();
            out.push(Red {
                suite,
                evidence: String::new(),
                own,
            });
        } else if let Some(last) = out.last_mut() {
            last.evidence.push_str(line);
            last.evidence.push('\n');
        } else if !line.trim().is_empty() {
            return Err("reds: evidence before the first '@@ <suite>' line".into());
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests;
