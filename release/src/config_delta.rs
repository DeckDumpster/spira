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
use spira_config::writers::{self, Records};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use toml::map::Map;
use toml::Value;

pub(crate) use spira_config::config_delta::{apply, registry_keys};
pub use spira_config::config_delta::{
    complete, load, scratch_dir, staged_for_tree, Delta, DELTA_PATH,
};
use spira_config::config_delta::{
    completion, converge, get, is_spira_key, key_path, read_layers, releases_of, remove, set, stage_tree_delta,
    REGISTRY_DIRS,
};

type Table = Map<String, Value>;

const UNDO_DIR: &str = "config-undo";
const RETIRED_FILE: &str = "config-retired";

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

/// The releases directory the layers `spec` name (or the `releases` flag) give, read from the
/// TOML itself so no registry resolution — and no process-wide config cache — is touched.
pub fn releases_for_spec(spec: &str, flag: Option<&Path>) -> Result<Option<PathBuf>, String> {
    Ok(releases_of(&read_layers(spec)?.2, flag))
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

/// The REQUIRED keys this host leaves unset or empty for the release tree at `tree`: what
/// `release verify` refuses whatever the tree holds, until the host's config is filled.
pub fn unfilled_required(
    spec: &str,
    releases: Option<&Path>,
    tree: &Path,
) -> Result<Vec<String>, String> {
    let (files, _, original) = read_layers(spec)?;
    let active = releases_of(&original, releases)
        .map(|r| r.join(crate::activate::CURRENT))
        .filter(|a| a.exists());
    let (mut delta, mut unfilled) = completion(&original, tree, active.as_deref(), load(tree)?)?;
    if let Some(active) = &active {
        converge(&files, &original, tree, active, &mut delta)?;
    }
    if !delta.is_empty() {
        let (_, post, _) = apply(&original, &delta, &[], true)?;
        unfilled.extend(empty_required(&post, tree)?);
    }
    Ok(unfilled)
}

/// [`unfilled_required`] for a commit not yet built.
pub fn unfilled_required_for_commit(
    git: &dyn crate::git::Git,
    spec: &str,
    releases: Option<&Path>,
    repo: &Path,
    commit: &str,
) -> Result<Vec<String>, String> {
    let sha = git.resolve(repo, commit)?;
    let tree = scratch_dir()?;
    let unfilled = git
        .archive(repo, &sha, &tree)
        .and_then(|()| unfilled_required(spec, releases, &tree));
    let _ = fs::remove_dir_all(&tree);
    unfilled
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

fn empty_required(post: &[Table], rel: &Path) -> Result<Vec<String>, String> {
    Ok(registry_keys(rel)?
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
        .collect())
}

fn refuse_empty_required(post: &[Table], rel: &Path) -> Result<(), String> {
    let empty = empty_required(post, rel)?;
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
        let mut cmd = spira_config::bounded::timeout();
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
        let mut cmd = spira_config::bounded::timeout();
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
            [persona.spike]\nclaude_config_dir = \"/c\"\n\
            [persona.pilgrim]\ntool = \"agy\"\nclaude_config_dir = \"/d\"\n\
            [persona.mender]\nmodel = \"m\"\n\
            [tool.agy]\ncommand = [\"agy\"]\nsignin = \"agy-home\"\n"
            .parse()
            .unwrap();
        let (_, post, undo) = apply(std::slice::from_ref(&live), &delta, &[], false).unwrap();
        let want: Table = "[persona.builder]\nsign_ins = [\"claude:/a\", \"claude:/b\"]\n\
            [persona.spike]\nsign_ins = [\"claude:/c\"]\n\
            [persona.pilgrim]\nsign_ins = [\"agy:agy-home\"]\n\
            [persona.mender]\nmodel = \"m\"\n\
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
            let path = format!("persona.pilgrim.{key}");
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
    fn activation_leaves_a_retired_key_the_operator_unset_absent() {
        let delta = shipped();
        let unset: Table = "[spira]\nmax_dwarves = 0\n".parse().unwrap();
        let (pre, _, _) = apply(&[unset], &delta, &[], false).unwrap();
        assert_eq!(get(&pre[0], "spira.runtime_intake_gh_secs"), None);
    }
}
