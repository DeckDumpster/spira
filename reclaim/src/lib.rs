//! Lossless reclamation of idle tmp directories and the shared compilation cache, the read of what git
//! maintenance would find to do, and the size cap on appended logs. Only the log cap loses anything: lines
//! older than the copies it keeps.

#[cfg(test)]
#[macro_use]
extern crate spira_test_id;
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

const TMP_GRACE_SECS: u64 = 3600;

pub struct Usage {
    pub bytes: u64,
    pub newest: u64,
}

pub fn usage(p: &Path) -> Usage {
    let mut u = Usage { bytes: 0, newest: 0 };
    let mut stack = vec![p.to_path_buf()];
    while let Some(d) = stack.pop() {
        let Ok(md) = fs::symlink_metadata(&d) else { continue };
        u.bytes += md.blocks() * 512;
        u.newest = u.newest.max(md.mtime().max(0) as u64);
        if md.is_dir() {
            if let Ok(rd) = fs::read_dir(&d) {
                stack.extend(rd.flatten().map(|e| e.path()));
            }
        }
    }
    u
}

/// Paths a live process stands in: cwd, open files, and the CARGO_TARGET_DIR it was handed.
pub fn held_paths(proc_root: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let Ok(rd) = fs::read_dir(proc_root) else { return out };
    for e in rd.flatten() {
        if !e.file_name().to_string_lossy().bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        let d = e.path();
        out.extend(fs::read_link(d.join("cwd")));
        if let Ok(fds) = fs::read_dir(d.join("fd")) {
            out.extend(fds.flatten().filter_map(|f| fs::read_link(f.path()).ok()));
        }
        if let Ok(env) = fs::read(d.join("environ")) {
            for kv in env.split(|b| *b == 0) {
                if let Some(v) = kv.strip_prefix(b"CARGO_TARGET_DIR=") {
                    out.push(PathBuf::from(String::from_utf8_lossy(v).into_owned()));
                }
            }
        }
    }
    out
}

#[derive(Debug, PartialEq)]
pub enum Verdict {
    Reclaim,
    Skip(String),
}

pub struct Candidate {
    pub path: PathBuf,
    pub bytes: u64,
    pub age: u64,
    pub verdict: Verdict,
}

pub fn judge(c: &Path, now: u64, idle_secs: u64, held: &[PathBuf]) -> Candidate {
    let u = usage(c);
    let age = now.saturating_sub(u.newest);
    let verdict = if fs::symlink_metadata(c).map(|m| m.file_type().is_symlink()).unwrap_or(true) {
        Verdict::Skip("symlink".into())
    } else if held.iter().any(|h| h.starts_with(c)) {
        Verdict::Skip("held by a live process".into())
    } else if age < idle_secs {
        Verdict::Skip(format!("touched {age}s ago"))
    } else {
        Verdict::Reclaim
    };
    Candidate { path: c.to_path_buf(), bytes: u.bytes, age, verdict }
}

/// The uid this process runs as: the owner of its own `/proc` entry.
pub fn own_uid() -> u32 {
    fs::metadata(Path::new(system_paths::PROC).join("self")).map_or(u32::MAX, |m| m.uid())
}

fn holds_socket_or_fifo(p: &Path) -> bool {
    use std::os::unix::fs::FileTypeExt;
    let mut stack = vec![p.to_path_buf()];
    while let Some(d) = stack.pop() {
        let Ok(md) = fs::symlink_metadata(&d) else { continue };
        let ft = md.file_type();
        if ft.is_socket() || ft.is_fifo() {
            return true;
        }
        if ft.is_dir() {
            match fs::read_dir(&d) {
                Ok(rd) => stack.extend(rd.flatten().map(|e| e.path())),
                Err(_) => return true,
            }
        }
    }
    false
}

/// The top-level directories of `root` owned by `uid`, oldest first. A socket or fifo inside keeps
/// a directory: `/proc/<pid>/fd` names a unix socket by inode, so its holder cannot be seen.
pub fn tmp_plan(root: &Path, uid: u32, now: u64, idle_secs: u64, held: &[PathBuf]) -> Vec<Candidate> {
    let Ok(rd) = fs::read_dir(root) else { return vec![] };
    let mut v: Vec<Candidate> = rd
        .flatten()
        .filter_map(|e| {
            let md = fs::symlink_metadata(e.path()).ok()?;
            (md.uid() == uid && (md.is_dir() || md.file_type().is_symlink())).then(|| e.path())
        })
        .map(|p| {
            let mut c = judge(&p, now, idle_secs, held);
            let unjudged_by_age = matches!(&c.verdict, Verdict::Reclaim) || matches!(&c.verdict, Verdict::Skip(w) if w.starts_with("touched"));
            if unjudged_by_age && holds_socket_or_fifo(&p) {
                c.verdict = Verdict::Skip("holds a socket or fifo".into());
            }
            c
        })
        .collect();
    v.sort_by_key(|c| std::cmp::Reverse(c.age));
    v
}

/// Every file under `root` as `(mtime, bytes, path)`, oldest first, leaving out a `.tmp` file
/// younger than an hour (a write still in progress).
pub fn cache_files(root: &Path, now: u64) -> Vec<(u64, u64, PathBuf)> {
    let mut files: Vec<(u64, u64, PathBuf)> = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(d) = stack.pop() {
        let Ok(rd) = fs::read_dir(&d) else { continue };
        for e in rd.flatten() {
            let Ok(md) = e.metadata() else { continue };
            if md.is_dir() {
                stack.push(e.path());
            } else if md.is_file() {
                let m = md.mtime().max(0) as u64;
                let fresh_tmp = e.file_name().to_string_lossy().ends_with(".tmp") && now.saturating_sub(m) < TMP_GRACE_SECS;
                if !fresh_tmp {
                    files.push((m, md.blocks() * 512, e.path()));
                }
            }
        }
    }
    files.sort();
    files
}

/// The files to remove, oldest first, until the total of `files` (oldest first) is at or under
/// `cap_bytes`. Pure.
pub fn trim_selection<P: Clone>(files: &[(u64, u64, P)], cap_bytes: u64) -> Vec<P> {
    let mut total: u64 = files.iter().map(|f| f.1).sum();
    let mut out = vec![];
    for (_, sz, p) in files {
        if total <= cap_bytes {
            break;
        }
        total -= sz;
        out.push(p.clone());
    }
    out
}

/// The files the `*.service` units in `unit_dir` append to that sit directly in `run_dir`.
pub fn unit_log_targets(unit_dir: &Path, run_dir: &Path) -> Vec<PathBuf> {
    let Ok(rd) = fs::read_dir(unit_dir) else { return vec![] };
    let mut out = std::collections::BTreeSet::new();
    for unit in rd.flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x == "service")) {
        let Ok(text) = fs::read_to_string(&unit) else { continue };
        for line in text.lines() {
            let line = line.trim();
            let target = ["StandardOutput=append:", "StandardError=append:"].iter().find_map(|k| line.strip_prefix(k));
            let Some(target) = target.map(Path::new) else { continue };
            if target.parent() == Some(run_dir) && target.file_name().is_some() {
                out.insert(target.to_path_buf());
            }
        }
    }
    out.into_iter().collect()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CapOutcome {
    Within { bytes: u64 },
    /// `kept` bytes are in `<path>.1`; `dropped` left the live file without being copied.
    Capped { kept: u64, dropped: u64 },
}

fn suffixed(path: &Path, suffix: &str) -> PathBuf {
    let mut s = path.as_os_str().to_owned();
    s.push(suffix);
    PathBuf::from(s)
}

/// The whole lines that start after the first newline of the last `cap_bytes` before `len`.
fn newest_lines(path: &Path, len: u64, cap_bytes: u64) -> Result<Vec<u8>, String> {
    use std::io::{Read, Seek, SeekFrom};
    let mut f = at(path, fs::File::open(path))?;
    at(path, f.seek(SeekFrom::Start(len - cap_bytes)))?;
    let mut window = Vec::new();
    at(path, f.take(cap_bytes).read_to_end(&mut window))?;
    let start = window.iter().position(|b| *b == b'\n').map_or(window.len(), |i| i + 1);
    window.drain(..start);
    Ok(window)
}

/// Rotates a log over `cap_bytes` by copy and truncate, keeping `keep` copies. The live path is never
/// renamed or unlinked: its writers hold it open with `O_APPEND`.
pub fn cap_log(path: &Path, cap_bytes: u64, keep: u64) -> Result<CapOutcome, String> {
    let meta = at(path, fs::symlink_metadata(path))?;
    if !meta.is_file() {
        return Err(format!("{}: not a regular file", path.display()));
    }
    let len = meta.len();
    if len <= cap_bytes {
        return Ok(CapOutcome::Within { bytes: len });
    }
    let mut kept = 0;
    if keep > 0 {
        let lines = newest_lines(path, len, cap_bytes)?;
        kept = lines.len() as u64;
        // The new copy is written before any older one moves, so a full disk costs no history.
        let tmp = suffixed(path, ".1.tmp");
        if let Err(e) = fs::write(&tmp, &lines) {
            let _ = fs::remove_file(&tmp);
            return Err(format!("{}: {e}", tmp.display()));
        }
        for n in (1..keep).rev() {
            let from = suffixed(path, &format!(".{n}"));
            if_present(&from, fs::rename(&from, suffixed(path, &format!(".{}", n + 1))))?;
        }
        at(&tmp, fs::rename(&tmp, suffixed(path, ".1")))?;
    }
    let live = at(path, fs::OpenOptions::new().write(true).open(path))?;
    let dropped = at(path, live.metadata())?.len().saturating_sub(kept);
    at(path, live.set_len(0))?;
    Ok(CapOutcome::Capped { kept, dropped })
}

/// What `git maintenance` has to work on in one repo.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Backlog {
    pub loose: u64,
    /// Packs written since the `multi-pack-index`; all of them when there is none.
    pub unindexed_packs: u64,
}

fn at<T>(path: &Path, r: std::io::Result<T>) -> Result<T, String> {
    r.map_err(|e| format!("{}: {e}", path.display()))
}

fn if_present<T>(path: &Path, r: std::io::Result<T>) -> Result<Option<T>, String> {
    match r {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        r => at(path, r).map(Some),
    }
}

fn object_dir(checkout: &Path) -> Result<PathBuf, String> {
    // Also refuses an empty path, which would otherwise join to the working directory's own `.git`.
    at(checkout, fs::metadata(checkout))?;
    let dot_git = checkout.join(".git");
    if if_present(&dot_git, fs::metadata(&dot_git))?.is_none() {
        return Ok(checkout.join("objects"));
    }
    // A pointer `git_dirs` cannot follow lands on a directory with no `objects/pack`, which the caller refuses.
    let (_, common) = spira_config::git_refs::git_dirs(checkout).ok_or_else(|| format!("{}: names no git directory", dot_git.display()))?;
    Ok(common.join("objects"))
}

/// Reads the repo's object directory; starts no program.
pub fn git_backlog(checkout: &Path) -> Result<Backlog, String> {
    let objects = object_dir(checkout)?;
    let pack = objects.join("pack");
    let midx = pack.join("multi-pack-index");
    let entries = at(&pack, fs::read_dir(&pack))?;
    let indexed_at = match if_present(&midx, fs::metadata(&midx))? {
        Some(md) => Some(at(&midx, md.modified())?),
        None => None,
    };
    let mut unindexed_packs = 0;
    for e in entries {
        let path = at(&pack, e)?.path();
        if path.extension().is_some_and(|x| x == "pack") {
            let written = at(&path, fs::metadata(&path).and_then(|m| m.modified()))?;
            unindexed_packs += u64::from(indexed_at.is_none_or(|t| written > t));
        }
    }
    let mut loose = 0;
    for byte in 0..=u8::MAX {
        let dir = objects.join(format!("{byte:02x}"));
        for e in if_present(&dir, fs::read_dir(&dir))?.into_iter().flatten() {
            at(&dir, e)?;
            loose += 1;
        }
    }
    Ok(Backlog { loose, unindexed_packs })
}

#[cfg(test)]
mod tests;
