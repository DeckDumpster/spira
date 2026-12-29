//! A restore: the snapshot, then every run after it replayed through the backend, each txn at
//! its own revision. It reads local files only; fetching them from the bucket is the
//! operator's, under their own identity. [`restore_from`] reads a directory holding
//! `snapshot/`, `sum/` and `revlog/`; [`restore_latest`] reads the latest snapshot's one object.

use std::fs;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};

use state_store::{Backend, Write};

use super::drill;
use super::revlog::{self, Run, LATEST_MAGIC, REVLOG, SUM};
use super::ship::{names, sha256_file};
use crate::{Options, SqliteBackend};
use runtime::ports::RealFs;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Restored {
    /// The snapshot file the restore started from.
    pub snapshot: PathBuf,
    pub snapshot_rev: u64,
    /// The head of the restored store: the last revision replayed, or the snapshot's own.
    pub through: u64,
    /// The runs replayed, oldest first, each with at least one revision after the snapshot.
    pub runs: Vec<Run>,
}

/// The runs in `dir` that a restore from revision `after` needs, in order; refused, naming the
/// revisions missing, when they leave a break.
pub fn plan(dir: &Path, after: u64) -> Result<Vec<PathBuf>, String> {
    let mut runs = Vec::new();
    for n in names(&RealFs, dir)? {
        let (from, to) = revlog::parse_run_name(&n)
            .ok_or_else(|| format!("{}: not a revision run", dir.join(&n).display()))?;
        runs.push((from, to, dir.join(n)));
    }
    let mut through = after;
    let mut out = Vec::new();
    for (from, to, path) in runs {
        if to <= through {
            continue;
        }
        if from > through + 1 {
            return Err(format!(
                "gap: revisions {}..={} are in no run (the next run is {})",
                through + 1,
                from - 1,
                revlog::run_name(from, to)
            ));
        }
        through = to;
        out.push(path);
    }
    Ok(out)
}

/// Each txn of `run` after the store's head, as the backend's commit of that revision.
pub fn replay(b: &SqliteBackend, run: &Run) -> Result<(), String> {
    let mut jumps = run.jumps.iter().peekable();
    for (main, entries) in revlog::mains(run) {
        while let Some(&&(a, z)) = jumps.peek().filter(|j| j.0 < main) {
            jump(b, a, z)?;
            jumps.next();
        }
        let head = b.head().map_err(|e| e.to_string())?;
        if main <= head {
            continue;
        }
        let batch: Vec<Write> = entries
            .iter()
            .map(|e| match &e.value {
                Some(v) => Ok(Write::Put {
                    key: e.key.clone(),
                    value: v.clone(),
                    create_rev: e.create_rev.ok_or_else(|| {
                        format!("{} at {main} is a put with no create revision", e.key)
                    })?,
                    prev: e.prev,
                }),
                None => Ok(Write::Delete {
                    key: e.key.clone(),
                    prev: e.prev.unwrap_or_default(),
                }),
            })
            .collect::<Result<_, String>>()?;
        let got = b.commit(main - 1, &batch).map_err(|e| {
            format!("revision {main} does not follow the restored head {head}: {e}")
        })?;
        if got != main {
            return Err(format!("revision {main} committed as {got}"));
        }
    }
    for &(a, z) in jumps {
        jump(b, a, z)?;
    }
    Ok(())
}

/// Re-records the original store's jump `a..=z`, unless the restored head is already past it.
fn jump(b: &SqliteBackend, a: u64, z: u64) -> Result<(), String> {
    let head = b.head().map_err(|e| e.to_string())?;
    if z <= head {
        return Ok(());
    }
    b.jump(a, z)
        .map_err(|e| format!("the jump {a}..={z} does not follow the restored head {head}: {e}"))
}

/// `spira-lc admin-restore --snapshot <file> --revlog <dir> --out <path>`. Every run is read and
/// checked before anything is written; `out` must not exist, and is left whole or absent.
pub fn restore(snapshot: &Path, revlog_dir: &Path, out: &Path) -> Result<Restored, String> {
    restore_with(snapshot, revlog_dir, out, &Options::offline)
}

/// The newest snapshot in `dir/snapshot/`, checked against its sum in `dir/sum/`, then every run
/// in `dir/revlog/` after it. An older snapshot is never taken in its place.
pub fn restore_from(
    dir: &Path,
    out: &Path,
    options: &dyn Fn() -> Options,
) -> Result<Restored, String> {
    restore_from_steps(dir, out, options, &mut |_| {})
}

/// [`restore_from`], naming each step to `enter` as it begins.
pub(crate) fn restore_from_steps(
    dir: &Path,
    out: &Path,
    options: &dyn Fn() -> Options,
    enter: &mut dyn FnMut(&'static str),
) -> Result<Restored, String> {
    let (_, snapshot) = drill::newest_snapshot(dir)?;
    enter("checksum");
    check_sum(dir, &snapshot)?;
    enter("restore");
    restore_with(&snapshot, &dir.join(REVLOG), out, options)
}

fn check_sum(dir: &Path, snapshot: &Path) -> Result<(), String> {
    let name = snapshot.file_name().unwrap_or_default().to_string_lossy();
    let sum = dir.join(SUM).join(name.as_ref());
    let staged = fs::read_to_string(&sum)
        .map_err(|e| format!("snapshot {name} has no sha256 at {}: {e}", sum.display()))?;
    let now = sha256_file(&RealFs, snapshot)?;
    if staged.trim() != now {
        return Err(format!(
            "snapshot {name} changed since it was staged: sha256 {now}, staged {}",
            staged.trim()
        ));
    }
    Ok(())
}

/// Restores the latest snapshot's object, refused when its bytes are not the ones its first line
/// sums. No run is replayed.
pub fn restore_latest(
    latest: &Path,
    out: &Path,
    options: &dyn Fn() -> Options,
) -> Result<Restored, String> {
    let at = |p: &Path| {
        let p = p.display().to_string();
        move |e: std::io::Error| format!("{p}: {e}")
    };
    let body = PathBuf::from(format!("{}.unframed", out.display()));
    let unframe = || -> Result<(), String> {
        let mut from = BufReader::new(fs::File::open(latest).map_err(at(latest))?);
        let mut header = Vec::new();
        from.read_until(b'\n', &mut header).map_err(at(latest))?;
        let header = String::from_utf8_lossy(&header);
        let staged = header
            .trim_end()
            .strip_prefix(LATEST_MAGIC)
            .ok_or_else(|| format!("{}: not a latest snapshot", latest.display()))?;
        let mut to = fs::File::create(&body).map_err(at(&body))?;
        std::io::copy(&mut from, &mut to).map_err(at(&body))?;
        let now = sha256_file(&RealFs, &body)?;
        if now != staged {
            return Err(format!(
                "the latest snapshot changed since it was staged: sha256 {now}, staged {staged}"
            ));
        }
        Ok(())
    };
    let res = unframe().and_then(|()| build(&body, None, out, options));
    let _ = fs::remove_file(&body);
    res.map(|r| Restored {
        snapshot: latest.to_path_buf(),
        ..r
    })
}

/// [`restore`] with the options the copy is opened under.
pub fn restore_with(
    snapshot: &Path,
    revlog_dir: &Path,
    out: &Path,
    options: &dyn Fn() -> Options,
) -> Result<Restored, String> {
    build(snapshot, Some(revlog_dir), out, options)
}

fn build(
    snapshot: &Path,
    revlog_dir: Option<&Path>,
    out: &Path,
    options: &dyn Fn() -> Options,
) -> Result<Restored, String> {
    if out.exists() {
        return Err(format!(
            "{} exists; a restore never overwrites",
            out.display()
        ));
    }
    fs::copy(snapshot, out).map_err(|e| format!("{}: {e}", snapshot.display()))?;
    let res = (|| {
        let b = SqliteBackend::open(out, options()).map_err(|e| e.to_string())?;
        let snapshot_rev = b.head().map_err(|e| e.to_string())?;
        let mut runs = Vec::new();
        let planned = revlog_dir.map(|d| plan(d, snapshot_rev)).transpose()?;
        for p in planned.unwrap_or_default() {
            let bytes = fs::read(&p).map_err(|e| format!("{}: {e}", p.display()))?;
            runs.push(revlog::decode(&bytes).map_err(|e| format!("{}: {e}", p.display()))?);
        }
        for r in &runs {
            replay(&b, r)?;
        }
        let through = b.head().map_err(|e| e.to_string())?;
        Ok(Restored {
            snapshot: snapshot.to_path_buf(),
            snapshot_rev,
            through,
            runs,
        })
    })();
    let _ = fs::remove_file(format!("{}.lock", out.display()));
    if res.is_err() {
        let _ = fs::remove_file(out);
        for side in ["-wal", "-shm"] {
            let _ = fs::remove_file(format!("{}{side}", out.display()));
        }
    }
    res
}
