//! The names a tree ships, and the text each one's verbs are looked for in.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};

use crate::rules::script_callers::normalize_path;
use crate::tool_refs::follow_shim;
use crate::{LintError, Tree};

const ROOT: &str = "Cargo.toml";
const DEPS: &str = "spira/deps.toml";
const MAIN: &str = "src/main.rs";

fn table(path: &str, text: &str) -> Result<toml::Table, LintError> {
    text.parse()
        .map_err(|e| LintError::Refused(format!("{path}: {e}")))
}

fn bins_of(path: &str, manifest: &str, has_main: bool) -> Result<Vec<String>, LintError> {
    spira_config::reach::member_bins(&table(path, manifest)?, has_main)
        .map_err(|e| LintError::Refused(format!("{path} {e}")))
}

/// Every shipped name and compat alias, with the member directory whose source implements it.
fn shipped(tree: &Tree) -> Result<BTreeMap<String, String>, LintError> {
    let text = |p: &str| {
        tree.text_of(p)
            .ok_or_else(|| LintError::Refused(format!("{p}: not in the walk")))
    };
    let members = tree
        .workspace_members(&table(ROOT, &text(ROOT)?)?)
        .filter(|m| !m.is_empty())
        .ok_or_else(|| LintError::Refused(format!("{ROOT} names no workspace members")))?;
    let mut out = BTreeMap::new();
    for dir in members {
        let manifest = format!("{dir}/{ROOT}");
        let has_main = tree.text_of(&format!("{dir}/{MAIN}")).is_some();
        for bin in bins_of(&manifest, &text(&manifest)?, has_main)? {
            out.insert(bin, dir.clone());
        }
    }
    if let Some(deps) = tree.text_of(DEPS) {
        let manifest = spira_config::deps::parse(&deps)
            .map_err(|e| LintError::Refused(format!("{DEPS}: {e}")))?;
        for c in manifest.compat {
            if let Some(dir) = out.get(&c.name).cloned() {
                out.insert(c.alias, dir);
            }
        }
    }
    Ok(out)
}

/// Names the base's members shipped that the tree no longer does: members whose manifest or
/// `main.rs` changed, and members no longer listed. Empty without a base.
fn dropped(tree: &Tree, now: &BTreeMap<String, String>) -> Result<BTreeSet<String>, LintError> {
    let mut out = BTreeSet::new();
    if tree.base.is_none() {
        return Ok(out);
    }
    let base = tree.base_commit()?;
    let refused = |e: String| LintError::Refused(e);
    let nul_list = |args: &[&str]| -> Result<Vec<String>, LintError> {
        Ok(String::from_utf8_lossy(&tree.git(args).map_err(refused)?)
            .split('\0')
            .filter(|p| !p.is_empty())
            .map(str::to_string)
            .collect())
    };
    let changed = nul_list(&["diff", "--name-only", "--no-renames", "-z", &base])?;
    let changed: BTreeSet<&str> = changed
        .iter()
        .filter_map(|p| match p.as_str() {
            ROOT => Some(""),
            p => [ROOT, MAIN]
                .iter()
                .find_map(|f| p.strip_suffix(f)?.strip_suffix('/')),
        })
        .collect();
    if changed.is_empty() {
        return Ok(out);
    }
    let paths = nul_list(&["ls-tree", "-r", "--name-only", "-z", &base])?;
    let paths: Vec<&str> = paths.iter().map(String::as_str).collect();
    let root = tree
        .show(&base, ROOT)
        .ok_or_else(|| refused(format!("the base has no {ROOT}")))?;
    let files: BTreeSet<&str> = paths.iter().copied().collect();
    let before = spira_config::reach::members_in_paths(&table(ROOT, &root)?, &paths, &|f: &str| {
        files.contains(f)
    })
    .unwrap_or_default();
    let listed: BTreeSet<String> = tree
        .workspace_members(&table(ROOT, &tree.read_text(ROOT))?)
        .unwrap_or_default()
        .into_iter()
        .collect();
    for dir in before {
        if !changed.contains(dir.as_str()) && listed.contains(&dir) {
            continue;
        }
        let manifest = format!("{dir}/{ROOT}");
        let text = tree
            .show(&base, &manifest)
            .ok_or_else(|| refused(format!("the base has no {manifest}")))?;
        let has_main = files.contains(format!("{dir}/{MAIN}").as_str());
        for bin in bins_of(&manifest, &text, has_main)? {
            if !now.contains_key(&bin) {
                out.insert(bin);
            }
        }
    }
    Ok(out)
}

/// A file, or a directory holding one.
fn exists(tree: &Tree, rel: &str) -> bool {
    let path = normalize_path(rel);
    let under = format!("{path}/");
    let at = tree.entries.partition_point(|e| e.path < under);
    tree.entry(&path).is_some_and(|e| tree.content(e).is_some())
        || tree.entries[at..]
            .iter()
            .take_while(|e| e.path.starts_with(&under))
            .any(|e| tree.content(e).is_some())
}

/// The Rust source under `dir/src`, the text a bin's verbs are looked for in.
fn source(tree: &Tree, dir: &str) -> String {
    let under = format!("{dir}/src/");
    let at = tree.entries.partition_point(|e| e.path < under);
    tree.entries[at..]
        .iter()
        .take_while(|e| e.path.starts_with(&under))
        .filter(|e| e.path.ends_with(".rs"))
        .filter_map(|e| tree.content(e))
        .map(String::from_utf8_lossy)
        .collect()
}

/// What `tree` ships, and what its base did that it no longer does.
pub struct Shipped<'t> {
    tree: &'t Tree,
    bins: BTreeMap<String, String>,
    dropped: BTreeSet<String>,
    sources: RefCell<BTreeMap<String, String>>,
}

impl<'t> Shipped<'t> {
    pub fn of(tree: &'t Tree) -> Result<Self, LintError> {
        let bins = shipped(tree)?;
        let dropped = dropped(tree, &bins)?;
        Ok(Shipped {
            tree,
            bins,
            dropped,
            sources: RefCell::default(),
        })
    }

    /// Every shipped bin and compat alias.
    pub fn names(&self) -> BTreeSet<String> {
        self.bins.keys().cloned().collect()
    }

    /// [`Shipped::names`] and those the base shipped: a bare `name verb` is judged for these.
    pub fn judged_names(&self) -> BTreeSet<String> {
        self.names()
            .into_iter()
            .chain(self.dropped.clone())
            .collect()
    }

    pub fn exists(&self, rel: &str) -> bool {
        exists(self.tree, rel)
    }

    /// A shipped bin, else the script of that name under spira/, the root or cockpit/.
    fn read(&self, name: &str) -> Option<String> {
        if let Some(dir) = self.bins.get(name) {
            return Some(
                self.sources
                    .borrow_mut()
                    .entry(dir.clone())
                    .or_insert_with(|| source(self.tree, dir))
                    .clone(),
            );
        }
        ["spira/", "", "cockpit/"]
            .iter()
            .find_map(|d| self.tree.text_of(&format!("{d}{name}")))
    }

    /// The text `name`'s verbs are looked for in, a shim's together with its binary's.
    pub fn lookup(&self, name: &str) -> Option<String> {
        self.read(name)
            .map(|text| follow_shim(&text, &|n| self.read(n)))
            // Empty text has no verbs, so every `<name> <verb>` is reported.
            .or_else(|| self.dropped.contains(name).then(String::new))
    }
}
