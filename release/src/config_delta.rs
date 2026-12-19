//! The config keys a release adds or drops (DESIGN.md "config delta"): declared in the
//! release's own tree, applied to the one source by `activate`, checked by the release's own
//! `spira-config` before anything is touched.
//!
//! Edits are made on the TOML value, never through the typed schema this binary links: the
//! schema that knows a new key is the new release's, and the one that knows a dropped key is
//! the old release's, so neither can be trusted to round-trip the other's file.

use crate::config::Config;
use crate::fsutil;
use spira_config::bounded::Counted as _;
use spira_config::writers::{self, Records, Writer};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use toml::map::Map;
use toml::Value;

pub const DELTA_PATH: &str = "spira/config-delta.toml";
const UNDO_DIR: &str = "config-undo";
const RETIRED_FILE: &str = "config-retired";
const REGISTRY_DIRS: [&str; 2] = ["spira/conf.d", "spira/conf.toml.d"];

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
        let d = Self::parse_unchecked(text)?;
        if let Some(k) = d.removed.iter().find(|k| d.added.contains_key(*k)) {
            return Err(format!("{k} is both added and removed"));
        }
        if let Some(k) = d.removed.iter().find(|k| d.replaced.contains_key(*k)) {
            return Err(format!("{k} is both replaced and removed"));
        }
        Ok(d)
    }

    /// An undo record: a key it names both ways is restored to its added value, the one the
    /// activation dropped.
    fn parse_undo(text: &str) -> Result<Delta, String> {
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
                d.replaced = spira_config::leaf_paths(&t).into_iter().collect();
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
        d.added = spira_config::leaf_paths(&spira_config::delta_added(text)?)
            .into_iter()
            .collect();
        spira_config::placeholder_paths(d.added.iter().map(|(k, v)| (k.as_str(), v)))?;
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
                    .map(|d| entry(spira_config::CLAUDE_TOOL, d))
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

fn is_spira_key(path: &str) -> bool {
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
        let base = home
            .join(spira_config::delta::DELTA_FILE)
            .display()
            .to_string();
        if spira_config::delta::fragment_paths(&home).is_ok_and(|f| !f.is_empty()) {
            format!("{base} with {}", spira_config::delta::DELTA_DIR)
        } else {
            base
        }
    };
    let Some(text) = spira_config::delta::delta_text(&home)? else {
        return Ok(None);
    };
    let d = Delta::parse(&text).map_err(|e| format!("{}: {e}", name()))?;
    if home.join("testlib/complete.toml").is_file() {
        let added = spira_config::delta_added(&text).map_err(|e| format!("{}: {e}", name()))?;
        spira_config::check_delta(&home, &added).map_err(|e| format!("{}: {e}", name()))?;
    }
    Ok(Some(d))
}

pub fn undo_path(state: &Path, sha: &str) -> PathBuf {
    state.join(UNDO_DIR).join(sha)
}

/// The record of how to put the config back for a rollback off `sha`, if one was kept.
pub fn load_undo(state: &Path, sha: &str) -> Result<Option<Delta>, String> {
    let p = undo_path(state, sha);
    match fs::read_to_string(&p) {
        Ok(t) => Delta::parse_undo(&t)
            .or_else(|e| legacy_undo(&t).ok_or(e))
            .map(Some)
            .map_err(|e| format!("{}: {e}", p.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("cannot read {}: {e}", p.display())),
    }
}

/// An undo record written before the delta took the config's own shape: its keys sat in an `[added]` table.
fn legacy_undo(text: &str) -> Option<Delta> {
    let Value::Table(mut top) = text.parse::<Value>().ok()? else {
        return None;
    };
    let Some(Value::Table(added)) = top.remove("added") else {
        return None;
    };
    let mut d = Delta::parse(&toml::to_string(&Value::Table(top)).ok()?).ok()?;
    d.added = added.into_iter().collect();
    Some(d)
}

/// Keeps `undo` and who had written what it puts back. An empty undo, as re-activating the
/// release in force gives, leaves the record already kept.
pub fn save_undo(state: &Path, sha: &str, undo: &Delta, records: &Records) -> Result<(), String> {
    if undo.is_empty() {
        return Ok(());
    }
    let p = undo_path(state, sha);
    fs::create_dir_all(p.parent().unwrap_or(state))
        .map_err(|e| format!("cannot create {}: {e}", state.join(UNDO_DIR).display()))?;
    let json = serde_json::to_string(records).map_err(|e| e.to_string())?;
    fsutil::write_atomic(&undo_writers_path(state, sha), &json)?;
    fsutil::write_atomic(&p, &undo.render())
}

/// Keys an earlier activation left in the config because a process running the code before it
/// may still resolve them; the next activation removes them.
pub fn load_retired(state: &Path) -> Vec<String> {
    fs::read_to_string(state.join(RETIRED_FILE))
        .map(|t| {
            t.lines()
                .map(str::trim)
                .filter(|l| !l.is_empty())
                .map(String::from)
                .collect()
        })
        .unwrap_or_default()
}

pub fn save_retired(state: &Path, keys: &[String]) -> Result<(), String> {
    let p = state.join(RETIRED_FILE);
    if keys.is_empty() {
        let _ = fs::remove_file(&p);
        return Ok(());
    }
    fsutil::write_atomic(&p, &format!("{}\n", keys.join("\n")))
}

pub fn clear_undo(state: &Path, sha: &str) {
    let _ = fs::remove_file(undo_path(state, sha));
    let _ = fs::remove_file(undo_writers_path(state, sha));
}

/// Kept beside the undo record, not in it: an older release reads every table there as keys.
fn undo_writers_path(state: &Path, sha: &str) -> PathBuf {
    state.join(UNDO_DIR).join(format!("{sha}.writers"))
}

/// Who had written the keys a rollback off `sha` puts back.
pub fn load_undo_writers(state: &Path, sha: &str) -> Result<Records, String> {
    let p = undo_writers_path(state, sha);
    match fs::read_to_string(&p) {
        Ok(t) => serde_json::from_str(&t).map_err(|e| format!("{}: {e}", p.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Records::new()),
        Err(e) => Err(format!("cannot read {}: {e}", p.display())),
    }
}

fn under(key: &str, path: &str) -> bool {
    key.strip_prefix(path)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with('.'))
}

/// The records the renames in `delta` move: first for the `spira` keys `apply` creates, which
/// replace whatever a blank new key held, then for the persona tables, which fill. A new key
/// already set keeps its own value and record.
fn renamed_records(delta: &Delta, original: &[Table], in_force: &Records) -> (Records, Records) {
    let (mut spira, mut persona) = (Records::new(), Records::new());
    for (from, to) in &delta.renamed {
        let set_already = original
            .iter()
            .any(|t| get(t, to).is_some_and(|v| v.as_str() != Some("")));
        let moved = match is_spira_key(from) {
            true if set_already => continue,
            true => &mut spira,
            false => &mut persona,
        };
        for (key, by) in in_force.iter().filter(|(k, _)| under(k, from)) {
            moved.insert(format!("{to}{}", &key[from.len()..]), *by);
        }
    }
    (spira, persona)
}

fn get<'a>(t: &'a Table, path: &str) -> Option<&'a Value> {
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

fn set(t: &mut Table, path: &str, v: Value) -> Result<(), String> {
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

fn remove(t: &mut Table, path: &str) -> Option<Value> {
    let parts: Vec<&str> = path.split('.').collect();
    let (last, dirs) = parts.split_last()?;
    let mut cur = t;
    for d in dirs {
        cur = cur.get_mut(*d)?.as_table_mut()?;
    }
    cur.remove(*last)
}

/// A delta resolved against the config files in force, validated by the target release.
pub struct Txn {
    files: Vec<PathBuf>,
    original_text: Vec<String>,
    original: Vec<Table>,
    pre: Vec<Table>,
    post: Vec<Table>,
    /// What puts the config back for a rollback: the keys this added, the values this dropped.
    pub undo: Delta,
    /// Who had written the values `undo` puts back.
    pub undo_writers: Records,
    /// Each layer's writer record as the activation found it; `None` where it cannot be read.
    records: Vec<Option<Records>>,
    /// Records that replace those of the keys the pre write gives a renamed key's value.
    moved: Records,
    /// Records for the keys this writes that another key, or an earlier activation, held.
    carried: Records,
    /// Key paths (and the tables under them) the delta sets outright: a concurrent change to one does not stop the write.
    forced: Vec<String>,
    /// The dropped keys this activation leaves in the config until the next one.
    pub deferred: Vec<String>,
}

/// `delta` applied to `original`: the added keys (one an operator already set stays; one held as
/// the empty string was written undefaulted by an install and takes the release's value), then
/// the keys `retired` (left by the previous activation) removed, and what undoes both. The
/// delta's own dropped keys are removed only when `defer` is off: a process still running the
/// previous release's code resolves them until it exits.
pub(crate) fn apply(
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
            let out = spira_config::rename::rename_persona_lenient(&text, old, new)?;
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
fn read_layers(spec: &str) -> Result<(Vec<PathBuf>, Vec<String>, Vec<Table>), String> {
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

/// The layers `spec` names with the release's whole delta applied, staged in a scratch dir:
/// what a binary of `sha` must resolve its config from BEFORE `activate` has written the
/// delta, since that binary's registry requires the keys the delta adds and its schema
/// refuses the keys the delta drops. `None` when the release declares no delta, or the
/// releases directory (`releases` flag, else `spira.releases` in the layers) cannot be told —
/// the caller's plain resolution then reports whatever is wrong.
pub fn staged_for_resolution(
    spec: &str,
    releases: Option<&Path>,
    sha: &str,
) -> Result<Option<(PathBuf, String)>, String> {
    let (files, _, original) = read_layers(spec)?;
    let Some(releases) = releases_of(&original, releases) else {
        return Ok(None);
    };
    stage_tree_delta(&files, &original, &releases.join(sha))
}

fn releases_of(original: &[Table], flag: Option<&Path>) -> Option<PathBuf> {
    let from_layers = original
        .iter()
        .rev()
        .find_map(|t| get(t, "spira.releases").and_then(Value::as_str))
        .filter(|s| !s.is_empty())
        .map(PathBuf::from);
    flag.map(Path::to_path_buf).or(from_layers)
}

/// The releases directory the layers `spec` name (or the `releases` flag) give, read from the
/// TOML itself so no registry resolution — and no process-wide config cache — is touched.
pub fn releases_for_spec(spec: &str, flag: Option<&Path>) -> Result<Option<PathBuf>, String> {
    Ok(releases_of(&read_layers(spec)?.2, flag))
}

/// [`staged_for_resolution`] for a source tree (or release) at `tree`: the round VM stages
/// the delta its head declares before any release exists to read it from.
pub fn staged_for_tree(spec: &str, tree: &Path) -> Result<Option<(PathBuf, String)>, String> {
    let (files, _, original) = read_layers(spec)?;
    stage_tree_delta(&files, &original, tree)
}

/// [`staged_for_tree`] for a commit not yet built: `build` runs the candidate's binaries
/// against production config before any release directory exists to read the delta from.
pub fn staged_for_commit(
    git: &dyn crate::git::Git,
    spec: &str,
    repo: &Path,
    commit: &str,
) -> Result<Option<(PathBuf, String)>, String> {
    let (files, _, original) = read_layers(spec)?;
    let sha = git.resolve(repo, commit)?;
    let tree = scratch_dir()?;
    let staged = git
        .archive(repo, &sha, &tree)
        .and_then(|()| stage_tree_delta(&files, &original, &tree));
    let _ = fs::remove_dir_all(&tree);
    staged
}

fn stage_tree_delta(
    files: &[PathBuf],
    original: &[Table],
    tree: &Path,
) -> Result<Option<(PathBuf, String)>, String> {
    let active = original
        .iter()
        .rev()
        .find_map(|t| get(t, "spira.releases").and_then(Value::as_str))
        .filter(|s| !s.is_empty())
        .map(|r| Path::new(r).join(crate::activate::CURRENT));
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

/// Resolve `delta` against the layers `$SPIRA_TOML` names, and have `rel`'s own `spira-config`
/// validate the result. Nothing on disk changes. An added key already present in any layer
/// is the operator's and is left as it is.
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

pub(crate) fn registry_keys(
    rel: &Path,
) -> Result<Vec<spira_config::registry::RegistryKey>, String> {
    let mut keys = Vec::new();
    for dir in REGISTRY_DIRS {
        let dir = rel.join(dir);
        if dir.is_dir() {
            keys.extend(spira_config::registry::load(&dir)?.into_values());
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
    if !unset.is_empty() {
        return Err(format!(
            "this release makes config keys REQUIRED that this box does not set, and its config delta does not set them; set each in the config (or ship the value in config-delta.toml) and retry; nothing changed:\n  {}",
            unset.join("\n  ")
        ));
    }
    Ok((!d.is_empty()).then_some(d))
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

/// Whether `rel` carries a registry and `cfg` names the config to resolve it against: such a
/// release is checked for resolving every key even when it declares no change.
pub fn must_resolve(cfg: &Config, rel: &Path) -> bool {
    cfg.toml_spec().is_some()
        && REGISTRY_DIRS.iter().any(|d| rel.join(d).is_dir())
        && fsutil::is_executable(&rel.join("bin/spira-config"))
}

/// [`complete`] and [`converge`] against the layers `cfg` names, and a line for each key kept
/// back; `delta` as it stands when no layer is named.
pub fn complete_for(
    cfg: &Config,
    rel: &Path,
    delta: Option<Delta>,
) -> Result<(Option<Delta>, Vec<String>), String> {
    let spec = match cfg.toml_spec() {
        Some(spec) if REGISTRY_DIRS.iter().any(|d| rel.join(d).is_dir()) => spec,
        _ => return Ok((delta, Vec::new())),
    };
    let (files, _, original) = read_layers(&spec)?;
    let active = cfg.releases.join(crate::activate::CURRENT);
    let mut d = complete(&original, rel, Some(&active), delta)?.unwrap_or_default();
    let kept = converge(&files, &original, rel, &active, &mut d)?;
    Ok(((!d.is_empty()).then_some(d), kept))
}

/// Whether the two paths are one release: activating it again changes no shipped default, and the
/// undo record kept for it must survive.
fn same_release(a: &Path, b: &Path) -> bool {
    matches!((fs::canonicalize(a), fs::canonicalize(b)), (Ok(a), Ok(b)) if a == b)
}

/// Gives `delta` the default `rel` ships for each key the config holds and neither the operator
/// nor install wrote; a key with no writer record moves only off the default `replaced` shipped.
/// Returns one line for each key kept whose shipped default moved, or that could not be judged.
fn converge(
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

/// [`converge`] for an install, which applies no delta: writes the converged keys over the
/// config in force and returns the lines to print. Nothing here stops the install.
pub fn converge_in_place(cfg: &Config, rel: &Path, replaced: &Path) -> Vec<String> {
    let Some(spec) = cfg.toml_spec() else {
        return Vec::new();
    };
    let run = || {
        let (files, _, original) = read_layers(&spec)?;
        let mut delta = Delta::default();
        let kept = converge(&files, &original, rel, replaced, &mut delta)?;
        if !delta.converged.is_empty() {
            assemble(cfg, rel, &delta, false)?.apply_pre()?;
        }
        Ok::<_, String>(kept)
    };
    run().unwrap_or_else(|e| {
        vec![format!(
            "config: not converged, so every key keeps its value: {e}"
        )]
    })
}

fn literal_default(k: &spira_config::registry::RegistryKey) -> Result<Value, String> {
    spira_config::registry::literal_default(k)
}

fn key_path(registry_name: &str) -> String {
    format!(
        "spira.{}",
        registry_name
            .strip_prefix("SPIRA_")
            .unwrap_or(registry_name)
            .to_ascii_lowercase()
    )
}

/// `retired` split into the keys to drop now and the keys to hold: the release being replaced
/// still declares a held key, so its running processes would refuse a config without it.
fn split_retired(
    retired: Vec<String>,
    active: &Path,
) -> Result<(Vec<String>, Vec<String>), String> {
    if retired.is_empty() || !active.exists() {
        return Ok((retired, Vec::new()));
    }
    let declared = declared_paths(active)?;
    Ok(retired.into_iter().partition(|k| !declared.contains(k)))
}

fn declared_paths(rel: &Path) -> Result<std::collections::BTreeSet<String>, String> {
    Ok(registry_keys(rel)?
        .into_iter()
        .map(|k| key_path(&k.name))
        .collect())
}

/// The retired keys `rel`'s registry does not declare; one it declares again is live, not retired.
fn still_retired(retired: Vec<String>, rel: &Path) -> Result<Vec<String>, String> {
    if retired.is_empty() {
        return Ok(retired);
    }
    let declared = declared_paths(rel)?;
    Ok(retired
        .into_iter()
        .filter(|k| !declared.contains(k))
        .collect())
}

/// `defer` leaves the delta's dropped keys in the config for one more activation; a rollback
/// passes `false`, since the release it returns to rejects keys it does not know.
pub fn prepare(cfg: &Config, rel: &Path, delta: &Delta, defer: bool) -> Result<Txn, String> {
    let txn = assemble(cfg, rel, delta, defer)?;
    txn.validate(cfg, rel)?;
    Ok(txn)
}

/// [`prepare`] without the release's own check of the result.
fn assemble(cfg: &Config, rel: &Path, delta: &Delta, defer: bool) -> Result<Txn, String> {
    let spec = cfg.toml_spec().ok_or(
        "this release declares config changes but SPIRA_TOML names no file to apply them to",
    )?;
    let (files, original_text, original) = read_layers(&spec)?;
    let expanded = delta.expanded(&original);
    let (retired, held) = if defer {
        let mut retired = still_retired(load_retired(&cfg.state_dir()?), rel)?;
        retired.retain(|k| !expanded.added.contains_key(k));
        split_retired(retired, &cfg.releases.join(crate::activate::CURRENT))?
    } else {
        Default::default()
    };
    let (pre, post, undo) = apply(&original, delta, &retired, defer)?;
    if defer {
        refuse_empty_required(&post, rel)?;
    }
    // An unreadable record stops nothing: its layer is written and the record left as found.
    let records = files.iter().map(|f| writers::read(f).ok()).collect();
    let in_force = writers::in_force(&files).unwrap_or_default();
    let (moved, carried) = renamed_records(delta, &original, &in_force);
    let undo_writers = in_force
        .into_iter()
        .filter(|(k, _)| undo.added.keys().any(|dropped| under(k, dropped)))
        .collect();
    let delta = &expanded;
    let mut deferred: Vec<String> = if defer {
        delta
            .removed
            .iter()
            .filter(|k| original.iter().any(|t| get(t, k).is_some()))
            .cloned()
            .collect()
    } else {
        Vec::new()
    };
    for k in held {
        if !deferred.contains(&k) {
            deferred.push(k);
        }
    }
    Ok(Txn {
        files,
        original_text,
        original,
        pre,
        post,
        undo,
        undo_writers,
        records,
        moved,
        carried,
        forced: forced_paths(delta),
        deferred,
    })
}

fn forced_paths(delta: &Delta) -> Vec<String> {
    let personas = delta
        .renamed
        .iter()
        .filter(|(f, _)| !is_spira_key(f))
        .flat_map(|(f, t)| [f.clone(), t.clone()]);
    delta.replaced.keys().cloned().chain(personas).collect()
}

fn leaves(t: &Table) -> BTreeMap<String, Value> {
    fn walk(prefix: &str, t: &Table, out: &mut BTreeMap<String, Value>) {
        for (k, v) in t {
            let path = if prefix.is_empty() {
                k.clone()
            } else {
                format!("{prefix}.{k}")
            };
            match v {
                Value::Table(inner) => walk(&path, inner, out),
                _ => {
                    out.insert(path, v.clone());
                }
            }
        }
    }
    let mut out = BTreeMap::new();
    walk("", t, &mut out);
    out
}

/// `current` with each key that differs between `base` and `target` moved to `target`'s value,
/// unless `current` no longer holds `base`'s value for it and the key is not `forced`.
fn merge(
    base: &Table,
    target: &Table,
    current: &Table,
    forced: &[String],
) -> Result<Table, String> {
    let (from, to) = (leaves(base), leaves(target));
    let mut out = current.clone();
    let keys: std::collections::BTreeSet<&String> = from.keys().chain(to.keys()).collect();
    for k in keys {
        if from.get(k) == to.get(k) {
            continue;
        }
        let under = |p: &String| k == p || k.starts_with(&format!("{p}."));
        if !forced.iter().any(under) && get(current, k) != from.get(k) {
            continue;
        }
        match to.get(k) {
            Some(v) => set(&mut out, k, v.clone())?,
            None => {
                remove(&mut out, k);
                prune_empty_parents(&mut out, k, target);
            }
        }
    }
    Ok(out)
}

/// Drop the tables a removed key `path` left empty, unless `keep` holds them.
fn prune_empty_parents(t: &mut Table, path: &str, keep: &Table) {
    let parts: Vec<&str> = path.split('.').collect();
    for n in (1..parts.len()).rev() {
        let parent = parts[..n].join(".");
        let empty = get(t, &parent)
            .and_then(Value::as_table)
            .is_some_and(Table::is_empty);
        if !empty || get(keep, &parent).is_some() {
            return;
        }
        remove(t, &parent);
    }
}

fn refuse_empty_required(post: &[Table], rel: &Path) -> Result<(), String> {
    let empty: Vec<String> = registry_keys(rel)?
        .into_iter()
        .filter(|k| k.required)
        .filter_map(|k| {
            let path = key_path(&k.name);
            let blank = post
                .iter()
                .rev()
                .find_map(|t| get(t, &path))
                .and_then(Value::as_str)
                .is_some_and(|v| v.trim().is_empty());
            blank.then(|| format!("{} (config key {path}): {}", k.name, k.doc))
        })
        .collect();
    if empty.is_empty() {
        return Ok(());
    }
    Err(format!("this release leaves REQUIRED config keys empty; set each to a value in the config or its config delta and retry; nothing changed:\n  {}", empty.join("\n  ")))
}

impl Txn {
    fn validate(&self, cfg: &Config, rel: &Path) -> Result<(), String> {
        let bin = rel.join("bin/spira-config");
        if !fsutil::is_executable(&bin) {
            return Err(format!(
                "{} is missing; cannot check the config this release needs",
                bin.display()
            ));
        }
        let scratch = scratch_dir()?;
        let result = self.validate_in(cfg, rel, &bin, &scratch);
        let _ = fs::remove_dir_all(&scratch);
        result
    }

    /// Write the layers with the delta fully applied into `dir`; returns the `SPIRA_TOML` value naming them.
    pub fn stage(&self, dir: &Path) -> Result<String, String> {
        let mut staged = Vec::new();
        for (i, t) in self.post.iter().enumerate() {
            let p = dir.join(format!("layer{i}.toml"));
            let text =
                toml::to_string_pretty(&Value::Table(t.clone())).map_err(|e| e.to_string())?;
            fs::write(&p, text).map_err(|e| format!("cannot write {}: {e}", p.display()))?;
            staged.push(p.display().to_string());
        }
        Ok(staged.join(":"))
    }

    fn validate_in(
        &self,
        cfg: &Config,
        rel: &Path,
        bin: &Path,
        scratch: &Path,
    ) -> Result<(), String> {
        let spec = self.stage(scratch)?;
        // batch-job: the new binary's config load, bounded at 60 s by timeout(1).
        let mut cmd = Command::new("timeout");
        cmd.arg("60")
            .arg(bin)
            .arg("validate")
            .env("SPIRA_TOML", &spec);
        for (k, v) in crate::verify::pre_activate_env(cfg, rel)? {
            cmd.env(k, v);
        }
        let out = cmd
            .counted()
            .output()
            .map_err(|e| format!("cannot run {}: {e}", bin.display()))?;
        if !out.status.success() {
            return Err(self.refusal(
                "cannot load the config with its declared changes applied",
                &out.stderr,
            ));
        }
        // batch-job: the new binary's resolution of every key, bounded at 60 s by timeout(1).
        let mut cmd = Command::new("timeout");
        cmd.arg("60")
            .arg(bin)
            .args(["resolve", "--sh-all"])
            .env_clear()
            .env("SPIRA_TOML", spec);
        cmd.envs(crate::activate::resolve_env(rel));
        for var in ["HOME", "XDG_CONFIG_HOME", "XDG_DATA_HOME"] {
            if let Some(v) = std::env::var_os(var) {
                cmd.env(var, v);
            }
        }
        for (k, v) in crate::verify::pre_activate_env(cfg, rel)? {
            cmd.env(k, v);
        }
        let out = cmd
            .counted()
            .output()
            .map_err(|e| format!("cannot run {}: {e}", bin.display()))?;
        if out.status.success() {
            return Ok(());
        }
        Err(self.refusal(
            "cannot resolve every config key with its declared changes applied",
            &out.stderr,
        ))
    }

    fn refusal(&self, what: &str, stderr: &[u8]) -> String {
        let err = String::from_utf8_lossy(stderr);
        let lines: Vec<&str> = err.lines().collect();
        let kept: Vec<&str> = lines
            .iter()
            .enumerate()
            .filter(|(i, l)| i + 5 >= lines.len() || l.contains("is not declared"))
            .map(|(_, l)| *l)
            .collect();
        format!(
            "this release {what} ({}); nothing changed: {}",
            self.files
                .iter()
                .map(|f| f.display().to_string())
                .collect::<Vec<_>>()
                .join(":"),
            kept.join(" | ")
        )
    }

    /// Puts back the records of the keys a rollback restores.
    pub fn carry(&mut self, records: Records) {
        for (k, by) in records {
            self.carried.entry(k).or_insert(by);
        }
    }

    fn found(&self, i: usize) -> Records {
        self.records[i].clone().unwrap_or_default()
    }

    /// Writes layer `i`, then drops the records of the keys it removed, gives `moved` to its
    /// keys and `records` to those of its keys that have none.
    fn write_layer(
        &self,
        i: usize,
        text: &str,
        moved: &Records,
        records: &Records,
    ) -> Result<(), String> {
        spira_config::write_atomic(&self.files[i], text)
            .map_err(|e| format!("cannot write {}: {e}", self.files[i].display()))?;
        match self.records[i] {
            Some(_) => writers::follow(&self.files[i], moved, records),
            None => Ok(()),
        }
    }

    /// The layer as it stands; `None` when the file is absent. A layer that cannot be read or
    /// parsed is an error, not a licence to overwrite it from the copy read at the start.
    fn on_disk(&self, i: usize) -> Result<Option<Table>, String> {
        let p = &self.files[i];
        match fs::read_to_string(p) {
            Ok(t) => t
                .parse()
                .map(Some)
                .map_err(|e| format!("cannot parse {}: {e}", p.display())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(format!("cannot read {}: {e}", p.display())),
        }
    }

    /// Move layer `i` from `base` to `target`, applied to the layer as it stands now: a key
    /// changed since `base` was read keeps its value. A layer still equal to `base` is written
    /// whole from `target`.
    fn write_layer_change(
        &self,
        i: usize,
        base: &Table,
        target: &Table,
        moved: &Records,
    ) -> Result<(), String> {
        let to = match self.on_disk(i)? {
            Some(current) if current != *base => {
                let merged = merge(base, target, &current, &self.forced)?;
                if merged == current {
                    return Ok(());
                }
                merged
            }
            _ => target.clone(),
        };
        let text = toml::to_string_pretty(&Value::Table(to)).map_err(|e| e.to_string())?;
        self.write_layer(i, &text, moved, &self.carried)
    }

    fn write_changed(&self, from: &[Table], to: &[Table], moved: &Records) -> Result<(), String> {
        for i in 0..to.len() {
            if from[i] != to[i] {
                self.write_layer_change(i, &from[i], &to[i], moved)?;
            }
        }
        Ok(())
    }

    /// Before the flip: write the keys the release adds. The old release has not stopped
    /// running yet, so everything it still needs stays.
    pub fn apply_pre(&self) -> Result<(), String> {
        for i in 0..self.files.len() {
            if self.original[i] != self.pre[i] {
                spira_config::backup_existing(&self.files[i])
                    .map_err(|e| format!("cannot back up {}: {e}", self.files[i].display()))?;
            }
        }
        self.write_changed(&self.original, &self.pre, &self.moved)
            .map_err(|e| {
                let undo = self.restore();
                if undo.is_empty() {
                    e
                } else {
                    format!("{e}; restoring the config also failed: {}", undo.join("; "))
                }
            })
    }

    /// After the flip: drop the keys the release dropped, which the old release needed until now.
    pub fn apply_post(&self) -> Result<(), String> {
        self.write_changed(&self.pre, &self.post, &Records::new())
    }

    /// Undo what this activation wrote to every layer, leaving any other key as it finds it.
    /// Returns the problems it hit.
    pub fn restore(&self) -> Vec<String> {
        let mut errs = Vec::new();
        for i in 0..self.files.len() {
            if self.original[i] == self.post[i] {
                continue;
            }
            let ours =
                |c: &Table| *c == self.pre[i] || *c == self.post[i] || *c == self.original[i];
            let result = self.on_disk(i).and_then(|disk| match disk {
                Some(current) if !ours(&current) => {
                    let m = merge(&self.post[i], &self.original[i], &current, &[])?;
                    let text =
                        toml::to_string_pretty(&Value::Table(m)).map_err(|e| e.to_string())?;
                    self.write_layer(i, &text, &Records::new(), &self.found(i))
                }
                _ => self.write_layer(i, &self.original_text[i], &Records::new(), &self.found(i)),
            });
            if let Err(e) = result {
                errs.push(e);
            }
        }
        errs
    }
}

#[cfg(test)]
mod retire_tests {
    use super::*;

    #[test_id(tr5ghlu)]
    #[test]
    fn putting_a_config_layer_back_keeps_its_access_acl() {
        let t = testkit::TempDir::new("config-delta-acl");
        let file = t.path().join("layer.toml");
        fs::write(&file, "new = 1\n").unwrap();
        let acl = testkit::acl::named_user();
        if !testkit::acl::set(&file, testkit::acl::ACCESS, &acl) {
            return;
        }
        let txn = Txn {
            files: vec![file.clone()],
            original_text: vec!["old = 1\n".into()],
            original: vec!["old = 1".parse().unwrap()],
            pre: vec!["new = 1".parse().unwrap()],
            post: vec!["new = 1".parse().unwrap()],
            undo: Delta::default(),
            undo_writers: Records::new(),
            records: vec![Some(Records::new())],
            moved: Records::new(),
            carried: Records::new(),
            forced: Vec::new(),
            deferred: Vec::new(),
        };

        assert_eq!(txn.restore(), Vec::<String>::new());

        assert_eq!(fs::read_to_string(&file).unwrap(), "old = 1\n");
        assert_eq!(testkit::acl::access(&file), Some(acl));
    }

    #[test_id(tsi0007)]
    #[test]
    fn the_old_sign_in_keys_move_to_sign_ins_and_a_rollback_puts_them_back() {
        let delta = Delta::parse(
            "removed = [\"persona.*.claude_config_dir\", \"persona.*.tool\", \"tool.*.signin\"]",
        )
        .unwrap();
        let live: Table = "[persona.builder]\nclaude_config_dir = [\"/a\", \"/b\"]\n\
            [persona.czar]\nclaude_config_dir = \"/c\"\n\
            [persona.mimir]\ntool = \"agy\"\nclaude_config_dir = \"/d\"\n\
            [persona.warden]\nmodel = \"m\"\n\
            [tool.agy]\ncommand = [\"agy\"]\nsignin = \"agy-home\"\n"
            .parse()
            .unwrap();
        let (_, post, undo) = apply(std::slice::from_ref(&live), &delta, &[], false).unwrap();
        let want: Table = "[persona.builder]\nsign_ins = [\"claude:/a\", \"claude:/b\"]\n\
            [persona.czar]\nsign_ins = [\"claude:/c\"]\n\
            [persona.mimir]\nsign_ins = [\"agy:agy-home\"]\n\
            [persona.warden]\nmodel = \"m\"\n\
            [tool.agy]\ncommand = [\"agy\"]\n"
            .parse()
            .unwrap();
        assert_eq!(post[0], want);
        let (_, back, _) = apply(&post, &undo, &[], false).unwrap();
        assert_eq!(
            get(&back[0], "tool.agy.signin"),
            get(&live, "tool.agy.signin")
        );
        for key in ["claude_config_dir", "tool"] {
            let path = format!("persona.mimir.{key}");
            assert_eq!(get(&back[0], &path), get(&live, &path));
        }
        assert_eq!(get(&back[0], "persona.builder.sign_ins"), None);
    }

    /// The delta files alone: [`load`] and [`complete`] also read the whole registry and walk the
    /// checkout, which on a cold, busy disk outlasts a unit test's deadline.
    fn shipped() -> Delta {
        let home = spira_config::resolve::locate_home_for_process().unwrap();
        let text = spira_config::delta::delta_text(&home)
            .unwrap()
            .expect("the checkout ships a config delta");
        Delta::parse(&text).unwrap()
    }

    #[test_id(twe7q6v)]
    #[test]
    fn the_shipped_delta_keeps_the_backend_a_config_declares_and_gives_podman_to_one_that_declares_none(
    ) {
        let backend = |live: &str| {
            let live: Table = live.parse().unwrap();
            let (kept, _, _) = apply(&[live], &shipped(), &[], false).unwrap();
            get(&kept[0], "spira.container_backend").cloned()
        };
        assert_eq!(backend("[spira]\n"), Some(Value::String("podman".into())));
        assert_eq!(
            backend("[spira]\ncontainer_backend = \"docker\"\n"),
            Some(Value::String("docker".into()))
        );
    }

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

    #[test_id(tqv8ll1)]
    #[test]
    fn activation_sheds_the_archivist_config_from_a_host_shaped_like_the_last_release() {
        let live: Table = "[spira]\narchivist_every = \"40\"\narchivist_idle = 1800\narchivist_model = \"claude-opus-5\"\narchivist_per_pass = \"1\"\narchivist_timeout = \"900\"\narchivist_timeout_retries = \"3\"\narchivist_fail_retries = \"5\"\narchivist_fail_backoff = \"600\"\nruntime_persona_archivist_secs = 300\n[persona.archivist]\nclaude_config_dir = [\"/fixture/accounts/archivist\"]\n"
        .parse()
        .unwrap();
        let (_, post, _) = apply(&[live], &shipped(), &[], false).unwrap();
        let after = &post[0];
        for gone in [
            "persona.archivist",
            "spira.archivist_every",
            "spira.archivist_idle",
            "spira.archivist_model",
            "spira.archivist_per_pass",
            "spira.archivist_timeout",
            "spira.archivist_timeout_retries",
            "spira.archivist_fail_retries",
            "spira.archivist_fail_backoff",
            "spira.runtime_persona_archivist_secs",
            "spira.ctx_idle",
        ] {
            assert!(get(after, gone).is_none(), "{gone} survives activation");
        }
    }

    #[test_id(tnlq2ub)]
    #[test]
    fn activation_sets_the_intake_cadence_to_a_minute_over_a_live_config_holding_fifteen() {
        let delta = shipped();
        let live: Table = "[spira]\nruntime_intake_gh_secs = 900\n".parse().unwrap();

        let (pre, _, _) = apply(std::slice::from_ref(&live), &delta, &[], false).unwrap();
        assert_eq!(
            get(&pre[0], "spira.runtime_intake_gh_secs"),
            Some(&Value::Integer(60))
        );

        let added = Delta::parse("[spira]\nruntime_intake_gh_secs = 60\n").unwrap();
        let (kept, _, _) = apply(&[live], &added, &[], false).unwrap();
        assert_eq!(
            get(&kept[0], "spira.runtime_intake_gh_secs"),
            Some(&Value::Integer(900)),
            "control: an added entry keeps the live value"
        );
    }
}
