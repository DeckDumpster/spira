//! Warm unit builds: a finished gate hands its `debug` build directory to a small pool
//! and the next gate adopts one. Cargo fingerprints are workspace-relative, so mtimes are the
//! only obstacle; [`normalize`] ages unchanged tracked files. Mtimes say nothing about a unit the
//! donor never rebuilt, so the selective clean's record travels with the directory and drops each
//! crate whose bytes differ from it. Anything uncertain discards the directory: a cold build is
//! slow, a wrongly warm one is a wrong verdict.

use spira_config::bounded::Counted as _;
use spira_config::cargo_layout;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// The pool's directory under the target root. No gate tree has this name.
pub const POOL: &str = "warm-debug";
/// Donated directories kept; older ones are removed as new ones arrive.
pub const KEEP: usize = 2;
const BUILT_FROM: &str = "built-from";
const BUILT_AT: &str = "built-at";
pub(crate) const BUILD_DIR: &str = "debug";
/// Handed on beside `debug`: the selective clean's record judges its units too.
pub(crate) const NESTED: &str = crate::spawn_tally::TARGET;
/// What the selective clean keeps beside `debug` to say what the units there were built from.
pub(crate) const RECORD: [&str; 3] = [
    spira_config::build_dir::BUILT_RECORD,
    spira_config::build_dir::BUILT_STAMP,
    spira_config::build_dir::BUILT_RELEASED,
];
const ADOPT_LOCK: &str = ".adopt.lock";
/// Beside `debug`: `<sha256>  <path>` of each compiled file the gate copied out of a builder's
/// folder. A round checks them before it runs one.
pub(crate) const BUILDER_COPIED: &str = "builder-copied";
/// The name of the entry [`crate::engine::prebuild`] built or promoted of a landed commit. Adoption shares
/// it and never moves it, and no gate's donation displaces it.
const LANDED: &str = "landed-";
const PREBUILD_LOCK: &str = ".prebuild.lock";
const PREBUILD_TARGET: &str = ".prebuild.target";
/// How a prebuild's gate tree ends: `.gate.<repository>.prebuild`.
pub const PREBUILD_TREE: &str = ".prebuild";
const AGED: Duration = Duration::from_secs(1_000_000_000);

fn repo_pool(root: &Path, repo: &str) -> PathBuf {
    let name: String = repo
        .bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() || b == b'-' {
                (b as char).to_string()
            } else {
                format!("_{b:02x}")
            }
        })
        .collect();
    root.join(POOL)
        .join(if name.is_empty() { "_".into() } else { name })
}

fn entries(root: &Path, repo: &str) -> Vec<PathBuf> {
    let mut v: Vec<(SystemTime, PathBuf)> = fs::read_dir(repo_pool(root, repo))
        .map(|rd| {
            rd.flatten()
                .filter(|e| !e.file_name().to_string_lossy().contains(".claimed"))
                .filter(|e| e.path().is_dir())
                .map(|e| {
                    (
                        fs::metadata(e.path())
                            .and_then(|m| m.modified())
                            .unwrap_or(UNIX_EPOCH),
                        e.path(),
                    )
                })
                .collect()
        })
        .unwrap_or_default();
    v.sort();
    v.into_iter().map(|(_, p)| p).collect()
}

fn is_landed(entry: &Path) -> bool {
    entry
        .file_name()
        .is_some_and(|n| n.to_string_lossy().starts_with(LANDED))
}

pub(crate) fn is_prebuild_tree(tree: &Path) -> bool {
    tree.file_name()
        .is_some_and(|n| n.to_string_lossy().ends_with(PREBUILD_TREE))
}

fn read_trimmed(path: &Path) -> String {
    fs::read_to_string(path)
        .unwrap_or_default()
        .trim()
        .to_string()
}

/// The commit `repo`'s landed entry was built from.
pub fn landed(root: &Path, repo: &str) -> Option<String> {
    entries(root, repo)
        .iter()
        .rev()
        .find(|e| is_landed(e))
        .map(|e| read_trimmed(&e.join(BUILT_FROM)))
        .filter(|c| !c.is_empty())
}

fn is_ancestor(tree: &Path, commit: &str, of: &str) -> bool {
    Command::new("git")
        .arg("-C")
        .arg(tree)
        .args(["merge-base", "--is-ancestor", commit, of])
        .counted()
        .status() // batch-job: local ancestry in the gate tree
        .is_ok_and(|s| s.success())
}

/// The landed entry's commit, when `tree` holds it and a build made at `tip` does not: that
/// build is missing a landing the entry has.
pub fn landed_past(root: &Path, repo: &str, tree: &Path, tip: &str) -> Option<String> {
    landed(root, repo).filter(|c| is_ancestor(tree, c, "HEAD") && !is_ancestor(tree, c, tip))
}

/// Held for as long as one prebuild of `repo` runs, so each landed commit is compiled once.
pub fn prebuild_lock(root: &Path, repo: &str) -> std::io::Result<spira_config::admission::Mutex> {
    spira_config::admission::Mutex::lock(&repo_pool(root, repo), PREBUILD_LOCK)
}

/// Say which commit the holder of [`prebuild_lock`] is building.
pub fn announce_prebuild(root: &Path, repo: &str, commit: &str) -> std::io::Result<()> {
    fs::write(repo_pool(root, repo).join(PREBUILD_TARGET), commit)
}

/// When a prebuild of a commit `tree` holds has not handed on yet, wait for it to end: the gate
/// would otherwise compile the same units beside it. The commit waited for.
pub fn await_prebuild(root: &Path, repo: &str, tree: &Path) -> Option<String> {
    await_prebuild_noting(root, repo, tree, || {})
}

/// [`await_prebuild`], calling `waiting` once the prebuild is seen running and before the wait.
pub fn await_prebuild_noting(
    root: &Path,
    repo: &str,
    tree: &Path,
    waiting: impl FnOnce(),
) -> Option<String> {
    let target = read_trimmed(&repo_pool(root, repo).join(PREBUILD_TARGET));
    if target.is_empty()
        || is_prebuild_tree(tree)
        || landed(root, repo).as_deref() == Some(target.as_str())
        || !is_ancestor(tree, &target, "HEAD")
    {
        return None;
    }
    // A prebuild that died or failed holds no lock: there is nothing to wait for.
    if crate::target::lock_free(&repo_pool(root, repo).join(PREBUILD_LOCK)) {
        return None;
    }
    waiting();
    prebuild_lock(root, repo).ok().map(|_| target)
}

/// Bytes held by the pool (every repository's), for the target root's cap.
pub fn size(root: &Path) -> u64 {
    crate::target::size_of(&root.join(POOL))
}

/// Remove a pooled entry. It is renamed away first, so a clone being made of it sees that it
/// went: a half-removed directory still at its own name would pass for whole.
fn drop_entry(entry: &Path) -> bool {
    let going = PathBuf::from(format!(
        "{}.claimed-drop-{}",
        entry.display(),
        std::process::id()
    ));
    fs::rename(entry, &going).is_ok() && fs::remove_dir_all(&going).is_ok()
}

/// Remove every pooled directory (the root is short of room).
pub fn shed(root: &Path) {
    for entry in pooled_oldest_first(root, None) {
        drop_entry(&entry);
    }
    let _ = fs::remove_dir_all(root.join(POOL));
}

/// Every repository's unclaimed pooled entries except those under `skip`, oldest first.
fn pooled_oldest_first(root: &Path, skip: Option<&Path>) -> Vec<PathBuf> {
    let mut v: Vec<(SystemTime, PathBuf)> = fs::read_dir(root.join(POOL))
        .map(|rd| {
            rd.flatten()
                .map(|e| e.path())
                .filter(|p| Some(p.as_path()) != skip && p.is_dir())
                .collect::<Vec<_>>()
        })
        .unwrap_or_default()
        .into_iter()
        .flat_map(|d| {
            fs::read_dir(d)
                .map(|rd| rd.flatten().map(|e| e.path()).collect::<Vec<_>>())
                .unwrap_or_default()
        })
        .filter(|p| {
            p.is_dir()
                && !p
                    .file_name()
                    .is_some_and(|n| n.to_string_lossy().contains(".claimed"))
        })
        .map(|p| {
            (
                fs::metadata(&p)
                    .and_then(|m| m.modified())
                    .unwrap_or(UNIX_EPOCH),
                p,
            )
        })
        .collect();
    v.sort();
    v.into_iter().map(|(_, p)| p).collect()
}

/// Remove the oldest unclaimed pooled entry of any repository; the bytes it held, or None when
/// there is none to remove.
pub fn evict_oldest(root: &Path) -> Option<u64> {
    let oldest = pooled_oldest_first(root, None).into_iter().next()?;
    let held = crate::target::size_of(&oldest);
    drop_entry(&oldest).then_some(held)
}

/// A new entry of `repo`, filled by `fill` and recorded as built from `commit` in `tree`. It is
/// listed only once whole. A landed one replaces the last landed one; of the others, those past
/// [`KEEP`] go.
pub(crate) fn publish(
    root: &Path,
    repo: &str,
    commit: &str,
    tree: &Path,
    landed: bool,
    fill: impl FnOnce(&Path) -> bool,
) -> bool {
    let pool = repo_pool(root, repo);
    if fs::create_dir_all(&pool).is_err() {
        return false;
    }
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let prefix = if landed { LANDED } else { "" };
    let name = format!("{prefix}{nanos}-{}", std::process::id());
    let (staged, entry) = (pool.join(format!("{name}.claimed-new")), pool.join(name));
    let whole = fs::create_dir(&staged).is_ok()
        && fill(&staged)
        && fs::write(staged.join(BUILT_FROM), commit).is_ok()
        && fs::write(staged.join(BUILT_AT), tree.as_os_str().as_encoded_bytes()).is_ok()
        // The pool orders entries by this.
        && fs::File::open(&staged)
            .and_then(|d| d.set_modified(SystemTime::now()))
            .is_ok()
        && fs::rename(&staged, &entry).is_ok();
    if !whole {
        let _ = fs::remove_dir_all(&staged);
        return false;
    }
    let all: Vec<PathBuf> = entries(root, repo)
        .into_iter()
        .filter(|e| is_landed(e) == landed)
        .collect();
    let keep = if landed { 1 } else { KEEP };
    for old in all.iter().take(all.len().saturating_sub(keep)) {
        drop_entry(old);
    }
    true
}

/// Whether `profile` holds anything compiled, in either of cargo's layouts.
pub(crate) fn has_compiled(profile: &Path) -> bool {
    profile.join("deps").is_dir() || !cargo_layout::split_unit_dirs(profile).is_empty()
}

/// Move `dest` (a gate tree's finished `debug` directory) into the pool, recorded as built from
/// `commit` in `tree`. A directory with no compiled dependencies, or no commit, is not worth keeping.
pub fn donate(root: &Path, repo: &str, dest: &Path, commit: &str, tree: &Path) -> bool {
    if commit.is_empty() || !has_compiled(dest) {
        return false;
    }
    publish(root, repo, commit, tree, is_prebuild_tree(tree), |entry| {
        if fs::rename(dest, entry.join(BUILD_DIR)).is_err() {
            return false;
        }
        if let Some(beside) = dest.parent() {
            for f in RECORD.into_iter().chain([NESTED, BUILDER_COPIED]) {
                let _ = fs::rename(beside.join(f), entry.join(f));
            }
        }
        // What this gate linked over a copy is its own now.
        drop_relinked(entry).is_ok()
    })
}

/// The pool's side of a gate that built in its builder's `folder`, which stays where it is: a copy
/// of the folder's `debug`, nested build and record joins the pool, which is then held under
/// `cap_mib`. Never a link: the builder can write into what it links. `ran` is [`compiled_hashes`]
/// of the folder as the gate ran it; a copy it does not vouch for is left out.
pub fn donate_shared(
    root: &Path,
    repo: &str,
    folder: &Path,
    tree: &Path,
    ran: &str,
    cap_mib: u64,
) -> Option<String> {
    let debug = folder.join(BUILD_DIR);
    let commit = head_of(tree);
    if commit.is_empty() || !has_compiled(&debug) {
        return None;
    }
    let mut failed = None;
    publish(root, repo, &commit, tree, false, |entry| {
        let shared = [BUILD_DIR]
            .iter()
            .chain(&RECORD)
            .chain([&NESTED])
            .filter(|f| folder.join(f).exists())
            .try_for_each(|f| copy_tree(&folder.join(f), &entry.join(f)))
            .and_then(|()| keep_what_ran(entry, ran));
        failed = shared.err();
        failed.is_none()
    })
    .then(|| bound(root, repo, cap_mib << 20))
    .or_else(|| {
        let why = failed.map_or_else(|| "the entry could not be listed".into(), |e| e.to_string());
        Some(format!(
            "gate: the builder's directory did not join the warm pool ({why})"
        ))
    })
}

fn head_of(tree: &Path) -> String {
    Command::new("git")
        .arg("-C")
        .arg(tree)
        .args(["rev-parse", "HEAD"])
        .counted()
        .output() // batch-job: local rev-parse in the gate tree
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_default()
}

/// Order pooled entries `(path, built-from commit)`, given oldest first, by files changed from
/// that commit to HEAD ascending, ties newest first; an entry with no count comes last.
pub fn nearest_first(
    entries: Vec<(PathBuf, String)>,
    changed: impl Fn(&str) -> Option<usize>,
) -> Vec<PathBuf> {
    let mut v: Vec<(Option<usize>, usize, PathBuf)> = entries
        .into_iter()
        .enumerate()
        .map(|(i, (p, c))| (changed(&c), i, p))
        .collect();
    v.sort_by_key(|(n, i, _)| (n.is_none(), *n, std::cmp::Reverse(*i)));
    v.into_iter().map(|(_, _, p)| p).collect()
}

fn files_changed(tree: &Path, commit: &str) -> Option<usize> {
    if commit.is_empty() {
        return None;
    }
    let o = Command::new("git")
        .arg("-C")
        .arg(tree)
        .args(["diff", "--name-only", "-z", "--no-renames", commit, "HEAD"])
        .counted()
        .output()
        .ok()?; // batch-job: git over the gate tree, under the gate's own cap
    o.status.success().then(|| {
        o.stdout
            .split(|b| *b == 0)
            .filter(|r| !r.is_empty())
            .count()
    })
}

/// What [`adopt`] found.
#[derive(Debug, PartialEq, Eq)]
pub enum Claim {
    /// `dest` holds the entry built from `commit` in the tree `built_in`; `kept` is the pooled
    /// entry it was shared from, when it was the repository's last one.
    Got {
        commit: String,
        built_in: PathBuf,
        kept: Option<PathBuf>,
    },
    /// An entry was there and could not be trusted or read; it is removed.
    Discarded(String),
    /// An entry was there and could not be taken; it is left.
    Failed(String),
}

fn is_full(e: &std::io::Error) -> bool {
    use std::io::ErrorKind::{QuotaExceeded, StorageFull};
    matches!(e.kind(), StorageFull | QuotaExceeded)
}

/// Whether cargo, rustc and the linker only ever replace this file with a new one, never write
/// into it: compiled libraries, metadata and programs. Dep-info, split debug info, fingerprints
/// and whatever a build script left in its `out` are rewritten in place. A file this does not
/// know is taken to be rewritten.
fn replaced_not_rewritten(path: &Path, mode: u32) -> bool {
    let in_out = || {
        path.ancestors().skip(1).any(|a| {
            a.file_name().is_some_and(|n| n == "out")
                && (is_in_build(a) || a.parent().is_some_and(cargo_layout::is_split_unit_dir))
        })
    };
    let compiled = path
        .extension()
        .is_some_and(|x| x == "rlib" || x == "rmeta" || x == "so");
    (compiled || mode & 0o111 != 0) && (cargo_layout::in_compile_out(path) || !in_out())
}

/// Whether `out` is a build script's `build/<unit>/out`, as cargo wrote it before 1.100.
fn is_in_build(out: &Path) -> bool {
    out.parent()
        .and_then(Path::parent)
        .and_then(Path::file_name)
        .is_some_and(|n| n == "build")
}

/// Make `to` a second build directory holding what `from` holds, mtimes and all (cargo judges
/// freshness by them), that a build in either leaves the other unchanged: a file a build replaces
/// is hard-linked, and one a build writes into gets bytes of its own. `incremental` is a cache no
/// gate build reads and stays behind. A link that cannot be made is an error, never a copy.
pub(crate) fn share_tree(from: &Path, to: &Path) -> std::io::Result<()> {
    mirror(from, to, true)
}

/// [`share_tree`] with every file's bytes its own.
pub(crate) fn copy_tree(from: &Path, to: &Path) -> std::io::Result<()> {
    mirror(from, to, false)
}

fn mirror(from: &Path, to: &Path, link: bool) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let named = |p: &Path, e: std::io::Error| {
        std::io::Error::new(e.kind(), format!("{}: {e}", p.display()))
    };
    let meta = fs::symlink_metadata(from).map_err(|e| named(from, e))?;
    if meta.is_dir() {
        fs::create_dir(to).map_err(|e| named(to, e))?;
        for entry in fs::read_dir(from).map_err(|e| named(from, e))? {
            let name = entry.map_err(|e| named(from, e))?.file_name();
            if name != "incremental" {
                mirror(&from.join(&name), &to.join(&name), link)?;
            }
        }
    } else if meta.is_symlink() {
        let target = fs::read_link(from).map_err(|e| named(from, e))?;
        std::os::unix::fs::symlink(target, to).map_err(|e| named(to, e))?;
    } else if link && replaced_not_rewritten(from, meta.permissions().mode()) {
        return fs::hard_link(from, to).map_err(|e| named(to, e));
    } else {
        fs::copy(from, to).map_err(|e| named(to, e))?;
    }
    let at = meta.modified().map_err(|e| named(from, e))?;
    set_mtime(to, at).map_err(std::io::Error::other)
}

fn sha256_of(path: &Path) -> std::io::Result<String> {
    use sha2::{Digest, Sha256};
    let mut file = fs::File::open(path)?;
    let mut hash = Sha256::new();
    let mut buf = vec![0; 1 << 16];
    loop {
        match std::io::Read::read(&mut file, &mut buf)? {
            0 => break,
            n => hash.update(&buf[..n]),
        }
    }
    Ok(hash.finalize().iter().map(|b| format!("{b:02x}")).collect())
}

/// `<sha256>  <path>` of every compiled file of the build directories under `folder`.
pub(crate) fn compiled_hashes(folder: &Path) -> std::io::Result<String> {
    let mut lines = String::new();
    for path in compiled_files(folder)? {
        let rel = path.strip_prefix(folder).unwrap_or(&path).display();
        lines.push_str(&format!("{}  {rel}\n", sha256_of(&path)?));
    }
    Ok(lines)
}

fn compiled_files(folder: &Path) -> std::io::Result<Vec<PathBuf>> {
    use std::os::unix::fs::PermissionsExt;
    let mut out = Vec::new();
    let mut dirs = vec![folder.join(BUILD_DIR), folder.join(NESTED)];
    while let Some(dir) = dirs.pop() {
        if !dir.is_dir() {
            continue;
        }
        for e in fs::read_dir(&dir)? {
            let path = e?.path();
            let meta = fs::symlink_metadata(&path)?;
            if meta.is_dir() {
                if path.file_name().is_some_and(|n| n != "incremental") {
                    dirs.push(path);
                }
            } else if meta.is_file() && replaced_not_rewritten(&path, meta.permissions().mode()) {
                out.push(path);
            }
        }
    }
    Ok(out)
}

/// Remove each compiled file of `entry` whose bytes `ran` does not name, and record the rest.
fn keep_what_ran(entry: &Path, ran: &str) -> std::io::Result<()> {
    let ran: std::collections::HashSet<&str> = ran.lines().collect();
    let mut kept = String::new();
    for path in compiled_files(entry)? {
        let rel = path.strip_prefix(entry).unwrap_or(&path).display();
        let line = format!("{}  {rel}", sha256_of(&path)?);
        if ran.contains(line.as_str()) {
            kept.push_str(&line);
            kept.push('\n');
        } else {
            fs::remove_file(&path)?;
        }
    }
    fs::write(entry.join(BUILDER_COPIED), kept)
}

/// The recorded `(line, file)`s under `dir`, each with whether the file still holds those bytes.
fn recorded_copies(dir: &Path) -> std::io::Result<Vec<(String, PathBuf, bool)>> {
    let text = match fs::read_to_string(dir.join(BUILDER_COPIED)) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e),
    };
    Ok(text
        .lines()
        .filter_map(|l| {
            let (hash, rel) = l.split_once("  ")?;
            let file = dir.join(rel);
            let same = sha256_of(&file).is_ok_and(|h| h == hash);
            Some((l.to_string(), file, same))
        })
        .collect())
}

fn drop_relinked(dir: &Path) -> std::io::Result<()> {
    let recorded = recorded_copies(dir)?;
    if recorded.is_empty() {
        return Ok(());
    }
    let kept: String = recorded
        .iter()
        .filter(|(_, _, same)| *same)
        .map(|(line, _, _)| format!("{line}\n"))
        .collect();
    fs::write(dir.join(BUILDER_COPIED), kept)
}

/// Remove every recorded copy under `dir` whose bytes changed since it was recorded, so cargo
/// links it again. Returns the files removed.
pub(crate) fn remove_altered_copies(dir: &Path) -> std::io::Result<usize> {
    let mut removed = 0;
    for (_, file, same) in recorded_copies(dir)? {
        if !same && fs::symlink_metadata(&file).is_ok() {
            fs::remove_file(&file)?;
            removed += 1;
        }
    }
    Ok(removed)
}

/// Fill the empty directory `dest` from the pooled entry built nearest `tree`'s HEAD. None when
/// `dest` holds anything already or the pool has nothing to give. The repository's last entry is
/// [`share_tree`]d rather than moved, so a gate that is still running leaves the next one
/// something to adopt.
pub fn adopt(root: &Path, repo: &str, dest: &Path, tree: &Path) -> Option<Claim> {
    adopt_sharing(root, repo, dest, tree, &share_tree, None)
}

/// [`adopt`] with the way the last entry is shared. A filesystem too full to share it on moves it.
fn adopt_sharing(
    root: &Path,
    repo: &str,
    dest: &Path,
    tree: &Path,
    share_with: &dyn Fn(&Path, &Path) -> std::io::Result<()>,
    keep_pooled: Option<&dyn Fn(&str) -> bool>,
) -> Option<Claim> {
    if fs::read_dir(dest).ok()?.next().is_some() {
        return None;
    }
    let pool = repo_pool(root, repo);
    if !pool.is_dir() {
        return None;
    }
    let _one_claim = match spira_config::admission::Mutex::lock(&pool, ADOPT_LOCK) {
        Ok(held) => held,
        Err(e) => return Some(Claim::Failed(format!("{}: {e}", pool.display()))),
    };
    let read = |p: &Path, f: &str| {
        fs::read_to_string(p.join(f))
            .unwrap_or_default()
            .trim()
            .to_string()
    };
    let mut listed = entries(root, repo);
    // Last wins a tie in `nearest_first`.
    listed.sort_by_key(|p| is_landed(p));
    let pooled = listed
        .into_iter()
        .map(|p| {
            let commit = read(&p, BUILT_FROM);
            (p, commit)
        })
        .collect();
    let mut missed = None;
    for entry in nearest_first(pooled, |c| files_changed(tree, c)) {
        if keep_pooled.is_some_and(|usable| !usable(&read(&entry, BUILT_FROM))) {
            continue;
        }
        let commit = read(&entry, BUILT_FROM);
        let at = read(&entry, BUILT_AT);
        if commit.is_empty() || at.is_empty() {
            drop_entry(&entry);
            missed = Some(Claim::Discarded(format!(
                "{}: no readable record of what it was built from",
                entry.display()
            )));
            continue;
        }
        let claimed = PathBuf::from(format!(
            "{}.claimed-{}",
            entry.display(),
            std::process::id()
        ));
        let mut share =
            keep_pooled.is_some() || is_landed(&entry) || entries(root, repo).len() == 1;
        let mut taken = if share {
            share_with(&entry, &claimed)
        } else {
            fs::rename(&entry, &claimed)
        };
        if keep_pooled.is_none() && share && taken.as_ref().is_err_and(is_full) {
            let _ = fs::remove_dir_all(&claimed);
            share = false;
            taken = fs::rename(&entry, &claimed);
        }
        // An eviction renames the entry away before it removes a byte.
        let moved = taken.is_ok()
            && (!share || entry.is_dir())
            && fs::remove_dir(dest).is_ok()
            && fs::rename(claimed.join(BUILD_DIR), dest).is_ok();
        if moved {
            if let Some(beside) = dest.parent() {
                for f in RECORD.into_iter().chain([BUILDER_COPIED]) {
                    let _ = fs::remove_file(beside.join(f));
                    let _ = fs::rename(claimed.join(f), beside.join(f));
                }
                // With no record nothing would judge the nested units, so they stay behind.
                if beside.join(RECORD[0]).is_file() {
                    // Over the empty directory: an entry without one leaves it standing.
                    let _ = fs::rename(claimed.join(NESTED), beside.join(NESTED));
                }
            }
        }
        let _ = fs::remove_dir_all(&claimed);
        if moved {
            return Some(Claim::Got {
                commit,
                built_in: PathBuf::from(at),
                kept: share.then_some(entry),
            });
        }
        let _ = fs::create_dir_all(dest);
        let why = taken.err().map_or_else(String::new, |e| format!(" ({e})"));
        missed = Some(Claim::Failed(format!(
            "{}: could not be {} into {}{why}",
            entry.display(),
            if share { "shared" } else { "moved" },
            dest.display()
        )));
    }
    missed
}

/// Remove every unit of `dir` (a `debug` build directory) whose compile read an environment
/// variable holding `built_in` — `env!("CARGO_MANIFEST_DIR")` bakes the tree's path into a
/// binary, and cargo's fingerprints are tree-relative so would call it fresh in another tree.
/// Reads rustc's `env-dep:` lines in each unit's dep-info, of every unit but a downloaded package's
/// ([`downloaded`]). Returns the units removed.
pub fn purge_path_bound_units(dir: &Path, built_in: &Path) -> usize {
    let tree = built_in.to_string_lossy().into_owned();
    let home = built_in
        .file_name()
        .map(|n| format!("/{}/", n.to_string_lossy()));
    purge_units(dir, |l| {
        l.contains(&tree) || home.as_deref().is_some_and(|h| l.contains(h))
    })
}

/// [`purge_path_bound_units`] for a directory whose builder's tree is not recorded: every unit
/// that baked in a path of a sibling of `tree`, where the harness keeps its worktrees.
pub fn purge_foreign_tree_units(dir: &Path, tree: &Path) -> usize {
    let Some(trees) = tree.parent() else {
        return 0;
    };
    let siblings = format!("{}/", trees.display());
    let own = tree.to_string_lossy().into_owned();
    purge_units(dir, |l| {
        l.split_once('=').is_some_and(|(_, v)| {
            v.strip_prefix(&siblings).is_some_and(|_| {
                v != own && !v.strip_prefix(&own).is_some_and(|r| r.starts_with('/'))
            })
        })
    })
}

fn purge_units(dir: &Path, bound_by: impl Fn(&str) -> bool) -> usize {
    let bound = |text: &str| {
        !downloaded(text)
            && text
                .lines()
                .filter(|l| l.starts_with("# env-dep:"))
                .any(&bound_by)
    };
    let mut split = 0;
    for unit in cargo_layout::profile_units(dir) {
        if unit.is_split()
            && unit
                .rustc_dep_infos()
                .iter()
                .any(|d| fs::read_to_string(d).is_ok_and(|t| bound(&t)))
        {
            let _ = fs::remove_dir_all(unit.discard_dir());
            split += 1;
        }
    }
    let Ok(rd) = fs::read_dir(dir.join("deps")) else {
        return split;
    };
    let mut hashes = std::collections::BTreeSet::new();
    for e in rd.flatten() {
        let path = e.path();
        if path.extension().is_none_or(|x| x != "d") {
            continue;
        }
        let Ok(text) = fs::read_to_string(&path) else {
            continue;
        };
        if bound(&text) {
            if let Some(h) = path
                .file_stem()
                .and_then(|s| s.to_str())
                .and_then(|s| s.rsplit_once('-'))
                .map(|(_, h)| h.to_string())
            {
                hashes.insert(h);
            }
        }
    }
    for h in &hashes {
        let suffix = format!("-{h}");
        for sub in ["deps", ".fingerprint", "build"] {
            let Ok(rd) = fs::read_dir(dir.join(sub)) else {
                continue;
            };
            for e in rd.flatten() {
                let name = e.file_name().to_string_lossy().into_owned();
                let stem = name.split('.').next().unwrap_or(&name);
                if stem.ends_with(&suffix) {
                    let _ = fs::remove_dir_all(e.path()).or_else(|_| fs::remove_file(e.path()));
                }
            }
        }
    }
    hashes.len() + split
}

/// Make the paths a downloaded package's kept fingerprint, dep-info and build-script record name
/// under `from` (the tree that built `dir`) name `to`. Its `OUT_DIR` lies under the builder's
/// tree, whose own directory is gone, so cargo would call the unit's inputs missing and rebuild
/// it and everything above it. Mtimes are kept. Returns the files rewritten.
pub fn rehome_downloaded_units(dir: &Path, from: &Path, to: &Path) -> Result<usize, String> {
    let trees = Trees::of(from, to);
    let mut packages = std::collections::BTreeSet::new();
    let mut files = Vec::new();
    let split: Vec<_> = cargo_layout::profile_units(dir)
        .into_iter()
        .filter(cargo_layout::Unit::is_split)
        .collect();
    for unit in &split {
        for path in unit.rustc_dep_infos() {
            let Ok(text) = fs::read_to_string(&path) else {
                continue;
            };
            if downloaded(&text) {
                packages.insert(unit.package.replace('_', "-"));
                packages.extend(registry_packages(&text));
                files.push((path, true));
            }
        }
    }
    for e in fs::read_dir(dir.join("deps"))
        .into_iter()
        .flatten()
        .flatten()
    {
        let path = e.path();
        if path.extension().is_none_or(|x| x != "d") {
            continue;
        }
        let Ok(text) = fs::read_to_string(&path) else {
            continue;
        };
        if downloaded(&text) {
            let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("");
            packages.extend(stem.rsplit_once('-').map(|(p, _)| p.replace('_', "-")));
            packages.extend(registry_packages(&text));
            files.push((path, true));
        }
    }
    let of_package = |name: &str| {
        name.rsplit_once('-').is_some_and(|(pkg, h)| {
            packages.contains(&pkg.replace('_', "-")) && h.bytes().all(|b| b.is_ascii_hexdigit())
        })
    };
    let mut units = Vec::new();
    for sub in [".fingerprint", "build"] {
        let old = fs::read_dir(dir.join(sub)).into_iter().flatten().flatten();
        let old = old.filter(|e| of_package(&e.file_name().to_string_lossy()));
        units.extend(old.map(|e| e.path()));
    }
    for unit in split
        .iter()
        .filter(|u| packages.contains(&u.package.replace('_', "-")))
    {
        units.push(unit.fingerprint.clone());
        units.push(unit.discard_dir().join("run"));
    }
    for unit in units {
        for f in fs::read_dir(unit).into_iter().flatten().flatten() {
            let name = f.file_name().to_string_lossy().into_owned();
            if name.starts_with("dep-") {
                files.push((f.path(), false));
            } else if matches!(name.as_str(), "output" | "root-output" | "stdout")
                || name.ends_with(".d")
                || name.ends_with(".json")
            {
                files.push((f.path(), true));
            }
        }
    }
    let mut rewritten = 0;
    for (path, text) in files {
        let named = |e: &dyn std::fmt::Display| format!("{}: {e}", path.display());
        let bytes = fs::read(&path).map_err(|e| named(&e))?;
        let moved = if text {
            trees.replace(&bytes)
        } else {
            trees.replace_dep_info(&bytes).map_err(|e| named(&e))?
        };
        if moved != bytes {
            let at = fs::metadata(&path)
                .and_then(|m| m.modified())
                .map_err(|e| named(&e))?;
            fs::write(&path, moved).map_err(|e| named(&e))?;
            set_mtime(&path, at)?;
            rewritten += 1;
        }
    }
    Ok(rewritten)
}

/// Package names (hyphenated) of the registry sources a dep-info names: cargo names a unit's
/// files by its crate name, but its fingerprint and build directories by its package name.
fn registry_packages(dep_info: &str) -> Vec<String> {
    let mut out = Vec::new();
    for line in dep_info.lines().filter(|l| !l.starts_with('#')) {
        for chunk in line.split(CARGO_DOWNLOADS[0]).skip(1) {
            let mut parts = chunk.split('/').skip(1);
            let Some(dir) = parts.next() else { continue };
            let cut = dir.match_indices('-').map(|(i, _)| i).find(|&i| {
                let core = dir[i + 1..].split(['-', '+']).next().unwrap_or("");
                let parts: Vec<_> = core.split('.').collect();
                parts.len() == 3
                    && parts
                        .iter()
                        .all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()))
            });
            if let Some(cut) = cut {
                out.push(dir[..cut].replace('_', "-"));
            }
        }
    }
    out
}

/// The tree a directory was built in, and the one adopting it. Paths of either that a record
/// names are moved to the adopter, and so are those of any other worktree's `target/` beside it:
/// a pooled directory donated again names the tree it was adopted from.
struct Trees<'a> {
    from: &'a [u8],
    to: &'a [u8],
    beside: Option<(Vec<u8>, &'a [u8])>,
}

impl<'a> Trees<'a> {
    fn of(from: &'a Path, to: &'a Path) -> Self {
        let beside = to.parent().zip(to.file_name()).map(|(p, own)| {
            let mut dir = p.as_os_str().as_encoded_bytes().to_vec();
            dir.push(b'/');
            (dir, own.as_encoded_bytes())
        });
        Trees {
            from: from.as_os_str().as_encoded_bytes(),
            to: to.as_os_str().as_encoded_bytes(),
            beside,
        }
    }

    /// The length of the tree path that starts at `at`, if it is one to move.
    fn prefix_at(&self, bytes: &[u8], at: usize) -> Option<usize> {
        if starts_path(bytes, at, self.from) {
            return Some(self.from.len());
        }
        let (dir, own) = self.beside.as_ref()?;
        let rest = bytes[at..].strip_prefix(dir.as_slice())?;
        let name = rest.iter().position(|&b| b == b'/')?;
        let tail = &rest[name..];
        (name > 0 && &rest[..name] != *own && tail.starts_with(b"/target/"))
            .then_some(dir.len() + name)
    }

    fn replace(&self, bytes: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(bytes.len());
        let mut i = 0;
        while i < bytes.len() {
            if let Some(n) = self.prefix_at(bytes, i) {
                out.extend_from_slice(self.to);
                i += n;
            } else {
                out.push(bytes[i]);
                i += 1;
            }
        }
        out
    }

    /// Cargo's dep-info file holds each path as a little-endian `u32` length and its bytes. A
    /// path of a tree is rewritten with its length; one with no length that spans it is an error.
    fn replace_dep_info(&self, bytes: &[u8]) -> Result<Vec<u8>, String> {
        let mut out = Vec::with_capacity(bytes.len());
        let mut i = 0;
        while i < bytes.len() {
            if let Some(n) = self.prefix_at(bytes, i) {
                let spanned = out
                    .len()
                    .checked_sub(4)
                    .map(|at| {
                        (
                            at,
                            u32::from_le_bytes(out[at..].try_into().unwrap()) as usize,
                        )
                    })
                    .filter(|(_, len)| *len >= n && i + len <= bytes.len());
                let Some((at, len)) = spanned else {
                    return Err("a path of the building tree has no length that spans it".into());
                };
                out.truncate(at);
                out.extend_from_slice(&((self.to.len() + len - n) as u32).to_le_bytes());
                out.extend_from_slice(self.to);
                out.extend_from_slice(&bytes[i + n..i + len]);
                i += len;
            } else {
                out.push(bytes[i]);
                i += 1;
            }
        }
        Ok(out)
    }
}

/// Whether `from` starts a path at `at` in `bytes`: not the front of a longer name.
fn starts_path(bytes: &[u8], at: usize, from: &[u8]) -> bool {
    bytes[at..].starts_with(from)
        && bytes
            .get(at + from.len())
            .is_none_or(|b| !(b.is_ascii_alphanumeric() || b"-_.".contains(b)))
}

const CARGO_DOWNLOADS: [&str; 2] = [
    "/registry/src/",  // not a path: a part of cargo's download layout
    "/git/checkouts/", // not a path: a part of cargo's download layout
];

/// Whether a unit's dep-info names a source cargo downloaded. Such a package reads nothing of a
/// tree; the `OUT_DIR` it reads lies under one only because the build directory is linked there.
fn downloaded(dep_info: &str) -> bool {
    dep_info
        .lines()
        .filter(|l| !l.starts_with('#'))
        .any(|l| CARGO_DOWNLOADS.iter().any(|d| l.contains(d)))
}

/// Set the mtime of `p` itself: of a symlink, the link's.
fn set_mtime(p: &Path, to: SystemTime) -> Result<(), String> {
    use std::os::unix::ffi::OsStrExt;
    let fail = |e: std::io::Error| format!("{}: {e}", p.display());
    let since = to
        .duration_since(UNIX_EPOCH)
        .map_err(|e| format!("{}: {e}", p.display()))?;
    let times = [
        libc::timespec {
            tv_sec: 0,
            tv_nsec: libc::UTIME_OMIT,
        },
        libc::timespec {
            tv_sec: since.as_secs() as libc::time_t,
            tv_nsec: since.subsec_nanos() as _,
        },
    ];
    let path = std::ffi::CString::new(p.as_os_str().as_bytes())
        .map_err(|e| format!("{}: {e}", p.display()))?;
    // SAFETY: a NUL-terminated path and an array of the two timespecs utimensat reads.
    let rc = unsafe {
        libc::utimensat(
            libc::AT_FDCWD,
            path.as_ptr(),
            times.as_ptr(),
            libc::AT_SYMLINK_NOFOLLOW,
        )
    };
    if rc == 0 {
        Ok(())
    } else {
        Err(fail(std::io::Error::last_os_error()))
    }
}

/// Age every tracked file of `tree` that is unchanged from `built_from` to HEAD, and every
/// directory none of whose changes (or a descendant's) is in that diff: a build script's
/// `rerun-if-changed` on a directory reads the directory's own mtime too.
///
/// Every present file that differs from `built_from` is made newer than the adopted build: a
/// changed file written before the donor compiled would read as fresh. A tracked symlink is aged
/// as a link; a changed one also makes its target newer, since cargo follows it. Anything else
/// that is neither a file nor gone, and a changed link to anything but a file of this tree,
/// cannot be proven newer, so it is an error. Returns `(aged, made newer)`.
pub fn normalize(tree: &Path, built_from: &str) -> Result<(usize, usize), String> {
    let git = |args: &[&str]| -> Result<Vec<u8>, String> {
        let o = Command::new("git")
            .arg("-C")
            .arg(tree)
            .args(args)
            .counted()
            .output() // batch-job: git over the gate tree, under the gate's own cap
            .map_err(|e| format!("git: {e}"))?;
        if o.status.success() {
            Ok(o.stdout)
        } else {
            Err(format!(
                "git {}: {}",
                args.join(" "),
                String::from_utf8_lossy(&o.stderr).trim()
            ))
        }
    };
    let changed = git(&[
        "diff",
        "--name-only",
        "-z",
        "--no-renames",
        built_from,
        "HEAD",
    ])?;
    let changed: std::collections::HashSet<&[u8]> = changed.split(|b| *b == 0).collect();
    let tracked = git(&["ls-files", "-z"])?;
    let old = UNIX_EPOCH + AGED;
    let mut aged = 0;
    let ancestors = |rel: &[u8]| -> Vec<PathBuf> {
        use std::os::unix::ffi::OsStrExt;
        Path::new(std::ffi::OsStr::from_bytes(rel))
            .ancestors()
            .skip(1)
            .filter(|a| !a.as_os_str().is_empty())
            .map(Path::to_path_buf)
            .collect()
    };
    let changed_dirs: std::collections::HashSet<PathBuf> = changed
        .iter()
        .filter(|r| !r.is_empty())
        .flat_map(|r| ancestors(r))
        .collect();
    let mut dirs = std::collections::BTreeSet::new();
    let now = SystemTime::now();
    let mut newer = 0;
    let real_tree = fs::canonicalize(tree).map_err(|e| format!("{}: {e}", tree.display()))?;
    let at = |rel: &[u8]| {
        use std::os::unix::ffi::OsStrExt;
        tree.join(std::ffi::OsStr::from_bytes(rel))
    };
    let unprovable = |p: &Path| {
        format!(
            "{}: changed since {built_from} and not a regular file",
            p.display()
        )
    };
    // Files made newer through a changed link: never aged again below.
    let mut followed = std::collections::HashSet::new();
    for rel in changed.iter().filter(|r| !r.is_empty()) {
        let p = at(rel);
        match fs::symlink_metadata(&p) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Ok(m) if m.is_file() => set_mtime(&p, now)?,
            Ok(m) if m.file_type().is_symlink() => {
                let target = fs::canonicalize(&p)
                    .ok()
                    .filter(|t| t.starts_with(&real_tree) && t.is_file())
                    .ok_or_else(|| unprovable(&p))?;
                set_mtime(&target, now)?;
                set_mtime(&p, now)?;
                followed.insert(target);
            }
            _ => return Err(unprovable(&p)),
        }
        newer += 1;
    }
    for rel in tracked
        .split(|b| *b == 0)
        .filter(|r| !r.is_empty() && !changed.contains(r))
    {
        let p = at(rel);
        match fs::symlink_metadata(&p) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Ok(m) if m.is_file() || m.file_type().is_symlink() => {
                if !followed.is_empty()
                    && fs::canonicalize(&p).is_ok_and(|c| followed.contains(&c))
                    && m.is_file()
                {
                    continue;
                }
                set_mtime(&p, old)?;
            }
            _ => return Err(unprovable(&p)),
        }
        aged += 1;
        dirs.extend(
            ancestors(rel)
                .into_iter()
                .filter(|d| !changed_dirs.contains(d)),
        );
    }
    for d in dirs {
        let p = tree.join(&d);
        let f = fs::File::options()
            .read(true)
            .open(&p)
            .map_err(|e| format!("{}: {e}", p.display()))?;
        f.set_modified(old)
            .map_err(|e| format!("{}: {e}", p.display()))?;
    }
    Ok((aged, newer))
}

pub const WARM_FROM: &str = "gate: build directory warm from ";
pub const COLD_OPEN: &str = "building cold (";
pub const BUILDER_IN: &str = "gate: build in ";

/// What [`warm_start`] did with the entry it adopted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Adopted {
    From(String),
    Discarded,
    Failed,
}

/// The gate's side of adoption: fill `dest`, age `tree`'s files, then `clean` the directory
/// holding `dest` for `tree`. A failure empties `dest` and drops the entry it came from.
/// `None` when nothing was there to adopt; otherwise what happened, with the line for the trial's log.
pub fn warm_start(
    root: &Path,
    repo: &str,
    dest: &Path,
    tree: &Path,
    clean: &dyn Fn(&Path) -> Result<(), String>,
) -> Option<(Adopted, String)> {
    settle(adopt(root, repo, dest, tree)?, dest, tree, clean, true)
}

/// [`warm_start`] for a reader that leaves the pool as it found it, taking only an entry whose
/// commit `usable` accepts.
pub(crate) fn warm_start_keeping(
    root: &Path,
    repo: &str,
    dest: &Path,
    tree: &Path,
    clean: &dyn Fn(&Path) -> Result<(), String>,
    usable: &dyn Fn(&str) -> bool,
) -> Option<(Adopted, String)> {
    let claim = adopt_sharing(root, repo, dest, tree, &share_tree, Some(usable))?;
    settle(claim, dest, tree, clean, false)
}

fn settle(
    claim: Claim,
    dest: &Path,
    tree: &Path,
    clean: &dyn Fn(&Path) -> Result<(), String>,
    drop_bad: bool,
) -> Option<(Adopted, String)> {
    let (commit, built_in, kept) = match claim {
        Claim::Got {
            commit,
            built_in,
            kept,
        } => (commit, built_in, kept),
        Claim::Discarded(why) => {
            return Some((
                Adopted::Discarded,
                format!("gate: warm build directory discarded, {COLD_OPEN}{why})"),
            ))
        }
        Claim::Failed(why) => {
            return Some((
                Adopted::Failed,
                format!("gate: warm build directory not taken, {COLD_OPEN}{why})"),
            ))
        }
    };
    let aged = normalize(tree, &commit).and_then(|counts| {
        let beside = dest.parent().ok_or("the build directory has no parent")?;
        let bound = if built_in == tree {
            0
        } else {
            purge_path_bound_units(dest, &built_in)
                + purge_path_bound_units(&beside.join(NESTED).join(BUILD_DIR), &built_in)
        };
        for d in [dest.to_path_buf(), beside.join(NESTED).join(BUILD_DIR)] {
            rehome_downloaded_units(&d, &built_in, tree)?;
        }
        let altered =
            remove_altered_copies(beside).map_err(|e| format!("{}: {e}", beside.display()))?;
        clean(beside)?;
        Ok((counts, bound, altered))
    });
    match aged {
        Ok(((n, newer), bound, altered)) => {
            let mut line = format!("{WARM_FROM}{commit} ({n} unchanged files aged, {bound} units rebuilt for their baked-in path, {newer} changed files made newer)");
            if altered > 0 {
                line.push_str(&format!(
                    "; {altered} builder-copied files no longer matched their hash and are linked again"
                ));
            }
            Some((Adopted::From(commit), line))
        }
        Err(e) => {
            if let Some(entry) = kept.filter(|_| drop_bad) {
                drop_entry(&entry);
            }
            let nested = dest.parent().map(|p| p.join(NESTED));
            for d in std::iter::once(dest).chain(nested.as_deref()) {
                let _ = fs::remove_dir_all(d);
                let _ = fs::create_dir_all(d);
            }
            Some((
                Adopted::Discarded,
                format!("gate: warm build directory from {commit} discarded, {COLD_OPEN}{e})"),
            ))
        }
    }
}

/// Entries the previous release left directly under the pool, before it was per repository.
fn remove_unscoped(root: &Path) {
    let Ok(rd) = fs::read_dir(root.join(POOL)) else {
        return;
    };
    for e in rd.flatten() {
        if e.path().join(BUILT_FROM).exists()
            || e.file_name().to_string_lossy().contains(".claimed")
        {
            let _ = fs::remove_dir_all(e.path());
        }
    }
}

/// Hold the whole pool at or under `cap_bytes`: drop `repo`'s older entries while over, then the other repositories' oldest, and empty
/// the pool when `repo`'s newest alone is still over. The line for the gate's log, with the
/// pool's size before and after.
pub fn bound(root: &Path, repo: &str, cap_bytes: u64) -> String {
    remove_unscoped(root);
    let before = size(root);
    let mut held = before;
    let others = || pooled_oldest_first(root, Some(&repo_pool(root, repo)));
    let mut older: Vec<PathBuf> = entries(root, repo).into_iter().rev().skip(1).collect();
    older.extend(others());
    older.sort_by_key(|p| is_landed(p));
    for old in older {
        if held <= cap_bytes {
            break;
        }
        let bytes = crate::target::size_of(&old);
        if drop_entry(&old) {
            held = held.saturating_sub(bytes);
        }
    }
    if held > cap_bytes {
        shed(root);
        held = 0;
    }
    let after = held;
    let emptied = if before > 0 && after == 0 {
        ", emptied (over the cap)"
    } else {
        ""
    };
    format!(
        "gate: warm build directory {} MiB before trimming, {} MiB after (cap {} MiB){emptied}",
        before >> 20,
        after >> 20,
        cap_bytes >> 20
    )
}

/// The gate's side of donation, for a finished `tree` whose `target/debug` links to the tmpfs;
/// the pool is then held under `cap_mib`. The line for the gate's log when something was donated.
pub fn donate_tree(tree: &Path, repo: &str, cap_mib: u64) -> Option<String> {
    let dest = fs::read_link(tree.join("target").join(BUILD_DIR)).ok()?;
    let root = dest
        .parent()
        .and_then(Path::parent)
        .filter(|_| !crate::target::is_warm(&dest) && !crate::target::is_pooled(&dest))?;
    let commit = head_of(tree);
    donate(root, repo, &dest, &commit, tree).then(|| bound(root, repo, cap_mib << 20))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// [`donate_shared`] of a folder the gate ran as it now stands.
    fn donate_as_run(
        root: &Path,
        repo: &str,
        folder: &Path,
        tree: &Path,
        cap_mib: u64,
    ) -> Option<String> {
        let ran = compiled_hashes(folder).unwrap_or_default();
        donate_shared(root, repo, folder, tree, &ran, cap_mib)
    }

    fn git(dir: &Path, args: &[&str]) -> String {
        let o = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(["-c", "user.name=t", "-c", "user.email=t@t"])
            .args(args)
            .output()
            .unwrap();
        assert!(
            o.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&o.stderr)
        );
        String::from_utf8_lossy(&o.stdout).trim().to_string()
    }
    fn mtime(p: &Path) -> SystemTime {
        fs::metadata(p).unwrap().modified().unwrap()
    }
    fn built(dir: &Path) {
        fs::create_dir_all(dir.join("deps")).unwrap();
        fs::write(dir.join("deps/libx.rlib"), "x").unwrap();
    }

    #[test_id(tqm3v8d)]
    #[test]
    fn a_builder_copy_is_recorded_and_a_gate_that_links_over_one_drops_its_line() {
        let t = testkit::TempDir::new("gate-warm-copied");
        let (root, folder) = (t.path().join("pool"), t.path().join("builder"));
        let (tree, _) = donor(t.path(), "unused", true);
        fs::create_dir_all(folder.join("debug/deps")).unwrap();
        for name in ["a.rlib", "b.rlib"] {
            fs::write(folder.join("debug/deps").join(name), name).unwrap();
        }
        let ran = compiled_hashes(&folder).unwrap();
        fs::write(folder.join("debug/deps/swapped.rlib"), "after the run").unwrap();
        donate_shared(&root, "r", &folder, &tree, &ran, 1 << 20).unwrap();
        let entry = entries(&root, "r").pop().unwrap();
        assert!(
            !entry.join("debug/deps/swapped.rlib").exists(),
            "a file the gate did not run never reaches the pool"
        );
        let listed = |dir: &Path| fs::read_to_string(dir.join(BUILDER_COPIED)).unwrap();
        assert!(
            listed(&entry).contains("  debug/deps/a.rlib")
                && listed(&entry).contains("  debug/deps/b.rlib"),
            "{}",
            listed(&entry)
        );

        let gate = t.path().join("gate");
        fs::create_dir_all(gate.join("debug")).unwrap();
        adopt(&root, "r", &gate.join("debug"), &tree).unwrap();
        fs::remove_file(gate.join("debug/deps/b.rlib")).unwrap();
        fs::write(gate.join("debug/deps/b.rlib"), "relinked").unwrap();
        assert!(donate(&root, "r", &gate.join("debug"), "c", &tree));
        let donated = entries(&root, "r").pop().unwrap();
        assert!(
            listed(&donated).contains("a.rlib") && !listed(&donated).contains("b.rlib"),
            "{}",
            listed(&donated)
        );
    }

    #[test_id(tytg7je)]
    #[test]
    fn evict_oldest_removes_one_unclaimed_entry_of_any_repository_oldest_first() {
        let t = testkit::TempDir::new("gate-warm-evict");
        let root = t.path();
        assert!(
            evict_oldest(root).is_none(),
            "an absent pool has nothing to evict"
        );
        for (i, repo) in ["a", "b"].into_iter().enumerate() {
            let d = root.join(format!("t{i}/debug"));
            built(&d);
            assert!(donate(root, repo, &d, "c", Path::new("t")));
        }
        let (ea, eb) = (entries(root, "a")[0].clone(), entries(root, "b")[0].clone());
        let claimed = PathBuf::from(format!("{}.claimed-1", ea.display()));
        fs::rename(&ea, &claimed).unwrap();
        assert!(evict_oldest(root).is_some());
        assert!(
            !eb.exists() && claimed.is_dir(),
            "the claimed entry is never evicted"
        );
        assert!(evict_oldest(root).is_none());
    }

    fn got(commit: &str, kept: Option<PathBuf>) -> Option<Claim> {
        Some(Claim::Got {
            commit: commit.into(),
            built_in: "t".into(),
            kept,
        })
    }

    #[test_id(tkgjupb)]
    #[test]
    fn adoption_moves_an_entry_while_another_remains_and_shares_the_last_one() {
        let t = testkit::TempDir::new("gate-warm-adopt");
        let root = t.path();
        let dirs = ["a", "b", "c", "d"].map(|n| root.join(format!("tree-{n}/debug")));
        for (d, commit) in dirs.iter().zip(["c1", "c2"]) {
            built(d);
            fs::write(d.join("deps/libx.d"), "x").unwrap();
            assert!(donate(root, "r", d, commit, Path::new("t")));
        }
        for d in &dirs[2..] {
            fs::create_dir_all(d).unwrap();
        }
        assert_eq!(adopt(root, "r", &dirs[2], Path::new("t")), got("c2", None));
        let last = entries(root, "r").pop().unwrap();
        assert_eq!(
            adopt(root, "r", &dirs[3], Path::new("t")),
            got("c1", Some(last.clone()))
        );
        assert!(dirs[3].join("deps/libx.rlib").is_file());
        assert!(last.join("debug/deps/libx.rlib").is_file());
        assert_eq!(
            mtime(&last.join("debug/deps/libx.rlib")),
            mtime(&dirs[3].join("deps/libx.rlib")),
            "cargo judges the clone by mtime"
        );
        use std::os::unix::fs::MetadataExt;
        let ino = |d: &Path, f: &str| fs::metadata(d.join(f)).unwrap().ino();
        let pooled = last.join("debug");
        assert_eq!(
            ino(&pooled, "deps/libx.rlib"),
            ino(&dirs[3], "deps/libx.rlib")
        );
        assert_ne!(
            ino(&pooled, "deps/libx.d"),
            ino(&dirs[3], "deps/libx.d"),
            "rustc writes into dep-info"
        );
    }

    fn landed_donor(t: &Path, commit: &str) {
        let d = t.join("landed/debug");
        built(&d);
        assert!(donate(t, "r", &d, commit, Path::new("t/.gate.r.prebuild")));
    }

    #[test_id(t902hqu)]
    #[test]
    fn a_landed_entry_is_shared_never_moved_and_no_gates_donation_displaces_it() {
        let t = testkit::TempDir::new("gate-warm-landed");
        let root = t.path();
        landed_donor(root, "c0");
        for (i, commit) in ["c1", "c2", "c3"].into_iter().enumerate() {
            let d = root.join(format!("g{i}/debug"));
            built(&d);
            assert!(donate(root, "r", &d, commit, Path::new("t")));
        }
        let all = entries(root, "r");
        assert_eq!(all.iter().filter(|e| is_landed(e)).count(), 1);
        assert_eq!(
            all.len(),
            1 + KEEP,
            "a gate's donation never pushes the landed one out"
        );
        assert_eq!(landed(root, "r").as_deref(), Some("c0"));

        let dest = root.join("dest/debug");
        fs::create_dir_all(&dest).unwrap();
        // None of the commits is real, so no entry is nearer: a tie, which the landed one wins.
        assert_eq!(
            adopt(root, "r", &dest, Path::new("t")),
            Some(Claim::Got {
                commit: "c0".into(),
                built_in: "t/.gate.r.prebuild".into(),
                kept: Some(
                    entries(root, "r")
                        .into_iter()
                        .find(|e| is_landed(e))
                        .unwrap()
                ),
            })
        );
        assert_eq!(entries(root, "r").len(), 1 + KEEP);
    }

    #[test_id(tcblanm)]
    #[test]
    fn a_builder_is_passed_over_only_when_the_landed_commit_is_one_its_build_lacks() {
        let t = testkit::TempDir::new("gate-warm-landed-past");
        let (tree, first) = donor(t.path(), "unused", true);
        fs::write(tree.join("f"), "2").unwrap();
        git(&tree, &["commit", "-qam", "second"]);
        let second = git(&tree, &["rev-parse", "HEAD"]);
        let root = t.path().join("pool");
        landed_donor(&root, &second);
        assert_eq!(landed_past(&root, "r", &tree, &first), Some(second.clone()));
        assert_eq!(landed_past(&root, "r", &tree, &second), None);
        landed_donor(&root, "not-in-this-tree");
        assert_eq!(landed_past(&root, "r", &tree, &first), None);
    }

    #[test_id(t06beq6)]
    #[test]
    fn a_gate_waits_for_the_prebuild_of_a_commit_its_tree_holds_and_for_no_other() {
        use std::sync::{mpsc, Arc, Mutex};
        let t = testkit::TempDir::new("gate-warm-await");
        let (tree, head) = donor(t.path(), "unused", true);
        let root = t.path().join("pool");
        let held = prebuild_lock(&root, "r").unwrap();
        announce_prebuild(&root, "r", &head).unwrap();
        let prebuild_tree = t.path().join(".gate.r.prebuild");
        assert_eq!(
            await_prebuild(&root, "r", &prebuild_tree),
            None,
            "the prebuild never waits for itself"
        );
        landed_donor(&root, &head);
        assert_eq!(
            await_prebuild(&root, "r", &tree),
            None,
            "a commit already built is no wait"
        );
        landed_donor(&root, "an-older-commit");
        announce_prebuild(&root, "r", "not-in-this-tree").unwrap();
        assert_eq!(
            await_prebuild(&root, "r", &tree),
            None,
            "nor one the tree does not hold"
        );

        announce_prebuild(&root, "r", &head).unwrap();
        let order = Arc::new(Mutex::new(Vec::new()));
        let (entering, entered) = mpsc::channel();
        let waiter = {
            let (root, tree, order) = (root.clone(), tree.clone(), order.clone());
            std::thread::spawn(move || {
                let waited_for =
                    await_prebuild_noting(&root, "r", &tree, || entering.send(()).unwrap());
                order.lock().unwrap().push("returned");
                waited_for
            })
        };
        entered.recv().unwrap();
        order.lock().unwrap().push("released");
        drop(held);
        assert_eq!(waiter.join().unwrap(), Some(head));
        assert_eq!(*order.lock().unwrap(), ["released", "returned"]);
    }

    #[test_id(tdp4w9z)]
    #[test]
    fn a_prebuild_that_holds_no_lock_is_no_wait() {
        let t = testkit::TempDir::new("gate-warm-await-dead");
        let (tree, head) = donor(t.path(), "unused", true);
        let root = t.path().join("pool");
        drop(prebuild_lock(&root, "r").unwrap());
        announce_prebuild(&root, "r", &head).unwrap();
        assert_eq!(await_prebuild(&root, "r", &tree), None);
    }

    #[test_id(tp1hq7b)]
    #[test]
    fn the_last_entry_is_moved_when_the_filesystem_is_too_full_to_share_it() {
        let t = testkit::TempDir::new("gate-warm-full");
        let root = t.path();
        let (a, b) = (root.join("a/debug"), root.join("b/debug"));
        built(&a);
        assert!(donate(root, "r", &a, "c1", Path::new("t")));
        fs::create_dir_all(&b).unwrap();
        let full = |_: &Path, to: &Path| {
            fs::create_dir_all(to).unwrap();
            Err(std::io::ErrorKind::StorageFull.into())
        };
        assert_eq!(
            adopt_sharing(root, "r", &b, Path::new("t"), &full, None),
            got("c1", None)
        );
        assert!(b.join("deps/libx.rlib").is_file());
        assert!(entries(root, "r").is_empty());
    }

    #[test_id(tla6r8t)]
    #[test]
    fn a_builders_directory_that_cannot_be_shared_adds_no_entry_to_the_pool_and_says_why() {
        use std::os::unix::fs::PermissionsExt;
        let t = testkit::TempDir::new("gate-warm-unshareable");
        let root = t.path().join("root");
        let (tree, _) = donor(t.path(), "builder", true);
        let locked = root.join("builder/debug/deps/libx.d");
        fs::write(&locked, "x").unwrap();
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o0)).unwrap();
        let said = donate_as_run(&root, "r", &root.join("builder"), &tree, 1 << 20).unwrap();
        assert!(
            said.contains("did not join") && said.contains("libx.d"),
            "{said}"
        );
        assert!(entries(&root, "r").is_empty());
    }

    #[test_id(tr6ov39)]
    #[test]
    fn nearest_first_orders_by_files_changed_then_newest_and_unknown_last() {
        let e = |n: &str, c: &str| (PathBuf::from(n), c.to_string());
        let count = |c: &str| match c {
            "far" => Some(40),
            "near" | "near2" => Some(3),
            _ => None,
        };
        let got = nearest_first(
            vec![
                e("unknown", "?"),
                e("near", "near"),
                e("near2", "near2"),
                e("far", "far"),
            ],
            count,
        );
        assert_eq!(got, ["near2", "near", "far", "unknown"].map(PathBuf::from));
    }

    #[test_id(t2xgggo)]
    #[test]
    fn a_directory_donated_under_one_repository_is_adopted_only_under_that_one() {
        let t = testkit::TempDir::new("gate-warm-repos");
        let root = t.path();
        let (d, b, a) = (
            root.join("t/debug"),
            root.join("b/debug"),
            root.join("a/debug"),
        );
        built(&d);
        assert!(donate(root, "a", &d, "c1", Path::new("t")));
        fs::create_dir_all(&b).unwrap();
        assert_eq!(adopt(root, "b", &b, Path::new("t")), None);
        fs::create_dir_all(&a).unwrap();
        let last = entries(root, "a").pop();
        assert_eq!(adopt(root, "a", &a, Path::new("t")), got("c1", last));
    }

    #[test_id(teom45d)]
    #[test]
    fn the_cap_covers_every_repositorys_entries_and_the_previous_layout_is_removed() {
        let t = testkit::TempDir::new("gate-warm-cap-repos");
        let root = t.path();
        for (i, repo) in ["a", "b"].into_iter().enumerate() {
            let d = root.join(format!("t{i}/debug"));
            fill(&d, 2);
            assert!(donate(root, repo, &d, "c", Path::new("t")));
        }
        let old = root.join(POOL).join("1-2");
        fill(&old.join(BUILD_DIR), 1);
        fs::write(old.join(BUILT_FROM), "c").unwrap();
        bound(root, "b", 3 << 20);
        assert!(
            !old.exists(),
            "an entry directly under the pool is the previous layout"
        );
        assert!(size(root) <= 3 << 20, "the cap held across repositories");
        assert_eq!(
            entries(root, "b").len(),
            1,
            "the donating repository's entry is the one kept"
        );
        assert!(entries(root, "a").is_empty());
    }

    #[test_id(tj6n0fo)]
    #[test]
    fn repository_names_that_could_alias_or_escape_get_pools_of_their_own() {
        let root = Path::new("r");
        let pools: std::collections::HashSet<PathBuf> = ["a/b", "a_b", "..", ".", "", "a"]
            .iter()
            .map(|n| repo_pool(root, n))
            .collect();
        assert_eq!(pools.len(), 6);
        assert!(pools.iter().all(|p| p.parent() == Some(&root.join(POOL))));
    }

    #[test_id(tlgh2qq)]
    #[test]
    fn bounding_never_removes_an_entry_another_gate_has_claimed() {
        let t = testkit::TempDir::new("gate-warm-claimed");
        let root = t.path();
        for i in 0..2 {
            let d = root.join(format!("t{i}/debug"));
            fill(&d, 2);
            assert!(donate(root, "a", &d, "c", Path::new("t")));
        }
        let entry = entries(root, "a").pop().unwrap();
        let claimed = PathBuf::from(format!("{}.claimed-1", entry.display()));
        fs::rename(&entry, &claimed).unwrap();
        bound(root, "b", 3 << 20);
        assert!(claimed.is_dir());
        assert!(
            entries(root, "a").is_empty(),
            "the unclaimed entry made way"
        );
    }

    #[test_id(t3rdtrd)]
    #[test]
    fn a_pooled_entry_without_its_build_path_is_not_adopted() {
        let t = testkit::TempDir::new("gate-warm-no-built-at");
        let root = t.path();
        let (a, b) = (root.join("tree-a/debug"), root.join("tree-b/debug"));
        built(&a);
        assert!(donate(root, "r", &a, "abc123", Path::new("t")));
        let entry = entries(root, "r").pop().unwrap();
        fs::remove_file(entry.join(BUILT_AT)).unwrap();
        fs::create_dir_all(&b).unwrap();
        assert!(matches!(
            adopt(root, "r", &b, Path::new("t")),
            Some(Claim::Discarded(_))
        ));
        assert!(!entry.exists() && !b.join("deps/libx.rlib").exists());
    }

    #[test_id(t81i9r0)]
    #[test]
    fn a_directory_that_already_holds_output_is_never_overwritten_by_adoption() {
        let t = testkit::TempDir::new("gate-warm-busy");
        let root = t.path();
        let (a, b) = (root.join("a/debug"), root.join("b/debug"));
        built(&a);
        donate(root, "r", &a, "c1", Path::new("t"));
        built(&b);
        assert_eq!(adopt(root, "r", &b, Path::new("t")), None);
        assert_eq!(entries(root, "r").len(), 1);
    }

    #[test_id(tkbcjt3)]
    #[test]
    fn nothing_built_or_no_commit_is_not_donated() {
        let t = testkit::TempDir::new("gate-warm-empty");
        let root = t.path();
        let a = root.join("a/debug");
        fs::create_dir_all(&a).unwrap();
        assert!(!donate(root, "r", &a, "c1", Path::new("t")));
        built(&a);
        assert!(!donate(root, "r", &a, "", Path::new("t")));
        assert!(a.join("deps").is_dir());
    }

    #[test_id(tmvn42r)]
    #[test]
    fn the_pool_keeps_only_the_newest_entries() {
        let t = testkit::TempDir::new("gate-warm-keep");
        let root = t.path();
        for i in 0..KEEP + 2 {
            let d = root.join(format!("t{i}/debug"));
            built(&d);
            assert!(donate(root, "r", &d, &format!("c{i}"), Path::new("t")));
            let e = entries(root, "r").pop().unwrap();
            fs::File::open(&e)
                .unwrap()
                .set_modified(UNIX_EPOCH + Duration::from_secs(1000 + i as u64))
                .unwrap();
        }
        assert_eq!(entries(root, "r").len(), KEEP);
    }

    #[test_id(tiidygn)]
    #[test]
    fn only_the_files_that_differ_from_the_built_commit_stay_new() {
        let t = testkit::TempDir::new("gate-warm-mtime");
        let tree = t.path();
        git(tree, &["init", "-q"]);
        fs::create_dir_all(tree.join("crate/src")).unwrap();
        fs::write(tree.join("crate/src/lib.rs"), "1").unwrap();
        fs::write(tree.join("crate/src/other.rs"), "1").unwrap();
        git(tree, &["add", "."]);
        git(tree, &["commit", "-qm", "base"]);
        let base = git(tree, &["rev-parse", "HEAD"]);
        fs::write(tree.join("crate/src/lib.rs"), "2").unwrap();
        git(tree, &["commit", "-qam", "change"]);
        let n = normalize(tree, &base).unwrap().0;
        assert_eq!(n, 1);
        assert!(mtime(&tree.join("crate/src/other.rs")) == UNIX_EPOCH + AGED);
        assert!(mtime(&tree.join("crate/src/lib.rs")) != UNIX_EPOCH + AGED);
    }

    fn two_commits(t: &Path, edit: impl Fn(&Path)) -> (PathBuf, String) {
        let tree = t.join("tree");
        fs::create_dir_all(tree.join("crate/src")).unwrap();
        git(&tree, &["init", "-q"]);
        fs::write(tree.join("crate/src/rule.rs"), "1").unwrap();
        fs::write(tree.join("crate/src/same.rs"), "1").unwrap();
        git(&tree, &["add", "."]);
        git(&tree, &["commit", "-qm", "a"]);
        let a = git(&tree, &["rev-parse", "HEAD"]);
        edit(&tree);
        git(&tree, &["add", "."]);
        git(&tree, &["commit", "-qm", "b"]);
        (tree, a)
    }

    fn newest_in(dir: &Path) -> SystemTime {
        fs::read_dir(dir)
            .unwrap()
            .flatten()
            .map(|e| {
                if e.path().is_dir() {
                    newest_in(&e.path())
                } else {
                    mtime(&e.path())
                }
            })
            .max()
            .unwrap_or(UNIX_EPOCH)
    }

    fn adopt_donor_built_at(t: &Path, tree: &Path, a: &str) -> PathBuf {
        let root = t.join("root");
        let donor = root.join("donor/debug");
        built(&donor);
        let donor_built = SystemTime::now() - Duration::from_secs(60);
        fs::File::open(donor.join("deps/libx.rlib"))
            .unwrap()
            .set_modified(donor_built)
            .unwrap();
        assert!(donate(&root, "r", &donor, a, tree));
        let dest = root.join("dest/debug");
        fs::create_dir_all(&dest).unwrap();
        let (adopted, line) = warm_start(&root, "r", &dest, tree, &|_| Ok(())).unwrap();
        assert_eq!(adopted, Adopted::From(a.to_string()), "{line}");
        assert!(line.contains("changed files made newer"), "{line}");
        dest
    }

    #[test_id(tn1w3r8)]
    #[test]
    fn a_changed_file_older_than_the_donors_build_is_made_newer_than_every_adopted_output() {
        let t = testkit::TempDir::new("gate-warm-changed-old");
        let (tree, a) = two_commits(t.path(), |tree| {
            fs::write(tree.join("crate/src/rule.rs"), "2").unwrap()
        });
        fs::File::open(tree.join("crate/src/rule.rs"))
            .unwrap()
            .set_modified(UNIX_EPOCH + Duration::from_secs(5000))
            .unwrap();
        let dest = adopt_donor_built_at(t.path(), &tree, &a);
        assert!(mtime(&tree.join("crate/src/rule.rs")) > newest_in(&dest));
        assert!(mtime(&tree.join("crate/src/same.rs")) == UNIX_EPOCH + AGED);
    }

    #[test_id(tq7d2xk)]
    #[test]
    fn a_file_added_since_the_donors_commit_is_made_newer_than_every_adopted_output() {
        let t = testkit::TempDir::new("gate-warm-added-old");
        let (tree, a) = two_commits(t.path(), |tree| {
            fs::write(tree.join("crate/src/new.rs"), "1").unwrap()
        });
        fs::File::open(tree.join("crate/src/new.rs"))
            .unwrap()
            .set_modified(UNIX_EPOCH + Duration::from_secs(5000))
            .unwrap();
        let dest = adopt_donor_built_at(t.path(), &tree, &a);
        assert!(mtime(&tree.join("crate/src/new.rs")) > newest_in(&dest));
    }

    #[test_id(tou19o7)]
    #[test]
    fn a_changed_symlink_to_nothing_this_tree_holds_discards_the_adopted_directory() {
        for target in ["../../../outside", "absent.rs", "."] {
            let t = testkit::TempDir::new("gate-warm-changed-link");
            fs::write(t.path().join("outside"), "1").unwrap();
            let (tree, a) = two_commits(t.path(), |tree| {
                std::os::unix::fs::symlink(target, tree.join("crate/src/link.rs")).unwrap()
            });
            let err = normalize(&tree, &a).unwrap_err();
            assert!(err.contains("not a regular file"), "{target}: {err}");
        }
    }

    #[test_id(t9ljnad)]
    #[test]
    fn a_changed_symlinks_target_is_made_newer_and_an_unchanged_link_is_aged() {
        let t = testkit::TempDir::new("gate-warm-link");
        let (tree, a) = two_commits(t.path(), |tree| {
            std::os::unix::fs::symlink("same.rs", tree.join("crate/src/link.rs")).unwrap()
        });
        let link = tree.join("crate/src/link.rs");
        let own = |p: &Path| fs::symlink_metadata(p).unwrap().modified().unwrap();
        normalize(&tree, &a).unwrap();
        assert!(mtime(&tree.join("crate/src/same.rs")) != UNIX_EPOCH + AGED);
        let b = git(&tree, &["rev-parse", "HEAD"]);
        normalize(&tree, &b).unwrap();
        assert_eq!(own(&link), UNIX_EPOCH + AGED);
        assert_eq!(mtime(&tree.join("crate/src/same.rs")), UNIX_EPOCH + AGED);
    }

    #[test_id(ttt9aaw)]
    #[test]
    fn units_that_baked_in_a_sibling_worktrees_path_are_purged_and_this_trees_are_not() {
        let t = testkit::TempDir::new("gate-warm-foreign");
        let d = t.path().join("debug");
        fs::create_dir_all(d.join("deps")).unwrap();
        for (unit, env) in [
            ("sib-aaaa", "CARGO_MANIFEST_DIR=run/worktree/sp-a/x"),
            ("own-bbbb", "CARGO_MANIFEST_DIR=run/worktree/.gate.r/x"),
            ("out-cccc", "OUT_DIR=pool/1/debug/build/out"),
            ("pre-dddd", "CARGO_MANIFEST_DIR=run/worktree/.gate.r2/x"),
        ] {
            fs::write(
                d.join(format!("deps/{unit}.d")),
                format!("# env-dep:{env}\n"),
            )
            .unwrap();
        }
        let tree = Path::new("run/worktree/.gate.r");
        assert_eq!(purge_foreign_tree_units(&d, tree), 2);
        assert!(d.join("deps/own-bbbb.d").exists() && d.join("deps/out-cccc.d").exists());
        assert!(!d.join("deps/sib-aaaa.d").exists() && !d.join("deps/pre-dddd.d").exists());
    }

    #[test_id(t40f067)]
    #[test]
    fn adoption_takes_the_entry_built_nearest_head_even_when_it_is_the_older() {
        let t = testkit::TempDir::new("gate-warm-nearest");
        let root = t.path();
        let tree = root.join("tree");
        fs::create_dir_all(&tree).unwrap();
        git(&tree, &["init", "-q"]);
        let mut commits = vec![];
        for i in 0..3 {
            fs::write(tree.join(format!("f{i}")), "1").unwrap();
            git(&tree, &["add", "."]);
            git(&tree, &["commit", "-qm", "c"]);
            commits.push(git(&tree, &["rev-parse", "HEAD"]));
        }
        let (near, far) = (root.join("near/debug"), root.join("far/debug"));
        built(&near);
        built(&far);
        assert!(donate(root, "r", &near, &commits[1], &tree));
        assert!(donate(root, "r", &far, &commits[0], &tree));
        let dest = root.join("dest/debug");
        fs::create_dir_all(&dest).unwrap();
        let got = adopt(root, "r", &dest, &tree);
        assert!(
            matches!(&got, Some(Claim::Got { commit, .. }) if *commit == commits[1]),
            "{got:?}"
        );
    }

    #[test_id(thog2k3)]
    #[test]
    fn a_directory_holding_only_unchanged_files_is_aged_with_them() {
        let t = testkit::TempDir::new("gate-warm-dirs");
        let tree = t.path();
        git(tree, &["init", "-q"]);
        for d in ["crate/rules", "crate/src"] {
            fs::create_dir_all(tree.join(d)).unwrap();
            fs::write(tree.join(d).join("a.rs"), "1").unwrap();
        }
        git(tree, &["add", "."]);
        git(tree, &["commit", "-qm", "base"]);
        let base = git(tree, &["rev-parse", "HEAD"]);
        fs::write(tree.join("crate/src/b.rs"), "1").unwrap();
        git(tree, &["add", "."]);
        git(tree, &["commit", "-qm", "add"]);
        normalize(tree, &base).unwrap();
        assert!(
            mtime(&tree.join("crate/rules")) == UNIX_EPOCH + AGED,
            "a rerun-if-changed directory must look as old as its files"
        );
        assert!(
            mtime(&tree.join("crate/src")) != UNIX_EPOCH + AGED,
            "a directory that gained a file changed"
        );
    }

    #[test_id(t0detp5)]
    #[test]
    fn an_unknown_built_commit_discards_the_adopted_directory() {
        let t = testkit::TempDir::new("gate-warm-unknown");
        let root = t.path().join("root");
        let tree = t.path().join("tree");
        fs::create_dir_all(&tree).unwrap();
        git(&tree, &["init", "-q"]);
        fs::write(tree.join("f"), "1").unwrap();
        git(&tree, &["add", "."]);
        git(&tree, &["commit", "-qm", "base"]);
        let (a, b) = (root.join("a/debug"), root.join("b/debug"));
        built(&a);
        donate(
            &root,
            "r",
            &a,
            "0123456789012345678901234567890123456789",
            Path::new("t"),
        );
        fs::create_dir_all(&b).unwrap();
        let (adopted, line) = warm_start(&root, "r", &b, &tree, &|_| Ok(())).unwrap();
        assert_eq!(adopted, Adopted::Discarded, "{line}");
        assert!(line.contains("discarded"), "{line}");
        assert!(b.is_dir() && fs::read_dir(&b).unwrap().next().is_none());
    }

    #[test_id(t8r4qmn)]
    #[test]
    fn a_downloaded_packages_unit_is_kept_though_its_out_dir_lies_under_another_tree() {
        let t = testkit::TempDir::new("gate-warm-downloaded");
        let d = t.path().join("debug");
        fs::create_dir_all(d.join("deps")).unwrap();
        let dep_info = |unit: &str, source: &str| {
            let env = "OUT_DIR=w/.gate.h.a/target/debug/build/out";
            fs::write(
                d.join(format!("deps/{unit}.d")),
                format!("deps/x: {source}\n\n# env-dep:{env}\n"),
            )
            .unwrap();
        };
        dep_info("reg-aaaa", "c/registry/src/index-0f/reg-1.0.0/src/lib.rs");
        dep_info("git-bbbb", "c/git/checkouts/git-0f/1e/src/lib.rs");
        dep_info("member-cccc", "member/src/lib.rs");

        assert_eq!(purge_path_bound_units(&d, Path::new("w/.gate.h.a")), 1);
        assert_eq!(purge_foreign_tree_units(&d, Path::new("w/.gate.h.b")), 0);
        assert!(d.join("deps/reg-aaaa.d").exists() && d.join("deps/git-bbbb.d").exists());
        assert!(!d.join("deps/member-cccc.d").exists());
    }

    #[test_id(ttt1t0x)]
    #[test]
    fn a_downloaded_packages_build_output_resolves_from_the_adopting_tree_once_the_donors_is_gone()
    {
        let t = testkit::TempDir::new("gate-warm-rehome");
        let root = t.path().join("root");
        let tree = t.path().join("adopter");
        fs::create_dir_all(&tree).unwrap();
        git(&tree, &["init", "-q"]);
        fs::write(tree.join("f"), "1").unwrap();
        git(&tree, &["add", "."]);
        git(&tree, &["commit", "-qm", "base"]);
        let base = git(&tree, &["rev-parse", "HEAD"]);
        let donor = t.path().join("donor");
        let link = |tree: &Path, dest: &Path| {
            fs::create_dir_all(tree.join("target")).unwrap();
            std::os::unix::fs::symlink(dest, tree.join("target/debug")).unwrap();
        };
        let (a, b) = (root.join("a/debug"), root.join("b/debug"));
        let out = donor.join("target/debug/build/serde_core-1111111111111111/out");
        let source = t
            .path()
            .join("cargo/registry/src/index-0f/serde_core-1.0.0/src/lib.rs");
        let source = source.to_str().unwrap();
        fs::create_dir_all(&out).unwrap();
        fs::write(out.join("private.rs"), "x").unwrap();
        let build = a.join("build/serde_core-1111111111111111");
        fs::create_dir_all(a.join("deps")).unwrap();
        fs::create_dir_all(a.join(".fingerprint/serde_core-2222222222222222")).unwrap();
        fs::create_dir_all(build.join("out")).unwrap();
        fs::write(build.join("out/private.rs"), "x").unwrap();
        let named = out.join("private.rs");
        fs::write(
            a.join("deps/serde_core-2222222222222222.d"),
            format!(
                "deps/x: {source} {}\n\n# env-dep:OUT_DIR={}\n",
                named.display(),
                out.display()
            ),
        )
        .unwrap();
        fs::write(a.join("deps/libserde_core-2222222222222222.rlib"), "x").unwrap();
        let mut info = vec![1u8];
        for path in [source, named.to_str().unwrap()] {
            info.extend((path.len() as u32).to_le_bytes());
            info.extend(path.as_bytes());
            info.push(0);
        }
        fs::write(
            a.join(".fingerprint/serde_core-2222222222222222/dep-lib-serde_core"),
            &info,
        )
        .unwrap();
        fs::write(
            build.join("output"),
            format!("cargo:rustc-link-search=native={}\n", out.display()),
        )
        .unwrap();
        assert!(donate(&root, "r", &a, &base, &donor));
        fs::remove_dir_all(&donor).unwrap();

        fs::create_dir_all(&b).unwrap();
        link(&tree, &b);
        let (adopted, line) = warm_start(&root, "r", &b, &tree, &|_| Ok(())).unwrap();
        assert_eq!(adopted, Adopted::From(base), "{line}");

        let named_by = |bytes: &[u8]| {
            let text = String::from_utf8_lossy(bytes).into_owned();
            text.split(|c: char| c.is_whitespace() || c == '=' || c.is_control())
                .filter(|w| w.contains("/build/"))
                .map(|w| {
                    PathBuf::from(
                        w.trim_start_matches(|c: char| !c.is_ascii_alphanumeric() && c != '/'),
                    )
                })
                .filter(|p| p.is_absolute())
                .collect::<Vec<_>>()
        };
        let mut seen = 0;
        for f in [
            "deps/serde_core-2222222222222222.d",
            ".fingerprint/serde_core-2222222222222222/dep-lib-serde_core",
            "build/serde_core-1111111111111111/output",
        ] {
            for p in named_by(&fs::read(b.join(f)).unwrap()) {
                seen += 1;
                assert!(p.starts_with(&tree), "{f} names {}", p.display());
                let file = if p.extension().is_some() {
                    p
                } else {
                    p.join("private.rs")
                };
                assert!(
                    file.is_file(),
                    "{f} names {}, which does not resolve",
                    file.display()
                );
            }
        }
        assert!(
            seen >= 4,
            "the fixture names paths of the donor's tree: {seen}"
        );
        assert!(b.join("deps/libserde_core-2222222222222222.rlib").is_file());
    }

    #[test_id(tcr032r)]
    #[test]
    fn only_units_whose_compile_read_the_donors_path_are_purged() {
        let t = testkit::TempDir::new("gate-warm-purge");
        let d = t.path().join("debug");
        for (unit, env) in [
            ("bound-aaaa", "CARGO_MANIFEST_DIR=/w/.gate.h.a/bound"),
            ("plain-bbbb", "CARGO_PKG_NAME=plain"),
            ("out-cccc", "OUT_DIR=/root/.gate.h.a/debug/build/out"),
        ] {
            fs::create_dir_all(d.join(".fingerprint").join(unit)).unwrap();
            fs::create_dir_all(d.join("deps")).unwrap();
            let h = unit.rsplit('-').next().unwrap();
            fs::write(
                d.join(format!("deps/{}.d", unit)),
                format!("deps/x: src/lib.rs\n\n# env-dep:{env}\n"),
            )
            .unwrap();
            fs::write(
                d.join(format!(
                    "deps/lib{}-{h}.rlib",
                    unit.split('-').next().unwrap()
                )),
                "x",
            )
            .unwrap();
        }
        assert_eq!(purge_path_bound_units(&d, Path::new("w/.gate.h.a")), 2);
        assert!(
            !d.join(".fingerprint/bound-aaaa").exists()
                && !d.join("deps/libbound-aaaa.rlib").exists()
        );
        assert!(
            d.join(".fingerprint/plain-bbbb").is_dir()
                && d.join("deps/libplain-bbbb.rlib").is_file()
        );
    }

    #[test_id(tnl5w9p)]
    #[test]
    fn a_new_layout_directory_is_pooled_linked_purged_and_rehomed_unit_by_unit() {
        use std::os::unix::fs::MetadataExt;
        let t = testkit::TempDir::new("gate-warm-split");
        let (tree, _) = donor(t.path(), "seed", false);
        let root = t.path().join("pool");
        let folder = t.path().join("folder");
        let debug = folder.join("debug");
        let put = |rel: &str, text: &str| {
            let at = debug.join(rel);
            fs::create_dir_all(at.parent().unwrap()).unwrap();
            fs::write(at, text).unwrap();
        };
        let (lib, run, reg) = (
            "build/bound/1111111111111111",
            "build/bound/2222222222222222",
            "build/reg/3333333333333333",
        );
        put(&format!("{lib}/fingerprint/dep-lib-bound"), "");
        put(&format!("{lib}/out/libbound.rlib"), "x");
        put(
            &format!("{lib}/out/bound.d"),
            "x: src/lib.rs\n# env-dep:D=w/.gate.h.a/bound\n",
        );
        put(&format!("{run}/fingerprint/run-build-script-x"), "");
        put(&format!("{run}/out/generated.rlib"), "x");
        put(&format!("{reg}/fingerprint/dep-lib-reg"), "");
        put(
            &format!("{reg}/out/reg.d"),
            "x: c/registry/src/i/reg-1.0.0/src/lib.rs\n",
        );
        put(&format!("{reg}/run/stdout"), "p=w/.gate.h.a/target/debug\n");

        donate_as_run(&root, "r", &folder, &tree, 1 << 20)
            .expect("a split layout is worth pooling");
        let pooled = entries(&root, "r").pop().unwrap().join("debug");
        let shared = |rel: String| {
            let ino = |p: &Path| fs::metadata(p.join(&rel)).unwrap().ino();
            ino(&debug) == ino(&pooled)
        };
        for rel in [
            format!("{lib}/out/libbound.rlib"),
            format!("{lib}/out/bound.d"),
            format!("{run}/out/generated.rlib"),
        ] {
            assert!(
                !shared(rel.clone()),
                "{rel}: the builder can write into a link"
            );
        }

        let (from, to) = (Path::new("w/.gate.h.a"), Path::new("w/.gate.h.b"));
        assert_eq!(rehome_downloaded_units(&pooled, from, to), Ok(1));
        assert_eq!(
            fs::read_to_string(pooled.join(format!("{reg}/run/stdout"))).unwrap(),
            "p=w/.gate.h.b/target/debug\n"
        );
        assert_eq!(purge_path_bound_units(&pooled, from), 1);
        assert!(!pooled.join(lib).exists() && pooled.join(reg).exists());
    }

    #[test_id(t6rm0qf)]
    #[test]
    fn a_directory_adopted_at_another_path_ages_unchanged_sources_and_drops_only_units_bound_to_the_donors_path(
    ) {
        // Real git, though a unit test: warm_start itself diffs the tree through it.
        let t = testkit::TempDir::new("gate-warm-adopted-elsewhere");
        let root = t.path().join("root");
        let tree = t.path().join("tree");
        fs::create_dir_all(&tree).unwrap();
        git(&tree, &["init", "-q"]);
        fs::write(tree.join("changed.rs"), "1").unwrap();
        fs::write(tree.join("unchanged.rs"), "1").unwrap();
        git(&tree, &["add", "."]);
        git(&tree, &["commit", "-qm", "base"]);
        let base = git(&tree, &["rev-parse", "HEAD"]);
        fs::write(tree.join("changed.rs"), "2").unwrap();
        git(&tree, &["commit", "-qam", "change"]);
        let donor_built_by = |slot: &str, at: &Path| {
            let d = root.join(slot).join("debug");
            for (unit, env) in [
                (
                    "bound-aaaa",
                    format!("CARGO_MANIFEST_DIR={}/pin", at.display()),
                ),
                ("plain-bbbb", "CARGO_PKG_NAME=plain".into()),
            ] {
                let (name, hash) = unit.split_once('-').unwrap();
                fs::create_dir_all(d.join(".fingerprint").join(unit)).unwrap();
                fs::create_dir_all(d.join("deps")).unwrap();
                fs::write(
                    d.join(format!("deps/{unit}.d")),
                    format!("deps/x: src/lib.rs\n\n# env-dep:{env}\n"),
                )
                .unwrap();
                fs::write(d.join(format!("deps/lib{name}-{hash}.rlib")), "x").unwrap();
            }
            assert!(donate(&root, "r", &d, &base, at));
        };
        let adopted_into = |slot: &str| {
            let d = root.join(slot).join("debug");
            fs::create_dir_all(&d).unwrap();
            let (adopted, line) = warm_start(&root, "r", &d, &tree, &|_| Ok(())).unwrap();
            assert_eq!(adopted, Adopted::From(base.clone()), "{line}");
            assert!(line.starts_with(WARM_FROM), "{line}");
            (d, line)
        };
        let holds = |d: &Path, unit: &str, lib: &str| {
            (
                d.join(".fingerprint").join(unit).exists(),
                d.join("deps").join(lib).exists(),
            )
        };

        donor_built_by("tree-a", &t.path().join("donor-tree"));
        let (b, line) = adopted_into("tree-b");
        assert!(
            line.contains("1 unchanged files aged, 1 units rebuilt"),
            "{line}"
        );
        assert_eq!(
            holds(&b, "bound-aaaa", "libbound-aaaa.rlib"),
            (false, false),
            "{line}"
        );
        assert_eq!(
            holds(&b, "plain-bbbb", "libplain-bbbb.rlib"),
            (true, true),
            "{line}"
        );
        assert!(
            mtime(&tree.join("unchanged.rs")) == UNIX_EPOCH + AGED,
            "an unchanged source must be aged"
        );
        assert!(
            mtime(&tree.join("changed.rs")) != UNIX_EPOCH + AGED,
            "a changed source must stay new"
        );

        donor_built_by("tree-c", &tree);
        let (d, line) = adopted_into("tree-d");
        assert!(line.contains("0 units rebuilt"), "{line}");
        assert_eq!(
            holds(&d, "bound-aaaa", "libbound-aaaa.rlib"),
            (true, true),
            "{line}"
        );
    }

    fn fill(dir: &Path, mib: usize) {
        fs::create_dir_all(dir.join("deps")).unwrap();
        fs::write(dir.join("deps/libbig.rlib"), vec![7u8; mib << 20]).unwrap();
    }

    #[test_id(tf06slv)]
    #[test]
    fn a_pool_over_the_cap_loses_its_older_entries_first_and_is_emptied_when_the_newest_alone_is_over(
    ) {
        let t = testkit::TempDir::new("gate-warm-bound");
        let root = t.path();
        for i in 0..2 {
            let d = root.join(format!("t{i}/debug"));
            fill(&d, 2);
            assert!(donate(root, "r", &d, &format!("c{i}"), Path::new("t")));
            let e = entries(root, "r").pop().unwrap();
            fs::File::open(&e)
                .unwrap()
                .set_modified(UNIX_EPOCH + Duration::from_secs(1000 + i as u64))
                .unwrap();
        }
        let newest = entries(root, "r").pop().unwrap();
        let line = bound(root, "r", 3 << 20);
        assert_eq!(entries(root, "r"), vec![newest], "{line}");
        assert!(size(root) <= 3 << 20 && size(root) > 0, "{line}");
        assert!(
            line.contains(&format!(", {} MiB after", size(root) >> 20)),
            "the size the line reports is the one on disk: {line}"
        );
        let line = bound(root, "r", 1 << 20);
        assert_eq!(size(root), 0, "{line}");
        assert!(line.contains("emptied"), "{line}");
    }

    /// A tree of one commit, a donor slot at `root/<slot>` holding both builds, and a record.
    fn donor(t: &Path, slot: &str, record: bool) -> (PathBuf, String) {
        let tree = t.join("tree");
        if !tree.exists() {
            fs::create_dir_all(&tree).unwrap();
            git(&tree, &["init", "-q"]);
            fs::write(tree.join("f"), "1").unwrap();
            git(&tree, &["add", "."]);
            git(&tree, &["commit", "-qm", "base"]);
        }
        let beside = t.join("root").join(slot);
        built(&beside.join("debug"));
        built(&beside.join(NESTED).join("debug"));
        if record {
            fs::write(beside.join(RECORD[0]), "").unwrap();
        }
        (tree.clone(), git(&tree, &["rev-parse", "HEAD"]))
    }

    fn empty_dest(root: &Path) -> PathBuf {
        let dest = root.join("dest/debug");
        fs::create_dir_all(&dest).unwrap();
        fs::create_dir_all(dest.parent().unwrap().join(NESTED)).unwrap();
        dest
    }

    #[test_id(tbg4v6v)]
    #[test]
    fn a_builders_nested_build_joins_the_pool_and_is_adopted_from_it() {
        let t = testkit::TempDir::new("gate-warm-nested-shared");
        let root = t.path().join("root");
        let (tree, _) = donor(t.path(), "builder", true);
        let mark = spira_config::build_dir::BUILT_RELEASED;
        let released = SystemTime::now() - Duration::from_secs(3600);
        fs::File::create(root.join("builder").join(mark))
            .unwrap()
            .set_modified(released)
            .unwrap();
        let said = donate_as_run(&root, "r", &root.join("builder"), &tree, 1 << 20);
        assert!(said.is_some());
        let dest = empty_dest(&root);
        warm_start(&root, "r", &dest, &tree, &|_| Ok(())).unwrap();
        let adopted = fs::metadata(root.join("dest").join(mark)).unwrap();
        assert_eq!(adopted.modified().unwrap(), released);
        let nested = root.join("dest").join(NESTED);
        assert!(nested.join("debug/deps/libx.rlib").is_file());
    }

    #[test_id(tjd4vc9)]
    #[test]
    fn adopting_an_entry_with_no_nested_build_leaves_the_trees_own_directory() {
        let t = testkit::TempDir::new("gate-warm-nested-absent");
        let root = t.path().join("root");
        let (tree, commit) = donor(t.path(), "a", true);
        fs::remove_dir_all(root.join("a").join(NESTED)).unwrap();
        assert!(donate(&root, "r", &root.join("a/debug"), &commit, &tree));
        let dest = empty_dest(&root);
        warm_start(&root, "r", &dest, &tree, &|_| Ok(())).unwrap();
        assert!(dest.join("deps/libx.rlib").is_file());
        assert!(root.join("dest").join(NESTED).is_dir());
    }

    #[test_id(tia0ovg)]
    #[test]
    fn a_nested_build_with_no_record_to_judge_it_is_not_adopted() {
        let t = testkit::TempDir::new("gate-warm-nested-norecord");
        let root = t.path().join("root");
        let (tree, commit) = donor(t.path(), "a", false);
        assert!(donate(&root, "r", &root.join("a/debug"), &commit, &tree));
        let dest = empty_dest(&root);
        warm_start(&root, "r", &dest, &tree, &|_| Ok(())).unwrap();
        assert!(dest.join("deps/libx.rlib").is_file());
        let nested = root.join("dest").join(NESTED);
        assert!(!nested.join("debug").exists());
    }

    #[test_id(tpqj7sk)]
    #[test]
    fn a_nested_unit_bound_to_the_donors_path_is_purged_and_a_discard_empties_the_nested_build() {
        let t = testkit::TempDir::new("gate-warm-nested-purge");
        let root = t.path().join("root");
        let elsewhere = t.path().join("w/.gate.h.a");
        for (slot, cleans) in [("a", true), ("b", false)] {
            let (tree, commit) = donor(t.path(), slot, true);
            let deps = root.join(slot).join(NESTED).join("debug/deps");
            fs::write(
                deps.join("bound-aaaa.d"),
                format!(
                    "x: l.rs\n\n# env-dep:CLIPPY_CONF_DIR={}/c\n",
                    elsewhere.display()
                ),
            )
            .unwrap();
            fs::write(deps.join("libbound-aaaa.rmeta"), "x").unwrap();
            assert!(donate(
                &root,
                "r",
                &root.join(slot).join("debug"),
                &commit,
                &elsewhere
            ));
            let dest = empty_dest(&root);
            let clean = |_: &Path| match cleans {
                true => Ok(()),
                false => Err("no".to_string()),
            };
            warm_start(&root, "r", &dest, &tree, &clean).unwrap();
            let nested = root.join("dest").join(NESTED);
            assert!(!nested.join("debug/deps/libbound-aaaa.rmeta").exists());
            assert_eq!(nested.join("debug/deps/libx.rlib").is_file(), cleans);
            assert!(nested.is_dir(), "the tree's link still resolves");
            fs::remove_dir_all(root.join("dest")).unwrap();
        }
    }

    #[test_id(ta9iujs)]
    #[test]
    fn a_nested_downloaded_unit_is_rehomed_and_a_sibling_trees_path_is_left_alone() {
        let t = testkit::TempDir::new("gate-warm-nested-rehome");
        let root = t.path().join("root");
        let elsewhere = t.path().join("w/.gate.h.a");
        let sibling = t.path().join("w/.gate.h.a2");
        let (tree, commit) = donor(t.path(), "a", true);
        let deps = root.join("a").join(NESTED).join("debug/deps");
        let (own, other) = (elsewhere.join("out"), sibling.join("out"));
        fs::write(
            deps.join("reg-aaaa.d"),
            format!(
                "x: c/registry/src/i/reg/src/lib.rs {}\n\n# env-dep:OUT_DIR={}\n",
                own.display(),
                other.display()
            ),
        )
        .unwrap();
        assert!(donate(
            &root,
            "r",
            &root.join("a/debug"),
            &commit,
            &elsewhere
        ));
        let dest = empty_dest(&root);
        warm_start(&root, "r", &dest, &tree, &|_| Ok(())).unwrap();
        let text = fs::read_to_string(root.join("dest").join(NESTED).join("debug/deps/reg-aaaa.d"))
            .unwrap();
        assert!(
            text.contains(&format!("{}\n", tree.join("out").display())),
            "{text}"
        );
        assert!(
            text.contains(&format!("OUT_DIR={}\n", other.display())),
            "{text}"
        );
    }

    #[test_id(tkx7p2m)]
    #[test]
    fn a_hyphenated_downloaded_packages_records_name_no_tree_but_the_adopting_one() {
        hyphenated_records_adopted(false);
    }

    #[test_id(tkx7p3n)]
    #[test]
    fn a_directory_adopted_again_by_its_recorded_builder_loses_the_prebuild_paths_it_still_names() {
        hyphenated_records_adopted(true);
    }

    fn hyphenated_records_adopted(builder_adopts: bool) {
        let t = testkit::TempDir::new("gate-warm-hyphen");
        let root = t.path().join("root");
        let donor_tree = t.path().join(if builder_adopts {
            ".gate.h.stale"
        } else {
            "w/.gate.h.a"
        });
        let outside = t.path().join("w/.gate.h.keep/target/debug/build/x/out");
        let prebuild = t.path().join(".gate.h.prebuild");
        let (tree, commit) = donor(t.path(), "a", true);
        let source = t
            .path()
            .join("cargo/registry/src/index-0f/foo-2d-bar-1.0.0/src/lib.rs");
        let source = source.to_str().unwrap();
        let (bh, fh) = ("aaaaaaaaaaaaaaaa", "bbbbbbbbbbbbbbbb");
        let record = |tree: &Path| {
            tree.join(format!("target/debug/build/foo-2d-bar-{bh}/out"))
                .display()
                .to_string()
        };
        for sub in ["debug", "nested/debug"] {
            let sub = sub.replace("nested", NESTED);
            let d = root.join("a").join(sub);
            let unit = d.join(format!("build/foo-2d-bar-{bh}"));
            let fp = d.join(format!(".fingerprint/foo-2d-bar-{fh}"));
            fs::create_dir_all(unit.join("out")).unwrap();
            fs::write(unit.join("out/gen.rs"), "x").unwrap();
            fs::create_dir_all(&fp).unwrap();
            fs::write(
                d.join(format!("deps/fb-{fh}.d")),
                format!(
                    "deps/x: {source} {0}/gen.rs\n\n# env-dep:OUT_DIR={0}\n",
                    record(&donor_tree)
                ),
            )
            .unwrap();
            let mut info = vec![1u8];
            for path in [source.to_string(), format!("{}/gen.rs", record(&prebuild))] {
                info.extend((path.len() as u32).to_le_bytes());
                info.extend(path.as_bytes());
                info.push(0);
            }
            fs::write(fp.join("dep-lib-fb"), &info).unwrap();
            fs::write(
                fp.join("run-build-script-build-script-build.json"),
                format!("{{\"paths\":[\"{}/gen.rs\"]}}", record(&donor_tree)),
            )
            .unwrap();
            fs::write(
                unit.join("output"),
                format!("cargo:rustc-link-search=native={}\n", record(&donor_tree)),
            )
            .unwrap();
            fs::write(unit.join("root-output"), record(&prebuild)).unwrap();
            let mut kept = fs::read_to_string(unit.join("output")).unwrap();
            kept.push_str(&format!("cargo:rerun-if-changed={}\n", outside.display()));
            fs::write(unit.join("output"), kept).unwrap();
        }
        assert!(donate(
            &root,
            "r",
            &root.join("a/debug"),
            &commit,
            if builder_adopts { &tree } else { &donor_tree }
        ));
        let dest = empty_dest(&root);
        fs::create_dir_all(tree.join("target")).unwrap();
        std::os::unix::fs::symlink(&dest, tree.join("target/debug")).unwrap();
        let (adopted, line) = warm_start(&root, "r", &dest, &tree, &|_| Ok(())).unwrap();
        assert_eq!(adopted, Adopted::From(commit), "{line}");

        let mine = record(&tree);
        for d in [dest.clone(), root.join("dest").join(NESTED).join("debug")] {
            for f in [
                format!("deps/fb-{fh}.d"),
                format!(".fingerprint/foo-2d-bar-{fh}/dep-lib-fb"),
                format!(".fingerprint/foo-2d-bar-{fh}/run-build-script-build-script-build.json"),
                format!("build/foo-2d-bar-{bh}/output"),
                format!("build/foo-2d-bar-{bh}/root-output"),
            ] {
                let text = String::from_utf8_lossy(&fs::read(d.join(&f)).unwrap()).into_owned();
                assert!(!text.contains(donor_tree.to_str().unwrap()), "{f}: {text}");
                assert!(!text.contains(prebuild.to_str().unwrap()), "{f}: {text}");
                assert!(text.contains(&mine), "{f}: {text}");
            }
            assert!(Path::new(&mine).join("gen.rs").is_file());
            let output =
                fs::read_to_string(d.join(format!("build/foo-2d-bar-{bh}/output"))).unwrap();
            assert!(output.contains(outside.to_str().unwrap()), "{output}");
        }
    }

    #[test_id(tkx7p4o)]
    #[test]
    fn rehoming_a_record_keeps_its_modification_time() {
        let t = testkit::TempDir::new("gate-warm-rehome-mtime");
        let (from, to) = (t.path().join("w/.gate.h.a"), t.path().join("w/.gate.h.b"));
        let d = t.path().join("debug");
        fs::create_dir_all(d.join("deps")).unwrap();
        let file = d.join("deps/reg-aaaa.d");
        fs::write(
            &file,
            format!(
                "x: c/registry/src/i/reg-1.0.0/src/lib.rs {}/out\n",
                from.display()
            ),
        )
        .unwrap();
        let old = SystemTime::now() - Duration::from_secs(86_400 * 3);
        fs::File::options()
            .write(true)
            .open(&file)
            .unwrap()
            .set_modified(old)
            .unwrap();
        assert_eq!(rehome_downloaded_units(&d, &from, &to), Ok(1));
        assert_eq!(fs::metadata(&file).unwrap().modified().unwrap(), old);
        assert!(fs::read_to_string(&file)
            .unwrap()
            .contains(to.to_str().unwrap()));
    }

    #[test_id(tiffd0i)]
    #[test]
    fn a_finished_tree_donates_the_directory_its_link_points_at() {
        let t = testkit::TempDir::new("gate-warm-tree");
        let root = t.path().join("root");
        let tree = t.path().join("tree");
        fs::create_dir_all(tree.join("target")).unwrap();
        git(&tree, &["init", "-q"]);
        fs::write(tree.join("f"), "1").unwrap();
        git(&tree, &["add", "."]);
        git(&tree, &["commit", "-qm", "base"]);
        let dest = root.join("name/debug");
        built(&dest);
        std::os::unix::fs::symlink(&dest, tree.join("target/debug")).unwrap();
        assert!(donate_tree(&tree, "r", 1 << 20).is_some());
        assert_eq!(entries(&root, "r").len(), 1);
        assert!(!dest.exists());
    }

    /// A workspace crate built with different features is a different unit, so a donor built from
    /// a different `-p` selection leaves it, and everything above it, to rebuild. A dependent that
    /// asks a workspace crate for features makes the crate's own feature set depend on which
    /// dependents a gate selected.
    #[test_id(t52wqvc)]
    #[test]
    fn a_workspace_crates_features_do_not_depend_on_which_dependents_a_gate_selects() {
        let manifest = spira_config::resolve::checkout_root_for_process()
            .unwrap()
            .join("Cargo.toml");
        let o = Command::new("cargo") // batch-job: reads the workspace manifest, no build
            .args([
                "metadata",
                "--format-version",
                "1",
                "--no-deps",
                "--offline",
                "--manifest-path",
            ])
            .arg(&manifest)
            .output()
            .unwrap();
        assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
        let meta: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
        let pkgs = meta["packages"].as_array().unwrap();
        let names: Vec<&str> = pkgs.iter().map(|p| p["name"].as_str().unwrap()).collect();
        let mut asked: Vec<String> = pkgs
            .iter()
            .flat_map(|p| {
                p["dependencies"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(move |d| (p["name"].as_str().unwrap(), d))
            })
            .filter(|(_, d)| {
                names.contains(&d["name"].as_str().unwrap())
                    && !d["features"].as_array().unwrap().is_empty()
            })
            .map(|(from, d)| format!("{from} -> {}", d["name"].as_str().unwrap()))
            .collect();
        asked.sort();
        assert!(asked.is_empty(), "{asked:?}");
    }
}
