//! `release bind`: the operator's record that an imported release was packed from a commit of the
//! harness repository, so a native landing can reuse its binaries for that commit's tree. Only
//! these verbs write one; nothing infers a binding from a matching tree.

use crate::build;
use crate::config::Config;
use crate::fsutil::{self, Node};
use crate::git::Git;
use crate::import;
use crate::install::Unpack;
use crate::manifest;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

const BIN: &str = "bin";
const MODEL_BIN: &str = spira_config::release_env::MODEL_BIN_DIR;
const GENERATED: &str = crate::activate::GENERATED_KEYS;
const CONF_GEN: &str = "spira/conf-gen.sh";
const NOT_PACKED: &str = "not what build-tarball.sh adds";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Binding {
    pub release: String,
    pub commit: String,
    pub tree: String,
}

/// What `spira/build-tarball.sh` runs on a staged tree, behind a port so no test runs it.
pub trait Packer {
    /// Run the staged tree's `spira/conf-gen.sh`, which writes the generated key list.
    fn generate_config(&self, tree: &Path) -> Result<(), String>;
}

pub struct RealPacker;

impl Packer for RealPacker {
    fn generate_config(&self, tree: &Path) -> Result<(), String> {
        build::regenerate_config(tree)
    }
}

pub fn dir(state: &Path) -> PathBuf {
    state.join("bindings")
}

fn path(state: &Path, release: &str) -> Result<PathBuf, String> {
    if release.is_empty() || release == "." || release == ".." || release.contains('/') {
        return Err(format!("{release:?} is not a release name"));
    }
    Ok(dir(state).join(format!("{release}.json")))
}

pub fn read(state: &Path, release: &str) -> Result<Option<Binding>, String> {
    let at = path(state, release)?;
    match fs::read_to_string(&at) {
        Ok(text) => serde_json::from_str(&text)
            .map(Some)
            .map_err(|e| format!("{} is not a binding: {e}", at.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("cannot read {}: {e}", at.display())),
    }
}

pub fn list(state: &Path) -> Result<Vec<Binding>, String> {
    let rd = match fs::read_dir(dir(state)) {
        Ok(rd) => rd,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(format!("cannot read {}: {e}", dir(state).display())),
    };
    let mut out = Vec::new();
    for ent in rd.flatten() {
        let name = ent.file_name().to_string_lossy().into_owned();
        if let Some(release) = name.strip_suffix(".json") {
            out.extend(read(state, release)?);
        }
    }
    out.sort_by(|a, b| a.release.cmp(&b.release));
    Ok(out)
}

pub fn delete(state: &Path, release: &str) -> Result<(), String> {
    match fs::remove_file(path(state, release)?) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Err(format!(
            "{release} has no binding; `release bind list` names the bound releases"
        )),
        Err(e) => Err(format!("cannot delete the binding of {release}: {e}")),
    }
}

pub fn save(state: &Path, b: &Binding) -> Result<(), String> {
    let text = serde_json::to_string(b).map_err(|e| e.to_string())?;
    fs::create_dir_all(dir(state))
        .map_err(|e| format!("cannot create {}: {e}", dir(state).display()))?;
    fsutil::write_atomic(&path(state, &b.release)?, &format!("{text}\n"))
}

/// `release bind create`: refused when `release` is already bound.
pub fn create(
    cfg: &Config,
    ports: &Ports,
    release: &str,
    commit: &str,
    tarball: &Path,
) -> Result<Binding, String> {
    let state = cfg.state_dir()?;
    if let Some(b) = read(&state, release)? {
        return Err(format!(
            "{release} is already bound to {}; `release bind update {release} <commit> <tarball>` checks it again",
            b.commit
        ));
    }
    let b = checked(cfg, ports, release, commit, tarball)?;
    save(&state, &b)?;
    Ok(b)
}

/// `release bind update`: checks the binding again and replaces it; refused when there is none.
pub fn update(
    cfg: &Config,
    ports: &Ports,
    release: &str,
    commit: &str,
    tarball: &Path,
) -> Result<Binding, String> {
    let state = cfg.state_dir()?;
    if read(&state, release)?.is_none() {
        return Err(format!(
            "{release} has no binding; `release bind create {release} <commit> <tarball>` makes one"
        ));
    }
    let b = checked(cfg, ports, release, commit, tarball)?;
    save(&state, &b)?;
    Ok(b)
}

pub struct Ports<'a> {
    pub git: &'a dyn Git,
    pub packer: &'a dyn Packer,
    pub unpack: &'a dyn Unpack,
    pub repo: &'a Path,
}

fn instead(release: &str) -> String {
    format!(
        "run `release bind` with the commit of the harness repository that holds exactly the source of {release}'s tarball; nothing was recorded"
    )
}

fn checked(
    cfg: &Config,
    ports: &Ports,
    release: &str,
    commit: &str,
    tarball: &Path,
) -> Result<Binding, String> {
    if !crate::is_sha(release) || !cfg.releases.join(release).is_dir() {
        return Err(format!(
            "{release} is not a release in {}; `release import <tarball>` makes it",
            cfg.releases.display()
        ));
    }
    let sha = ports
        .git
        .resolve(ports.repo, commit)
        .map_err(|e| format!("{commit} does not resolve in {}: {e}", ports.repo.display()))?;
    let up = import::unpack_verified(cfg, ports.unpack, tarball, "bind")?;
    if up.sha != release {
        return Err(format!(
            "{} is the tarball of {}, not of {release}; bind {release} with its own tarball",
            tarball.display(),
            up.sha
        ));
    }
    let shipped = cfg.releases.join(release);
    let differing: Vec<String> = up
        .programs
        .iter()
        .filter(|(p, want)| {
            let at = shipped.join(p);
            let model = p.starts_with(&format!("{MODEL_BIN}/"));
            if model && !at.exists() {
                return false;
            }
            fsutil::sha256_file(&at).as_ref() != Ok(*want)
        })
        .map(|(p, _)| format!("{p}: differs from the release's own"))
        .collect();
    if !differing.is_empty() {
        return Err(format!(
            "{}'s programs are not {release}'s own bin/:\n  {}",
            tarball.display(),
            differing.join("\n  ")
        ));
    }

    let want = up.dir.join("want");
    fs::create_dir(&want).map_err(|e| format!("cannot create {}: {e}", want.display()))?;
    ports.git.archive(ports.repo, &sha, &want)?;
    fsutil::make_writable(&up.top);
    strip_packer_additions(ports.packer, &up.top, &want).map_err(|why| {
        format!(
            "cannot bind {release} to {sha}: {why}; {}",
            instead(release)
        )
    })?;
    let tree = ports.git.tree_id(ports.repo, &sha)?;
    let have = ports.git.tree_of_dir(&up.top)?;
    if have != tree {
        let at = first_difference(&up.top, &want)?.unwrap_or_else(|| {
            "no path differs from git archive, so an export attribute changed the tarball"
                .to_string()
        });
        return Err(format!(
            "cannot bind {release} to {sha}: the tarball's source tree is {have}, the commit's is {tree}; first difference: {at}; {}",
            instead(release)
        ));
    }
    Ok(Binding {
        release: release.to_string(),
        commit: sha,
        tree,
    })
}

/// Takes off `top` everything `build-tarball.sh` adds to `git archive` of the commit in `want`,
/// refusing an addition that is not what it writes. A path the commit tracks is never one.
fn strip_packer_additions(packer: &dyn Packer, top: &Path, want: &Path) -> Result<(), String> {
    let tracked = |rel: &str| want.join(rel).symlink_metadata().is_ok();
    if want.join(CONF_GEN).is_file() && !tracked(GENERATED) {
        packer.generate_config(want)?;
        let made = fs::read(want.join(GENERATED))
            .map_err(|e| format!("{CONF_GEN} wrote no {GENERATED}: {e}"))?;
        fs::remove_file(want.join(GENERATED))
            .map_err(|e| format!("cannot remove the generated {GENERATED}: {e}"))?;
        let at = top.join(GENERATED);
        if fs::symlink_metadata(&at).is_ok_and(|m| m.is_file()) && fs::read(&at).ok() == Some(made)
        {
            fs::remove_file(&at).map_err(|e| format!("cannot take off {GENERATED}: {e}"))?;
        } else {
            return Err(format!("{GENERATED}: {NOT_PACKED}"));
        }
    }
    for (name, alias) in crate::compat::read(want) {
        let link = format!("spira/{alias}");
        if !top.join(BIN).join(&name).is_file() || tracked(&link) {
            continue;
        }
        let at = top.join(&link);
        let target = format!("../{BIN}/{name}");
        if fs::read_link(&at).is_ok_and(|t| t == Path::new(&target)) {
            fs::remove_file(&at).map_err(|e| format!("cannot take off {link}: {e}"))?;
        } else {
            return Err(format!("{link}: {NOT_PACKED} (a symlink to {target})"));
        }
    }
    // A tarball packed on a Mac carries these too.
    for (link, target) in launchd_units::systemd_links() {
        let at = top.join(&link);
        if !link.starts_with("spira/") || tracked(&link) || at.symlink_metadata().is_err() {
            continue;
        }
        if fs::read_link(&at).is_ok_and(|t| t == Path::new(&target)) {
            fs::remove_file(&at).map_err(|e| format!("cannot take off {link}: {e}"))?;
        } else {
            return Err(format!("{link}: {NOT_PACKED} (a symlink to {target})"));
        }
    }
    for gone in [BIN, MODEL_BIN] {
        fsutil::remove_tree(&top.join(gone))?;
    }
    fs::remove_file(top.join(manifest::FILE)).map_err(|e| format!("cannot take off MANIFEST: {e}"))
}

#[derive(PartialEq)]
enum Entry {
    File { exec: bool, sha256: String },
    Link(String),
}

fn entries(root: &Path) -> Result<BTreeMap<String, Entry>, String> {
    let mut out = BTreeMap::new();
    for (rel, node) in fsutil::walk(root)? {
        let at = root.join(&rel);
        match node {
            Node::Dir => {}
            Node::Link(t) => {
                out.insert(rel, Entry::Link(t));
            }
            Node::File => {
                let sha256 = fsutil::sha256_file(&at)?;
                let exec = fsutil::is_executable(&at);
                out.insert(rel, Entry::File { exec, sha256 });
            }
        }
    }
    Ok(out)
}

fn kind(e: &Entry) -> &'static str {
    match e {
        Entry::File { .. } => "file",
        Entry::Link(_) => "symlink",
    }
}

/// The first path, in order, where `tarball` and the commit's archive `want` differ, and how.
fn first_difference(tarball: &Path, want: &Path) -> Result<Option<String>, String> {
    let (have, wanted) = (entries(tarball)?, entries(want)?);
    let paths: BTreeSet<&String> = have.keys().chain(wanted.keys()).collect();
    for p in paths {
        let said = match (have.get(p), wanted.get(p)) {
            (Some(_), None) => "added: the commit does not track it".to_string(),
            (None, Some(_)) => "missing: the tarball does not hold it".to_string(),
            (Some(a), Some(b)) if kind(a) != kind(b) => {
                format!("kind differs (tarball {}, commit {})", kind(a), kind(b))
            }
            (Some(Entry::Link(a)), Some(Entry::Link(b))) if a != b => {
                format!("symlink target differs (tarball {a}, commit {b})")
            }
            (Some(Entry::File { exec: a, .. }), Some(Entry::File { exec: b, .. })) if a != b => {
                format!(
                    "mode differs (tarball {}, commit {})",
                    if *a { "100755" } else { "100644" },
                    if *b { "100755" } else { "100644" }
                )
            }
            (Some(a), Some(b)) if a != b => "content differs".to_string(),
            _ => continue,
        };
        return Ok(Some(format!("{p}: {said}")));
    }
    Ok(None)
}
