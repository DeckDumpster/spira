//! `release import <tarball>`: a published release tarball (`spira/build-tarball.sh`) becomes
//! the sha-named release `release build <commit> --bin-dir` would make of it.

use crate::build::{self, Built, Cleanup};
use crate::config::Config;
use crate::fsutil::{self, Node};
use crate::install::Unpack;
use crate::machine::{self, ReleaseState};
use crate::manifest;
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

const BIN: &str = "bin";
const MODEL_BIN: &str = spira_config::release_env::MODEL_BIN_DIR;
const FETCH_AGAIN: &str = "fetch the published tarball again and check its checksum";

/// The tarball's own MANIFEST: not the native format (DESIGN.md "MANIFEST"), since it carries a
/// `timestamp` and hashes programs only.
#[derive(Default)]
struct Published {
    commit: Option<String>,
    repo: Option<String>,
    release_repo: Option<String>,
    programs: BTreeMap<String, String>,
    problems: Vec<String>,
}

fn parse(text: &str) -> Published {
    let mut m = Published::default();
    for (i, line) in text.lines().enumerate().filter(|(_, l)| !l.is_empty()) {
        match line.split_once(' ') {
            Some(("commit", v)) => m.commit = Some(v.to_string()),
            Some(("repo", v)) => m.repo = Some(v.to_string()),
            Some(("release-repo", v)) => m.release_repo = Some(v.to_string()),
            Some(("timestamp", _)) => {}
            Some((path, hash)) if is_program_path(path) => {
                m.programs.insert(path.to_string(), hash.to_string());
            }
            _ => m
                .problems
                .push(format!("MANIFEST line {}: cannot parse {line:?}", i + 1)),
        }
    }
    if !m.commit.as_deref().is_some_and(crate::is_sha) {
        m.problems.push(format!(
            "MANIFEST has no commit line naming a full sha (got {:?})",
            m.commit.take().unwrap_or_default()
        ));
    }
    m
}

fn is_program_path(path: &str) -> bool {
    path.split_once('/').is_some_and(|(dir, name)| {
        (dir == BIN || dir == MODEL_BIN) && !name.contains('/') && name != ".." && name != "."
    })
}

/// Every listed program that is missing or changed. A link is judged by what it leads to.
fn listed_problems(top: &Path, m: &Published) -> Vec<String> {
    let mut problems = Vec::new();
    for (path, want) in &m.programs {
        let at = top.join(path);
        if !at.is_file() {
            problems.push(format!("{path}: listed in MANIFEST but absent"));
            continue;
        }
        match fsutil::sha256_file(&at) {
            Ok(got) if &got == want => {}
            Ok(got) => problems.push(format!("{path}: sha256 {got}, MANIFEST says {want}")),
            Err(e) => problems.push(e),
        }
    }
    problems
}

/// What is wrong with an installed release against the tarball MANIFEST it carries, which hashes
/// programs only: nothing it does not list is looked at.
pub(crate) fn published_problems(release: &Path) -> Vec<String> {
    let text = match fs::read_to_string(release.join(manifest::FILE)) {
        Ok(t) => t,
        Err(e) => return vec![format!("cannot read its MANIFEST: {e}")],
    };
    let m = parse(&text);
    let mut problems = m.problems.clone();
    if m.programs.is_empty() {
        problems.push("MANIFEST lists no program".into());
    }
    problems.extend(listed_problems(release, &m));
    problems
}

/// Every way the unpacked tree's programs differ from what its MANIFEST lists and its workspace
/// declares. A program nothing hashes is refused too: it would ship unchecked.
fn program_problems(top: &Path, m: &Published) -> Vec<String> {
    let mut problems = listed_problems(top, m);
    let declared = crate::workspace::expected_bins(top).unwrap_or_else(|e| {
        problems.push(e);
        Vec::new()
    });
    for name in &declared {
        if !m.programs.contains_key(&format!("{BIN}/{name}")) {
            problems.push(format!(
                "{BIN}/{name}: the workspace declares it and MANIFEST does not list it"
            ));
        }
    }
    for dir in [BIN, MODEL_BIN] {
        if !top.join(dir).is_dir() {
            continue;
        }
        let found = fsutil::walk(&top.join(dir)).unwrap_or_else(|e| {
            problems.push(e);
            Vec::new()
        });
        for (rel, node) in found {
            let path = format!("{dir}/{rel}");
            if !m.programs.contains_key(&path) {
                problems.push(format!("{path}: not listed in MANIFEST"));
            } else if dir == BIN && node == Node::File && !declared.contains(&rel) {
                problems.push(format!(
                    "{path}: the workspace at this commit declares no such program"
                ));
            }
        }
    }
    problems
}

fn top_dir(unpacked: &Path) -> Option<PathBuf> {
    let mut entries = fs::read_dir(unpacked).ok()?.flatten();
    let only = entries.next()?;
    let is_dir = only.file_type().is_ok_and(|t| t.is_dir());
    let top = only.path();
    (entries.next().is_none() && is_dir && top.join(manifest::FILE).is_file()).then_some(top)
}

/// A tarball unpacked into a scratch directory under the releases directory and checked against
/// its own MANIFEST. The scratch is removed when this drops.
pub(crate) struct Unpacked {
    pub dir: PathBuf,
    pub top: PathBuf,
    pub sha: String,
    pub repo: Option<String>,
    pub release_repo: Option<String>,
    pub programs: BTreeMap<String, String>,
    _guard: Cleanup,
}

/// Unpacks `tarball` and refuses unless it is the release its MANIFEST describes.
pub(crate) fn unpack_verified(
    cfg: &Config,
    un: &dyn Unpack,
    tarball: &Path,
    label: &str,
) -> Result<Unpacked, String> {
    fs::create_dir_all(&cfg.releases)
        .map_err(|e| format!("cannot create {}: {e}", cfg.releases.display()))?;
    let pid = std::process::id();
    let unpacked = cfg.releases.join(format!(".stage-{label}-{pid}"));
    let _ = fsutil::remove_tree(&unpacked);
    fs::create_dir(&unpacked).map_err(|e| format!("cannot create {}: {e}", unpacked.display()))?;
    let guard = Cleanup(Some(unpacked.clone()));
    let tree = unpacked.join("tree");
    fs::create_dir(&tree).map_err(|e| format!("cannot create {}: {e}", tree.display()))?;
    un.extract(tarball, &tree)
        .map_err(|e| format!("{e} — {FETCH_AGAIN}"))?;
    let top = top_dir(&tree).ok_or_else(|| {
        format!(
            "{} does not unpack to one top-level directory holding a MANIFEST — {FETCH_AGAIN}",
            tarball.display()
        )
    })?;

    let text = fs::read_to_string(top.join(manifest::FILE))
        .map_err(|e| format!("cannot read the tarball's MANIFEST: {e}"))?;
    let m = parse(&text);
    let mut problems = m.problems.clone();
    problems.extend(program_problems(&top, &m));
    let sha = match m.commit {
        Some(sha) if problems.is_empty() => sha,
        _ => {
            return Err(format!(
                "{} is not the release its MANIFEST describes — {FETCH_AGAIN}:\n  {}",
                tarball.display(),
                problems.join("\n  ")
            ))
        }
    };
    Ok(Unpacked {
        dir: unpacked,
        top,
        sha,
        repo: m.repo,
        release_repo: m.release_repo,
        programs: m.programs,
        _guard: guard,
    })
}

pub fn import(
    cfg: &Config,
    un: &dyn Unpack,
    tarball: &Path,
    system_dirs: &[PathBuf],
) -> Result<Built, String> {
    let named = un.peek_manifest(tarball).and_then(|t| parse(&t).commit);
    if let Some(built) = named.and_then(|sha| build::present(cfg, &sha, "importing")) {
        return Ok(built);
    }
    let Unpacked {
        dir: unpacked,
        top,
        sha,
        repo,
        release_repo,
        _guard,
        ..
    } = unpack_verified(cfg, un, tarball, "import")?;
    let pid = std::process::id();
    if let Some(built) = build::present(cfg, &sha, "importing") {
        return Ok(built);
    }

    // What the release makes for itself comes off.
    let stage = cfg.releases.join(format!(".stage-{sha}-{pid}"));
    let _ = fsutil::remove_tree(&stage);
    fsutil::make_writable(&top);
    fs::rename(&top, &stage)
        .map_err(|e| format!("cannot move {} to {}: {e}", top.display(), stage.display()))?;
    let mut stage_guard = Cleanup(Some(stage.clone()));
    let programs = unpacked.join(BIN);
    fs::rename(stage.join(BIN), &programs)
        .map_err(|e| format!("cannot set the tarball's bin/ aside: {e}"))?;
    fsutil::remove_tree(&stage.join(MODEL_BIN))?;
    fs::remove_file(stage.join(manifest::FILE))
        .map_err(|e| format!("cannot remove the tarball's MANIFEST: {e}"))?;
    build::refuse_reserved(&stage, &sha)?;
    build::regenerate_config(&stage).map_err(|e| format!("{sha}: {e}"))?;

    let dir = cfg.releases.join(&sha);
    let made = build::assemble(
        &stage,
        &dir,
        &build::Assembly {
            sha: &sha,
            programs: &programs,
            repo,
            release_repo,
            system_dirs,
            clean_worker: None,
        },
    )?;
    stage_guard.0 = None;
    machine::record(cfg, &sha, ReleaseState::Cut, "imported")?;
    eprintln!(
        "release: imported {sha}: {} binaries, {} files",
        made.binaries, made.files
    );
    Ok(Built {
        sha,
        dir,
        fresh: true,
    })
}
