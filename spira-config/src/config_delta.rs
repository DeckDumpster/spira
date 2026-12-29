//! The config keys a tree's delta adds or drops, applied to the layers in force and staged:
//! what `release config-stage` prints, and what a resolve for another tree reads.
//!
//! Edits are made on the TOML value, never through the typed schema this binary links: the
//! schema that knows a new key is the new release's, and the one that knows a dropped key is
//! the old release's, so neither can be trusted to round-trip the other's file.

use crate::writers::{self, Writer};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use toml::map::Map;
use toml::Value;

/// The link under the releases directory that names the active release.
pub const CURRENT: &str = "current";
pub const DELTA_PATH: &str = "spira/config-delta.toml";
pub const REGISTRY_DIRS: [&str; 2] = ["spira/conf.d", "spira/conf.toml.d"];

type Table = Map<String, Value>;

#[derive(Debug, Default, Clone, PartialEq)]
pub struct Delta {
    pub added: BTreeMap<String, Value>,
    pub removed: Vec<String>,
    /// `persona.<old>` → `persona.<new>`: the persona's table, roster entry and lane entry move.
    /// `spira.<old>` → `spira.<new>`: the operator's value is carried to the new key and the old one dropped.
    pub renamed: BTreeMap<String, String>,
    /// Keys whose value is set outright, whatever the config holds: the task-mode overrides with
    /// the entries naming a task the release does not declare dropped, and, in an undo record,
    /// the value such a drop replaced.
    pub replaced: BTreeMap<String, Value>,
    /// Keys nobody set, moving to this release's default ([`converge`]). Never read from a
    /// delta file, and unlike `replaced` a change made while the activation runs wins.
    pub converged: BTreeMap<String, Value>,
}

const TASK_MODE_OVERRIDES: &str = "SPIRA_TASK_MODE_OVERRIDES";

/// `live`, a `name=mode` list, without the entries naming a task `declared` lacks, and a line
/// naming each dropped entry; `None` when every entry names a declared task.
fn drop_undeclared_overrides(live: &str, declared: &[String]) -> Option<(String, Vec<String>)> {
    let name = |e: &str| e.split_once('=').map_or(e, |x| x.0).to_string();
    let entries = live
        .split(|c: char| c == ',' || c.is_whitespace())
        .filter(|e| !e.is_empty());
    let (kept, dropped): (Vec<&str>, Vec<&str>) =
        entries.partition(|e| declared.contains(&name(e)));
    let lines: Vec<String> = dropped
        .iter()
        .map(|e| format!("release: dropping {e} from spira.task_mode_overrides: this release does not declare task {}", name(e)))
        .collect();
    (!dropped.is_empty()).then(|| (kept.join(" "), lines))
}

impl Delta {
    pub fn is_empty(&self) -> bool {
        self.added.is_empty()
            && self.removed.is_empty()
            && self.renamed.is_empty()
            && self.replaced.is_empty()
            && self.converged.is_empty()
    }

    pub fn parse(text: &str) -> Result<Delta, String> {
        let mut d = Self::parse_unchecked(text)?;
        if let Some(k) = d.removed.iter().find(|k| d.added.contains_key(*k)) {
            return Err(format!("{k} is both added and removed"));
        }
        d.replaced.retain(|k, _| !d.removed.contains(k));
        Ok(d)
    }

    /// An undo record: a key it names both ways is restored to its added value, the one the
    /// activation dropped.
    pub fn parse_undo(text: &str) -> Result<Delta, String> {
        let mut d = Self::parse_unchecked(text)?;
        let added = &d.added;
        d.removed.retain(|k| !added.contains_key(k));
        Ok(d)
    }

    fn parse_unchecked(text: &str) -> Result<Delta, String> {
        let Value::Table(mut top) = text.parse::<Value>().map_err(|e| e.to_string())? else {
            return Err("not a TOML table".into());
        };
        let mut d = Delta::default();
        let text = &match top.remove("replaced") {
            None => text.to_string(),
            Some(Value::Table(t)) => {
                d.replaced = crate::leaf_paths(&t).into_iter().collect();
                toml::to_string(&Value::Table(top.clone())).map_err(|e| e.to_string())?
            }
            Some(_) => return Err("replaced must be a table of config keys".into()),
        };
        for (k, v) in top {
            match (k.as_str(), v) {
                ("removed", Value::Array(a)) => {
                    for item in a {
                        let Value::String(s) = item else {
                            return Err("removed must list key paths as strings".into());
                        };
                        d.removed.push(s);
                    }
                }
                ("renamed", Value::Table(t)) => {
                    for (from, to) in t {
                        let Value::String(to) = to else {
                            return Err("renamed must map key paths to key paths as strings".into());
                        };
                        match (is_spira_key(&from), is_spira_key(&to)) {
                            (true, true) => {}
                            (false, false) => {
                                persona_name(&from)?;
                                persona_name(&to)?;
                            }
                            _ => return Err(format!("{from:?} = {to:?}: a rename is persona.<old> to persona.<new>, or spira.<old> to spira.<new>")),
                        }
                        d.renamed.insert(from, to);
                    }
                }
                _ => {}
            }
        }
        d.added = crate::leaf_paths(&crate::delta_added(text)?)
            .into_iter()
            .collect();
        crate::placeholder_paths(d.added.iter().map(|(k, v)| (k.as_str(), v)))?;
        for k in d.added.keys().chain(d.removed.iter()) {
            if k.split('.').any(str::is_empty) {
                return Err(format!("{k:?} is not a dotted key path"));
            }
        }
        Ok(d)
    }

    /// The delta with each `spira.*` rename resolved against `layers`: a value the operator set
    /// under the old key becomes the new key's added value and the old key is dropped. A rename
    /// whose old key is absent changes nothing, so the new key keeps its declared default.
    pub fn expanded(&self, layers: &[Table]) -> Delta {
        let mut d = self.clone();
        for (from, to) in self.renamed.iter().filter(|(f, _)| is_spira_key(f)) {
            if let Some(v) = layers.iter().rev().find_map(|t| get(t, from)) {
                d.added.insert(to.clone(), v.clone());
                if !d.removed.contains(from) {
                    d.removed.push(from.clone());
                }
            }
        }
        d.carry_sign_ins(layers);
        d
    }

    /// The `*` paths of the sign-in keys that became `persona.<rune>.sign_ins`, resolved against
    /// `layers`: each rune's old value is added under the new key and the old keys are dropped by
    /// name. A rune that ran a declared tool keeps running it, on the sign-in that tool named.
    fn carry_sign_ins(&mut self, layers: &[Table]) {
        const OLD: [&str; 3] = [
            "persona.*.claude_config_dir",
            "persona.*.tool",
            "tool.*.signin",
        ];
        if !OLD.iter().any(|k| self.removed.iter().any(|r| r == k)) {
            return;
        }
        self.removed.retain(|r| !OLD.contains(&r.as_str()));
        let names = |table: &str| -> Vec<String> {
            let mut all: Vec<String> = layers
                .iter()
                .filter_map(|t| t.get(table).and_then(Value::as_table))
                .flat_map(|t| t.keys().cloned())
                .collect();
            all.sort();
            all.dedup();
            all
        };
        let held = |key: &str| layers.iter().rev().find_map(|t| get(t, key));
        let drop_key = |key: String, removed: &mut Vec<String>| {
            if held(&key).is_some() && !removed.contains(&key) {
                removed.push(key);
            }
        };
        for rune in names("persona") {
            let dirs = format!("persona.{rune}.claude_config_dir");
            let tool = format!("persona.{rune}.tool");
            let entry = |tool: &str, path: &str| Value::String(format!("{tool}:{path}"));
            let on_tool = held(&tool).and_then(Value::as_str).and_then(|name| {
                let signin = held(&format!("tool.{name}.signin"))?.as_str()?;
                Some(vec![entry(name, signin)])
            });
            let on_claude = || -> Vec<Value> {
                let listed = match held(&dirs) {
                    Some(Value::Array(a)) => a.iter().filter_map(Value::as_str).collect(),
                    Some(v) => v.as_str().into_iter().collect(),
                    None => Vec::new(),
                };
                listed
                    .into_iter()
                    .filter(|d: &&str| !d.is_empty())
                    .map(|d| entry(crate::CLAUDE_TOOL, d))
                    .collect()
            };
            let entries = on_tool.unwrap_or_else(on_claude);
            let key = format!("persona.{rune}.sign_ins");
            if !entries.is_empty() && held(&key).is_none() {
                self.added.insert(key, Value::Array(entries));
            }
            drop_key(dirs, &mut self.removed);
            drop_key(tool, &mut self.removed);
        }
        for name in names("tool") {
            drop_key(format!("tool.{name}.signin"), &mut self.removed);
        }
    }

    pub fn render(&self) -> String {
        let mut top = Table::new();
        if !self.removed.is_empty() {
            top.insert(
                "removed".into(),
                Value::Array(self.removed.iter().cloned().map(Value::String).collect()),
            );
        }
        if !self.renamed.is_empty() {
            top.insert(
                "renamed".into(),
                Value::Table(
                    self.renamed
                        .iter()
                        .map(|(k, v)| (k.clone(), Value::String(v.clone())))
                        .collect(),
                ),
            );
        }
        for (k, v) in &self.added {
            let _ = set(&mut top, k, v.clone());
        }
        if !self.replaced.is_empty() {
            let mut r = Table::new();
            for (k, v) in &self.replaced {
                let _ = set(&mut r, k, v.clone());
            }
            top.insert("replaced".into(), Value::Table(r));
        }
        toml::to_string_pretty(&Value::Table(top)).unwrap_or_default()
    }
}

pub fn is_spira_key(path: &str) -> bool {
    path.strip_prefix("spira.")
        .is_some_and(|n| !n.is_empty() && !n.contains('.'))
}

fn persona_name(path: &str) -> Result<&str, String> {
    match path.strip_prefix("persona.") {
        Some(n) if !n.is_empty() && !n.contains('.') => Ok(n),
        _ => Err(format!(
            "{path:?}: only persona tables can be renamed, as persona.<name>"
        )),
    }
}
/// The delta a release declares, base file and fragments together; `None` when its tree has none.
pub fn load(rel: &Path) -> Result<Option<Delta>, String> {
    let home = rel.join("spira");
    let name = || {
        let base = home.join(crate::delta::DELTA_FILE).display().to_string();
        if crate::delta::fragment_paths(&home).is_ok_and(|f| !f.is_empty()) {
            format!("{base} with {}", crate::delta::DELTA_DIR)
        } else {
            base
        }
    };
    let Some(text) = crate::delta::delta_text(&home)? else {
        return Ok(None);
    };
    let d = Delta::parse(&text).map_err(|e| format!("{}: {e}", name()))?;
    if home.join("testlib/complete.toml").is_file() {
        let added = crate::delta_added(&text).map_err(|e| format!("{}: {e}", name()))?;
        crate::check_delta(&home, &added).map_err(|e| format!("{}: {e}", name()))?;
    }
    Ok(Some(d))
}

pub fn get<'a>(t: &'a Table, path: &str) -> Option<&'a Value> {
    let mut cur = t;
    let mut parts = path.split('.').peekable();
    while let Some(p) = parts.next() {
        let v = cur.get(p)?;
        if parts.peek().is_none() {
            return Some(v);
        }
        cur = v.as_table()?;
    }
    None
}

pub fn set(t: &mut Table, path: &str, v: Value) -> Result<(), String> {
    let parts: Vec<&str> = path.split('.').collect();
    let (last, dirs) = parts.split_last().ok_or("empty key path")?;
    let mut cur = t;
    for d in dirs {
        let e = cur
            .entry(d.to_string())
            .or_insert_with(|| Value::Table(Table::new()));
        cur = e
            .as_table_mut()
            .ok_or_else(|| format!("cannot set {path}: {d} is not a table"))?;
    }
    cur.insert(last.to_string(), v);
    Ok(())
}

pub fn remove(t: &mut Table, path: &str) -> Option<Value> {
    let parts: Vec<&str> = path.split('.').collect();
    let (last, dirs) = parts.split_last()?;
    let mut cur = t;
    for d in dirs {
        cur = cur.get_mut(*d)?.as_table_mut()?;
    }
    cur.remove(*last)
}

/// `delta` applied to `original`: the added keys (one an operator already set stays; one held as
/// the empty string was written undefaulted by an install and takes the release's value), then
/// the keys `retired` (left by the previous activation) removed, and what undoes both. The
/// delta's own dropped keys are removed only when `defer` is off: a process still running the
/// previous release's code resolves them until it exits.
pub fn apply(
    original: &[Table],
    delta: &Delta,
    retired: &[String],
    defer: bool,
) -> Result<(Vec<Table>, Vec<Table>, Delta), String> {
    let delta = &delta.expanded(original);
    let mut pre = original.to_vec();
    let mut undo = Delta::default();
    for (k, v) in &delta.added {
        let blank = |t: &Table| get(t, k).and_then(Value::as_str) == Some("");
        if pre.iter().any(|t| get(t, k).is_some() && !blank(t)) {
            continue;
        }
        if pre.iter().any(blank) {
            for t in pre.iter_mut().filter(|t| blank(t)) {
                set(t, k, v.clone())?;
            }
            continue;
        }
        set(&mut pre[0], k, v.clone())?;
        undo.removed.push(k.clone());
    }
    for (k, v) in &delta.replaced {
        match (0..pre.len()).rev().find(|&i| get(&pre[i], k).is_some()) {
            Some(i) => {
                let old = get(&pre[i], k).cloned().unwrap_or_else(|| v.clone());
                if old != *v {
                    set(&mut pre[i], k, v.clone())?;
                    undo.replaced.insert(k.clone(), old);
                }
            }
            None => {
                set(&mut pre[0], k, v.clone())?;
                undo.removed.push(k.clone());
            }
        }
    }
    for (k, v) in &delta.converged {
        let Some(i) = (0..pre.len()).rev().find(|&i| get(&pre[i], k).is_some()) else {
            continue;
        };
        if let Some(old) = get(&pre[i], k).cloned() {
            set(&mut pre[i], k, v.clone())?;
            if !undo.removed.contains(k) {
                undo.replaced.insert(k.clone(), old);
            }
        }
    }
    let mut post = pre.clone();
    let dropping = retired
        .iter()
        .chain(delta.removed.iter().filter(|_| !defer));
    for k in dropping {
        for t in post.iter_mut() {
            remove(t, k);
        }
        if let Some(v) = original.iter().find_map(|t| get(t, k)) {
            if undo.replaced.contains_key(k) {
                continue;
            }
            undo.added.entry(k.clone()).or_insert_with(|| v.clone());
        }
    }
    for (from, to) in delta.renamed.iter().filter(|(f, _)| !is_spira_key(f)) {
        let (old, new) = (persona_name(from)?, persona_name(to)?);
        let mut moved = false;
        for t in post.iter_mut() {
            let text =
                toml::to_string_pretty(&Value::Table(t.clone())).map_err(|e| e.to_string())?;
            let out = crate::rename::rename_persona_lenient(&text, old, new)?;
            let Value::Table(renamed) = out.parse::<Value>().map_err(|e| e.to_string())? else {
                return Err("rename left a non-table".into());
            };
            if renamed != *t {
                *t = renamed;
                moved = true;
            }
        }
        if moved {
            undo.renamed.insert(to.clone(), from.clone());
        }
    }
    Ok((pre, post, undo))
}

#[allow(clippy::type_complexity)]
pub fn read_layers(spec: &str) -> Result<(Vec<PathBuf>, Vec<String>, Vec<Table>), String> {
    let files: Vec<PathBuf> = spec
        .split(':')
        .filter(|p| !p.is_empty())
        .map(PathBuf::from)
        .collect();
    if files.is_empty() {
        return Err(
            "this release declares config changes but SPIRA_TOML names no file to apply them to"
                .into(),
        );
    }
    let (mut original_text, mut original) = (Vec::new(), Vec::new());
    for f in &files {
        let text =
            fs::read_to_string(f).map_err(|e| format!("cannot read {}: {e}", f.display()))?;
        let Value::Table(t) = text
            .parse::<Value>()
            .map_err(|e| format!("{}: {e}", f.display()))?
        else {
            return Err(format!("{}: not a TOML table", f.display()));
        };
        original_text.push(text);
        original.push(t);
    }
    Ok((files, original_text, original))
}

pub fn releases_of(original: &[Table], flag: Option<&Path>) -> Option<PathBuf> {
    let from_layers = original
        .iter()
        .rev()
        .find_map(|t| get(t, "spira.releases").and_then(Value::as_str))
        .filter(|s| !s.is_empty())
        .map(PathBuf::from);
    flag.map(Path::to_path_buf).or(from_layers)
}

/// [`staged_for_resolution`] for a source tree (or release) at `tree`: the round VM stages
/// the delta its head declares before any release exists to read it from.
pub fn staged_for_tree(spec: &str, tree: &Path) -> Result<Option<(PathBuf, String)>, String> {
    let (files, _, original) = read_layers(spec)?;
    stage_tree_delta(&files, &original, tree)
}

pub fn stage_tree_delta(
    files: &[PathBuf],
    original: &[Table],
    tree: &Path,
) -> Result<Option<(PathBuf, String)>, String> {
    let active = original
        .iter()
        .rev()
        .find_map(|t| get(t, "spira.releases").and_then(Value::as_str))
        .filter(|s| !s.is_empty())
        .map(|r| Path::new(r).join(CURRENT));
    let mut delta = complete(original, tree, active.as_deref(), load(tree)?)?.unwrap_or_default();
    if let Some(active) = &active {
        converge(files, original, tree, active, &mut delta)?;
    }
    if delta.is_empty() {
        return Ok(None);
    }
    let (_, post, _) = apply(original, &delta, &[], true)?;
    let dir = scratch_dir()?;
    let mut staged = Vec::new();
    for (i, t) in post.iter().enumerate() {
        let p = dir.join(format!("layer{i}.toml"));
        let text = toml::to_string_pretty(&Value::Table(t.clone())).map_err(|e| e.to_string())?;
        if let Err(e) = fs::write(&p, text) {
            let _ = fs::remove_dir_all(&dir);
            return Err(format!("cannot write {}: {e}", p.display()));
        }
        staged.push(p.display().to_string());
    }
    Ok(Some((dir, staged.join(":"))))
}

pub fn scratch_dir() -> Result<PathBuf, String> {
    let d = std::env::temp_dir().join(format!(
        "release-config-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    fs::create_dir_all(&d).map_err(|e| format!("cannot create {}: {e}", d.display()))?;
    Ok(d)
}

pub fn registry_keys(rel: &Path) -> Result<Vec<crate::registry::RegistryKey>, String> {
    let mut keys = Vec::new();
    for dir in REGISTRY_DIRS {
        let dir = rel.join(dir);
        if dir.is_dir() {
            keys.extend(crate::registry::load(&dir)?.into_values());
        }
    }
    Ok(keys)
}

/// The release's delta plus the registry default of every key its registry declares, the layers lack and the delta does not
/// mention, so a key added to the registry without a delta entry still reaches the config.
/// A key the running release already declared is added too: the new release resolves every key.
/// A new key whose default is absent or computed refuses, naming it. `None` when there is nothing
/// to apply.
pub fn complete(
    original: &[Table],
    rel: &Path,
    active: Option<&Path>,
    delta: Option<Delta>,
) -> Result<Option<Delta>, String> {
    let (d, unset) = completion(original, rel, active, delta)?;
    if !unset.is_empty() {
        return Err(format!(
            "this release makes config keys REQUIRED that this box does not set, and its config delta does not set them; set each in the config (or ship the value in config-delta.toml) and retry; nothing changed:\n  {}",
            unset.join("\n  ")
        ));
    }
    Ok((!d.is_empty()).then_some(d))
}

/// [`complete`]'s delta, and the REQUIRED keys nothing sets.
pub fn completion(
    original: &[Table],
    rel: &Path,
    active: Option<&Path>,
    delta: Option<Delta>,
) -> Result<(Delta, Vec<String>), String> {
    let mut d = delta.unwrap_or_default();
    let mut unset = Vec::new();
    let known: std::collections::BTreeSet<String> = match active {
        Some(a) => registry_keys(a)?.into_iter().map(|k| k.name).collect(),
        None => Default::default(),
    };
    for k in registry_keys(rel)? {
        let path = key_path(&k.name);
        if k.name == TASK_MODE_OVERRIDES && !d.replaced.contains_key(&path) {
            let live = original
                .iter()
                .rev()
                .find_map(|t| get(t, &path))
                .and_then(Value::as_str);
            if let Some(live) = live.filter(|l| !l.trim().is_empty()) {
                match declared_tasks(rel)? {
                    Some(declared) => {
                        if let Some((kept, lines)) = drop_undeclared_overrides(live, &declared) {
                            for line in lines {
                                eprintln!("{line}");
                            }
                            d.replaced.insert(path.clone(), Value::String(kept));
                        }
                    }
                    None => {
                        return Err(format!(
                            "spira.task_mode_overrides is {live:?} but this release declares no task (no task.toml under it); nothing changed"
                        ));
                    }
                }
            }
        }
        if d.added.contains_key(&path)
            || d.removed.contains(&path)
            || original.iter().any(|t| get(t, &path).is_some())
        {
            continue;
        }
        if known.contains(&k.name) {
            if let Ok(v) = literal_default(&k) {
                d.added.insert(path, v);
            }
            continue;
        }
        if k.required && active.is_some() {
            unset.push(format!("{} (config key {path}): {}", k.name, k.doc));
            continue;
        }
        if let Ok(v) = literal_default(&k) {
            d.added.insert(path, v);
        }
        // No literal default, or one computed on the box: the key is optional and its code supplies
        // the value; refusing it would block a host with no active release.
    }
    if let Some(active) = active {
        roster_new_personas(original, rel, active, &mut d);
    }
    unroster_retired_personas(original, rel, &mut d);
    Ok((d, unset))
}

/// The tasks the release at `rel` declares; `None` for a tree that declares none.
fn declared_tasks(rel: &Path) -> Result<Option<Vec<String>>, String> {
    let found = task_declaration::declared_names(rel)?;
    Ok((!found.is_empty()).then_some(found))
}

/// The called personas `home` ships; empty when it has no runes to read.
fn called_personas(rel: &Path) -> std::collections::BTreeSet<String> {
    let Ok(dir) = fs::read_dir(rel.join("spira/runes")) else {
        return Default::default();
    };
    dir.flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "rune"))
        .filter(|p| {
            !fs::read_to_string(p)
                .unwrap_or_default()
                .lines()
                .any(|l| l.trim() == "RUNE_CALL=operator")
        })
        .filter_map(|p| Some(p.file_stem()?.to_str()?.to_string()))
        .collect()
}

/// A persona this release ships and the running one does not joins an explicit `spira.runes`:
/// an unrostered persona is never called, and nobody edits the live roster by hand. One the
/// running release already ships keeps the operator's choice.
fn roster_new_personas(original: &[Table], rel: &Path, active: &Path, d: &mut Delta) {
    const ROSTER: &str = "spira.runes";
    let shipped = called_personas(active);
    if shipped.is_empty() {
        return;
    }
    let new: Vec<String> = called_personas(rel).difference(&shipped).cloned().collect();
    let live = original.iter().rev().find_map(|t| get(t, ROSTER));
    let Some(roster) = live.or_else(|| d.added.get(ROSTER)) else {
        return;
    };
    let mut names: Vec<String> = match roster {
        Value::Array(a) => a
            .iter()
            .filter_map(|v| v.as_str())
            .map(String::from)
            .collect(),
        Value::String(s) => s.split_whitespace().map(String::from).collect(),
        _ => return,
    };
    let missing: Vec<String> = new.into_iter().filter(|n| !names.contains(n)).collect();
    if names.is_empty() || missing.is_empty() {
        return;
    }
    names.extend(missing);
    let grown = match roster {
        Value::String(_) => Value::String(names.join(" ")),
        _ => Value::Array(names.into_iter().map(Value::String).collect()),
    };
    let into = if live.is_some() {
        &mut d.replaced
    } else {
        &mut d.added
    };
    into.insert(ROSTER.into(), grown);
}

/// Personas no release ships any more. A box keeps one on its explicit roster until it is taken
/// off, and a rostered name with no model table is refused, so it goes with its table.
const RETIRED_PERSONAS: &[&str] = &["ops"];

fn unroster_retired_personas(original: &[Table], rel: &Path, d: &mut Delta) {
    const ROSTER: &str = "spira.runes";
    let shipped = called_personas(rel);
    if shipped.is_empty() {
        return;
    }
    let live = original.iter().rev().find_map(|t| get(t, ROSTER));
    let Some(roster) = d
        .replaced
        .get(ROSTER)
        .or(live)
        .or_else(|| d.added.get(ROSTER))
    else {
        return;
    };
    let names: Vec<String> = match roster {
        Value::Array(a) => a
            .iter()
            .filter_map(|v| v.as_str())
            .map(String::from)
            .collect(),
        Value::String(s) => s.split_whitespace().map(String::from).collect(),
        _ => return,
    };
    let kept: Vec<String> = names
        .iter()
        .filter(|n| !RETIRED_PERSONAS.contains(&n.as_str()) || shipped.contains(*n))
        .cloned()
        .collect();
    if kept == names {
        return;
    }
    let pruned = match roster {
        Value::String(_) => Value::String(kept.join(" ")),
        _ => Value::Array(kept.into_iter().map(Value::String).collect()),
    };
    let into = if live.is_some() {
        &mut d.replaced
    } else {
        &mut d.added
    };
    into.insert(ROSTER.into(), pruned);
}

/// Whether the two paths are one release: activating it again changes no shipped default, and the
/// undo record kept for it must survive.
fn same_release(a: &Path, b: &Path) -> bool {
    matches!((fs::canonicalize(a), fs::canonicalize(b)), (Ok(a), Ok(b)) if a == b)
}

/// Gives `delta` the default `rel` ships for each key the config holds and neither the operator
/// nor install wrote; a key with no writer record moves only off the default `replaced` shipped.
/// Returns one line for each key kept whose shipped default moved, or that could not be judged.
pub fn converge(
    files: &[PathBuf],
    original: &[Table],
    rel: &Path,
    replaced: &Path,
    delta: &mut Delta,
) -> Result<Vec<String>, String> {
    if same_release(rel, replaced) {
        return Ok(Vec::new());
    }
    let records: Vec<_> = files.iter().map(|f| writers::read(f)).collect();
    let shipped_before: BTreeMap<String, Option<Value>> = registry_keys(replaced)?
        .iter()
        .map(|k| (key_path(&k.name), literal_default(k).ok()))
        .collect();
    let holding = |path: &str| {
        (0..original.len())
            .rev()
            .find_map(|i| get(&original[i], path).map(|v| (i, v)))
    };
    let blank = |v: &Value| v.as_str() == Some("");
    let mut kept = Vec::new();
    for k in registry_keys(rel)? {
        let Ok(new) = literal_default(&k) else {
            continue;
        };
        let path = key_path(&k.name);
        if delta.removed.contains(&path) || delta.replaced.contains_key(&path) {
            continue;
        }
        let renamed_from = delta.renamed.iter().find_map(|(from, to)| {
            (*to == path && is_spira_key(from) && holding(from).is_some()).then_some(from.as_str())
        });
        let held = match (holding(&path), renamed_from) {
            (Some((_, v)), Some(from)) if blank(v) => Some(from),
            (Some(_), _) => Some(path.as_str()),
            (None, from) => from,
        };
        let Some((held, (layer, live))) = held.and_then(|h| Some((h, holding(h)?))) else {
            continue;
        };
        if *live == new || (blank(live) && delta.added.contains_key(&path)) {
            continue;
        }
        let before = shipped_before.get(held);
        let moved = before.is_some_and(|b| b.as_ref() != Some(&new));
        let at_old = before.is_some_and(|b| b.as_ref() == Some(live));
        let keep = |why: String| format!("config: kept {path} = {live}; {why}");
        let by = match &records[layer] {
            Ok(r) => r.get(held).copied(),
            Err(e) => {
                kept.push(keep(format!("this release ships {new}, and {e}")));
                continue;
            }
        };
        let comparable = at_old || std::mem::discriminant(live) == std::mem::discriminant(&new);
        if !comparable && by != Some(Writer::Program) {
            kept.push(keep(format!(
                "it cannot be compared with {new}, which this release ships, being of another type"
            )));
            continue;
        }
        let takes_new = match by {
            Some(Writer::Operator | Writer::Install) => false,
            Some(Writer::Program) => true,
            None => at_old,
        };
        if takes_new {
            delta.converged.insert(path.clone(), new);
        } else if moved {
            kept.push(keep(format!(
                "this release ships {new} (writer record: {})",
                by.map_or("none", Writer::as_str)
            )));
        }
    }
    Ok(kept)
}

fn literal_default(k: &crate::registry::RegistryKey) -> Result<Value, String> {
    crate::registry::literal_default(k)
}

pub fn key_path(registry_name: &str) -> String {
    format!(
        "spira.{}",
        registry_name
            .strip_prefix("SPIRA_")
            .unwrap_or(registry_name)
            .to_ascii_lowercase()
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(t3kr2ae)]
    #[test]
    fn an_override_naming_a_task_the_release_does_not_declare_is_dropped_with_a_line_naming_it() {
        let declared = vec!["heartbeat".to_string(), "asks".to_string()];
        let (kept, lines) =
            drop_undeclared_overrides("heartbeat=observe gone.task=act asks=act", &declared)
                .expect("one entry is dropped");
        assert_eq!(kept, "heartbeat=observe asks=act");
        assert_eq!(lines.len(), 1);
        assert!(lines[0].contains("gone.task"), "{lines:?}");
        assert!(
            drop_undeclared_overrides("heartbeat=observe", &declared).is_none(),
            "control: a list naming only declared tasks is left alone"
        );
    }
}
