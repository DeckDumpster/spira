//! Guards a foreign repository's warm cargo target against stale mtimes across trees.
//!
//! Cargo trusts mtimes inside `CARGO_TARGET_DIR`, so switching to a tree whose files are older
//! than an earlier build can reuse another branch's compiled workspace crates. This records the
//! workspace files and unit timestamps behind a target and invalidates only units whose inputs
//! differ or that were compiled outside the record — keeping unchanged crates and external
//! dependencies warm.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::cargo_layout::{self, Unit};

pub const RECORD_FILE: &str = ".spira-foreign-target.json";
const RECORD_VERSION: u32 = 1;

fn is_skipped_dir(name: &str) -> bool {
    matches!(name, ".git" | "target")
}

/// Workspace-level files outside or at the root whose bytes affect cargo's build (mirrors `spira/target-clean.sh`).
const ROOT_FILES: [&str; 6] = [
    "Cargo.toml",
    "Cargo.lock",
    "rust-toolchain.toml",
    "rust-toolchain",
    ".cargo/config.toml",
    ".cargo/config",
];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemberInfo {
    /// Directory relative to the tree root (`""` for the root itself), using `/` separators.
    pub dir: String,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct WorkspaceInfo {
    /// Workspace root relative to the tree root (`""` for the root itself).
    root: String,
    has_root_package: bool,
    members: Vec<MemberInfo>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Record {
    version: u32,
    generation: u64,
    files: BTreeMap<String, String>,
    units: BTreeMap<String, (i64, u32)>,
}

/// Snapshot of the warm target when a run attached to it, used at publish time to detect
/// concurrent writes to the warm target while the run did not hold the exclusive lock.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ObservedState {
    record_digest: Option<String>,
    units: BTreeMap<String, Option<(i64, u32)>>,
}

/// What a cached overlay run prepared for its `upper` layer and what `publish` needs to finish it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OverlayPlan {
    pub stale_units: BTreeSet<String>,
    pub observed: ObservedState,
    members: Vec<MemberInfo>,
    workspaces: Vec<WorkspaceInfo>,
    workdir: String,
    files: Option<BTreeMap<String, String>>,
    tree: PathBuf,
    next_generation: u64,
}

/// State held across an in-place build (such as a host landing round) under the exclusive lock.
#[derive(Debug, Clone)]
pub struct PendingInPlace {
    members: Vec<MemberInfo>,
    workspaces: Vec<WorkspaceInfo>,
    workdir: String,
    files: Option<BTreeMap<String, String>>,
    tree: PathBuf,
    next_generation: u64,
}

fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn path_to_slash(p: &Path) -> String {
    p.components()
        .filter_map(|c| match c {
            Component::Normal(s) => Some(s.to_string_lossy().into_owned()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("/")
}

fn join_rel(base: &str, child: &str) -> String {
    match (base.is_empty(), child.is_empty()) {
        (true, _) => child.to_string(),
        (_, true) => base.to_string(),
        (false, false) => format!("{base}/{child}"),
    }
}

fn normalize_rel(path: &Path) -> Option<String> {
    let mut parts: Vec<String> = Vec::new();
    for c in path.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => {
                parts.pop()?;
            }
            Component::Normal(s) => parts.push(s.to_string_lossy().into_owned()),
            Component::RootDir | Component::Prefix(_) => return None,
        }
    }
    Some(parts.join("/"))
}

fn system_time_key(t: SystemTime) -> (i64, u32) {
    match t.duration_since(UNIX_EPOCH) {
        Ok(d) => (d.as_secs() as i64, d.subsec_nanos()),
        Err(e) => {
            let d = e.duration();
            let nanos = d.subsec_nanos();
            if nanos == 0 {
                (-(d.as_secs() as i64), 0)
            } else {
                (-(d.as_secs() as i64) - 1, 1_000_000_000 - nanos)
            }
        }
    }
}

fn unit_mtime(unit: &Unit) -> Option<(i64, u32)> {
    let mut best: Option<(i64, u32)> = None;
    let mut consider = |p: &Path| {
        if let Ok(m) = fs::metadata(p).and_then(|m| m.modified()) {
            let k = system_time_key(m);
            if best.is_none_or(|b| k > b) {
                best = Some(k);
            }
        }
    };
    if let Ok(entries) = fs::read_dir(&unit.fingerprint) {
        for entry in entries.flatten() {
            consider(&entry.path());
        }
    }
    if unit.is_split() {
        consider(&unit.discard_dir().join("run/invoked.timestamp"));
    }
    best
}

fn parse_toml(path: &Path) -> Option<toml::Table> {
    fs::read_to_string(path).ok()?.parse::<toml::Table>().ok()
}

fn package_name(manifest: &toml::Table) -> Option<String> {
    manifest
        .get("package")?
        .get("name")?
        .as_str()
        .map(str::to_string)
}

/// Discovers Cargo workspaces/packages in `tree`: root `Cargo.toml` if present, otherwise any
/// depth-1 subdirectory holding a `Cargo.toml`. `Err` when a present `Cargo.toml` is unreadable
/// or unparseable (fail closed).
fn discover_workspaces(tree: &Path) -> Result<Vec<WorkspaceInfo>, String> {
    let mut roots: Vec<String> = Vec::new();
    if tree.join("Cargo.toml").is_file() {
        roots.push(String::new());
    } else if let Ok(entries) = fs::read_dir(tree) {
        let mut subdirs: Vec<String> = entries
            .flatten()
            .filter_map(|e| {
                let name = e.file_name().to_string_lossy().into_owned();
                if is_skipped_dir(&name) {
                    return None;
                }
                let p = e.path();
                (e.file_type().is_ok_and(|t| t.is_dir()) && p.join("Cargo.toml").is_file())
                    .then_some(name)
            })
            .collect();
        subdirs.sort();
        roots.extend(subdirs);
    }

    let mut workspaces = Vec::new();
    for ws_rel in roots {
        let ws_dir = if ws_rel.is_empty() {
            tree.to_path_buf()
        } else {
            tree.join(&ws_rel)
        };
        let manifest_path = ws_dir.join("Cargo.toml");
        let manifest = parse_toml(&manifest_path)
            .ok_or_else(|| format!("cannot parse {}", manifest_path.display()))?;
        let mut member_dirs =
            workspace_members::disk_members(&ws_dir, &manifest).unwrap_or_default();
        let has_root_package = package_name(&manifest).is_some();
        if has_root_package && !member_dirs.iter().any(|d| d.is_empty()) {
            member_dirs.insert(0, String::new());
        }
        let mut members = Vec::new();
        for d in member_dirs {
            let m_path = if d.is_empty() {
                ws_dir.join("Cargo.toml")
            } else {
                ws_dir.join(&d).join("Cargo.toml")
            };
            let m_manifest =
                parse_toml(&m_path).ok_or_else(|| format!("cannot parse {}", m_path.display()))?;
            if let Some(name) = package_name(&m_manifest) {
                members.push(MemberInfo {
                    dir: join_rel(&ws_rel, &d),
                    name,
                });
            }
        }
        workspaces.push(WorkspaceInfo {
            root: ws_rel,
            has_root_package,
            members,
        });
    }
    Ok(workspaces)
}

fn all_members(workspaces: &[WorkspaceInfo]) -> Vec<MemberInfo> {
    let mut out = Vec::new();
    let mut seen = BTreeSet::new();
    for ws in workspaces {
        for m in &ws.members {
            if seen.insert((m.dir.clone(), m.name.clone())) {
                out.push(m.clone());
            }
        }
    }
    out
}

fn member_names(members: &[MemberInfo]) -> BTreeSet<&str> {
    members.iter().map(|m| m.name.as_str()).collect()
}

/// Longest-prefix member directory containing `rel_path`.
fn owner_of<'a>(rel_path: &str, members: &'a [MemberInfo]) -> Option<&'a str> {
    members
        .iter()
        .filter(|m| {
            m.dir.is_empty()
                || rel_path == m.dir
                || rel_path
                    .strip_prefix(&m.dir)
                    .is_some_and(|rest| rest.starts_with('/'))
        })
        .max_by_key(|m| m.dir.len())
        .map(|m| m.name.as_str())
}

fn hash_file(path: &Path) -> Result<String, String> {
    let bytes = fs::read(path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    Ok(sha256_hex(&bytes))
}

fn walk_member_files(
    tree: &Path,
    dir_rel: &str,
    other_members: &BTreeSet<String>,
    out: &mut BTreeMap<String, String>,
) -> Result<(), String> {
    let dir = if dir_rel.is_empty() {
        tree.to_path_buf()
    } else {
        tree.join(dir_rel)
    };
    let entries = fs::read_dir(&dir).map_err(|e| format!("cannot read {}: {e}", dir.display()))?;
    for entry in entries {
        let entry = entry.map_err(|e| format!("cannot read {}: {e}", dir.display()))?;
        let name = entry.file_name().to_string_lossy().into_owned();
        let rel = join_rel(dir_rel, &name);
        let path = entry.path();
        let kind = entry
            .file_type()
            .map_err(|e| format!("cannot stat {}: {e}", path.display()))?;
        if kind.is_dir() {
            if is_skipped_dir(&name) || other_members.contains(&rel) {
                continue;
            }
            walk_member_files(tree, &rel, other_members, out)?;
        } else if kind.is_file() {
            out.insert(rel, hash_file(&path)?);
        } else if kind.is_symlink() {
            let meta = fs::metadata(&path)
                .map_err(|e| format!("cannot follow symlink {}: {e}", path.display()))?;
            if meta.is_file() {
                out.insert(rel, hash_file(&path)?);
            }
        }
    }
    Ok(())
}

/// Binary `dep-*` file parser (Cargo's encoded dep-info format).
fn parse_binary_dep_info(bytes: &[u8]) -> Option<Vec<(bool, PathBuf)>> {
    fn take<'a>(r: &mut &'a [u8], n: usize) -> Option<&'a [u8]> {
        let (head, tail) = r.split_at_checked(n)?;
        *r = tail;
        Some(head)
    }
    fn u32_le(r: &mut &[u8]) -> Option<usize> {
        Some(u32::from_le_bytes(take(r, 4)?.try_into().ok()?) as usize)
    }
    const HEADER: [u8; 6] = [1, 0, 0, 0, 0xff, 1];
    let mut rest = bytes.strip_prefix(&HEADER)?;
    let count = u32_le(&mut rest)?;
    let mut out = Vec::with_capacity(count);
    for _ in 0..count {
        let in_pkg = match take(&mut rest, 1)?[0] {
            0 => true,
            1 => false,
            _ => return None,
        };
        let len = u32_le(&mut rest)?;
        let raw = take(&mut rest, len)?;
        use std::os::unix::ffi::OsStrExt;
        let path = PathBuf::from(std::ffi::OsStr::from_bytes(raw));
        let has_checksum = take(&mut rest, 1)?[0];
        if has_checksum != 0 {
            // Skip checksum length + bytes if present (Cargo's optional checksum mode).
            let c_len = u32_le(&mut rest)?;
            take(&mut rest, c_len)?;
        }
        out.push((in_pkg, path));
    }
    Some(out)
}

fn resolve_dep_path(raw: &Path, base_rel: &str, tree: &Path, workdir: &Path) -> Option<String> {
    let rel = if raw.is_absolute() {
        if let Ok(stripped) = raw.strip_prefix(workdir) {
            normalize_rel(stripped)?
        } else if let Ok(stripped) = raw.strip_prefix(tree) {
            normalize_rel(stripped)?
        } else {
            return None;
        }
    } else if base_rel.is_empty() {
        normalize_rel(raw)?
    } else {
        normalize_rel(&Path::new(base_rel).join(raw))?
    };
    if rel.is_empty() || rel.split('/').any(is_skipped_dir) {
        return None;
    }
    Some(rel)
}

fn parse_rustc_dep_paths(text: &str) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for line in text.lines() {
        if line.starts_with('#') {
            continue;
        }
        if let Some((_, deps)) = line.split_once(": ") {
            for token in deps.replace("\\ ", "\0").split_whitespace() {
                let p = token.replace('\0', " ");
                if !p.is_empty() {
                    out.push(PathBuf::from(p));
                }
            }
        }
    }
    out
}

fn parse_build_script_rerun_paths(unit: &Unit) -> Vec<PathBuf> {
    let mut out = Vec::new();
    if let Ok(entries) = fs::read_dir(&unit.fingerprint) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if !(name.starts_with("run-build-script-") && name.ends_with(".json")) {
                continue;
            }
            let Ok(text) = fs::read_to_string(entry.path()) else {
                continue;
            };
            let Ok(val) = serde_json::from_str::<serde_json::Value>(&text) else {
                continue;
            };
            if let Some(locals) = val.get("local").and_then(|v| v.as_array()) {
                for item in locals {
                    if let Some(paths) = item
                        .get("RerunIfChanged")
                        .and_then(|r| r.get("paths"))
                        .and_then(|p| p.as_array())
                    {
                        for p in paths.iter().filter_map(|v| v.as_str()) {
                            if !p.is_empty() {
                                out.push(PathBuf::from(p));
                            }
                        }
                    }
                }
            }
        }
    }
    out
}

/// Extra files outside member directories that workspace units in `target` read (e.g. via
/// `include_str!` or `cargo:rerun-if-changed`). Returns `rel_path -> set of reading packages`.
fn dep_info_extras(
    target: &Path,
    tree: &Path,
    workdir: &Path,
    workspaces: &[WorkspaceInfo],
    members: &[MemberInfo],
) -> BTreeMap<String, BTreeSet<String>> {
    let mut readers: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let by_name: BTreeMap<&str, &MemberInfo> =
        members.iter().map(|m| (m.name.as_str(), m)).collect();
    let ws_of_member = |member_dir: &str| -> &str {
        workspaces
            .iter()
            .filter(|w| {
                w.root.is_empty()
                    || member_dir == w.root
                    || member_dir
                        .strip_prefix(&w.root)
                        .is_some_and(|r| r.starts_with('/'))
            })
            .max_by_key(|w| w.root.len())
            .map(|w| w.root.as_str())
            .unwrap_or("")
    };

    for unit in cargo_layout::folder_units(target) {
        let Some(member) = by_name.get(unit.package.as_str()) else {
            continue;
        };
        let ws_rel = ws_of_member(&member.dir);
        let mut candidates: Vec<String> = Vec::new();

        for d_file in unit.rustc_dep_infos() {
            if let Ok(text) = fs::read_to_string(&d_file) {
                for p in parse_rustc_dep_paths(&text) {
                    if let Some(rel) = resolve_dep_path(&p, ws_rel, tree, workdir) {
                        candidates.push(rel);
                    }
                }
            }
        }
        if let Ok(entries) = fs::read_dir(&unit.fingerprint) {
            for entry in entries.flatten() {
                if !entry.file_name().to_string_lossy().starts_with("dep-") {
                    continue;
                }
                if let Ok(bytes) = fs::read(entry.path()) {
                    if let Some(paths) = parse_binary_dep_info(&bytes) {
                        for (in_pkg, p) in paths {
                            let base = if in_pkg { member.dir.as_str() } else { ws_rel };
                            if let Some(rel) = resolve_dep_path(&p, base, tree, workdir) {
                                candidates.push(rel);
                            }
                        }
                    }
                }
            }
        }
        for p in parse_build_script_rerun_paths(&unit) {
            if let Some(rel) = resolve_dep_path(&p, &member.dir, tree, workdir) {
                candidates.push(rel);
            }
        }

        for rel in candidates {
            // Skip paths already owned by a member directory.
            if owner_of(&rel, members).is_some() {
                continue;
            }
            let full = tree.join(&rel);
            if full.is_file() {
                readers.entry(rel).or_default().insert(member.name.clone());
            } else if full.is_dir() {
                if let Ok(entries) = fs::read_dir(&full) {
                    for e in entries.flatten() {
                        if e.file_type().is_ok_and(|t| t.is_file()) {
                            let child = join_rel(&rel, &e.file_name().to_string_lossy());
                            if owner_of(&child, members).is_none() {
                                readers
                                    .entry(child)
                                    .or_default()
                                    .insert(member.name.clone());
                            }
                        }
                    }
                }
            }
        }
    }
    readers
}

fn hash_tree_files(
    tree: &Path,
    workspaces: &[WorkspaceInfo],
    members: &[MemberInfo],
    extra_paths: &BTreeMap<String, BTreeSet<String>>,
) -> Result<BTreeMap<String, String>, String> {
    let mut files = BTreeMap::new();
    for ws in workspaces {
        for root_file in ROOT_FILES {
            let rel = join_rel(&ws.root, root_file);
            let full = tree.join(&rel);
            if full.is_file() {
                files.insert(rel, hash_file(&full)?);
            }
        }
    }
    let member_dirs: BTreeSet<String> = members.iter().map(|m| m.dir.clone()).collect();
    for m in members {
        let mut others = member_dirs.clone();
        others.remove(&m.dir);
        walk_member_files(tree, &m.dir, &others, &mut files)?;
    }
    for rel in extra_paths.keys() {
        let full = tree.join(rel);
        if full.is_file() {
            files.insert(rel.clone(), hash_file(&full)?);
        }
    }
    Ok(files)
}

fn read_record(target: &Path) -> (Option<String>, Option<Record>) {
    let path = target.join(RECORD_FILE);
    let Ok(bytes) = fs::read(&path) else {
        return (None, None);
    };
    let digest = sha256_hex(&bytes);
    let record = serde_json::from_slice::<Record>(&bytes)
        .ok()
        .filter(|r| r.version == RECORD_VERSION);
    (Some(digest), record)
}

fn workspace_units(target: &Path, members: &[MemberInfo]) -> Vec<(String, Unit)> {
    let names = member_names(members);
    let mut out = Vec::new();
    for u in cargo_layout::folder_units(target) {
        if !names.contains(u.package.as_str()) {
            continue;
        }
        let Ok(rel) = u.discard_dir().strip_prefix(target) else {
            continue;
        };
        let rel = path_to_slash(rel);
        if !rel.is_empty() {
            out.push((rel, u));
        }
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

fn observe_state(target: &Path, members: &[MemberInfo]) -> ObservedState {
    let (record_digest, _) = read_record(target);
    let units = workspace_units(target, members)
        .into_iter()
        .map(|(rel, u)| (rel, unit_mtime(&u)))
        .collect();
    ObservedState {
        record_digest,
        units,
    }
}

fn is_cargo_keyed_root(rel: &str, workspaces: &[WorkspaceInfo]) -> bool {
    for ws in workspaces {
        for name in ["Cargo.lock", "rust-toolchain.toml", "rust-toolchain"] {
            if rel == join_rel(&ws.root, name) {
                return true;
            }
        }
        if !ws.has_root_package && rel == join_rel(&ws.root, "Cargo.toml") {
            return true;
        }
    }
    false
}

fn is_global_build_input(rel: &str, workspaces: &[WorkspaceInfo]) -> bool {
    for ws in workspaces {
        for name in [".cargo/config.toml", ".cargo/config"] {
            if rel == join_rel(&ws.root, name) {
                return true;
            }
        }
    }
    false
}

/// Computes which workspace units in `target` are stale for `tree`.
fn plan_stale_units(
    target: &Path,
    tree: &Path,
    workdir: &Path,
    workspaces: &[WorkspaceInfo],
    members: &[MemberInfo],
) -> (BTreeSet<String>, Option<BTreeMap<String, String>>, u64) {
    let units = workspace_units(target, members);
    let (_, record) = read_record(target);
    let next_generation = record
        .as_ref()
        .map_or(1, |r| r.generation.saturating_add(1));
    let extras = dep_info_extras(target, tree, workdir, workspaces, members);
    let current_files = hash_tree_files(tree, workspaces, members, &extras).ok();

    let (Some(rec), Some(files)) = (record, current_files.as_ref()) else {
        let all = units.into_iter().map(|(rel, _)| rel).collect();
        return (all, current_files, next_generation);
    };

    let mut stale = BTreeSet::new();
    // Drop any unit built or modified outside the record (e.g. a stopped or untracked build).
    for (rel, u) in &units {
        match (rec.units.get(rel), unit_mtime(u)) {
            (Some(&recorded), Some(actual)) if recorded == actual => {}
            _ => {
                stale.insert(rel.clone());
            }
        }
    }

    let mut changed_paths = BTreeSet::new();
    for (p, h) in files {
        if rec.files.get(p) != Some(h) {
            changed_paths.insert(p.as_str());
        }
    }
    for p in rec.files.keys() {
        if !files.contains_key(p) {
            changed_paths.insert(p.as_str());
        }
    }

    let mut clean_all = false;
    let mut changed_crates: BTreeSet<String> = BTreeSet::new();
    for p in changed_paths {
        if is_global_build_input(p, workspaces) {
            clean_all = true;
            break;
        }
        if is_cargo_keyed_root(p, workspaces) {
            continue;
        }
        if let Some(owner) = owner_of(p, members) {
            changed_crates.insert(owner.to_string());
        } else if let Some(readers) = extras.get(p) {
            changed_crates.extend(readers.iter().cloned());
        } else {
            // An extra file recorded earlier changed or disappeared and no dep-info claims it.
            clean_all = true;
            break;
        }
    }

    if clean_all {
        stale.extend(units.into_iter().map(|(rel, _)| rel));
    } else if !changed_crates.is_empty() {
        for (rel, u) in &units {
            if changed_crates.contains(&u.package) {
                stale.insert(rel.clone());
            }
        }
    }

    (stale, current_files, next_generation)
}

fn ensure_upper_parents(lower: &Path, upper: &Path, rel: &Path) -> std::io::Result<()> {
    let mut ancestors: Vec<&Path> = rel
        .ancestors()
        .skip(1)
        .filter(|a| !a.as_os_str().is_empty())
        .collect();
    ancestors.reverse();
    #[cfg(unix)]
    let euid = unsafe { libc::geteuid() };
    for anc in ancestors {
        let u_dir = upper.join(anc);
        if is_whiteout(&u_dir) {
            fs::remove_file(&u_dir)?;
        }
        if !u_dir.is_dir() {
            match fs::create_dir(&u_dir) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(e) => return Err(e),
            }
            #[cfg(unix)]
            if let Ok(meta) = fs::metadata(lower.join(anc)) {
                use std::os::unix::fs::{MetadataExt, PermissionsExt};
                let mode = if meta.uid() != euid {
                    0o777
                } else {
                    meta.permissions().mode()
                };
                let _ = fs::set_permissions(&u_dir, fs::Permissions::from_mode(mode));
            }
        }
    }
    Ok(())
}

fn is_whiteout(path: &Path) -> bool {
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::fs::{FileTypeExt, MetadataExt};
        fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_char_device() && m.rdev() == 0)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = path;
        false
    }
}

fn remove_any(path: &Path) -> std::io::Result<()> {
    match fs::symlink_metadata(path) {
        Ok(m) if m.is_dir() => fs::remove_dir_all(path),
        Ok(_) => fs::remove_file(path),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
    }
}

fn invalidate_in_upper(lower: &Path, upper: &Path, rel: &Path) -> std::io::Result<()> {
    let dst = upper.join(rel);
    #[cfg(target_os = "linux")]
    {
        if is_whiteout(&dst) {
            return Ok(());
        }
        ensure_upper_parents(lower, upper, rel)?;
        remove_any(&dst)?;
        use std::ffi::CString;
        use std::os::unix::ffi::OsStrExt;
        let c = CString::new(dst.as_os_str().as_bytes())
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidInput, e))?;
        // SAFETY: NUL-terminated path; Linux allows unprivileged 0:0 overlay whiteouts.
        if unsafe { libc::mknod(c.as_ptr(), libc::S_IFCHR | 0o600, 0) } != 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(())
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = lower;
        remove_any(&dst)
    }
}

/// Prepares `upper` so that mounting `(lower, upper)` hides every workspace unit in `lower` that
/// does not match `tree` (or was compiled outside `lower`'s record). Returns `Ok(None)` when `tree`
/// holds no Cargo project.
pub fn prepare_overlay(
    lower: &Path,
    upper: &Path,
    tree: &Path,
    workdir: &str,
    previous: Option<&OverlayPlan>,
) -> Result<Option<OverlayPlan>, String> {
    let workspaces = match discover_workspaces(tree) {
        Ok(ws) if ws.is_empty() => return Ok(None),
        Ok(ws) => ws,
        Err(_) => {
            // Unparseable Cargo.toml: fail closed by hiding every unit in `lower`.
            let units: BTreeSet<String> = cargo_layout::folder_units(lower)
                .into_iter()
                .filter_map(|u| u.discard_dir().strip_prefix(lower).ok().map(path_to_slash))
                .filter(|r| !r.is_empty())
                .collect();
            for rel in &units {
                invalidate_in_upper(lower, upper, Path::new(rel))
                    .map_err(|e| format!("cannot hide stale unit {rel}: {e}"))?;
            }
            return Ok(Some(OverlayPlan {
                stale_units: units,
                observed: ObservedState {
                    record_digest: read_record(lower).0,
                    units: BTreeMap::new(),
                },
                members: Vec::new(),
                workspaces: Vec::new(),
                workdir: workdir.to_string(),
                files: None,
                tree: tree.to_path_buf(),
                next_generation: 1,
            }));
        }
    };
    let members = all_members(&workspaces);
    let observed = observe_state(lower, &members);
    let workdir_path = Path::new(workdir);
    let (mut stale_units, current_files, next_generation) =
        plan_stale_units(lower, tree, workdir_path, &workspaces, &members);

    if let Some(prev) = previous {
        let same_lower = prev.observed == observed;
        let same_files = prev.files.is_some() && prev.files == current_files;
        if same_lower && same_files {
            return Ok(Some(prev.clone()));
        }
        // In a continuing share whose tree changed, drop changed crates from `upper` too.
        if !same_files {
            let upper_units = workspace_units(upper, &members);
            for (rel, _) in upper_units {
                if let Err(e) = remove_any(&upper.join(&rel)) {
                    return Err(format!("cannot clean share unit {rel}: {e}"));
                }
            }
        }
        stale_units.extend(prev.stale_units.iter().cloned());
    }

    for rel in &stale_units {
        if let Some(prev) = previous {
            let same_files = prev.files.is_some() && prev.files == current_files;
            if same_files && prev.stale_units.contains(rel) && upper.join(rel).is_dir() {
                continue;
            }
        }
        invalidate_in_upper(lower, upper, Path::new(rel))
            .map_err(|e| format!("cannot hide stale unit {rel}: {e}"))?;
    }

    Ok(Some(OverlayPlan {
        stale_units,
        observed,
        members,
        workspaces,
        workdir: workdir.to_string(),
        files: current_files,
        tree: tree.to_path_buf(),
        next_generation,
    }))
}

/// Whether `target` is still at the exact state `plan` observed when the run attached.
pub fn target_unchanged(target: &Path, plan: &OverlayPlan) -> bool {
    observe_state(target, &plan.members) == plan.observed
}

/// Removes the existing record and every invalidated unit from `target` before `move_into` merges
/// `upper` into `target`. Must be called under the exclusive cache lock.
pub fn prepare_publish(target: &Path, plan: &OverlayPlan) -> Result<(), (PathBuf, std::io::Error)> {
    let record = target.join(RECORD_FILE);
    remove_any(&record).map_err(|e| (record, e))?;
    for rel in &plan.stale_units {
        let p = target.join(rel);
        remove_any(&p).map_err(|e| (p, e))?;
    }
    Ok(())
}

/// Writes the updated record into `target` after a publish or in-place build succeeded. Must be
/// called under the exclusive cache lock.
fn write_record_for(
    target: &Path,
    tree: &Path,
    workdir: &str,
    workspaces: &[WorkspaceInfo],
    members: &[MemberInfo],
    base_files: Option<&BTreeMap<String, String>>,
    generation: u64,
) -> Result<(), String> {
    let Some(base) = base_files else {
        return Ok(());
    };
    if members.is_empty() {
        return Ok(());
    }
    let mut files = base.clone();
    let extras = dep_info_extras(target, tree, Path::new(workdir), workspaces, members);
    for rel in extras.keys() {
        if !files.contains_key(rel) {
            let full = tree.join(rel);
            if !full.is_file() {
                // An extra file referenced by dep-info cannot be hashed (e.g. tree gone): leave unrecorded.
                return Ok(());
            }
            files.insert(rel.clone(), hash_file(&full)?);
        }
    }
    let mut units = BTreeMap::new();
    for (rel, u) in workspace_units(target, members) {
        let Some(m) = unit_mtime(&u) else {
            return Ok(());
        };
        units.insert(rel, m);
    }
    let record = Record {
        version: RECORD_VERSION,
        generation,
        files,
        units,
    };
    let bytes = serde_json::to_vec(&record).map_err(|e| e.to_string())?;
    let tmp = target.join(format!("{RECORD_FILE}.tmp.{}", std::process::id()));
    let dst = target.join(RECORD_FILE);
    fs::write(&tmp, bytes).map_err(|e| format!("cannot write {}: {e}", tmp.display()))?;
    fs::rename(&tmp, &dst).map_err(|e| {
        let _ = fs::remove_file(&tmp);
        format!("cannot replace {}: {e}", dst.display())
    })
}

pub fn finish_publish(target: &Path, plan: &OverlayPlan) -> Result<(), String> {
    write_record_for(
        target,
        &plan.tree,
        &plan.workdir,
        &plan.workspaces,
        &plan.members,
        plan.files.as_ref(),
        plan.next_generation,
    )
}

/// Cleans stale workspace units directly in `target` before an in-place build (such as a host
/// landing round) under the exclusive cache lock, and removes the existing record so a failed or
/// stopped build leaves `target` unrecorded.
pub fn clean_in_place(
    target: &Path,
    tree: &Path,
    workdir: &str,
) -> Result<Option<PendingInPlace>, String> {
    let workspaces = match discover_workspaces(tree) {
        Ok(ws) if ws.is_empty() => return Ok(None),
        Ok(ws) => ws,
        Err(_) => {
            remove_any(&target.join(RECORD_FILE))
                .map_err(|e| format!("cannot clear {}: {e}", target.join(RECORD_FILE).display()))?;
            for u in cargo_layout::folder_units(target) {
                remove_any(u.discard_dir()).map_err(|e| {
                    format!(
                        "cannot remove stale unit {}: {e}",
                        u.discard_dir().display()
                    )
                })?;
            }
            return Ok(None);
        }
    };
    let members = all_members(&workspaces);
    let (stale_units, files, next_generation) =
        plan_stale_units(target, tree, Path::new(workdir), &workspaces, &members);
    remove_any(&target.join(RECORD_FILE))
        .map_err(|e| format!("cannot clear {}: {e}", target.join(RECORD_FILE).display()))?;
    for rel in &stale_units {
        let p = target.join(rel);
        remove_any(&p).map_err(|e| format!("cannot remove stale unit {}: {e}", p.display()))?;
    }
    Ok(Some(PendingInPlace {
        members,
        workspaces,
        workdir: workdir.to_string(),
        files,
        tree: tree.to_path_buf(),
        next_generation,
    }))
}

/// Records `target` after an in-place build passed. Must be called under the exclusive cache lock.
pub fn finish_in_place(target: &Path, pending: &PendingInPlace) -> Result<(), String> {
    write_record_for(
        target,
        &pending.tree,
        &pending.workdir,
        &pending.workspaces,
        &pending.members,
        pending.files.as_ref(),
        pending.next_generation,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use spira_test_id::test_id;

    fn put(path: &Path, content: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
    }

    fn fake_unit(target: &Path, pkg: &str, hash: &str, old_layout: bool) -> PathBuf {
        if old_layout {
            let fp = target.join(format!("debug/.fingerprint/{pkg}-{hash}"));
            put(&fp.join("invoked.timestamp"), "");
            fp
        } else {
            let unit = target.join(format!("debug/build/{pkg}/{hash}"));
            put(&unit.join("fingerprint/invoked.timestamp"), "");
            put(&unit.join(format!("fingerprint/dep-lib-{pkg}")), "");
            put(&unit.join("out/stub.d"), "");
            unit
        }
    }

    #[test_id(t7fkn2b)]
    #[test]
    fn selective_clean_invalidates_only_changed_crates_and_keeps_external_deps() {
        let tmp = testkit::TempDir::new("foreign-guard-selective");
        let root = tmp.path();
        let tree = root.join("tree");
        let target = root.join("target");
        put(
            &tree.join("Cargo.toml"),
            "[workspace]\nmembers = [\"a\", \"b\"]\n",
        );
        put(&tree.join("a/Cargo.toml"), "[package]\nname = \"a\"\n");
        put(&tree.join("a/src/lib.rs"), "pub fn a() -> u32 { 1 }\n");
        put(&tree.join("b/Cargo.toml"), "[package]\nname = \"b\"\n");
        put(&tree.join("b/src/lib.rs"), "pub fn b() -> u32 { 1 }\n");

        let a_unit = fake_unit(&target, "a", "0123456789abcdef", false);
        let b_unit = fake_unit(&target, "b", "fedcba9876543210", true);
        let ext_unit = fake_unit(&target, "serde", "1111111111111111", false);

        const WORK: &str = system_paths::guest::WORK;
        // No record yet: cleans workspace crates a and b, leaves external serde untouched.
        let pending = clean_in_place(&target, &tree, WORK).unwrap().unwrap();
        assert!(!a_unit.exists() && !b_unit.exists());
        assert!(ext_unit.exists(), "external dependency stays warm");

        // Rebuild a and b, record target.
        let a_unit = fake_unit(&target, "a", "0123456789abcdef", false);
        let b_unit = fake_unit(&target, "b", "fedcba9876543210", true);
        finish_in_place(&target, &pending).unwrap();

        // Unchanged tree: nothing cleaned.
        let upper = root.join("upper-unchanged");
        fs::create_dir_all(&upper).unwrap();
        let plan = prepare_overlay(&target, &upper, &tree, WORK, None)
            .unwrap()
            .unwrap();
        assert!(plan.stale_units.is_empty(), "{:?}", plan.stale_units);

        // Change only crate a: only a is invalidated; b and serde stay warm.
        put(&tree.join("a/src/lib.rs"), "pub fn a() -> u32 { 2 }\n");
        let upper2 = root.join("upper-changed");
        fs::create_dir_all(&upper2).unwrap();
        let plan2 = prepare_overlay(&target, &upper2, &tree, WORK, None)
            .unwrap()
            .unwrap();
        assert_eq!(
            plan2.stale_units.iter().cloned().collect::<Vec<_>>(),
            vec!["debug/build/a/0123456789abcdef"]
        );
        assert!(a_unit.exists() && b_unit.exists(), "lower is never mutated");
        #[cfg(target_os = "linux")]
        assert!(is_whiteout(&upper2.join("debug/build/a/0123456789abcdef")));
    }

    #[test_id(t7fkn3c)]
    #[test]
    fn untracked_writes_and_extra_dep_info_files_invalidate_affected_units() {
        let tmp = testkit::TempDir::new("foreign-guard-untracked");
        let root = tmp.path();
        let tree = root.join("tree");
        let target = root.join("target");
        put(
            &tree.join("Cargo.toml"),
            "[workspace]\nmembers = [\"a\", \"b\"]\n",
        );
        put(&tree.join("a/Cargo.toml"), "[package]\nname = \"a\"\n");
        put(
            &tree.join("a/src/lib.rs"),
            "pub const X: &str = include_str!(\"../../shared.txt\");\n",
        );
        put(&tree.join("b/Cargo.toml"), "[package]\nname = \"b\"\n");
        put(&tree.join("b/src/lib.rs"), "pub fn b() {}\n");
        put(&tree.join("shared.txt"), "v1");

        const WORK: &str = system_paths::guest::WORK;
        let pending = clean_in_place(&target, &tree, WORK).unwrap().unwrap();
        let a_unit = fake_unit(&target, "a", "0123456789abcdef", false);
        put(
            &a_unit.join("out/a.d"),
            &format!("a.rlib: a/src/lib.rs {WORK}/shared.txt\n"),
        );
        let _b_unit = fake_unit(&target, "b", "fedcba9876543210", false);
        finish_in_place(&target, &pending).unwrap();

        // Editing shared.txt invalidates only crate a (which reads it), not b.
        put(&tree.join("shared.txt"), "v2");
        let upper = root.join("u1");
        fs::create_dir_all(&upper).unwrap();
        let plan = prepare_overlay(&target, &upper, &tree, WORK, None)
            .unwrap()
            .unwrap();
        assert_eq!(
            plan.stale_units.iter().cloned().collect::<Vec<_>>(),
            vec!["debug/build/a/0123456789abcdef"]
        );

        // Restore shared.txt, then simulate an untracked build adding a new unit for b.
        put(&tree.join("shared.txt"), "v1");
        let _extra_b = fake_unit(&target, "b", "aaaaaaaaaaaaaaaa", false);
        let upper2 = root.join("u2");
        fs::create_dir_all(&upper2).unwrap();
        let plan2 = prepare_overlay(&target, &upper2, &tree, WORK, None)
            .unwrap()
            .unwrap();
        assert_eq!(
            plan2.stale_units.iter().cloned().collect::<Vec<_>>(),
            vec!["debug/build/b/aaaaaaaaaaaaaaaa"]
        );
    }

    #[test_id(t7fkn4d)]
    #[test]
    fn a_stopped_in_place_build_leaves_target_unrecorded_so_the_next_run_invalidates_its_units() {
        let tmp = testkit::TempDir::new("foreign-guard-stopped");
        let root = tmp.path();
        let tree = root.join("tree");
        let target = root.join("target");
        put(&tree.join("Cargo.toml"), "[package]\nname = \"solo\"\n");
        put(&tree.join("src/lib.rs"), "pub fn x() -> u32 { 1 }\n");

        const WORK: &str = system_paths::guest::WORK;
        let pending = clean_in_place(&target, &tree, WORK).unwrap().unwrap();
        let _u1 = fake_unit(&target, "solo", "0123456789abcdef", false);
        finish_in_place(&target, &pending).unwrap();
        assert!(target.join(RECORD_FILE).is_file());

        // Start a second in-place build (like a landing round) that compiles and stops without finishing.
        let _pending2 = clean_in_place(&target, &tree, WORK).unwrap().unwrap();
        let _u2 = fake_unit(&target, "solo", "0123456789abcdef", false);
        assert!(!target.join(RECORD_FILE).exists());

        // The next overlay run sees no valid record and invalidates the stopped round's unit.
        let upper = root.join("upper");
        fs::create_dir_all(&upper).unwrap();
        let plan = prepare_overlay(&target, &upper, &tree, WORK, None)
            .unwrap()
            .unwrap();
        assert_eq!(
            plan.stale_units.iter().cloned().collect::<Vec<_>>(),
            vec!["debug/build/solo/0123456789abcdef"]
        );
    }
}
