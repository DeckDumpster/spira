//! Owned build directories (sp-ke0uk8): each dwarf session builds in ONE cargo target it owns
//! for its whole bead, as a single developer would — change, build, change, build.
//!
//! The directories live under the bases on the compile disks (`SPIRA_DWARF_BUILD_BASE`, a
//! whitespace-separated list of directories), as `<base>/<repository>/<n>`: a folder belongs to
//! one repository for its whole life. Beside folder `<n>` sit `<n>.lock` (its lease), `<n>.json`
//! (its [`FolderRecord`]), `<n>.gate` (a gate's reservation) and `<n>.live` or `<n>.idle.<nanos>`
//! (the [`Index`] a lease reads in one listing, so that it opens no folder it does not take). `<n>` counts from 1 per
//! repository and is unique across the bases. A new folder is made on the base holding the fewest;
//! an existing one stays where it is. A lease is a non-blocking exclusive `flock` on the lock
//! file, held by the dwarf process from the session's start to its teardown; the kernel drops it
//! when the holder dies, so a dead holder's directory becomes idle — never deleted — with nothing
//! to reap. Rules:
//!
//! - **Live is untouchable.** Nothing writes to or deletes a directory whose lease is live.
//!   There is no cap on a live directory and no trimming while it builds.
//! - **A lease is its repository's.** [`lease_for`] takes the repository's most recently used
//!   free folder, else makes its next one. It never waits for, takes or wipes another
//!   repository's folder. A repository already holding `ceiling` leased folders is refused (a
//!   reactive persona's dwarf asks with no ceiling). The
//!   scan and the take run under the repository's allocation lock (`<repo>/.alloc.lock`), held
//!   only that long, so the ceiling and the numbering hold under concurrent leases.
//! - **Warm start.** A folder whose record is missing, unreadable, of an unknown version or
//!   another repository's is emptied and leased as new. The shared selective clean
//!   ([`CLEAN_SCRIPT`]) cleans only the workspace crates whose bytes differ from the tree that
//!   directory was last made consistent with. Any clean but a release's also drops each workspace
//!   unit built after that last recorded run (`.unit-tests-built-stamp`): the record cannot name
//!   what such a build was made from. It then re-points each workspace unit left, whose files
//!   all match the record, at the new tree and marks it fresh; any other is removed ([`repoint`]).
//!   A submitted builder's release reserves its folder
//!   (`<n>.gate`, naming the bead) for that bead's gate: for [`RESERVATION_HOLDS`] no
//!   [`lease_for`] takes it and no release cuts or counts it as surplus, after which it is taken only when
//!   no unreserved one is idle; any take or deletion removes the reservation. A release
//!   judges every crate changed since that record by unit: a unit stamped after the
//!   newest mtime and ctime of the crate's changed files is kept, any other is removed, and a crate
//!   left with no kept unit (or with a deleted file) is cleaned, before the new record is written,
//!   so the record never names bytes the artifacts were not built from. First it removes each
//!   unit built since the last release whose outputs name another checkout as its source.
//! - **Flat folders move once.** [`migrate_flat`] moves each idle `dir.<n>` that records its
//!   repository into that repository's directory and deletes the other idle ones.
//! - **A builder never measures.** A lease hands over a folder by the record alone; a release
//!   records it, leaves `<base>/.released/<repo>.<n>` and exits. Trimming, deletion and every
//!   look at the disk are [`pool`]'s, which the host's `sweep.pool` task runs.
//!
//! - **Every lease reports.** Its holder logs and pushes one [`LeaseReport`] when it releases.
//!
//! Dependencies still come from sccache, which is shared, content-addressed and append-only, so
//! no lease can make another session's dependencies cold.

pub mod pool;
mod repoint;

use crate::cargo_layout;
use std::collections::{BTreeMap, BTreeSet};
use std::os::unix::io::AsRawFd;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

/// Registry key: the directories holding the owned build directories, one per compile disk, separated by whitespace.
pub const BASE_ENV: &str = "SPIRA_DWARF_BUILD_BASE";
/// Registry key: GiB the owned build directories may hold together before idle ones are evicted.
pub const BUDGET_ENV: &str = "SPIRA_DWARF_BUILD_BUDGET_GIB";
/// Registry key: how many folders one repository may hold leased at once.
pub const CEILING_ENV: &str = "SPIRA_DWARF_BUILD_FOLDERS_PER_REPO";
/// The shared selective clean (`spira/target-clean.sh`): the one copy of the logic, called by
/// `spira/unit-tests.sh` and by the lease path.
pub const CLEAN_SCRIPT: &str = "target-clean.sh";

const BOXED_SUFFIX: &str = "@box";

/// The pool a box builds in for `repo`. No build on the host leases from it, so nothing compiled
/// in a box reaches one.
pub fn boxed_pool(repo: &str) -> String {
    format!("{repo}{BOXED_SUFFIX}")
}

/// The directory of the `spawn-tally` fence's clippy config copies under cargo's home, one per
/// content: a file there is never rewritten and belongs to no checkout.
pub const KEPT_CLIPPY_CONF: &str = "spira-spawn-tally";

/// In a profile directory: the whole seconds the lease's first build there took.
/// `spira/unit-tests.sh` writes the one in `debug/`.
pub const FIRST_BUILD: &str = ".lease-first-build-secs";
/// The profile directories that may hold a [`FIRST_BUILD`], in the order a report reads them.
const TIMED_PROFILES: [&str; 2] = ["debug", "release"];
/// The selective clean's deadline, in seconds as `timeout` takes them.
pub const CLEAN_DEADLINE_SECS: &str = "900";

/// Record `took` as the first build in `profile_dir`, unless one is already recorded. Best
/// effort: a lost measurement must not fail a build.
pub fn note_first_build(profile_dir: &Path, took: std::time::Duration) {
    let _ = std::fs::create_dir_all(profile_dir);
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(profile_dir.join(FIRST_BUILD))
    {
        let _ = std::io::Write::write_all(&mut f, took.as_secs().to_string().as_bytes());
    }
}

/// A held slot lock: the lock file, released by `LOCK_UN` when dropped.
struct SlotLock(std::fs::File);

impl Drop for SlotLock {
    fn drop(&mut self) {
        // SAFETY: unlocking our own fd; closing alone would leave a forked child holding it.
        unsafe { libc::flock(self.0.as_raw_fd(), libc::LOCK_UN) };
    }
}

/// A live lease on one owned build directory. Dropping it releases the directory without
/// stamping it; [`Lease::release`] is the teardown path. Either way its [`SlotLock`] releases
/// the lock by `LOCK_UN`.
pub struct Lease {
    dir: PathBuf,
    repo: String,
    lock: SlotLock,
    /// True when the directory held a previous session's build (a warm start).
    pub reused: bool,
    /// Why a folder that held a build was emptied instead of reused.
    unreadable: Option<String>,
    /// The tree the folder's trusted record said it last held, as found at the lease.
    last_built: Option<String>,
    tree: Option<String>,
    toolchain: Option<String>,
    holder: HolderRecord,
    started: SystemTime,
    /// What the lease-time clean did; None until the caller says.
    cleaned: Option<LeaseState>,
    /// What went wrong or moved on the way to this lease: for the caller's log.
    pub notes: Vec<String>,
}

impl std::fmt::Debug for Lease {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Lease")
            .field("dir", &self.dir)
            .field("reused", &self.reused)
            .finish()
    }
}

/// A lease that ends any way short of its process dying leaves its folder marked idle, while the
/// lock is still held.
impl Drop for Lease {
    fn drop(&mut self) {
        mark_idle(&self.dir, SystemTime::now());
    }
}

impl Lease {
    pub fn last_built_tree(&self) -> Option<&str> {
        self.last_built.as_deref()
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// What the lease got, for the caller's log line.
    pub fn start(&self) -> String {
        match (self.reused, &self.unreadable) {
            (true, _) => "warm".into(),
            (false, Some(why)) => format!("new (record unreadable: {why})"),
            (false, None) => "new".into(),
        }
    }

    /// When the lease was taken: the cut a trim measures "touched during the lease" against.
    pub fn started(&self) -> SystemTime {
        self.started
    }

    /// Take the lease-time clean's report as what the lease started from.
    pub fn note_clean(&mut self, report: &CleanReport) {
        if let Some(f) = &report.failed {
            self.cleaned = Some(LeaseState::CleanFailed {
                step: f.step.clone(),
                error: f.error.clone(),
            });
            return;
        }
        let wiped = report.acts.iter().find(|a| a.branch == "whole-workspace");
        let crates: std::collections::BTreeSet<&String> =
            report.acts.iter().flat_map(|a| &a.crates).collect();
        self.cleaned = Some(match wiped {
            _ if !self.reused => LeaseState::New,
            Some(act) => LeaseState::Wiped {
                cause: act.cause.clone(),
                inputs: act.inputs.clone(),
            },
            None if crates.is_empty() => LeaseState::Warm,
            None => LeaseState::CleanedCrates {
                crates: crates.len(),
            },
        });
    }

    /// [`Lease::note_clean`] for the lease-time clean of `root`; after one that succeeded, the
    /// folder's record names the tree and toolchain it was cleaned for, so a holder that never
    /// releases still leaves them.
    pub fn note_cleaned(&mut self, root: &Path, report: &CleanReport) {
        self.note_clean(report);
        if report.failed.is_none() {
            self.tree = head_tree(root);
            self.toolchain = toolchain_of(root);
            write_record(
                &self.dir,
                &FolderRecord::new(
                    &self.repo,
                    self.tree.clone(),
                    self.toolchain.clone(),
                    SystemTime::now(),
                ),
            );
        }
    }

    /// The lease-time clean failed with `error`. The workspace crates' units go and the
    /// dependencies stay; the folder is [`empty`] only when those units cannot be removed.
    pub fn after_failed_clean(&mut self, error: &str) {
        let report = clean_report(&self.dir);
        let failed = report.as_ref().and_then(|r| r.failed.as_ref());
        let step = failed.map_or("no-report", |f| f.step.as_str()).to_string();
        let text = failed
            .map(|f| f.error.as_str())
            .filter(|t| !t.is_empty())
            .unwrap_or(error)
            .to_string();
        let units_gone = report
            .as_ref()
            .is_some_and(|r| r.acts.iter().any(|a| a.branch == FAILED_CLEAN_BRANCH));
        if !units_gone && !self.drop_workspace_units(report.as_ref()) {
            empty(&self.dir);
            let _ = std::fs::write(self.dir.join(BUILT_GONE), "clean-failed\n");
            self.cleaned = Some(LeaseState::Wiped {
                cause: "workspace-units-unremovable".into(),
                inputs: Vec::new(),
            });
            return;
        }
        self.cleaned = Some(LeaseState::CleanFailed { step, error: text });
    }

    /// Remove every workspace member's fingerprints and the record of what was built; true when all went.
    fn drop_workspace_units(&self, report: Option<&CleanReport>) -> bool {
        let mut names: std::collections::BTreeSet<String> = report
            .into_iter()
            .flat_map(|r| &r.acts)
            .flat_map(|a| a.crates.iter().cloned())
            .collect();
        names.extend(member_names(Path::new(&self.holder.tree)));
        if names.is_empty() {
            return false;
        }
        let mut all = cargo_layout::folder_units(&self.dir)
            .into_iter()
            .filter(|u| names.contains(&u.package))
            .all(|u| std::fs::remove_dir_all(u.discard_dir()).is_ok());
        for f in [BUILT_RECORD, BUILT_STAMP] {
            all &= std::fs::remove_file(self.dir.join(f)).is_ok() || !self.dir.join(f).exists();
        }
        all && std::fs::write(self.dir.join(BUILT_GONE), "clean-failed\n").is_ok()
    }

    /// What this lease reports for `item`. Read it before releasing: the next lease removes the
    /// first-build record.
    pub fn report(&self, item: &str) -> LeaseReport {
        let unclean = if self.reused {
            LeaseState::Warm
        } else {
            LeaseState::New
        };
        let first_build_secs = TIMED_PROFILES.iter().find_map(|p| {
            std::fs::read_to_string(self.dir.join(p).join(FIRST_BUILD))
                .ok()?
                .trim()
                .parse()
                .ok()
        });
        LeaseReport {
            item: item.to_string(),
            repo: self.repo.clone(),
            folder: self.dir.clone(),
            state: self.cleaned.clone().unwrap_or(unclean),
            first_build_secs,
        }
    }

    /// Note the tree at `root` as the one this lease built, for the record its release writes.
    pub fn note_root(&mut self, root: &Path) {
        self.tree = head_tree(root);
        self.toolchain = toolchain_of(root);
        self.note_tree_path(root);
    }

    /// Say which tree the holder builds, in the holder sidecar, without reading the tree.
    pub fn note_tree_path(&mut self, root: &Path) {
        self.holder.tree = root.display().to_string();
        write_holder(&self.dir, &self.holder);
    }

    /// Say the holder is process `pid`: its cgroup is the one the sidecar names.
    pub fn note_holder_pid(&mut self, pid: i32) {
        let cgroup = cgroup_of_pid(&pid.to_string());
        self.note_holder_cgroup(&cgroup);
    }

    /// Say the holder runs in `cgroup` (a path under the cgroup2 mount, without its leading `/`).
    pub fn note_holder_cgroup(&mut self, cgroup: &str) {
        self.holder.cgroup = cgroup.trim_start_matches('/').to_string();
        write_holder(&self.dir, &self.holder);
    }

    /// Release the folder to idle, recording now as its last use so the next lease prefers it,
    /// and leave the release for the pool's service. Reads nothing under the folder.
    pub fn release(self) {
        write_record(
            &self.dir,
            &FolderRecord::new(
                &self.repo,
                self.tree.clone(),
                self.toolchain.clone(),
                SystemTime::now(),
            ),
        );
        let (dir, started) = (self.dir.clone(), self.started);
        let _ = std::fs::remove_file(side(&dir, "holder"));
        let _ = self.lock.0.set_len(0);
        drop(self);
        if let Err(e) = pool::mark_released(&dir, started) {
            eprintln!(
                "cannot mark {} released ({e}): it is not trimmed until its next release",
                dir.display()
            );
        }
    }

    /// [`Lease::release`], leaving the folder reserved for `bead`'s gate ([`reserved`]): only
    /// [`lease_dir`] takes it while the reservation holds. The result is that of writing the
    /// reservation; the folder is released either way.
    pub fn release_reserved(self, bead: &str) -> std::io::Result<()> {
        let reserved = std::fs::write(side(&self.dir, "gate"), bead);
        self.release();
        reserved
    }
}

/// Why a whole folder was deleted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Why {
    OverBudget { gib: u64 },
    Unregistered,
    Surplus { keep: usize },
}

/// One deleted directory; `repo` is None for a stray, which is no repository's.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Deleted {
    pub dir: PathBuf,
    pub repo: Option<String>,
    pub why: Why,
}

impl Deleted {
    /// The `why` label of `build_dir_evicted`.
    pub fn why_label(&self) -> &'static str {
        match self.why {
            Why::OverBudget { .. } => "budget",
            Why::Unregistered => "unregistered",
            Why::Surplus { .. } => "surplus",
        }
    }
}

/// The caller's log line.
impl std::fmt::Display for Deleted {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let repo = self.repo.as_deref().unwrap_or_default();
        write!(f, "evicted idle build directory {} (", self.dir.display())?;
        match self.why {
            Why::OverBudget { gib } => write!(f, "over the {gib} GiB budget)"),
            Why::Unregistered => write!(f, "repo:{repo} is no longer registered)"),
            Why::Surplus { keep } => write!(f, "back to repo:{repo}'s {keep} folders)"),
        }
    }
}

/// How long a reservation keeps its folder for the bead's gate: past it, the gate is not coming.
pub const RESERVATION_HOLDS: std::time::Duration = std::time::Duration::from_secs(3600);

/// Whether `dir` is still kept for the gate of the bead that released it.
fn reserved(dir: &Path, now: SystemTime) -> bool {
    std::fs::metadata(side(dir, "gate"))
        .and_then(|m| m.modified())
        .is_ok_and(|at| {
            now.duration_since(at)
                .is_ok_and(|age| age < RESERVATION_HOLDS)
        })
}

/// The one [`Peaks`] version this build reads and writes.
const PEAKS_VERSION: u32 = 1;
const PEAKS_FILE: &str = "peaks.json";
/// How much of a repository's own lease history, ending at its newest lease, sets its normal count.
const PEAK_WINDOW: std::time::Duration = std::time::Duration::from_secs(24 * 3600);

/// `<first base>/<repo>/peaks.json`: how many folders the repository held at each lease.
#[derive(Debug, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Peaks {
    version: u32,
    peaks: Vec<Peak>,
}

#[derive(Debug, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Peak {
    #[serde(serialize_with = "write_utc_stamp", deserialize_with = "utc_stamp")]
    at: SystemTime,
    live: usize,
}

fn peaks_path(bases: &[PathBuf], repo: &str) -> Option<PathBuf> {
    bases.first().map(|b| b.join(repo).join(PEAKS_FILE))
}

/// The record; None when there is none, Err when it cannot be trusted.
fn read_peaks(path: &Path) -> Result<Option<Peaks>, String> {
    match read_versioned(path, PEAKS_VERSION) {
        Ok(peaks) => Ok(Some(peaks)),
        Err(_) if matches!(path.try_exists(), Ok(false)) => Ok(None),
        Err(why) => Err(why),
    }
}

/// How many of the repository's folders a lease holds: only one marked live is opened. The
/// caller holds the allocation lock.
fn leased_count(indexes: &[(PathBuf, Index)]) -> usize {
    indexes
        .iter()
        .flat_map(|(repo_dir, i)| {
            i.live
                .intersection(&i.slots)
                .map(move |n| repo_dir.join(n.to_string()))
        })
        .filter(|d| is_leased(d))
        .count()
}

fn is_leased(dir: &Path) -> bool {
    taken(dir) && !holder_of(dir).is_empty()
}

/// Whether the folder's lock is held, asked through a read-only open: a watcher of the lock files
/// hears nothing of the asking.
fn taken(dir: &Path) -> bool {
    let mut read = std::fs::OpenOptions::new();
    read.read(true);
    try_lock_opened(dir, &read).is_none()
}

/// What a folder is to a lease. A deletion holds an unnamed lock: that folder is not a build's.
enum Probe {
    Idle(SlotLock),
    Leased,
    Deleting,
    /// Held by the pool's service, which hands it back when it has trimmed it.
    Trimming,
}

/// What a lease passes through on its way to a folder: where a test sets the order of events.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Step {
    FoundHeld,
    Waiting,
}

/// Only under the repository's allocation lock, or a probe's own lock reads as a deletion.
fn probe(dir: &Path, note: &mut dyn FnMut(Step)) -> Probe {
    // Read before the lock is tried: a trim lets go of the lock before its mark, so no mark
    // here means its lock is already free.
    let trimming = side(dir, "trim").exists();
    if let Some(lock) = try_lock(dir) {
        return Probe::Idle(lock);
    }
    note(Step::FoundHeld);
    match () {
        _ if !holder_of(dir).is_empty() => Probe::Leased,
        _ if trimming => Probe::Trimming,
        _ => Probe::Deleting,
    }
}

/// Append a lease holding `live` folders at `at`, and prune to the window ending at the newest
/// entry. With no history to trust, the entry counts every folder the repository has, so no
/// release cuts on a count nobody recorded. Returns what could not be done. The caller holds the
/// allocation lock.
fn record_peak(bases: &[PathBuf], repo: &str, live: usize, at: SystemTime) -> Vec<String> {
    let Some(path) = peaks_path(bases, repo) else {
        return Vec::new();
    };
    let mut notes = Vec::new();
    let history = read_peaks(&path).unwrap_or_else(|e| {
        notes.push(format!("build folder history started again: {e}"));
        None
    });
    let (mut peaks, live) = match history {
        Some(r) => (r.peaks, live),
        None => (Vec::new(), live.max(repo_folders(bases, repo).len())),
    };
    peaks.push(Peak { at, live });
    let newest = peaks.iter().map(|p| p.at).max().unwrap_or(at);
    peaks.retain(|p| {
        newest
            .duration_since(p.at)
            .is_ok_and(|age| age <= PEAK_WINDOW)
    });
    let written = serde_json::to_string(&Peaks {
        version: PEAKS_VERSION,
        peaks,
    })
    .map_err(std::io::Error::other)
    .and_then(|text| crate::write_atomic(&path, &text));
    if let Err(e) = written {
        // An older record would understate the count, and a release would cut on it.
        let _ = std::fs::remove_file(&path);
        notes.push(format!(
            "cannot record the build folder history {}: {e}",
            path.display()
        ));
    }
    notes
}

/// Delete the repository's idle folders beyond its normal count, least recently used first.
/// Without a record it can trust, nothing is deleted.
fn delete_surplus(bases: &[PathBuf], repo: &str) -> Vec<Deleted> {
    let Ok(_alloc) = alloc_lock(bases, repo) else {
        return Vec::new();
    };
    let Some(path) = peaks_path(bases, repo) else {
        return Vec::new();
    };
    let most = match read_peaks(&path) {
        Ok(Some(r)) => r.peaks.iter().map(|p| p.live).max(),
        Ok(None) => None,
        Err(e) => {
            eprintln!("no surplus build folder of repo:{repo} is deleted: {e}");
            None
        }
    };
    let Some(keep) = most.map(|m| m.max(1)) else {
        return Vec::new();
    };
    // A reserved folder is its gate's: it is neither cut nor counted against the normal count.
    let now = SystemTime::now();
    let mut folders = repo_folders(bases, repo);
    folders.retain(|d| !reserved(d, now));
    let mut surplus = folders.len().saturating_sub(keep);
    let mut by_age: Vec<(SystemTime, PathBuf)> =
        folders.into_iter().map(|d| (last_used(&d), d)).collect();
    by_age.sort();
    let mut gone = Vec::new();
    for (_, dir) in by_age {
        if surplus == 0 {
            break;
        }
        let Some(held) = try_lock(&dir) else { continue };
        if discard(&dir, held) {
            surplus -= 1;
            gone.push(Deleted {
                dir,
                repo: Some(repo.to_string()),
                why: Why::Surplus { keep },
            });
        }
    }
    gone
}

/// The directory under a base where deleted folders wait for [`reap`].
const REAP_DIR: &str = ".reap";

/// Delete the idle folder `dir`: rename it, its record and its reservation into the base's
/// [`REAP_DIR`], then drop its lock file. The caller holds the repository's allocation lock, so no
/// lease can be opening that lock file.
fn discard(dir: &Path, held: SlotLock) -> bool {
    let parts = || {
        let repo_dir = dir.parent()?;
        Some((
            repo_dir.parent()?,
            repo_dir.file_name()?.to_str()?,
            dir.file_name()?.to_str()?,
        ))
    };
    let Some((base, repo, n)) = parts() else {
        return false;
    };
    let reap = base.join(REAP_DIR);
    if std::fs::create_dir_all(&reap).is_err() {
        return false;
    }
    let to = match arrive(base, dir, &format!("{repo}.{n}"), &epoch_nanos) {
        Ok(to) => to,
        Err(e) => {
            eprintln!("cannot delete idle build directory {}: {e}", dir.display());
            return false;
        }
    };
    for ext in ["json", "gate"] {
        let _ = std::fs::rename(side(dir, ext), side(&to, ext));
    }
    unmark(&Index::read(&base.join(repo)), dir);
    let _ = std::fs::remove_file(side(dir, "lock"));
    drop(held);
    true
}

/// Held while an arrival is stamped and renamed in, while a reap takes its start and lists, and
/// while its record is written: so a reap that began after a stamp has seen that entry.
const REAP_LOCK: &str = ".reap.done.lock";

fn reap_lock(base: &Path) -> std::io::Result<crate::admission::Mutex> {
    crate::admission::Mutex::lock(base, REAP_LOCK)
}

/// Rename `dir` into `base`'s [`REAP_DIR`] as `<name>.<arrival>`. A `dir` already gone is no error.
fn arrive(
    base: &Path,
    dir: &Path,
    name: &str,
    clock: &dyn Fn() -> u128,
) -> std::io::Result<PathBuf> {
    let _held = reap_lock(base)?;
    let to = base.join(REAP_DIR).join(format!("{name}.{}", clock()));
    match std::fs::rename(dir, &to) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
        _ => Ok(to),
    }
}

/// One base's part in a reap: when it began there and what it will try to remove.
struct Reaping {
    base: PathBuf,
    started: u128,
    waiting: Vec<PathBuf>,
}

/// None for a base that is not there, or whose lock cannot be taken: nothing is removed there.
fn begin_reap(base: &Path, clock: &dyn Fn() -> u128) -> Option<Reaping> {
    if !base.is_dir() {
        return None;
    }
    let _held = reap_lock(base)
        .map_err(|e| eprintln!("cannot reap under {}: {e}", base.display()))
        .ok()?;
    Some(Reaping {
        base: base.to_path_buf(),
        started: clock(),
        waiting: children(&base.join(REAP_DIR)),
    })
}

impl Reaping {
    fn finish(self) {
        self.waiting.iter().for_each(|c| remove_any(c));
        record_reap(&self.base, self.started);
    }
}

/// What waits under `base` and counts against the budget: what a finished reap that began after
/// it arrived has left, and anything whose name carries no arrival.
fn stuck(base: &Path) -> Vec<PathBuf> {
    // Before the listing, so nothing listed is judged by a reap that was still removing it.
    let through = reaped_through(base);
    let arrival = |e: &Path| {
        e.file_name()?
            .to_str()?
            .rsplit('.')
            .next()?
            .parse::<u128>()
            .ok()
    };
    children(&base.join(REAP_DIR))
        .into_iter()
        .filter(|e| arrival(e).is_none_or(|at| through.is_some_and(|began| at < began)))
        .collect()
}

/// How a waiting entry's arrival and a reap's start are written.
fn epoch_nanos() -> u128 {
    SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos()
}

/// Beside [`REAP_DIR`], not in it, so no reap removes it.
const REAP_DONE: &str = ".reap.done";

/// When the latest-begun reap that has finished under `base` began.
fn reaped_through(base: &Path) -> Option<u128> {
    std::fs::read_to_string(base.join(REAP_DONE))
        .ok()?
        .trim()
        .parse()
        .ok()
}

/// Record that a reap begun at `started` has finished under `base`. The record only moves forward.
fn record_reap(base: &Path, started: u128) {
    // The lock would make the directory again.
    if !base.is_dir() {
        return;
    }
    let written = reap_lock(base).and_then(|_held| match reaped_through(base) {
        Some(later) if later >= started => Ok(()),
        _ => crate::write_atomic(&base.join(REAP_DONE), &started.to_string()),
    });
    if let Err(e) = written {
        eprintln!(
            "cannot record the finished reap under {}: {e}",
            base.display()
        );
    }
}

/// Remove everything waiting to be reaped.
pub fn reap(bases: &[PathBuf]) {
    bases
        .iter()
        .filter_map(|b| begin_reap(b, &epoch_nanos))
        .for_each(Reaping::finish);
}

/// What a lease's folder held for it when it started.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LeaseState {
    Warm,
    New,
    CleanedCrates { crates: usize },
    Wiped { cause: String, inputs: Vec<String> },
    CleanFailed { step: String, error: String },
}

impl LeaseState {
    fn name(&self) -> &'static str {
        match self {
            LeaseState::Warm => "warm",
            LeaseState::New => "new",
            LeaseState::CleanedCrates { .. } => "cleaned-crates",
            LeaseState::Wiped { .. } => "wiped",
            LeaseState::CleanFailed { .. } => "clean-failed",
        }
    }

    fn cause(&self) -> Option<&str> {
        match self {
            LeaseState::Wiped { cause, .. } => Some(cause),
            LeaseState::CleanFailed { step, .. } => Some(step),
            _ => None,
        }
    }

    fn error(&self) -> Option<&str> {
        match self {
            LeaseState::CleanFailed { error, .. } => Some(error),
            _ => None,
        }
    }

    fn inputs(&self) -> &[String] {
        match self {
            LeaseState::Wiped { inputs, .. } => inputs,
            _ => &[],
        }
    }
}

/// The `inputs` label: one value for the clean's series and the lease's sample, so one query matches both.
fn inputs_label(inputs: &[String]) -> String {
    inputs.join(" ")
}

/// One lease, as its holder reports it at release.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LeaseReport {
    pub item: String,
    pub repo: String,
    pub folder: PathBuf,
    pub state: LeaseState,
    /// Cargo's time for the lease's first unit-test or release build; None when the leased folder
    /// holds no record of one.
    pub first_build_secs: Option<u64>,
}

impl std::fmt::Display for LeaseReport {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "build folder {} repo:{} item:{} state:{}",
            self.folder.display(),
            self.repo,
            self.item,
            self.state.name()
        )?;
        if let Some(cause) = self.state.cause() {
            write!(f, " cause:{cause}")?;
        }
        if let Some(error) = self.state.error() {
            write!(
                f,
                " error:{}",
                error.split_whitespace().collect::<Vec<_>>().join(" ")
            )?;
        }
        if !self.state.inputs().is_empty() {
            write!(f, " inputs:{}", self.state.inputs().join(","))?;
        }
        match self.first_build_secs {
            Some(secs) => write!(f, " first_build_secs:{secs}"),
            None => f.write_str(" first_build_secs:none"),
        }
    }
}

/// What kind of holder a lease is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum HolderKind {
    Dwarf,
    Gate,
    Queue,
    Hand,
}

/// What `<n>.holder` says about the live lease on folder `<n>`: removed at release.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
struct HolderRecord {
    kind: HolderKind,
    /// The holder's cgroup path under the cgroup2 mount, without its leading `/`.
    cgroup: String,
    /// The tree the holder builds; empty until it says.
    tree: String,
}

/// The cgroup `/proc/<pid>/cgroup` names (the v2 `0::` line), without its leading `/`; empty when unreadable.
fn cgroup_of_pid(pid: &str) -> String {
    let text = std::fs::read_to_string(Path::new(system_paths::PROC).join(pid).join("cgroup"))
        .unwrap_or_default();
    text.lines()
        .find_map(|l| l.strip_prefix("0::"))
        .map(|p| p.trim().trim_start_matches('/').to_string())
        .unwrap_or_default()
}

fn write_holder(dir: &Path, holder: &HolderRecord) {
    let (path, tmp) = (side(dir, "holder"), side(dir, "holder.tmp"));
    let written = serde_json::to_vec(holder)
        .map_err(std::io::Error::other)
        .and_then(|b| std::fs::write(&tmp, b))
        .and_then(|()| std::fs::rename(&tmp, &path));
    if written.is_err() {
        let _ = std::fs::remove_file(&path);
    }
}

/// A lease some process holds now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeldLease {
    pub kind: HolderKind,
    pub who: String,
    pub repo: String,
    /// The tree the holder builds; empty until it says.
    pub tree: String,
    pub dir: PathBuf,
    pub cgroup: String,
}

/// Every lease held now under `bases`, found by the non-blocking probe a lease uses on each
/// folder's lock; a folder's lock and holder files are read only when it is held. A held folder
/// with no readable holder file is not listed.
pub fn held(bases: &[PathBuf]) -> Vec<HeldLease> {
    let mut out = Vec::new();
    for base in bases {
        for repo_dir in repo_dirs(base) {
            let Some(repo) = repo_dir
                .file_name()
                .and_then(|n| n.to_str())
                .map(str::to_string)
            else {
                continue;
            };
            let numbers = slots(&repo_dir);
            if numbers.is_empty() {
                continue;
            }
            // The allocation lock keeps this probe's own lock from reading as a deletion to a lease.
            let Ok(_alloc) = alloc_lock(std::slice::from_ref(base), &repo) else {
                continue;
            };
            let leased: Vec<PathBuf> = numbers
                .iter()
                .map(|n| repo_dir.join(n.to_string()))
                .filter(|d| taken(d))
                .collect();
            for dir in leased {
                let Ok(bytes) = std::fs::read(side(&dir, "holder")) else {
                    continue;
                };
                let Ok(rec) = serde_json::from_slice::<HolderRecord>(&bytes) else {
                    continue;
                };
                let who = holder_of(&dir);
                if who.is_empty() {
                    continue;
                }
                out.push(HeldLease {
                    kind: rec.kind,
                    who,
                    repo: repo.clone(),
                    tree: rec.tree,
                    dir,
                    cgroup: rec.cgroup,
                });
            }
        }
    }
    out
}

/// The one [`FolderRecord`] version this build reads and writes.
pub const RECORD_VERSION: u32 = 1;

/// What `<n>.json` says about folder `<n>`.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FolderRecord {
    pub version: u32,
    pub repository: String,
    /// The `HEAD` tree id of the tree the last lease released from, when it was known.
    pub tree: Option<String>,
    /// The sha256 of that tree's toolchain file, when it has one.
    pub toolchain: Option<String>,
    #[serde(serialize_with = "write_utc_stamp", deserialize_with = "utc_stamp")]
    pub last_used: SystemTime,
}

impl FolderRecord {
    fn new(
        repository: &str,
        tree: Option<String>,
        toolchain: Option<String>,
        last_used: SystemTime,
    ) -> Self {
        FolderRecord {
            version: RECORD_VERSION,
            repository: repository.to_string(),
            tree,
            toolchain,
            last_used,
        }
    }
}

/// The record of the folder `dir`; the error names the file and what is wrong with it.
pub fn read_record(dir: &Path) -> Result<FolderRecord, String> {
    read_versioned(&side(dir, "json"), RECORD_VERSION)
}

/// A typed record whose `version` is `want`; the error names the file and what is wrong with it.
fn read_versioned<T: serde::de::DeserializeOwned>(path: &Path, want: u32) -> Result<T, String> {
    let fail = |why: String| format!("{}: {why}", path.display());
    // `take` drops the size hint `fs::read` asks for with a stat of its own.
    let mut bytes = Vec::new();
    std::fs::File::open(path)
        .and_then(|f| std::io::Read::read_to_end(&mut std::io::Read::take(f, u64::MAX), &mut bytes))
        .map_err(|e| fail(e.to_string()))?;
    let value: serde_json::Value =
        serde_json::from_slice(&bytes).map_err(|e| fail(e.to_string()))?;
    match value.get("version").and_then(serde_json::Value::as_u64) {
        Some(v) if v == u64::from(want) => serde_path_to_error::deserialize(value)
            .map_err(|e| fail(format!("{}: {}", e.path(), e.inner()))),
        Some(v) => Err(fail(format!("version {v} is not {want}"))),
        None => Err(fail("no version".into())),
    }
}

/// Write `record` atomically. One that cannot be written is removed, so the folder reads as
/// unknown and is emptied, never trusted on an older claim.
fn write_record(dir: &Path, record: &FolderRecord) {
    let (path, tmp) = (side(dir, "json"), side(dir, "json.tmp"));
    let written = serde_json::to_vec(record)
        .map_err(std::io::Error::other)
        .and_then(|bytes| std::fs::write(&tmp, bytes))
        .and_then(|()| std::fs::rename(&tmp, &path));
    if written.is_err() {
        let _ = std::fs::remove_file(&path);
    }
}

fn head_tree(root: &Path) -> Option<String> {
    let out = crate::bounded::bounded("git")
        .arg("-C")
        .arg(root)
        .args(["rev-parse", "--verify", "-q", "HEAD^{tree}"])
        .stdin(std::process::Stdio::null())
        .output()
        .ok()?;
    let id = String::from_utf8_lossy(&out.stdout).trim().to_string();
    (out.status.success() && !id.is_empty()).then_some(id)
}

fn toolchain_of(root: &Path) -> Option<String> {
    let bytes = ["rust-toolchain.toml", "rust-toolchain"]
        .iter()
        .find_map(|f| std::fs::read(root.join(f)).ok())?;
    Some(crate::input_hash::sha256_hex(&bytes))
}

/// The bases a [`BASE_ENV`] value lists.
pub fn parse_bases(value: &str) -> Vec<PathBuf> {
    value.split_whitespace().map(PathBuf::from).collect()
}

/// The configured bases; empty when [`BASE_ENV`] is unset or blank.
pub fn configured_bases() -> Vec<PathBuf> {
    crate::process::cfg(BASE_ENV)
        .map(|v| parse_bases(&v))
        .unwrap_or_default()
}

/// The file `<name>.<ext>` beside the folder `dir`.
fn side(dir: &Path, ext: &str) -> PathBuf {
    let mut name = dir.file_name().unwrap_or_default().to_os_string();
    name.push(".");
    name.push(ext);
    dir.with_file_name(name)
}

/// Whether `dir` is a folder of the pool: it has its lease lock beside it.
pub fn is_slot(dir: &Path) -> bool {
    dir.file_name().is_some() && side(dir, "lock").is_file()
}

/// What one repository directory's names say, without opening anything under it. A folder with no
/// marker is unknown to a lease until the pool's service marks it ([`pool::sweep`]).
#[derive(Default)]
struct Index {
    slots: BTreeSet<u64>,
    live: BTreeSet<u64>,
    gated: BTreeSet<u64>,
    /// Each idle marker: the folder's number and when it was last used.
    idle: Vec<(u64, u128)>,
}

impl Index {
    fn read(repo_dir: &Path) -> Index {
        let mut index = Index::default();
        for name in names(repo_dir) {
            let Some((n, kind)) = name.split_once('.') else {
                continue;
            };
            let Some(n) = slot_number(n) else {
                continue;
            };
            match kind {
                "lock" => {
                    index.slots.insert(n);
                }
                "live" => {
                    index.live.insert(n);
                }
                "gate" => {
                    index.gated.insert(n);
                }
                _ => {
                    if let Some(at) = kind.strip_prefix("idle.").and_then(|s| s.parse().ok()) {
                        index.idle.push((n, at));
                    }
                }
            }
        }
        index
    }
}

fn idle_marker(dir: &Path, at: u128) -> PathBuf {
    side(dir, &format!("idle.{at}"))
}

/// Remove `dir`'s markers, `index` being its repository directory's.
fn unmark(index: &Index, dir: &Path) {
    let Some(n) = dir
        .file_name()
        .and_then(|n| n.to_str())
        .and_then(slot_number)
    else {
        return;
    };
    let _ = std::fs::remove_file(side(dir, "live"));
    for (_, at) in index.idle.iter().filter(|(of, _)| *of == n) {
        let _ = std::fs::remove_file(idle_marker(dir, *at));
    }
}

/// Only under the folder's lock.
fn mark_live(index: &Index, dir: &Path) {
    unmark(index, dir);
    let _ = std::fs::write(side(dir, "live"), "");
}

/// Only under the folder's lock.
fn mark_idle(dir: &Path, used: SystemTime) {
    let at = used
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let _ = std::fs::write(idle_marker(dir, at), "");
    let _ = std::fs::remove_file(side(dir, "live"));
}

/// Bring the markers of `repo` into line with its locks: a holder that died left its folder
/// marked live. The caller holds the allocation lock.
fn reindex(bases: &[PathBuf], repo: &str) {
    for base in bases {
        let repo_dir = base.join(repo);
        let index = Index::read(&repo_dir);
        let gone = index
            .live
            .iter()
            .chain(index.idle.iter().map(|(n, _)| n))
            .filter(|n| !index.slots.contains(n));
        for n in gone {
            unmark(&index, &repo_dir.join(n.to_string()));
        }
        for n in &index.slots {
            let dir = repo_dir.join(n.to_string());
            let Some(_held) = try_lock(&dir) else {
                if !index.live.contains(n) && !holder_of(&dir).is_empty() {
                    mark_live(&index, &dir);
                }
                continue;
            };
            let marked = index.idle.iter().any(|(of, _)| of == n);
            if index.live.contains(n) || !marked {
                unmark(&index, &dir);
                mark_idle(&dir, last_used(&dir));
            }
        }
    }
}

/// How many folders of the repository are marked live.
fn marked_live(indexes: &[(PathBuf, Index)]) -> usize {
    indexes
        .iter()
        .map(|(_, i)| i.live.intersection(&i.slots).count())
        .sum()
}

fn indexes(bases: &[PathBuf], repo: &str) -> Vec<(PathBuf, Index)> {
    bases
        .iter()
        .map(|b| b.join(repo))
        .map(|d| (d.clone(), Index::read(&d)))
        .collect()
}

const ALLOC_LOCK: &str = ".alloc.lock";

/// Whether `repo` can name a repository's directory: one path component, not hidden.
fn valid_repo(repo: &str) -> bool {
    !repo.is_empty() && !repo.contains('/') && !repo.starts_with('.')
}

fn slot_number(name: &str) -> Option<u64> {
    name.parse::<u64>()
        .ok()
        .filter(|n| *n > 0 && n.to_string() == name)
}

fn names(dir: &Path) -> Vec<String> {
    std::fs::read_dir(dir)
        .map(|rd| {
            rd.flatten()
                .filter_map(|e| e.file_name().into_string().ok())
                .collect()
        })
        .unwrap_or_default()
}

/// The `n` of every `<n>.lock` in the repository directory `repo_dir`, ascending.
fn slots(repo_dir: &Path) -> Vec<u64> {
    let mut v: Vec<u64> = names(repo_dir)
        .iter()
        .filter_map(|n| n.strip_suffix(".lock").and_then(slot_number))
        .collect();
    v.sort_unstable();
    v
}

/// The repository directories under `base`.
fn repo_dirs(base: &Path) -> Vec<PathBuf> {
    dirs(base)
        .into_iter()
        .filter(|d| {
            d.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(valid_repo)
        })
        .filter(|d| {
            names(d)
                .iter()
                .any(|n| n == ALLOC_LOCK || n.strip_suffix(".lock").and_then(slot_number).is_some())
        })
        .collect()
}

/// Every folder of the pool under `base`.
fn base_slots(base: &Path) -> Vec<PathBuf> {
    repo_dirs(base)
        .iter()
        .flat_map(|r| slots(r).into_iter().map(move |n| r.join(n.to_string())))
        .collect()
}

/// Every folder of `repo` across the bases.
fn repo_folders(bases: &[PathBuf], repo: &str) -> Vec<PathBuf> {
    bases
        .iter()
        .flat_map(|b| {
            let repo_dir = b.join(repo);
            slots(&repo_dir)
                .into_iter()
                .map(move |n| repo_dir.join(n.to_string()))
        })
        .collect()
}

/// Try the folder's lock without waiting: Some(guard holding it) when it was idle.
fn try_lock(dir: &Path) -> Option<SlotLock> {
    let mut write = std::fs::OpenOptions::new();
    write.write(true);
    try_lock_opened(dir, &write)
}

fn try_lock_opened(dir: &Path, how: &std::fs::OpenOptions) -> Option<SlotLock> {
    let f = how.open(side(dir, "lock")).ok()?;
    // SAFETY: flock on a descriptor we own; the lock lives as long as the guard.
    (unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0).then(|| SlotLock(f))
}

/// The repository's allocation lock, on the first base that can hold it. It waits, and is held
/// only while folders of that repository are scanned, numbered or taken.
fn alloc_lock(bases: &[PathBuf], repo: &str) -> std::io::Result<crate::admission::Mutex> {
    let mut last = None;
    for base in bases {
        match crate::admission::Mutex::lock(&base.join(repo), ALLOC_LOCK) {
            Ok(held) => return Ok(held),
            Err(e) => last = Some(e),
        }
    }
    Err(last.unwrap_or_else(|| std::io::Error::other("no build base is configured")))
}

/// When the folder was last used: its record's stamp, else never.
fn last_used(dir: &Path) -> SystemTime {
    read_record(dir)
        .map(|r| r.last_used)
        .unwrap_or(SystemTime::UNIX_EPOCH)
}

fn holds_anything(dir: &Path) -> bool {
    std::fs::read_dir(dir).is_ok_and(|rd| rd.flatten().any(|e| e.file_name() != BUILT_GONE))
}

/// The holder's name as [`claim`] wrote it; empty on a released folder.
fn holder_of(dir: &Path) -> String {
    std::fs::read_to_string(side(dir, "lock"))
        .unwrap_or_default()
        .trim()
        .to_string()
}

/// Why [`lease_for`] leased nothing.
#[derive(Debug)]
pub enum LeaseError {
    /// The repository already holds `ceiling` leased folders; `key` is where the ceiling is set.
    Ceiling {
        repo: String,
        ceiling: usize,
        key: &'static str,
    },
    /// The repository's name cannot name a directory.
    BadRepository(String),
    /// The pool's service said there is no room for another folder, and why.
    NoRoom(String),
    Io(std::io::Error),
}

impl std::fmt::Display for LeaseError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            LeaseError::NoRoom(why) => write!(f, "no room for a new build directory: {why}"),
            LeaseError::Ceiling { repo, ceiling, key } => write!(f, "repo:{repo} already has {ceiling} build folders leased, the most builds that can run at once ({key})"),
            LeaseError::BadRepository(repo) => write!(f, "{repo:?} cannot name a repository's build directory: it must be non-empty, hold no `/` and not start with `.`"),
            LeaseError::Io(e) => e.fmt(f),
        }
    }
}

impl std::error::Error for LeaseError {}

impl From<std::io::Error> for LeaseError {
    fn from(e: std::io::Error) -> Self {
        LeaseError::Io(e)
    }
}

/// Lease a build folder under `bases` for `who`, to build a tree of `repo`: the repository's most
/// recently used idle folder (never one [`reserved`] for a gate), else its next one,
/// on the base holding the fewest folders (the first listed on a tie). Refused when `ceiling` of
/// the repository's folders are leased. Never waits for a live folder and never touches another
/// repository's.
pub fn lease_for(
    bases: &[PathBuf],
    who: &str,
    repo: &str,
    ceiling: usize,
    kind: HolderKind,
) -> Result<Lease, LeaseError> {
    lease_for_profile(bases, who, repo, ceiling, kind, None)
}

/// [`lease_for`], taking an idle folder that holds a `profile` build before one that does not.
pub fn lease_for_profile(
    bases: &[PathBuf],
    who: &str,
    repo: &str,
    ceiling: usize,
    kind: HolderKind,
    profile: Option<&str>,
) -> Result<Lease, LeaseError> {
    lease_noting(bases, who, repo, ceiling, kind, profile, &mut |_| {})
}

fn lease_noting(
    bases: &[PathBuf],
    who: &str,
    repo: &str,
    ceiling: usize,
    kind: HolderKind,
    profile: Option<&str>,
    note: &mut dyn FnMut(Step),
) -> Result<Lease, LeaseError> {
    if !valid_repo(repo) {
        return Err(LeaseError::BadRepository(repo.to_string()));
    }
    for b in bases {
        let _ = std::fs::create_dir_all(b);
    }
    let (moved, failed) = migrate(bases);
    let mut notes: Vec<String> = moved
        .iter()
        .map(|(from, to)| describe_move(from, to.as_deref()))
        .chain(failed)
        .collect();
    let (alloc, leased, found) = loop {
        let alloc = alloc_lock(bases, repo)?;
        let mut seen = indexes(bases, repo);
        // Only at the ceiling is each live folder asked whether its holder is still there.
        if marked_live(&seen) >= ceiling {
            reindex(bases, repo);
            seen = indexes(bases, repo);
        }
        let leased = marked_live(&seen);
        if leased >= ceiling {
            break (alloc, leased, None);
        }
        let (found, trimming) = take_idle(&seen, profile, note);
        if found.is_some() || !trimming {
            break (alloc, leased, found);
        }
        drop(alloc);
        note(Step::Waiting);
        std::thread::sleep(std::time::Duration::from_millis(100));
    };
    if leased >= ceiling {
        notes.iter().for_each(|n| eprintln!("{n}"));
        return Err(LeaseError::Ceiling {
            repo: repo.to_string(),
            ceiling,
            key: CEILING_ENV,
        });
    }
    let (dir, mut lock) = match found {
        Some(found) => found,
        None => new_slot(bases, repo)?,
    };
    claim(&mut lock, who);
    mark_live(&Index::read(dir.parent().unwrap_or(&dir)), &dir);
    notes.extend(record_peak(bases, repo, leased + 1, SystemTime::now()));
    drop(alloc);
    let mut lease = take(dir, repo, lock, kind)?;
    lease.notes = notes;
    Ok(lease)
}

/// Lock the idle folder to lease: one no gate has reserved before one whose reservation expired,
/// then one holding a `profile` build, then the most recently used. Folders are opened in that
/// order, only until one is best. Also says whether the pool's service holds one of them.
fn take_idle(
    seen: &[(PathBuf, Index)],
    profile: Option<&str>,
    note: &mut dyn FnMut(Step),
) -> (Option<(PathBuf, SlotLock)>, bool) {
    let mut idle: Vec<(u128, bool, PathBuf)> = seen
        .iter()
        .flat_map(|(repo_dir, index)| {
            index
                .idle
                .iter()
                .filter(|(n, _)| index.slots.contains(n))
                .map(move |(n, at)| (*at, index.gated.contains(n), repo_dir.join(n.to_string())))
        })
        .collect();
    idle.sort_by(|a, b| b.cmp(a));
    let now = SystemTime::now();
    let mut trimming = false;
    let mut best: Option<((bool, bool), PathBuf, SlotLock)> = None;
    for (_, gated, dir) in idle {
        if gated && reserved(&dir, now) {
            continue;
        }
        let lock = match probe(&dir, note) {
            Probe::Idle(lock) => lock,
            Probe::Trimming => {
                trimming = true;
                continue;
            }
            Probe::Leased | Probe::Deleting => continue,
        };
        let rank = (!gated, profile.is_some_and(|p| dir.join(p).is_dir()));
        let unbeatable = rank.0 && (rank.1 || profile.is_none());
        if best.as_ref().is_none_or(|(of, ..)| rank > *of) {
            best = Some((rank, dir, lock));
        }
        if unbeatable {
            break;
        }
    }
    (best.map(|(_, dir, lock)| (dir, lock)), trimming)
}

/// The repositories under `bases` holding at least `ceiling` leased folders: those
/// [`lease_for`] would refuse now. Makes no folder and moves none; like a lease, taking the
/// allocation lock can make the repository's directory on the first base.
pub fn full_repositories(bases: &[PathBuf], ceiling: usize) -> Result<Vec<String>, LeaseError> {
    let mut repos = BTreeSet::new();
    for base in bases {
        // The listing helpers read an unreadable directory as empty, which here would be "not full".
        readable(base)?;
        for dir in repo_dirs(base) {
            readable(&dir)?;
            repos.extend(dir.file_name().and_then(|n| n.to_str()).map(str::to_string));
        }
    }
    let mut full = Vec::new();
    for repo in repos {
        if repo_folders(bases, &repo).is_empty() {
            continue;
        }
        let _alloc = alloc_lock(bases, &repo)?;
        if leased_count(&indexes(bases, &repo)) >= ceiling {
            full.push(repo);
        }
    }
    Ok(full)
}

/// Whether [`lease_for`] would refuse `repo` for want of room now: the pool's service says no
/// base has any, and the repository has no folder it may take.
pub fn refused_for_room(bases: &[PathBuf], repo: &str) -> Result<bool, LeaseError> {
    if bases.is_empty() || bases.iter().any(|b| pool::no_room(b).is_none()) || !valid_repo(repo) {
        return Ok(false);
    }
    // Asked first: the allocation lock would make the directory of a repository with no folder.
    if repo_folders(bases, repo).is_empty() {
        return Ok(true);
    }
    let _alloc = alloc_lock(bases, repo)?;
    let now = SystemTime::now();
    // Not `take_idle`: its write-open wakes the watcher of the bases, which asks this again.
    let takeable = indexes(bases, repo).iter().any(|(repo_dir, index)| {
        index
            .idle
            .iter()
            .filter(|(n, _)| index.slots.contains(n))
            .any(|(n, _)| {
                let dir = repo_dir.join(n.to_string());
                !(index.gated.contains(n) && reserved(&dir, now))
                    && takeable_by_a_lease(&dir, &mut |_| {})
            })
    });
    Ok(!takeable)
}

/// Whether a lease could have `dir`: idle, or being trimmed. The mark is read first, as in [`probe`].
fn takeable_by_a_lease(dir: &Path, note: &mut dyn FnMut(Step)) -> bool {
    let trimming = side(dir, "trim").exists();
    if !taken(dir) {
        return true;
    }
    note(Step::FoundHeld);
    trimming
}

/// Those of `known` and of the repositories with folders under `bases` that
/// [`refused_for_room`] says would be refused.
pub fn refused_repositories_for_room(
    bases: &[PathBuf],
    known: Vec<String>,
) -> Result<Vec<String>, LeaseError> {
    let mut repos: BTreeSet<String> = known.into_iter().collect();
    for dir in bases.iter().flat_map(|b| repo_dirs(b)) {
        repos.extend(dir.file_name().and_then(|n| n.to_str()).map(str::to_string));
    }
    let mut refused = Vec::new();
    for repo in repos {
        if refused_for_room(bases, &repo)? {
            refused.push(repo);
        }
    }
    Ok(refused)
}

/// `dir` can be listed, or is not there.
fn readable(dir: &Path) -> std::io::Result<()> {
    match std::fs::read_dir(dir) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(std::io::Error::new(
            e.kind(),
            format!("cannot list {}: {e}", dir.display()),
        )),
        _ => Ok(()),
    }
}

/// Why [`lease_dir`] did not lease the folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refused {
    /// `dir` is no folder of a configured base.
    NotASlot,
    /// The folder or its lock file is gone.
    Gone,
    /// Still held after the wait; `holder` is the lock file's trimmed content, as [`claim`] wrote it.
    Held { holder: String },
}

/// Lease the one named folder `dir` (`<base>/<repo>/<n>` under a configured base): waits at
/// most `wait` for a live holder that is `owner`, naming it on stderr; any other holder is refused at once.
/// The lease is a warm one unless the folder's record could not be trusted.
pub fn lease_dir(
    bases: &[PathBuf],
    dir: &Path,
    who: &str,
    kind: HolderKind,
    owner: &str,
    wait: std::time::Duration,
) -> std::io::Result<Result<Lease, Refused>> {
    lease_dir_noting(bases, dir, who, kind, owner, wait, || {})
}

/// [`lease_dir`], calling `on_wait` once, when the folder is held and the wait begins.
pub fn lease_dir_noting(
    bases: &[PathBuf],
    dir: &Path,
    who: &str,
    kind: HolderKind,
    owner: &str,
    wait: std::time::Duration,
    mut on_wait: impl FnMut(),
) -> std::io::Result<Result<Lease, Refused>> {
    lease_dir_stepping(bases, dir, who, kind, owner, wait, &mut |s| {
        if s == Step::Waiting {
            on_wait();
        }
    })
}

fn lease_dir_stepping(
    bases: &[PathBuf],
    dir: &Path,
    who: &str,
    kind: HolderKind,
    owner: &str,
    wait: std::time::Duration,
    note: &mut dyn FnMut(Step),
) -> std::io::Result<Result<Lease, Refused>> {
    let repository = || {
        slot_number(dir.file_name()?.to_str()?)?;
        let repo_dir = dir.parent()?;
        let repo = repo_dir.file_name()?.to_str().filter(|r| valid_repo(r))?;
        bases
            .iter()
            .any(|b| Some(b.as_path()) == repo_dir.parent())
            .then_some(repo)
    };
    let Some(repo) = repository().filter(|_| dir.is_absolute()) else {
        return Ok(Err(Refused::NotASlot));
    };
    if !dir.is_dir() || !is_slot(dir) {
        return Ok(Err(Refused::Gone));
    }
    let until = std::time::Instant::now() + wait;
    let mut named = false;
    let (lock, notes) = loop {
        // Under the allocation lock, so a scanning lease's probe never reads as a holder.
        let alloc = alloc_lock(bases, repo)?;
        // Deletions hold this lock too: a folder deleted during the wait is gone, not held.
        if !is_slot(dir) {
            return Ok(Err(Refused::Gone));
        }
        // Read before the lock is tried, as in [`probe`].
        let trimming = side(dir, "trim").exists();
        if let Some(mut f) = try_lock(dir) {
            claim(&mut f, who);
            mark_live(&Index::read(dir.parent().unwrap_or(dir)), dir);
            // Marked first, so the count includes it.
            let live = marked_live(&indexes(bases, repo));
            let notes = record_peak(bases, repo, live, SystemTime::now());
            break (f, notes);
        }
        drop(alloc);
        note(Step::FoundHeld);
        let now_holder = holder_of(dir);
        let late = std::time::Instant::now() >= until && !trimming;
        if late || (!now_holder.is_empty() && now_holder != owner) {
            return Ok(Err(Refused::Held { holder: now_holder }));
        }
        if !named {
            named = true;
            eprintln!(
                "waiting up to {}s for {} to release {}",
                wait.as_secs(),
                holder_of(dir),
                dir.display()
            );
            note(Step::Waiting);
            continue;
        }
        std::thread::sleep(std::time::Duration::from_millis(100).min(wait));
    };
    let mut lease = take(dir.to_path_buf(), repo, lock, kind)?;
    notes.iter().for_each(|n| eprintln!("{n}"));
    // The caller named the folder for what it holds: warm unless that had to be emptied.
    lease.reused = lease.unreadable.is_none();
    Ok(Ok(lease))
}

/// Make the repository's next folder, locked; the caller holds the allocation lock.
fn new_slot(bases: &[PathBuf], repo: &str) -> Result<(PathBuf, SlotLock), LeaseError> {
    let said: Vec<Option<String>> = bases.iter().map(|b| pool::no_room(b)).collect();
    if !said.is_empty() && said.iter().all(Option::is_some) {
        let why: Vec<String> = said.into_iter().flatten().collect();
        // Space may have come back with no release to say so.
        let _ = pool::signal_low_space(bases);
        return Err(LeaseError::NoRoom(why.join("; ")));
    }
    let mut fewest: Vec<(usize, usize)> = bases
        .iter()
        .enumerate()
        .filter(|(i, _)| said[*i].is_none())
        .map(|(i, b)| (base_slots(b).len(), i))
        .collect();
    fewest.sort_unstable();
    let mut last = None;
    for (_, i) in fewest {
        match new_slot_on(bases, &bases[i], repo) {
            Ok(made) => return Ok(made),
            Err(e) => last = Some(e),
        }
    }
    Err(last
        .unwrap_or_else(|| std::io::Error::other("no build base is configured"))
        .into())
}

/// [`new_slot`] on `base`, numbered past every folder the repository has on any of `bases`.
fn new_slot_on(bases: &[PathBuf], base: &Path, repo: &str) -> std::io::Result<(PathBuf, SlotLock)> {
    let repo_dir = base.join(repo);
    std::fs::create_dir_all(&repo_dir)?;
    let mut n = bases
        .iter()
        .filter_map(|b| slots(&b.join(repo)).last().copied())
        .max()
        .unwrap_or(0)
        + 1;
    loop {
        let dir = repo_dir.join(n.to_string());
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(side(&dir, "lock"))
        {
            Ok(_) => {
                if let Some(f) = try_lock(&dir) {
                    return Ok((dir, f));
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e),
        }
        n += 1;
    }
}

/// Write the holder's name into a lock just won: what counts the folder as leased.
fn claim(lock: &mut SlotLock, who: &str) {
    use std::io::Write;
    let _ = lock.0.set_len(0);
    let _ = lock.0.write_all(who.as_bytes());
}

fn take(dir: PathBuf, repo: &str, lock: SlotLock, kind: HolderKind) -> std::io::Result<Lease> {
    match std::fs::create_dir(&dir) {
        Err(e) if e.kind() != std::io::ErrorKind::AlreadyExists => return Err(e),
        _ => {}
    }
    let _ = std::fs::remove_file(side(&dir, "gate"));
    for profile in TIMED_PROFILES {
        let _ = std::fs::remove_file(dir.join(profile).join(FIRST_BUILD));
    }
    let record = read_record(&dir);
    let last_built = record
        .as_ref()
        .ok()
        .filter(|r| r.repository == repo)
        .and_then(|r| r.tree.clone());
    let trusted = record.and_then(|r| match r.repository == repo {
        true => Ok(()),
        false => Err(format!(
            "{}: names repository {:?}, not {repo:?}",
            side(&dir, "json").display(),
            r.repository
        )),
    });
    let held = holds_anything(&dir);
    let reused = held && trusted.is_ok();
    let unreadable = trusted.err().filter(|_| held);
    if unreadable.is_some() {
        empty(&dir);
    }
    // Written at once, so a holder that never releases still leaves a true repository.
    write_record(
        &dir,
        &FolderRecord::new(repo, None, None, SystemTime::now()),
    );
    let holder = HolderRecord {
        kind,
        cgroup: cgroup_of_pid("self"),
        tree: String::new(),
    };
    write_holder(&dir, &holder);
    Ok(Lease {
        dir,
        repo: repo.to_string(),
        lock,
        reused,
        unreadable,
        last_built,
        tree: None,
        toolchain: None,
        holder,
        started: SystemTime::now(),
        cleaned: None,
        notes: Vec::new(),
    })
}

/// The `n` of every flat `dir.<n>.lock` directly under `base`.
fn flat_slots(base: &Path) -> Vec<u64> {
    let mut v: Vec<u64> = names(base)
        .iter()
        .filter_map(|n| {
            n.strip_prefix("dir.")?
                .strip_suffix(".lock")
                .and_then(slot_number)
        })
        .collect();
    v.sort_unstable();
    v
}

/// One line for what [`migrate_flat`] did with a flat folder.
pub fn describe_move(from: &Path, to: Option<&Path>) -> String {
    match to {
        Some(to) => format!(
            "moved flat build directory {} to {}",
            from.display(),
            to.display()
        ),
        None => format!(
            "deleted flat build directory {} (it had no folder or no repository record)",
            from.display()
        ),
    }
}

/// Move each idle flat `<base>/dir.<n>` that records its repository to that repository's next
/// folder, and delete the other idle ones, with their side files. A held one is left for a later
/// call, as is one that cannot be moved or deleted. Returns each folder with where it went;
/// None when it was deleted.
pub fn migrate_flat(bases: &[PathBuf]) -> Vec<(PathBuf, Option<PathBuf>)> {
    let (done, failed) = migrate(bases);
    failed.iter().for_each(|f| eprintln!("{f}"));
    done
}

/// Each folder moved or deleted with where it went, and a line for each that could not be.
type Migrated = (Vec<(PathBuf, Option<PathBuf>)>, Vec<String>);

fn migrate(bases: &[PathBuf]) -> Migrated {
    let (mut done, mut failed) = (Vec::new(), Vec::new());
    for base in bases {
        for n in flat_slots(base) {
            let dir = base.join(format!("dir.{n}"));
            let Some(_held) = try_lock(&dir) else {
                continue;
            };
            // Another migration may have finished this one between the listing and the lock.
            if !is_slot(&dir) {
                continue;
            }
            let repo = std::fs::read_to_string(side(&dir, "repo"))
                .ok()
                .map(|r| r.trim().to_string())
                .filter(|r| valid_repo(r));
            let moved = match repo {
                Some(repo) if dir.is_dir() => move_flat(bases, base, &dir, &repo).map(Some),
                _ if dir.is_dir() => std::fs::remove_dir_all(&dir).map(|()| None),
                _ => Ok(None),
            };
            match moved {
                Ok(to) => {
                    for ext in ["lock", "repo", "gate", "gitconfig"] {
                        let _ = std::fs::remove_file(side(&dir, ext));
                    }
                    done.push((dir, to));
                }
                Err(e) => failed.push(format!(
                    "cannot move or delete flat build directory {}: {e}",
                    dir.display()
                )),
            }
        }
    }
    (done, failed)
}

fn move_flat(bases: &[PathBuf], base: &Path, from: &Path, repo: &str) -> std::io::Result<PathBuf> {
    let _alloc = alloc_lock(bases, repo)?;
    let idle_since = std::fs::metadata(side(from, "lock"))
        .and_then(|m| m.modified())
        .unwrap_or(SystemTime::UNIX_EPOCH);
    let (to, _lock) = new_slot_on(bases, base, repo)?;
    if let Err(e) = std::fs::rename(from, &to) {
        let _ = std::fs::remove_file(side(&to, "lock"));
        return Err(e);
    }
    write_record(&to, &FolderRecord::new(repo, None, None, idle_since));
    mark_idle(&to, idle_since);
    Ok(to)
}

/// Empty `dir` in place: everything under it goes, the directory stays. What cannot be removed
/// keeps only itself and the directories above it. Only for a directory the caller holds the lease on.
pub fn empty(dir: &Path) {
    if let Ok(rd) = std::fs::read_dir(dir) {
        for e in rd.flatten() {
            let p = e.path();
            let _ = if e.file_type().is_ok_and(|t| t.is_dir()) {
                std::fs::remove_dir_all(&p).or_else(|_| {
                    empty(&p);
                    std::fs::remove_dir(&p)
                })
            } else {
                std::fs::remove_file(&p)
            };
        }
    }
}

/// A file or directory untouched for this long, and not touched in the lease, is dropped on release.
pub const STALE_AFTER: std::time::Duration = std::time::Duration::from_secs(24 * 3600);
/// A profile folder nothing wrote in this long is dropped on release.
pub const PROFILE_IDLE_AFTER: std::time::Duration = std::time::Duration::from_secs(6 * 3600);

/// What a [`trim`] removed, each summed from the entries it removed.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Trimmed {
    pub idle_profiles: u64,
    pub incremental: u64,
    pub stale: u64,
    pub orphaned: u64,
}

impl Trimmed {
    pub fn bytes(&self) -> u64 {
        self.idle_profiles + self.incremental + self.stale + self.orphaned
    }
}

impl std::fmt::Display for Trimmed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "removed {} bytes: {} in idle profiles, {} of stale incremental state, {} of stale deps/fingerprint/build, {} of outputs with no fingerprint",
            self.bytes(), self.idle_profiles, self.incremental, self.stale, self.orphaned
        )
    }
}

/// The newest access (unless `writes_only`) or modification time of the unit entry `p`: a file's
/// own, else that of the files directly in it, which are cargo's records of the unit. Nothing
/// deeper is read. Directories' own times count only where there is no file: listing moves atime.
fn newest_touch(p: &Path, writes_only: bool) -> SystemTime {
    let Ok(md) = std::fs::symlink_metadata(p) else {
        return SystemTime::UNIX_EPOCH;
    };
    let touched = |md: &std::fs::Metadata| {
        let w = md.modified().unwrap_or(SystemTime::UNIX_EPOCH);
        if writes_only {
            w
        } else {
            w.max(md.accessed().unwrap_or(SystemTime::UNIX_EPOCH))
        }
    };
    if !md.is_dir() {
        return touched(&md);
    }
    children(p)
        .iter()
        .filter_map(|c| std::fs::symlink_metadata(c).ok())
        .filter(|m| !m.is_dir())
        .map(|m| touched(&m))
        .max()
        .unwrap_or_else(|| md.modified().unwrap_or(SystemTime::UNIX_EPOCH))
}

/// [`newest_touch`] of one of cargo's entries: a new-layout unit keeps its files a folder down.
fn entry_touch(p: &Path, writes_only: bool) -> SystemTime {
    let parts = if cargo_layout::is_split_unit_dir(p) {
        children(p)
    } else {
        Vec::new()
    };
    parts
        .iter()
        .map(|c| newest_touch(c, writes_only))
        .max()
        .unwrap_or_else(|| newest_touch(p, writes_only))
}

/// When cargo last wrote in `profile`: the newest write among the unit entries it names.
fn profile_written(profile: &Path) -> SystemTime {
    let files = children(profile).into_iter().filter(|p| !p.is_dir());
    let units = ["deps", ".fingerprint", "build"]
        .iter()
        .flat_map(|s| children(&profile.join(s)));
    let sessions = dirs(&profile.join("incremental"))
        .into_iter()
        .flat_map(|c| children(&c));
    files
        .chain(units)
        .chain(sessions)
        .chain(cargo_layout::split_unit_dirs(profile))
        .map(|p| entry_touch(&p, true))
        .max()
        .unwrap_or(SystemTime::UNIX_EPOCH)
}

/// The newest write of any file under `p`: a stray has no record to say.
fn newest_write(p: &Path) -> SystemTime {
    match std::fs::symlink_metadata(p) {
        Ok(md) if md.is_dir() => children(p)
            .iter()
            .map(|c| newest_write(c))
            .max()
            .unwrap_or(SystemTime::UNIX_EPOCH),
        Ok(md) => md.modified().unwrap_or(SystemTime::UNIX_EPOCH),
        Err(_) => SystemTime::UNIX_EPOCH,
    }
}

fn remove_any(p: &Path) {
    let _ = if std::fs::symlink_metadata(p).is_ok_and(|m| m.is_dir()) {
        std::fs::remove_dir_all(p)
    } else {
        std::fs::remove_file(p)
    };
}

/// Remove each of `entries` that nothing touched since `cut`; returns the bytes removed. Reads
/// count only where the filesystem records them: under `noatime` a read-only file looks untouched.
fn remove_untouched(entries: Vec<PathBuf>, cut: SystemTime) -> u64 {
    let mut bytes = 0;
    for p in entries {
        if entry_touch(&p, false) < cut {
            bytes += crate::build::size_of(&p);
            remove_any(&p);
        }
    }
    bytes
}

fn children(p: &Path) -> Vec<PathBuf> {
    std::fs::read_dir(p)
        .map(|rd| rd.flatten().map(|e| e.path()).collect())
        .unwrap_or_default()
}

fn dirs(p: &Path) -> Vec<PathBuf> {
    std::fs::read_dir(p)
        .map(|rd| {
            rd.flatten()
                .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
                .map(|e| e.path())
                .collect()
        })
        .unwrap_or_default()
}

/// Remove the outputs no fingerprint names, which cargo rebuilds from nothing: each
/// `<profile>/deps` output whose unit hash no `.fingerprint` directory carries, and each
/// `build/<package>/<hash>` with no `fingerprint` in it. No `deps` output goes unless the whole of
/// `.fingerprint` can be listed. Returns the bytes removed.
fn remove_orphaned(profile: &Path) -> u64 {
    let mut bytes = 0;
    let mut remove = |p: &Path| {
        bytes += crate::build::size_of(p);
        remove_any(p);
    };
    for unit in cargo_layout::split_unit_dirs(profile) {
        let found = std::fs::symlink_metadata(unit.join("fingerprint"));
        if found.is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound) {
            remove(&unit);
        }
    }
    let listed = std::fs::read_dir(profile.join(".fingerprint")).and_then(|rd| {
        rd.map(|e| e.map(|e| e.file_name()))
            .collect::<std::io::Result<Vec<_>>>()
    });
    let Ok(listed) = listed else { return bytes };
    let live: BTreeSet<&str> = listed
        .iter()
        .filter_map(|n| unit_hash(n.to_str()?))
        .collect();
    for p in children(&profile.join("deps")) {
        let stem = p
            .file_name()
            .and_then(|n| n.to_str())
            .and_then(|n| n.split('.').next());
        if stem.and_then(unit_hash).is_some_and(|h| !live.contains(h)) {
            remove(&p);
        }
    }
    bytes
}

/// The hash ending a cargo unit's name, `<name>-<16 hex digits>`.
fn unit_hash(name: &str) -> Option<&str> {
    let (_, hash) = name.rsplit_once('-')?;
    (hash.len() == 16 && hash.bytes().all(|b| b.is_ascii_hexdigit())).then_some(hash)
}

/// Trim a released build directory of what no later build can use: a profile folder nothing
/// wrote in [`PROFILE_IDLE_AFTER`]; then, per remaining profile, incremental session folders and
/// `deps`/`.fingerprint`/`build` entries that neither the lease (from `lease_start`) nor the last
/// [`STALE_AFTER`] read or wrote; then, at any age, the outputs with no fingerprint
/// ([`remove_orphaned`]). `now` is injected.
pub fn trim(dir: &Path, lease_start: SystemTime, now: SystemTime) -> Trimmed {
    let mut t = Trimmed::default();
    let stale_cut = lease_start.min(now - STALE_AFTER);
    let profiles = dirs(dir).into_iter().filter(|d| {
        ["deps", ".fingerprint", "build", "incremental"]
            .iter()
            .any(|s| d.join(s).is_dir())
    });
    for profile in profiles {
        if profile_written(&profile) < now - PROFILE_IDLE_AFTER {
            t.idle_profiles += crate::build::size_of(&profile);
            remove_any(&profile);
            continue;
        }
        let sessions = dirs(&profile.join("incremental"))
            .iter()
            .flat_map(|c| children(c))
            .collect();
        t.incremental += remove_untouched(sessions, stale_cut);
        for sub in ["deps", ".fingerprint"] {
            t.stale += remove_untouched(children(&profile.join(sub)), stale_cut);
        }
        // A new-layout package directory is judged unit by unit, not as one entry.
        let units = cargo_layout::split_unit_dirs(&profile);
        let packages: BTreeSet<PathBuf> = units
            .iter()
            .filter_map(|u| u.parent().map(Path::to_path_buf))
            .collect();
        let mut build = children(&profile.join("build"));
        build.retain(|p| !packages.contains(p));
        build.extend(units);
        t.stale += remove_untouched(build, stale_cut);
        t.orphaned += remove_orphaned(&profile);
        for package in &packages {
            // Refused while a unit is left in it.
            let _ = std::fs::remove_dir(package);
        }
    }
    t
}

/// [`evict_budget`]'s paths.
#[cfg(test)]
fn evict_idle_in(
    bases: &[PathBuf],
    budget_bytes: u64,
    size: &dyn Fn(&Path) -> u64,
) -> Vec<PathBuf> {
    evict_budget(bases, budget_bytes, size, &|_| true, &|| false)
        .into_iter()
        .map(|c| c.path)
        .collect()
}

fn is_idle(bases: &[PathBuf], repo: &str, dir: &Path) -> bool {
    let Ok(_alloc) = alloc_lock(bases, repo) else {
        return false;
    };
    // A local, so it drops before the allocation lock does.
    let probe = try_lock(dir);
    probe.is_some()
}

/// Delete idle directories until everything under the bases holds at most `budget_bytes`, one at
/// a time in [`next_victim`]'s order, among those `eligible` names. A live folder is measured but
/// never touched; a directory that is not a folder goes by the age of its newest write unless its
/// lease lock is held or it was written within [`PROFILE_IDLE_AFTER`].
fn evict_budget(
    bases: &[PathBuf],
    budget_bytes: u64,
    size: &dyn Fn(&Path) -> u64,
    eligible: &dyn Fn(&Path) -> bool,
    stop: &dyn Fn() -> bool,
) -> Vec<Candidate> {
    let (slots, strays) = pool::pool_dirs(bases);
    let sized: Vec<(Kind, u64, PathBuf)> = slots
        .into_iter()
        .map(|p| (Kind::Slot, p))
        .chain(strays.into_iter().map(|p| (Kind::Stray, p)))
        .map(|(kind, p)| (kind, size(&p), p))
        .collect();
    let waiting: u64 = bases.iter().flat_map(|b| stuck(b)).map(|c| size(&c)).sum();
    if sized.iter().map(|(_, bytes, _)| bytes).sum::<u64>() + waiting <= budget_bytes {
        return Vec::new();
    }
    let mut folders: Folders = BTreeMap::new();
    // Every folder there is, empty ones too: what another deletion is noticed by.
    let mut seen: Folders = BTreeMap::new();
    let mut fixed = waiting;
    let mut candidates = Vec::new();
    for (kind, bytes, path) in sized {
        let mut c = Candidate {
            path,
            kind,
            bytes,
            age: SystemTime::UNIX_EPOCH,
        };
        if let Some(repo) = c.repo() {
            *seen.entry(repo.to_string()).or_default() += 1;
            // Probed under the allocation lock, so a scanning lease never reads the probe as a holder.
            let idle = is_idle(bases, repo, &c.path);
            // An idle folder holding nothing is not one the repository would miss.
            if !idle || bytes > 0 {
                *folders.entry(repo.to_string()).or_default() += 1;
            }
            if !idle {
                fixed += bytes;
                continue;
            }
        }
        c.age = match kind {
            Kind::Slot => last_used(&c.path),
            Kind::Stray => newest_write(&c.path),
        };
        if !eligible(&c.path) {
            fixed += bytes;
            continue;
        }
        candidates.push(c);
    }
    evict_walk(
        candidates,
        &folders,
        fixed,
        budget_bytes,
        &mut |c| match c.repo() {
            _ if stop() => false,
            // Under both locks: a folder a session takes meanwhile is skipped.
            Some(repo) => {
                let Ok(_alloc) = alloc_lock(bases, repo) else {
                    return false;
                };
                let expected = seen.get(repo).copied().unwrap_or(0);
                // Another eviction took one since the count: this one may now be the last.
                if repo_folders(bases, repo).len() < expected {
                    return false;
                }
                let gone = try_lock(&c.path).is_some_and(|held| discard(&c.path, held));
                if gone {
                    seen.insert(repo.to_string(), expected - 1);
                }
                gone
            }
            // Read at the removal, not before the age scan: a lease or a write may have begun since.
            None => {
                let leased = side(&c.path, "lock").exists() && try_lock(&c.path).is_none();
                if leased || newest_write(&c.path) > SystemTime::now() - PROFILE_IDLE_AFTER {
                    return false;
                }
                remove_any(&c.path);
                let left = std::fs::symlink_metadata(&c.path).is_ok();
                if left {
                    eprintln!("cannot delete idle build directory {}", c.path.display());
                }
                !left
            }
        },
    )
}

/// The registry as [`evict_unregistered`] reads it: the rows of its map, none without a map.
pub fn registered_repos(registry: &crate::repos::Registry) -> Vec<String> {
    if registry.map_present() {
        registry.names()
    } else {
        Vec::new()
    }
}

/// Delete every idle folder of a repository `registered` does not name, and its directory once
/// nothing is left in it. A list without `home` is no list of this box's repositories: nothing is
/// deleted and the refusal is returned.
pub fn evict_unregistered(
    bases: &[PathBuf],
    home: &str,
    registered: &[String],
) -> Result<Vec<Deleted>, String> {
    if !registered.iter().any(|r| r == home) {
        return Err(format!("no build folder is deleted as unregistered: the repository registry {registered:?} does not name the home repository {home:?}, so it cannot be trusted"));
    }
    let gone_repos: BTreeSet<String> = bases
        .iter()
        .flat_map(|b| repo_dirs(b))
        .filter_map(|d| d.file_name()?.to_str().map(str::to_string))
        .filter(|r| {
            let of = r.strip_suffix(BOXED_SUFFIX).unwrap_or(r);
            !registered.iter().any(|n| n == of)
        })
        .collect();
    let mut gone = Vec::new();
    for repo in gone_repos {
        let Ok(_alloc) = alloc_lock(bases, &repo) else {
            continue;
        };
        for dir in repo_folders(bases, &repo) {
            if try_lock(&dir).is_some_and(|held| discard(&dir, held)) {
                gone.push(Deleted {
                    dir,
                    repo: Some(repo.clone()),
                    why: Why::Unregistered,
                });
            }
        }
        // The first base last: it holds the allocation lock.
        for base in bases.iter().rev() {
            let repo_dir = base.join(&repo);
            if slots(&repo_dir).is_empty() && dirs(&repo_dir).is_empty() {
                let _ = std::fs::remove_dir_all(&repo_dir);
            }
        }
    }
    Ok(gone)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Slot,
    Stray,
}

/// One directory under a base that eviction may remove; `age` is when it was last used.
#[derive(Debug, Clone)]
struct Candidate {
    path: PathBuf,
    kind: Kind,
    bytes: u64,
    age: SystemTime,
}

impl Candidate {
    /// The repository whose folder this is; None for a stray.
    fn repo(&self) -> Option<&str> {
        match self.kind {
            Kind::Slot => self.path.parent()?.file_name()?.to_str(),
            Kind::Stray => None,
        }
    }
}

/// Every repository's folder count, leased ones included.
type Folders = BTreeMap<String, usize>;

/// Which of the untried candidates goes next: strays, oldest first; then the least recently used
/// idle folder of the repository with the most idle ones (ties: the one whose oldest is least
/// recently used). While any repository holds two folders, no repository's last one goes.
fn next_victim(left: &[Candidate], folders: &Folders) -> Option<usize> {
    let age = |i: &usize| (left[*i].age, &left[*i].path);
    if let Some(stray) = (0..left.len())
        .filter(|i| left[*i].kind == Kind::Stray)
        .min_by_key(age)
    {
        return Some(stray);
    }
    let spare = folders.values().any(|n| *n > 1);
    let mut idle: BTreeMap<&str, Vec<usize>> = BTreeMap::new();
    for (i, c) in left.iter().enumerate() {
        if let Some(repo) = c.repo() {
            idle.entry(repo).or_default().push(i);
        }
    }
    idle.into_iter()
        .filter(|(repo, _)| !spare || folders.get(*repo).is_some_and(|n| *n > 1))
        .filter_map(|(_, of_repo)| Some((of_repo.len(), of_repo.into_iter().min_by_key(age)?)))
        .max_by(|(a_count, a), (b_count, b)| a_count.cmp(b_count).then_with(|| age(b).cmp(&age(a))))
        .map(|(_, oldest)| oldest)
}

/// Try [`next_victim`]s until the total (`fixed` bytes no candidate holds, plus theirs) is within
/// budget. `remove` tries one removal and says whether it happened; a refused candidate stays
/// counted. Empty directories are never tried. Returns what was removed, in order.
fn evict_walk(
    mut left: Vec<Candidate>,
    folders: &Folders,
    fixed: u64,
    budget_bytes: u64,
    remove: &mut dyn FnMut(&Candidate) -> bool,
) -> Vec<Candidate> {
    let mut folders = folders.clone();
    let mut total: u64 = fixed + left.iter().map(|c| c.bytes).sum::<u64>();
    left.retain(|c| c.bytes > 0);
    let mut gone = Vec::new();
    while total > budget_bytes {
        let Some(i) = next_victim(&left, &folders) else {
            break;
        };
        let c = left.swap_remove(i);
        if remove(&c) {
            total = total.saturating_sub(c.bytes);
            if let Some(n) = c.repo().and_then(|r| folders.get_mut(r)) {
                *n -= 1;
            }
            gone.push(c);
        }
    }
    gone
}

/// One gauge the pool reports.
#[derive(Debug, PartialEq)]
pub struct Sample {
    pub name: &'static str,
    pub value: f64,
    pub labels: Vec<(&'static str, String)>,
}

fn sample(name: &'static str, value: u64, dir: Option<String>) -> Sample {
    Sample {
        name,
        value: value as f64,
        labels: dir.into_iter().map(|d| ("dir", d)).collect(),
    }
}

/// One event per deleted directory.
pub fn eviction_samples(gone: &[Deleted]) -> Vec<Sample> {
    gone.iter()
        .map(|d| {
            let labels = vec![
                ("dir", d.dir.display().to_string()),
                ("repo", d.repo.clone().unwrap_or_default()),
                ("why", d.why_label().to_string()),
            ];
            Sample {
                name: "build_dir_evicted",
                value: 1.0,
                labels,
            }
        })
        .collect()
}

/// One `build_dir_lease` event, and the first build's seconds when one was recorded.
pub fn report_samples(report: &LeaseReport) -> Vec<Sample> {
    let (repo, state) = (
        ("repo", report.repo.clone()),
        ("state", report.state.name().to_string()),
    );
    let labels = vec![
        ("item", report.item.clone()),
        repo.clone(),
        ("folder", report.folder.display().to_string()),
        state.clone(),
        (
            "cause",
            report.state.cause().unwrap_or_default().to_string(),
        ),
        ("inputs", inputs_label(report.state.inputs())),
    ];
    let mut out = vec![Sample {
        name: "build_dir_lease",
        value: 1.0,
        labels,
    }];
    if let Some(secs) = report.first_build_secs {
        out.push(Sample {
            name: "build_dir_first_build_seconds",
            value: secs as f64,
            labels: vec![repo, state],
        });
    }
    out
}

/// Push `samples` as gauges; a failed push is counted by the sink, never returned.
pub fn push(sink: &spira_otel::metrics::MetricsSink, samples: &[Sample]) {
    let at = SystemTime::now();
    let series: Vec<spira_otel::metrics::Series> = samples
        .iter()
        .map(|s| spira_otel::metrics::Series {
            name: s.name.into(),
            value: s.value,
            labels: s
                .labels
                .iter()
                .map(|(k, v)| (k.to_string(), v.clone()))
                .collect(),
            at,
        })
        .collect();
    if !series.is_empty() {
        let _ = sink.try_push_series(&series);
    }
}

/// Push one lease's report: called once, at its release.
pub fn meter_report(report: &LeaseReport) {
    push(
        &crate::process::metrics_sink("build-dir"),
        &report_samples(report),
    );
}

/// The owned build directory a caller's `CARGO_TARGET_DIR` names, when it is one: an absolute
/// directory strictly under one of `bases`. Any other value is ignored, so an inherited override can
/// never redirect a build elsewhere.
pub fn owned(var: Option<std::ffi::OsString>, bases: &[PathBuf]) -> Option<PathBuf> {
    let p = PathBuf::from(var?);
    let ours = p.is_absolute() && p.is_dir() && bases.iter().any(|b| p != *b && p.starts_with(b));
    ours.then_some(p)
}

/// What the clean script writes in the build directory at exit.
const CLEAN_REPORT: &str = ".target-clean-report.json";

/// GB the cleans removed per day, by the script's branch, its cause and its inputs: the build inputs that changed, or why the record was missing.
pub const PANEL_CLEAN_GB_BY_CAUSE: &str =
    "sum by (branch, cause, inputs) (sum_over_time(build_dir_clean_bytes[1d])) / 1e9";
/// GB the cleans removed per day, by mode: lease, release and testenv's unit run.
pub const PANEL_CLEAN_GB_BY_MODE: &str =
    "sum by (mode) (sum_over_time(build_dir_clean_bytes[1d])) / 1e9";

/// Leases per day, by repository and the state each started in.
pub const PANEL_LEASES_BY_REPO_STATE: &str =
    "sum by (repo, state) (sum_over_time(build_dir_lease[1d]))";
/// Leases per day that started on a wiped folder or after a failed clean, by repository, cause and the clean's inputs.
pub const PANEL_WIPES_BY_CAUSE: &str = "sum by (repo, cause, inputs) (sum_over_time(build_dir_lease{state=~\"wiped|clean-failed\"}[1d]))";
/// The median of cargo's time for the lease's first unit-test or release build, by repository.
pub const PANEL_FIRST_BUILD_BY_REPO: &str =
    "max by (repo) (quantile_over_time(0.5, build_dir_first_build_seconds[1d]))";

/// One run of the clean script: `at` is its own clock at exit.
#[derive(Debug, serde::Serialize, serde::Deserialize)]
pub struct CleanReport {
    #[serde(deserialize_with = "utc_stamp", serialize_with = "write_utc_stamp")]
    pub at: SystemTime,
    pub rc: i32,
    pub acts: Vec<CleanAct>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failed: Option<CleanFailure>,
}

/// The step of the clean script that failed, and that step's own error text.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct CleanFailure {
    pub step: String,
    pub error: String,
}

/// The act that says the workspace units were dropped after a failed clean.
const FAILED_CLEAN_BRANCH: &str = "failed-clean";

/// One removal. `bytes` and `files` are None when cargo gave no count.
#[derive(Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct CleanAct {
    pub branch: String,
    pub cause: String,
    pub inputs: Vec<String>,
    pub crates: Vec<String>,
    pub bytes: Option<u64>,
    pub files: Option<u64>,
}

fn write_utc_stamp<S: serde::Serializer>(at: &SystemTime, s: S) -> Result<S::Ok, S::Error> {
    let since = at
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_err(serde::ser::Error::custom)?;
    let seconds = tsd::iso_utc(since.as_secs());
    s.serialize_str(&format!(
        "{}.{:09}Z",
        seconds.trim_end_matches('Z'),
        since.subsec_nanos()
    ))
}

/// `YYYY-MM-DDTHH:MM:SS.<9 digits>Z`, the script's `date -u`.
fn utc_stamp<'de, D: serde::Deserializer<'de>>(d: D) -> Result<SystemTime, D::Error> {
    let text = <String as serde::Deserialize>::deserialize(d)?;
    let parsed = || {
        let (seconds, nanos) = text.strip_suffix('Z')?.split_once('.')?;
        let nanos: u32 = nanos.parse().ok().filter(|_| nanos.len() == 9)?;
        Some(
            SystemTime::UNIX_EPOCH
                + std::time::Duration::new(tsd::parse_ts(&format!("{seconds}Z"))?, nanos),
        )
    };
    parsed().ok_or_else(|| {
        serde::de::Error::custom(format!("not a UTC stamp with nanoseconds: {text}"))
    })
}

/// The report of the last clean of `dir`; None when there is none or it does not parse.
pub fn clean_report(dir: &Path) -> Option<CleanReport> {
    clean_report_at(&dir.join(CLEAN_REPORT))
}

/// [`clean_report`] for a copy of the report kept elsewhere.
pub fn clean_report_at(path: &Path) -> Option<CleanReport> {
    serde_json::from_slice(&std::fs::read(path).ok()?).ok()
}

/// The series one clean reports, one set per act, stamped with the report's time. A clean that
/// removed nothing is one set of zeros under `branch="none"`; an unknown count has no sample.
pub fn clean_series(
    report: &CleanReport,
    dir: &Path,
    mode: &str,
    item: &str,
    repo: Option<&str>,
) -> Vec<spira_otel::metrics::Series> {
    let none = CleanAct {
        branch: "none".into(),
        cause: String::new(),
        inputs: Vec::new(),
        crates: Vec::new(),
        bytes: Some(0),
        files: Some(0),
    };
    let acts = if report.acts.is_empty() {
        std::slice::from_ref(&none)
    } else {
        report.acts.as_slice()
    };
    let mut out = Vec::new();
    for act in acts {
        let labels: Vec<(String, String)> = [
            ("dir", dir.display().to_string()),
            ("item", item.into()),
            ("repo", repo.unwrap_or_default().into()),
            ("mode", mode.into()),
            ("branch", act.branch.clone()),
            ("cause", act.cause.clone()),
            ("inputs", inputs_label(&act.inputs)),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_string(), v))
        .collect();
        let mut push = |name: &str, value: u64, labels: Vec<(String, String)>| {
            out.push(spira_otel::metrics::Series {
                name: name.into(),
                value: value as f64,
                labels,
                at: report.at,
            });
        };
        if let Some(bytes) = act.bytes {
            push("build_dir_clean_bytes", bytes, labels.clone());
        }
        if let Some(files) = act.files {
            push("build_dir_clean_files", files, labels.clone());
        }
        let mut named = labels;
        named.push(("crates".to_string(), act.crates.join(" ")));
        push("build_dir_clean_crates", act.crates.len() as u64, named);
    }
    out
}

pub const BUILT_RECORD: &str = ".unit-tests-built-manifest";
/// Written before a lease's clean hashes anything: its mtime is the time [`repoint`] gives.
const CLEAN_BEGAN: &str = ".unit-tests-clean-began";
/// Where [`BUILT_RECORD`] waits while [`repoint`] judges the units it describes.
const BUILT_UNJUDGED: &str = ".unit-tests-built-unjudged";
pub const BUILT_STAMP: &str = ".unit-tests-built-stamp";
/// When a release last judged which checkout compiled each unit. It travels with the units.
pub const BUILT_RELEASED: &str = ".target-clean-released";
/// In a unit's fingerprint directory: the mount a sandboxed build saw its tree at, then that
/// tree. [`CLEAN_SCRIPT`] reads it, for the compile it is not older than.
const COMPILED_AT_MOUNT: &str = "compiled-at-mount";
const MOUNT_BEGAN: &str = ".target-clean-mount-began";

/// The time on `dir`'s filesystem before a build in it, for [`note_mounted_units`].
pub fn build_began(dir: &Path) -> std::io::Result<SystemTime> {
    std::fs::create_dir_all(dir)?;
    std::fs::write(dir.join(MOUNT_BEGAN), "")?;
    std::fs::metadata(dir.join(MOUNT_BEGAN))?.modified()
}

/// Record on each unit of `dir` compiled since `began` that the `mount` its outputs name is
/// `tree`: without it a release takes the unit for another checkout's.
pub fn note_mounted_units(
    dir: &Path,
    began: SystemTime,
    mount: &Path,
    tree: &Path,
) -> std::io::Result<()> {
    let tree = tree.canonicalize()?;
    let mark = format!("{}\n{}\n", mount.display(), tree.display());
    for unit in cargo_layout::folder_units(dir) {
        let at = unit.fingerprint.join("invoked.timestamp");
        let compiled = std::fs::metadata(at).and_then(|m| m.modified());
        if compiled.is_ok_and(|at| at >= began) {
            std::fs::write(unit.fingerprint.join(COMPILED_AT_MOUNT), &mark)?;
        }
    }
    Ok(())
}

/// Why [`BUILT_RECORD`] is gone; [`CLEAN_SCRIPT`] reads it into a `missing-record` act's inputs.
const BUILT_GONE: &str = ".unit-tests-built-gone";

/// Run the shared selective clean (`script`, [`CLEAN_SCRIPT`]) for the tree at `root` against
/// the build directory `dir`: only the workspace crates whose bytes differ from the tree the
/// directory was last made consistent with are cleaned, and `root`'s manifest is recorded.
/// `release` (a lease's end) also cleans every crate with a file modified since the record. Any
/// other run then re-points the units left at `root` ([`repoint`]). `path` is the PATH cargo is
/// found on. Ok(the script's output) or Err(why).
/// `who` and `repo` are the lease's own: what the clean removed is pushed to the metrics store
/// under them, from the script's report.
pub fn clean(
    script: &Path,
    root: &Path,
    dir: &Path,
    path: &str,
    release: bool,
    who: &str,
    repo: Option<&str>,
) -> Result<String, String> {
    // A script that never starts writes nothing: an earlier run's report must not be pushed again.
    let _ = std::fs::remove_file(dir.join(CLEAN_REPORT));
    let before = (!release && root.join("Cargo.toml").is_file()).then(|| before_clean(dir));
    let mut r = run_clean(script, root, dir, path, release, CLEAN_DEADLINE_SECS);
    if let (Some(before), true) = (before, r.is_ok()) {
        if let Err(e) = repoint_after_clean(root, dir, before) {
            r = Err(e);
        }
    }
    if let Some(report) = clean_report(dir) {
        let series = clean_series(
            &report,
            dir,
            if release { "release" } else { "lease" },
            who,
            repo,
        );
        let _ = crate::process::metrics_sink("build-dir").try_push_series(&series);
    }
    if release && r.is_err() {
        let _ = std::fs::remove_file(dir.join(BUILT_RECORD));
        let _ = std::fs::remove_file(dir.join(BUILT_STAMP));
        let _ = std::fs::write(dir.join(BUILT_GONE), "release-clean-failed\n");
    }
    r
}

/// The record as the clean found it, and the time on the filesystem's clock before it ran.
fn before_clean(dir: &Path) -> (String, Option<SystemTime>) {
    let record = std::fs::read_to_string(dir.join(BUILT_RECORD)).unwrap_or_default();
    let began = std::fs::create_dir_all(dir)
        .and_then(|()| std::fs::write(dir.join(CLEAN_BEGAN), ""))
        .and_then(|()| std::fs::metadata(dir.join(CLEAN_BEGAN))?.modified());
    (record, began.ok())
}

/// [`repoint::repoint`] over the folder, adding what it removed to the clean's report.
fn repoint_after_clean(
    root: &Path,
    dir: &Path,
    (record, began): (String, Option<SystemTime>),
) -> Result<(), String> {
    // No report is a tree that is no cargo workspace: there is nothing to judge.
    let Some(mut report) = clean_report(dir) else {
        return Ok(());
    };
    let members = members(root);
    if members.is_empty() {
        return Ok(());
    }
    let judged = (|| {
        // Until every unit is judged no record vouches for them: an error or a death here leaves
        // the next lease to clean the workspace.
        let aside = match std::fs::rename(dir.join(BUILT_RECORD), dir.join(BUILT_UNJUDGED)) {
            Ok(()) => true,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
            Err(e) => return Err(format!("cannot set the record aside: {e}")),
        };
        if aside {
            std::fs::write(dir.join(BUILT_GONE), "repoint-unfinished\n")
                .map_err(|e| format!("cannot say why the record is aside: {e}"))?;
        }
        let root = root.canonicalize().map_err(|e| e.to_string())?;
        let dir = dir.canonicalize().map_err(|e| e.to_string())?;
        let began = began.ok_or("cannot tell when the clean began")?;
        let units = cargo_layout::folder_units(&dir);
        let record = repoint::read_record(&record);
        let removed = repoint::repoint(&root, &dir, &units, &members, record, began)?;
        if aside {
            std::fs::rename(dir.join(BUILT_UNJUDGED), dir.join(BUILT_RECORD))
                .and_then(|()| std::fs::remove_file(dir.join(BUILT_GONE)))
                .map_err(|e| format!("cannot restore the record: {e}"))?;
        }
        Ok::<_, String>(removed)
    })();
    let result = match judged {
        Ok(removed) => {
            if !removed.crates.is_empty() {
                report.acts.push(CleanAct {
                    branch: "unmatched-units".into(),
                    cause: "not-shown-to-match".into(),
                    inputs: Vec::new(),
                    crates: removed.crates.into_iter().collect(),
                    bytes: Some(removed.bytes),
                    files: Some(removed.files),
                });
            }
            Ok(())
        }
        Err(e) => {
            report.rc = 2;
            report.failed = Some(CleanFailure {
                step: "repoint".into(),
                error: e.clone(),
            });
            Err(e)
        }
    };
    if let Ok(bytes) = serde_json::to_vec(&report) {
        let _ = std::fs::write(dir.join(CLEAN_REPORT), bytes);
    }
    result
}

fn run_clean(
    script: &Path,
    root: &Path,
    dir: &Path,
    path: &str,
    release: bool,
    deadline: &str,
) -> Result<String, String> {
    // A whole-workspace `cargo clean` of a large target is slow: bounded by a deadline of its own.
    let mut cmd = crate::bounded::bounded_for("bash", deadline);
    cmd.arg(script);
    if release {
        cmd.arg("--release");
    }
    let out = cmd
        .arg(root)
        .current_dir(root)
        .env("CARGO_TARGET_DIR", dir)
        .env("PATH", path)
        .stdin(std::process::Stdio::null())
        .output()
        .map_err(|e| format!("cannot run {}: {e}", script.display()))?;
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    if out.status.success() {
        return Ok(text);
    }
    let said = format!(
        "{} exited {}: {}",
        script.display(),
        out.status,
        text.trim()
    );
    if clean_report(dir).is_none_or(|r| r.failed.is_none()) {
        let step = if out.status.code() == Some(124) {
            "deadline"
        } else {
            "no-report"
        };
        let acts = clean_report(dir).map(|r| r.acts).unwrap_or_default();
        let report = CleanReport {
            at: SystemTime::now(),
            rc: out.status.code().unwrap_or(-1),
            acts,
            failed: Some(CleanFailure {
                step: step.into(),
                error: said.clone(),
            }),
        };
        if let Ok(bytes) = serde_json::to_vec(&report) {
            let _ = std::fs::write(dir.join(CLEAN_REPORT), bytes);
        }
    }
    Err(said)
}

/// The names of the packages the workspace at `root` lists as members.
fn member_names(root: &Path) -> Vec<String> {
    members(root).into_iter().map(|m| m.name).collect()
}

/// The packages the workspace at `root` lists as members.
fn members(root: &Path) -> Vec<repoint::Member> {
    let read = |p: PathBuf| std::fs::read_to_string(p).ok()?.parse::<toml::Table>().ok();
    let Some(manifest) = read(root.join("Cargo.toml")) else {
        return Vec::new();
    };
    let dirs = crate::reach::disk_members(root, &manifest).unwrap_or_default();
    dirs.into_iter()
        .filter_map(|d| {
            let name = read(root.join(&d).join("Cargo.toml"))
                .and_then(|t| t.get("package")?.get("name")?.as_str().map(str::to_string))?;
            Some(repoint::Member {
                dir: PathBuf::from(d),
                name,
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    /// A lease of the one repository most tests build, under a ceiling none of them reaches.
    fn lease(bases: &[PathBuf], who: &str) -> Result<Lease, LeaseError> {
        lease_for(bases, who, "spira", 64, HolderKind::Hand)
    }

    fn lease_in(bases: &[PathBuf], who: &str, repo: &str) -> Lease {
        lease_for(bases, who, repo, 64, HolderKind::Hand).unwrap()
    }

    fn set_last_used(dir: &Path, secs: u64) {
        let mut r = read_record(dir).unwrap();
        r.last_used = SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(secs);
        write_record(dir, &r);
        if side(dir, "live").exists() {
            return;
        }
        unmark(&Index::read(dir.parent().unwrap()), dir);
        mark_idle(dir, r.last_used);
    }

    fn fill(p: &Path, kib: usize) {
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, vec![1u8; kib * 1024]).unwrap();
    }

    fn touch(p: &Path, accessed_ago: u64, modified_ago: u64) {
        touch_from(SystemTime::now(), p, accessed_ago, modified_ago);
    }

    /// A fixed instant: a test that hands `trim` this as its now reads no real clock.
    fn epoch_now() -> SystemTime {
        SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000)
    }

    fn touch_from(now: SystemTime, p: &Path, accessed_ago: u64, modified_ago: u64) {
        fill(p, 1);
        let ago = |s: u64| now - std::time::Duration::from_secs(s);
        let times = std::fs::FileTimes::new()
            .set_accessed(ago(accessed_ago))
            .set_modified(ago(modified_ago));
        std::fs::File::options()
            .write(true)
            .open(p)
            .unwrap()
            .set_times(times)
            .unwrap();
    }

    const H: u64 = 3600;

    #[test_id(taihmvp)]
    #[test]
    fn trim_drops_incremental_session_folders_the_lease_did_not_touch_and_a_day_old() {
        let now = epoch_now();
        let d = testkit::TempDir::new("bdir-trim-inc");
        let inc = d.path().join("debug/incremental/crate_a-1");
        touch_from(now, &inc.join("s-old/dep-graph.bin"), 30 * H, 30 * H);
        touch_from(now, &inc.join("s-fresh/dep-graph.bin"), 30 * H, 30 * H);
        touch_from(now, &inc.join("s-read/dep-graph.bin"), 30 * H, 30 * H);
        touch_from(now, &inc.join("s-recent/dep-graph.bin"), 2 * H, 2 * H);
        touch_from(now, &d.path().join("debug/deps/anchor"), 0, 0);
        let lease_start = now - std::time::Duration::from_secs(5 * H);
        touch_from(now, &inc.join("s-fresh/query-cache.bin"), 30 * H, H);
        touch_from(now, &inc.join("s-read/query-cache.bin"), H, 30 * H);
        let t = trim(d.path(), lease_start, now);
        assert!(
            !inc.join("s-old").exists(),
            "untouched in the lease and over 24 hours old goes"
        );
        assert!(inc.join("s-fresh").exists(), "written in the lease stays");
        assert!(inc.join("s-read").exists(), "read in the lease stays");
        assert!(
            inc.join("s-recent").exists(),
            "untouched but under 24 hours old stays"
        );
        assert!(
            t.incremental > 0 && t.stale == 0 && t.idle_profiles == 0 && t.bytes() == t.incremental,
            "{t:?}"
        );
    }

    #[test_id(tmdikj5)]
    #[test]
    fn trim_drops_deps_fingerprint_and_build_entries_untouched_in_the_lease_and_a_day_old() {
        let now = epoch_now();
        let d = testkit::TempDir::new("bdir-trim-deps");
        let p = d.path().join("debug");
        touch_from(now, &p.join("anchor"), 0, 0);
        for sub in [
            "deps/old.rlib",
            ".fingerprint/old-1/lib-old",
            "build/old-1/out",
        ] {
            touch_from(now, &p.join(sub), 30 * H, 30 * H);
        }
        touch_from(now, &p.join("deps/used.rlib"), H, 30 * H);
        touch_from(now, &p.join("deps/written.rlib"), 30 * H, H);
        touch_from(now, &p.join("deps/newish.rlib"), 3 * H, 3 * H);
        let lease_start = now - std::time::Duration::from_secs(5 * H);
        let t = trim(d.path(), lease_start, now);
        for gone in ["deps/old.rlib", ".fingerprint/old-1", "build/old-1"] {
            assert!(!p.join(gone).exists(), "{gone}");
        }
        for kept in ["deps/used.rlib", "deps/written.rlib", "deps/newish.rlib"] {
            assert!(p.join(kept).exists(), "{kept}");
        }
        assert!(t.stale > 0 && t.incremental == 0, "{t:?}");
    }

    #[test_id(tjay0sr)]
    #[test]
    fn trimming_drops_the_outputs_of_units_whose_fingerprint_is_gone() {
        let d = testkit::TempDir::new("bdir-release-orphans");
        let base = d.path().join("base");
        let l = lease(std::slice::from_ref(&base), "sp-a").unwrap();
        let p = l.dir().join("debug");
        let (live, gone) = ("00000000000000aa", "00000000000000bb");
        touch(&p.join(format!(".fingerprint/ours-{live}/lib-ours")), 0, 0);
        let outputs = |hash: &str| {
            [
                "libours-H.rlib",
                "libours-H.rmeta",
                "ours-H",
                "ours-H.d",
                "ours-H.ours.0a1b-cgu.0.rcgu.dwo",
            ]
            .map(|n| p.join("deps").join(n.replace('H', hash)))
        };
        for f in outputs(live).iter().chain(&outputs(gone)) {
            touch(f, 0, 0);
        }
        let unhashed = ["deps/libplugin.so", "deps/odd-name.d"].map(|n| p.join(n));
        unhashed.iter().for_each(|f| touch(f, 0, 0));
        let t = trim(l.dir(), l.started(), SystemTime::now());
        for f in outputs(gone) {
            assert!(!f.exists(), "no later build can reuse {}", f.display());
        }
        for f in outputs(live).iter().chain(&unhashed) {
            assert!(f.exists(), "{} must stay", f.display());
        }
        assert!(t.orphaned > 0, "{t:?}");
    }

    #[test_id(tnl7t3k)]
    #[test]
    fn in_cargos_new_layout_the_trim_judges_each_unit_and_drops_one_with_no_fingerprint() {
        let now = epoch_now();
        let d = testkit::TempDir::new("bdir-trim-split");
        let p = d.path().join("debug");
        let unit = |name: &str, hash: &str| p.join(format!("build/{name}/{hash:0>16}"));
        let (old, used, sole, bare) = (
            unit("a", "1"),
            unit("a", "2"),
            unit("b", "3"),
            unit("c", "4"),
        );
        for u in [&old, &sole] {
            touch_from(now, &u.join("fingerprint/dep-lib"), 30 * H, 30 * H);
        }
        touch_from(now, &used.join("fingerprint/dep-lib"), H, H);
        touch_from(now, &bare.join("out/libc.rlib"), H, H);
        // Later than every folder's own stamp, so only the file can say it.
        let later = SystemTime::now() + std::time::Duration::from_secs(100 * H);
        touch_from(later, &used.join("fingerprint/dep-lib"), 0, 0);
        assert_eq!(profile_written(&p), later);
        let t = trim(d.path(), now - std::time::Duration::from_secs(5 * H), now);
        assert!(
            !old.exists() && used.exists(),
            "judged by unit, not by package"
        );
        assert!(!p.join("build/b").exists(), "an emptied package goes");
        assert!(!bare.exists() && t.stale > 0 && t.orphaned > 0, "{t:?}");
    }

    #[test_id(tnl2c8s)]
    #[test]
    fn the_clean_drops_new_layout_units_for_changed_bytes_and_another_checkouts_outputs() {
        let d = testkit::TempDir::new("bdir-clean-split");
        let (tree, dir) = (d.path().join("tree"), d.path().join("target"));
        let put = |at: PathBuf, text: &str| {
            std::fs::create_dir_all(at.parent().unwrap()).unwrap();
            std::fs::write(at, text).unwrap();
        };
        put(
            tree.join("Cargo.toml"),
            "[workspace]\nmembers = [\"a\", \"b\", \"a-b\"]\n",
        );
        for name in ["a", "b", "a-b"] {
            put(
                tree.join(name).join("Cargo.toml"),
                &format!("[package]\nname = \"{name}\"\nversion = \"0.1.0\"\n"),
            );
            put(tree.join(name).join("src/lib.rs"), "");
        }
        put(tree.join("shared.txt"), "1");
        let unit = |name: &str| dir.join(format!("debug/build/{name}/00000000000000{name}0"));
        let units = || {
            for name in ["a", "b"] {
                // Cargo's encoded dep-info naming no file and no variable.
                std::fs::create_dir_all(unit(name).join("fingerprint")).unwrap();
                let mut bytes = vec![1, 0, 0, 0, 0xff, 1];
                bytes.extend([0; 8]);
                std::fs::write(unit(name).join("fingerprint/dep-lib"), bytes).unwrap();
                put(
                    unit(name).join(format!("out/{name}.d")),
                    &format!("x: {name}/src/lib.rs\n"),
                );
                put(unit(name).join("fingerprint/invoked.timestamp"), "");
            }
            put(unit("b").join("out/b.d"), "x: b/src/lib.rs shared.txt\n");
        };
        let script = testkit::manifest_dir().join("../spira/target-clean.sh");
        let path = std::env::var("PATH").unwrap_or_default();
        let run = |release: bool| {
            clean(&script, &tree, &dir, &path, release, "t", None).unwrap();
        };
        let left = || [unit("a").exists(), unit("b").exists()];
        // a's name is a prefix of this one's.
        let sibling = dir.join("debug/.fingerprint/a-b-00000000000000ab");
        let stamp = || {
            let file = std::fs::File::create(dir.join(BUILT_STAMP)).unwrap();
            file.set_modified(SystemTime::now()).unwrap();
        };
        run(false);
        units();
        stamp();
        // The record now names what b's dep-info names.
        run(false);
        units();
        std::fs::create_dir_all(&sibling).unwrap();
        stamp();
        run(false);
        stamp();
        assert_eq!(left(), [true, true], "nothing changed");
        std::fs::write(tree.join("a/src/lib.rs"), "// changed").unwrap();
        run(false);
        assert_eq!(left(), [false, true]);
        assert!(sibling.is_dir(), "cleaning a took a-b's unit");
        std::fs::write(tree.join("shared.txt"), "2").unwrap();
        run(false);
        assert_eq!(left(), [false, false], "named only by b's dep-info");
        run(true);
        units();
        put(unit("a").join("out/liba.rlib"), "elsewhere/a/src/lib.rs");
        run(true);
        assert_eq!(left(), [false, true], "another checkout compiled a");
    }

    #[test_id(t56sjoh)]
    #[test]
    fn trim_removes_no_output_as_orphaned_when_the_fingerprints_cannot_be_listed() {
        let d = testkit::TempDir::new("bdir-trim-no-fp");
        let out = d.path().join("debug/deps/libours-00000000000000bb.rlib");
        touch(&out, 0, 0);
        let t = trim(d.path(), SystemTime::now(), SystemTime::now());
        assert!(out.exists(), "an unlisted .fingerprint is not an empty one");
        assert_eq!(t.orphaned, 0, "{t:?}");
    }

    #[test_id(ty9ixba)]
    #[test]
    fn trim_drops_a_profile_nothing_wrote_in_six_hours_and_keeps_a_fresh_one() {
        let now = epoch_now();
        let d = testkit::TempDir::new("bdir-trim-profile");
        touch_from(now, &d.path().join("unittest/deps/x"), 8 * H, 8 * H);
        touch_from(now, &d.path().join("debug/deps/y"), 8 * H, 2 * H);
        touch_from(
            now,
            &d.path().join(".unit-tests-built-manifest"),
            8 * H,
            8 * H,
        );
        touch_from(now, &d.path().join("scratch/note"), 8 * H, 8 * H);
        let t = trim(d.path(), now, now);
        assert!(
            !d.path().join("unittest").exists(),
            "idle over 6 hours goes"
        );
        assert!(
            d.path().join("debug/deps/y").exists(),
            "written within 6 hours stays"
        );
        assert!(
            d.path().join(".unit-tests-built-manifest").exists(),
            "files beside the profiles are not profiles"
        );
        assert!(
            d.path().join("scratch/note").exists(),
            "a directory that is no profile is not trimmed"
        );
        assert!(t.idle_profiles > 0, "{t:?}");
    }

    #[test_id(twym2l8)]
    #[test]
    fn trim_drops_an_idle_profile_even_if_the_lease_only_read_it() {
        let d = testkit::TempDir::new("bdir-trim-read-profile");
        touch(&d.path().join("unittest/deps/x"), 0, 8 * H);
        trim(
            d.path(),
            SystemTime::now() - std::time::Duration::from_secs(H),
            SystemTime::now(),
        );
        assert!(
            !d.path().join("unittest").exists(),
            "the idle test is on writes: a read does not keep a profile"
        );
    }

    #[test_id(t50qbqp)]
    #[test]
    fn trim_keeps_what_a_lease_older_than_a_day_touched() {
        let d = testkit::TempDir::new("bdir-trim-cut");
        let p = d.path().join("debug");
        touch(&p.join("anchor"), 0, 0);
        touch(&p.join("deps/in_lease.rlib"), 30 * H, 30 * H);
        touch(&p.join("deps/before_lease.rlib"), 60 * H, 60 * H);
        let lease_start = SystemTime::now() - std::time::Duration::from_secs(40 * H);
        trim(d.path(), lease_start, SystemTime::now());
        assert!(
            p.join("deps/in_lease.rlib").exists(),
            "touched after the lease began stays, though over 24 hours old"
        );
        assert!(!p.join("deps/before_lease.rlib").exists());
    }

    #[test_id(twlh7hs)]
    #[test]
    fn a_second_lease_while_one_is_live_never_touches_the_live_directory() {
        let held = |p: &Path| u64::from(holds_anything(p)) * 100;
        let d = testkit::TempDir::new("bdir-live");
        let base = d.path().join("base");
        let a = lease(std::slice::from_ref(&base), "sp-a").expect("first lease");
        fill(&a.dir().join("debug/deps/liba.rlib"), 64);
        let b = lease(std::slice::from_ref(&base), "sp-b").expect("second lease");
        assert_ne!(
            a.dir(),
            b.dir(),
            "a live directory is never handed out twice"
        );
        assert!(a.dir().join("debug/deps/liba.rlib").exists());
        assert!(
            evict_idle_in(std::slice::from_ref(&base), 0, &held).is_empty(),
            "nothing idle: a budget of zero removes nothing live"
        );
        assert!(
            a.dir().join("debug/deps/liba.rlib").exists(),
            "the live directory is untouched under budget pressure"
        );
    }

    #[test_id(tdcauzu)]
    #[test]
    fn a_lease_writes_its_holder_and_a_release_removes_it() {
        let d = testkit::TempDir::new("bdir-holder");
        let bases = vec![d.path().join("base")];
        let mut l = lease_for(&bases, "sp-abc", "spira", 64, HolderKind::Dwarf).unwrap();
        let tree = d.path().join("tree");
        l.note_tree_path(&tree);
        let dir = l.dir().to_path_buf();
        let own = cgroup_of_pid("self");
        let want = HolderRecord {
            kind: HolderKind::Dwarf,
            cgroup: own.clone(),
            tree: tree.display().to_string(),
        };
        assert_eq!(
            serde_json::from_slice::<HolderRecord>(&std::fs::read(side(&dir, "holder")).unwrap())
                .unwrap(),
            want
        );
        assert_eq!(
            held(&bases),
            [HeldLease {
                kind: HolderKind::Dwarf,
                who: "sp-abc".into(),
                repo: "spira".into(),
                tree: want.tree.clone(),
                dir: dir.clone(),
                cgroup: own
            }]
        );
        l.release();
        assert!(!side(&dir, "holder").exists());
        assert_eq!(held(&bases), []);
    }

    #[test_id(t8mixdo)]
    #[test]
    fn a_lease_names_the_cgroup_of_the_pid_it_is_held_for() {
        let d = testkit::TempDir::new("bdir-holder-pid");
        let bases = vec![d.path().join("base")];
        let mut l = lease_for(&bases, "hand-1", "spira", 64, HolderKind::Hand).unwrap();
        l.note_holder_pid(std::process::id() as i32);
        let rec: HolderRecord =
            serde_json::from_slice(&std::fs::read(side(l.dir(), "holder")).unwrap()).unwrap();
        assert_eq!(
            (rec.kind, rec.cgroup),
            (HolderKind::Hand, cgroup_of_pid("self"))
        );
    }

    #[test_id(t53fx6v)]
    #[test]
    fn lease_dir_takes_an_idle_named_slot_and_a_released_one_is_lockable_again() {
        let d = testkit::TempDir::new("bdir-lease-dir");
        let bases = vec![d.path().join("base")];
        let first = lease(&bases, "builder").unwrap();
        let dir = first.dir().to_path_buf();
        first.release();
        let got = lease_dir(
            &bases,
            &dir,
            "gate",
            HolderKind::Gate,
            "builder",
            std::time::Duration::ZERO,
        )
        .unwrap()
        .expect("idle slot is leased");
        assert_eq!(got.dir(), dir);
        assert!(got.reused);
        got.release();
        assert!(lease_dir(
            &bases,
            &dir,
            "gate",
            HolderKind::Gate,
            "builder",
            std::time::Duration::ZERO
        )
        .unwrap()
        .is_ok());
    }

    /// Run `f` while a forked child, not yet exec'd, shares every open file description.
    fn beside_a_forked_child<T>(f: impl FnOnce() -> T) -> T {
        // SAFETY: the child calls only the async-signal-safe prctl, pause and _exit.
        let child = unsafe { libc::fork() };
        if child == 0 {
            // SAFETY: as above.
            unsafe {
                spira_provider_sdk::host::die_with_parent();
                libc::pause();
                libc::_exit(0);
            }
        }
        assert!(child > 0, "fork failed");
        let got = f();
        // SAFETY: `child` is our own unreaped child.
        unsafe {
            libc::kill(child, libc::SIGKILL);
            libc::waitpid(child, std::ptr::null_mut(), 0);
        }
        got
    }

    /// Whether a slot given up by `give_up` is leasable beside a forked child.
    fn lockable_beside_a_forked_child(tag: &str, give_up: fn(Lease)) -> Result<(), Refused> {
        let d = testkit::TempDir::new(tag);
        let bases = vec![d.path().join("base")];
        let l = lease(&bases, "builder").unwrap();
        let dir = l.dir().to_path_buf();
        beside_a_forked_child(|| {
            give_up(l);
            lease_dir(
                &bases,
                &dir,
                "probe",
                HolderKind::Gate,
                "",
                std::time::Duration::ZERO,
            )
            .unwrap()
            .map(drop)
        })
    }

    #[test_id(tam523y)]
    #[test]
    fn a_released_lease_is_lockable_while_a_forked_child_still_shares_its_lock() {
        let got = lockable_beside_a_forked_child("bdir-fork-release", |l| {
            l.release();
        });
        assert_eq!(got, Ok(()));
    }

    #[test_id(t30qgon)]
    #[test]
    fn a_dropped_lease_is_lockable_while_a_forked_child_still_shares_its_lock() {
        assert_eq!(
            lockable_beside_a_forked_child("bdir-fork-drop", drop),
            Ok(())
        );
    }

    #[test_id(t97w6tc)]
    #[test]
    fn a_dropped_slot_lock_is_lockable_while_a_forked_child_still_shares_it() {
        let d = testkit::TempDir::new("bdir-fork-slot-lock");
        let bases = vec![d.path().join("base")];
        let l = lease(&bases, "builder").unwrap();
        let dir = l.dir().to_path_buf();
        l.release();
        let g = try_lock(&dir).unwrap();
        let relocked = beside_a_forked_child(|| {
            drop(g);
            try_lock(&dir).is_some()
        });
        assert!(
            relocked,
            "a dropped slot lock is still held by the forked child"
        );
    }

    #[test_id(t0ujgqv)]
    #[test]
    fn lease_dir_gives_up_on_a_held_slot_and_takes_it_once_its_holder_releases() {
        let d = testkit::TempDir::new("bdir-lease-dir-held");
        let bases = vec![d.path().join("base")];
        let held = lease(&bases, "builder").unwrap();
        let dir = held.dir().to_path_buf();
        assert!(lease_dir(
            &bases,
            &dir,
            "gate",
            HolderKind::Gate,
            "builder",
            std::time::Duration::ZERO
        )
        .unwrap()
        .is_err());
        assert!(
            lease_dir(
                &bases,
                &dir,
                "gate",
                HolderKind::Gate,
                "builder",
                std::time::Duration::from_millis(150)
            )
            .unwrap()
            .is_err(),
            "held for the whole wait"
        );
        let waiter = {
            let (b, d) = (bases.clone(), dir.clone());
            std::thread::spawn(move || {
                lease_dir(
                    &b,
                    &d,
                    "gate",
                    HolderKind::Gate,
                    "builder",
                    std::time::Duration::from_secs(10),
                )
                .unwrap()
                .is_ok()
            })
        };
        held.release();
        assert!(
            waiter.join().unwrap(),
            "the waiter took the slot once its holder released"
        );
    }

    #[test_id(tw9mfua)]
    #[test]
    fn a_slot_whose_gate_reservation_expired_is_leased_after_an_older_warm_one_and_the_take_clears_it(
    ) {
        let d = testkit::TempDir::new("bdir-reserved");
        let bases = vec![d.path().join("base")];
        let (one, two) = (lease(&bases, "a").unwrap(), lease(&bases, "b").unwrap());
        let (d1, d2) = (one.dir().to_path_buf(), two.dir().to_path_buf());
        fill(&d1.join("x"), 8);
        fill(&d2.join("x"), 8);
        two.release();
        one.release_reserved("sp-a").unwrap();
        set_last_used(&d2, 1);
        let got = lease(&bases, "c").unwrap();
        assert_eq!(got.dir(), d2);
        assert!(side(&d1, "gate").exists());
        drop(got);
        let got = lease(&bases, "c").unwrap();
        assert_eq!(got.dir(), d2, "still idle and unreserved");
        let _held = got;
        age_reservation(&d1, RESERVATION_HOLDS);
        let only = lease(&bases, "d").unwrap();
        assert_eq!(
            only.dir(),
            d1,
            "an expired reservation is taken when nothing else is idle"
        );
        assert!(!side(&d1, "gate").exists());
    }

    fn age_reservation(dir: &Path, by: std::time::Duration) {
        std::fs::File::options()
            .write(true)
            .open(side(dir, "gate"))
            .unwrap()
            .set_modified(SystemTime::now() - by)
            .unwrap();
    }

    #[test_id(t5vloya)]
    #[test]
    fn a_lease_makes_a_new_folder_rather_than_take_one_just_reserved_for_a_gate() {
        let d = testkit::TempDir::new("bdir-reserved-only");
        let bases = vec![d.path().join("base")];
        let one = lease(&bases, "a").unwrap();
        let dir = one.dir().to_path_buf();
        fill(&dir.join("x"), 8);
        one.release_reserved("sp-a").unwrap();
        let got = lease(&bases, "b").unwrap();
        assert_ne!(got.dir(), dir);
        assert!(side(&dir, "gate").exists());
        got.release();
        let gone = delete_surplus(&bases, "spira");
        assert!(
            gone.is_empty() && dir.join("x").exists(),
            "a reserved folder is not cut as surplus: {gone:?}"
        );
    }

    #[test_id(tkjsqrr)]
    #[test]
    fn an_empty_unreserved_slot_is_leased_before_a_warm_reserved_one() {
        let d = testkit::TempDir::new("bdir-reserved-empty");
        let bases = vec![d.path().join("base")];
        let (one, two) = (lease(&bases, "a").unwrap(), lease(&bases, "b").unwrap());
        let (d1, d2) = (one.dir().to_path_buf(), two.dir().to_path_buf());
        fill(&d1.join("x"), 8);
        two.release();
        one.release_reserved("sp-a").unwrap();
        assert_eq!(lease(&bases, "c").unwrap().dir(), d2);
    }

    #[test_id(tztffqp)]
    #[test]
    fn a_reservation_that_cannot_be_written_is_returned_and_the_slot_is_still_released() {
        for blocked in [true, false] {
            let d = testkit::TempDir::new("bdir-reserve-write");
            let bases = vec![d.path().join("base")];
            let one = lease(&bases, "a").unwrap();
            let dir = one.dir().to_path_buf();
            if blocked {
                std::fs::create_dir(side(&dir, "gate")).unwrap();
            }
            let written = one.release_reserved("sp-a");
            assert_eq!(written.is_err(), blocked, "{written:?}");
            if !blocked {
                assert_eq!(std::fs::read_to_string(side(&dir, "gate")).unwrap(), "sp-a");
            }
            assert!(
                lease_dir(
                    &bases,
                    &dir,
                    "gate",
                    HolderKind::Gate,
                    "",
                    std::time::Duration::ZERO
                )
                .unwrap()
                .is_ok(),
                "the slot is released"
            );
        }
    }

    #[test_id(tplace2)]
    #[test]
    fn lease_dir_refuses_a_slot_held_by_another_session_at_once() {
        let d = testkit::TempDir::new("bdir-not-owner");
        let bases = vec![d.path().join("base")];
        let held = lease(&bases, "sp-b").unwrap();
        let (b, dir) = (bases.clone(), held.dir().to_path_buf());
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            tx.send(
                lease_dir(
                    &b,
                    &dir,
                    "gate",
                    HolderKind::Gate,
                    "sp-a",
                    std::time::Duration::from_secs(3600),
                )
                .unwrap()
                .err(),
            )
        });
        // clock-safe: the cap only bounds a wait for the refusal, which arrives at once
        let refused = rx
            .recv_timeout(std::time::Duration::from_secs(30))
            .expect("a slot another session holds is refused without waiting");
        assert_eq!(
            refused,
            Some(Refused::Held {
                holder: "sp-b".into()
            })
        );
    }

    #[test_id(tplace3)]
    #[test]
    fn evicting_a_reserved_idle_slot_removes_its_reservation() {
        let d = testkit::TempDir::new("bdir-evict-reserved");
        let base = d.path().join("base");
        let l = lease(std::slice::from_ref(&base), "sp-a").unwrap();
        fill(&l.dir().join("x"), 64);
        l.release_reserved("sp-a").unwrap();
        let gate = base.join("spira/1.gate");
        assert!(gate.exists());
        evict_idle_in(std::slice::from_ref(&base), 0, &crate::build::size_of);
        assert!(!gate.exists());
    }

    #[test_id(t0dlx6z)]
    #[test]
    fn lease_dir_names_the_holder_of_a_held_slot_and_a_missing_slot_as_gone() {
        let d = testkit::TempDir::new("bdir-lease-dir-why");
        let bases = vec![d.path().join("base")];
        let held = lease(&bases, "sp-other").unwrap();
        let dir = held.dir().to_path_buf();
        let why = |p: &Path| {
            lease_dir(
                &bases,
                p,
                "gate",
                HolderKind::Gate,
                "",
                std::time::Duration::ZERO,
            )
            .unwrap()
            .err()
        };
        assert_eq!(
            why(&dir),
            Some(Refused::Held {
                holder: "sp-other".into()
            })
        );
        assert_eq!(why(&bases[0].join("spira/99")), Some(Refused::Gone));
        assert_eq!(
            why(&d.path().join("elsewhere/spira/1")),
            Some(Refused::NotASlot)
        );
    }

    #[test_id(tha2k55)]
    #[test]
    fn lease_dir_refuses_a_path_outside_the_bases_a_missing_slot_and_a_non_slot_name() {
        let d = testkit::TempDir::new("bdir-lease-dir-refused");
        let base = d.path().join("base");
        let bases = vec![base.clone()];
        let l = lease(&bases, "builder").unwrap();
        let dir = l.dir().to_path_buf();
        l.release();
        let none = |p: &Path| {
            lease_dir(
                &bases,
                p,
                "gate",
                HolderKind::Gate,
                "",
                std::time::Duration::ZERO,
            )
            .unwrap()
            .is_err()
        };
        let outside = d.path().join("elsewhere/spira/1");
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(d.path().join("elsewhere/spira/1.lock"), "").unwrap();
        assert!(none(&outside));
        assert!(none(&base.join("spira/99")), "no such slot");
        assert!(none(&base), "the base is no slot");
        assert!(
            none(&base.join("spira")),
            "a repository's directory is no slot"
        );
        assert!(
            none(&dir.join("debug")),
            "a path inside a slot is not a slot"
        );
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(none(&dir), "a slot whose directory is gone");
    }

    #[test_id(t3qpn9j)]
    #[test]
    fn only_an_absolute_directory_under_the_base_is_an_owned_build_directory() {
        let d = testkit::TempDir::new("bdir-owned");
        let base = d.path().join("base");
        std::fs::create_dir_all(base.join("dir.1")).unwrap();
        let some = |p: &Path| Some(p.as_os_str().to_os_string());
        assert_eq!(
            owned(some(&base.join("dir.1")), std::slice::from_ref(&base)),
            Some(base.join("dir.1"))
        );
        assert_eq!(
            owned(some(&base), std::slice::from_ref(&base)),
            None,
            "the base itself is no directory of its own"
        );
        assert_eq!(
            owned(
                some(&d.path().join("elsewhere")),
                std::slice::from_ref(&base)
            ),
            None
        );
        assert_eq!(
            owned(some(&base.join("dir.1")), &[]),
            None,
            "no base configured: nothing is owned"
        );
        assert_eq!(
            owned(Some("rel/dir.1".into()), &[PathBuf::from("rel")]),
            None
        );
    }

    #[test_id(tp83kj5)]
    #[test]
    fn four_new_slots_over_two_bases_are_two_on_each() {
        let d = testkit::TempDir::new("bdir-two-bases");
        let bases = [d.path().join("b"), d.path().join("c")];
        let held: Vec<Lease> = (0..4)
            .map(|i| lease(&bases, &format!("sp-{i}")).unwrap())
            .collect();
        for b in &bases {
            assert_eq!(base_slots(b).len(), 2, "{}", b.display());
        }
        assert_eq!(held.len(), 4);
    }

    #[test_id(td88s3z)]
    #[test]
    fn a_new_slot_goes_to_the_base_with_fewer_slots_not_the_first_listed() {
        let d = testkit::TempDir::new("bdir-uneven");
        let bases = [d.path().join("b"), d.path().join("c")];
        let _crowded: Vec<Lease> = (0..3)
            .map(|i| lease(&bases[..1], &format!("sp-{i}")).unwrap())
            .collect();
        assert_eq!(
            lease(&bases, "sp-new")
                .unwrap()
                .dir()
                .parent()
                .and_then(Path::parent),
            Some(bases[1].as_path())
        );
    }

    #[test_id(tieniqv)]
    #[test]
    fn a_base_that_cannot_hold_a_slot_is_skipped_for_the_next() {
        let d = testkit::TempDir::new("bdir-unusable");
        let file = d.path().join("not-a-dir");
        std::fs::write(&file, "").unwrap();
        let bases = [file.join("b"), d.path().join("c")];
        assert_eq!(
            lease(&bases, "sp-a")
                .unwrap()
                .dir()
                .parent()
                .and_then(Path::parent),
            Some(bases[1].as_path())
        );
        assert!(
            lease(&bases[..1], "sp-b").is_err(),
            "positive control: with only the unusable base there is no slot"
        );
    }

    fn report_of(json: &str) -> CleanReport {
        serde_json::from_str(json).unwrap()
    }

    const TWO_ACTS: &str = r#"{"at":"2026-09-29T19:18:40.000000007Z","rc":0,"acts":[
        {"branch":"units-built-after-stamp","cause":"","inputs":[],"crates":["crate-a","crate-b"],"bytes":10,"files":2},
        {"branch":"whole-workspace","cause":"missing-record","inputs":[],"crates":[],"bytes":null,"files":4}]}"#;

    #[test_id(t6bcla5)]
    #[test]
    fn a_clean_reports_each_act_under_every_label_at_the_scripts_own_time() {
        let r = report_of(TWO_ACTS);
        let series = clean_series(&r, Path::new("pool/dir.7"), "lease", "sp-x", Some("spira"));
        let at = SystemTime::UNIX_EPOCH + Duration::new(1_790_709_520, 7);
        assert!(series.iter().all(|s| s.at == at), "{series:?}");
        let got: Vec<(&str, f64)> = series.iter().map(|s| (s.name.as_str(), s.value)).collect();
        assert_eq!(
            got,
            [
                ("build_dir_clean_bytes", 10.0),
                ("build_dir_clean_files", 2.0),
                ("build_dir_clean_crates", 2.0),
                ("build_dir_clean_files", 4.0),
                ("build_dir_clean_crates", 0.0)
            ],
            "an act whose bytes are unknown has no bytes sample"
        );
        let want = [
            ("dir", "pool/dir.7"),
            ("item", "sp-x"),
            ("repo", "spira"),
            ("mode", "lease"),
            ("branch", "units-built-after-stamp"),
            ("cause", ""),
            ("inputs", ""),
            ("crates", "crate-a crate-b"),
        ];
        let labels = |i: usize| {
            series[i]
                .labels
                .iter()
                .map(|(k, v)| (k.as_str(), v.as_str()))
                .collect::<Vec<_>>()
        };
        assert_eq!(labels(0), want[..7]);
        assert_eq!(labels(2), want);
        assert!(labels(3).contains(&("cause", "missing-record")));
    }

    #[test_id(txfsu9s)]
    #[test]
    fn a_clean_that_removed_nothing_reports_zeros_under_branch_none() {
        let r = report_of(r#"{"at":"2026-09-29T19:18:40.000000000Z","rc":0,"acts":[]}"#);
        let series = clean_series(&r, Path::new("pool/dir.7"), "release", "sp-x", None);
        let names: Vec<&str> = series.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(
            names,
            [
                "build_dir_clean_bytes",
                "build_dir_clean_files",
                "build_dir_clean_crates"
            ]
        );
        for s in &series {
            assert_eq!(s.value, 0.0);
            for (k, v) in [
                ("branch", "none"),
                ("cause", ""),
                ("repo", ""),
                ("mode", "release"),
            ] {
                assert!(s.labels.contains(&(k.to_string(), v.to_string())), "{s:?}");
            }
        }
    }

    #[test_id(tojyer7)]
    #[test]
    fn a_report_that_does_not_parse_is_no_report() {
        let d = testkit::TempDir::new("bdir-report");
        let write = |text: &str| std::fs::write(d.path().join(CLEAN_REPORT), text).unwrap();
        write(TWO_ACTS);
        assert!(clean_report(d.path()).is_some(), "positive control");
        for bad in [
            TWO_ACTS.replace(".000000007Z", ""),
            TWO_ACTS[..40].to_string(),
        ] {
            write(&bad);
            assert!(clean_report(d.path()).is_none(), "{bad}");
        }
    }

    #[test_id(t3pl2q3)]
    #[test]
    fn a_clean_series_push_reaches_the_endpoint() {
        let (addr, h) = spira_otel::metrics::fixture::fixture_sink();
        let sink =
            spira_otel::metrics::MetricsSink::new(Some(&addr), "build-dir", Duration::from_secs(2));
        let r = report_of(
            r#"{"at":"2026-09-29T19:18:40.000000000Z","rc":0,"acts":[{"branch":"whole-workspace","cause":"missing-record","inputs":[],"crates":[],"bytes":9,"files":1}]}"#,
        );
        sink.try_push_series(&clean_series(
            &r,
            Path::new("pool/dir.7"),
            "lease",
            "sp-x",
            None,
        ))
        .unwrap();
        let body = h.join().unwrap();
        for want in ["build_dir_clean_bytes", "branch", "whole-workspace"] {
            assert!(body.contains(want), "{want} missing from the push");
        }
    }

    #[test_id(tfpunjw)]
    #[test]
    fn the_clean_panel_runs_its_pinned_expressions() {
        let dash: serde_json::Value = serde_json::from_str(include_str!(
            "../../spira/metrics/grafana/dashboards/gate-tooling.json"
        ))
        .unwrap();
        let title = "build-directory cleans: GB removed per day by branch and cause";
        let panel = dash["panels"]
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["title"] == title)
            .expect(title);
        assert_eq!(panel["targets"][0]["expr"], PANEL_CLEAN_GB_BY_CAUSE);
        assert_eq!(panel["targets"][1]["expr"], PANEL_CLEAN_GB_BY_MODE);
    }

    #[test_id(tba5obp)]
    #[test]
    fn pushed_samples_reach_the_endpoint_with_their_names_and_the_dir_label() {
        let (addr, h) = spira_otel::metrics::fixture::fixture_sink();
        let sink = spira_otel::metrics::MetricsSink::new(
            Some(&addr),
            "build-dir",
            std::time::Duration::from_secs(2),
        );
        push(
            &sink,
            &eviction_samples(&[Deleted {
                dir: "x/dir.7".into(),
                repo: Some("a-repo".into()),
                why: Why::Unregistered,
            }]),
        );
        let body = h.join().unwrap();
        for want in [
            "build_dir_evicted",
            "dir",
            "x/dir.7",
            "build-dir",
            "a-repo",
            "unregistered",
        ] {
            assert!(body.contains(want), "{want} missing from the push");
        }
    }

    fn clean_of(acts: &[(&str, &str, &[&str])]) -> CleanReport {
        let acts = acts
            .iter()
            .map(|(branch, cause, crates)| CleanAct {
                branch: branch.to_string(),
                cause: cause.to_string(),
                inputs: Vec::new(),
                crates: crates.iter().map(|c| c.to_string()).collect(),
                bytes: None,
                files: None,
            })
            .collect();
        CleanReport {
            at: SystemTime::UNIX_EPOCH,
            rc: 0,
            acts,
            failed: None,
        }
    }

    #[test_id(t1s63vt)]
    #[test]
    fn a_lease_time_clean_sets_the_state_the_lease_started_in() {
        let d = testkit::TempDir::new("bdir-state");
        let base = d.path().join("base");
        let mut l = lease(std::slice::from_ref(&base), "sp-a").unwrap();
        l.note_clean(&clean_of(&[("whole-workspace", "missing-record", &[])]));
        assert_eq!(
            l.report("sp-a").state,
            LeaseState::New,
            "a lease that reused nothing is new, whatever its clean removed"
        );
        l.reused = true;
        l.note_clean(&clean_of(&[
            ("per-crate", "bytes-changed", &["a"]),
            ("whole-workspace", "build-input-changed", &[]),
        ]));
        assert_eq!(
            l.report("sp-a").state,
            LeaseState::Wiped {
                cause: "build-input-changed".into(),
                inputs: Vec::new()
            }
        );
        l.note_clean(&clean_of(&[
            ("units-built-after-stamp", "", &["a", "b"]),
            ("per-crate", "bytes-changed", &["b"]),
        ]));
        assert_eq!(
            l.report("sp-a").state,
            LeaseState::CleanedCrates { crates: 2 }
        );
        l.note_clean(&clean_of(&[]));
        assert_eq!(l.report("sp-a").state, LeaseState::Warm);
    }

    #[test_id(tdruk7b)]
    #[test]
    fn a_failed_clean_that_left_no_report_drops_the_workspace_units_and_keeps_the_dependencies() {
        let d = testkit::TempDir::new("bdir-state-failed");
        let base = d.path().join("base");
        let root = d.path().join("tree");
        std::fs::create_dir_all(root.join("a")).unwrap();
        std::fs::write(root.join("Cargo.toml"), "[workspace]\nmembers = [\"a\"]\n").unwrap();
        std::fs::write(root.join("a/Cargo.toml"), "[package]\nname = \"crate-a\"\n").unwrap();
        let mut l = lease(std::slice::from_ref(&base), "sp-a").unwrap();
        l.note_tree_path(&root);
        fill(
            &l.dir()
                .join("debug/.fingerprint/crate-a-0123456789abcdef/x"),
            1,
        );
        fill(
            &l.dir()
                .join("debug/.fingerprint/crate-ab-0123456789abcdef/x"),
            1,
        );
        fill(&l.dir().join("debug/deps/libdep.rlib"), 1);
        l.after_failed_clean("exited 1");
        assert!(l.dir().join("debug/deps/libdep.rlib").exists());
        assert!(!l
            .dir()
            .join("debug/.fingerprint/crate-a-0123456789abcdef")
            .exists());
        assert!(
            l.dir()
                .join("debug/.fingerprint/crate-ab-0123456789abcdef")
                .exists(),
            "only the member's own units"
        );
        assert_eq!(
            l.report("sp-a").state,
            LeaseState::CleanFailed {
                step: "no-report".into(),
                error: "exited 1".into()
            }
        );
    }

    #[test_id(tkh33y0)]
    #[test]
    fn workspace_units_that_cannot_be_removed_empty_the_folder_and_say_so() {
        let d = testkit::TempDir::new("bdir-state-unremovable");
        let base = d.path().join("base");
        let root = d.path().join("tree");
        std::fs::create_dir_all(root.join("a")).unwrap();
        std::fs::write(root.join("Cargo.toml"), "[workspace]\nmembers = [\"a\"]\n").unwrap();
        std::fs::write(root.join("a/Cargo.toml"), "[package]\nname = \"crate-a\"\n").unwrap();
        let mut l = lease(std::slice::from_ref(&base), "sp-a").unwrap();
        l.note_tree_path(&root);
        let fingerprints = l.dir().join("debug/.fingerprint");
        fill(&fingerprints.join("crate-a-0123456789abcdef/x"), 1);
        // Several, as a directory is listed in no fixed order: some come after the one that stays.
        let others = [
            "deps",
            "build",
            "examples",
            "incremental",
            "a",
            "z",
            "0",
            "~",
        ]
        .map(|name| l.dir().join("debug").join(name).join("libdep.rlib"));
        for other in &others {
            fill(other, 1);
        }
        let set_readonly = |readonly: bool| {
            let mut perms = std::fs::metadata(&fingerprints).unwrap().permissions();
            perms.set_readonly(readonly);
            std::fs::set_permissions(&fingerprints, perms).unwrap();
        };
        set_readonly(true);
        l.after_failed_clean("exited 1");
        set_readonly(false);
        assert_eq!(
            l.report("sp-a").state,
            LeaseState::Wiped {
                cause: "workspace-units-unremovable".into(),
                inputs: Vec::new()
            }
        );
        let left: Vec<_> = others.iter().filter(|p| p.exists()).collect();
        assert!(left.is_empty(), "{left:?}");
    }

    #[test_id(tv6wi0x)]
    #[test]
    fn a_clean_failed_lease_reports_one_line_and_samples_carrying_the_step_and_never_the_error() {
        let state = LeaseState::CleanFailed {
            step: "per-crate-clean".into(),
            error: "rm: cannot remove\n  'x': \"busy\"\n".into(),
        };
        let report = LeaseReport {
            state,
            ..wiped_report(None)
        };
        let said = report.to_string();
        assert!(said.contains(" state:clean-failed cause:per-crate-clean error:rm: cannot remove 'x': \"busy\" first_build_secs:none"), "{said}");
        assert_eq!(said.lines().count(), 1);
        let labels = &report_samples(&report)[0].labels;
        assert!(
            labels.contains(&("state", "clean-failed".to_string()))
                && labels.contains(&("cause", "per-crate-clean".to_string())),
            "{labels:?}"
        );
        assert!(
            labels.iter().all(|(_, v)| !v.contains("busy")),
            "{labels:?}"
        );
    }

    fn stub_script(d: &Path, body: &str) -> PathBuf {
        let path = d.join("target-clean.sh");
        std::fs::write(&path, body).unwrap();
        path
    }

    #[test_id(t4hi24y)]
    #[test]
    fn a_clean_stopped_at_its_deadline_or_leaving_no_report_is_a_named_failure() {
        let d = testkit::TempDir::new("bdir-run-clean");
        let (root, target) = (d.path().join("tree"), d.path().join("target"));
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(&target).unwrap();
        let mut l = lease(&[d.path().join("base")], "sp-a").unwrap();
        for (body, deadline, step) in [
            ("sleep 30\n", "0.2", "deadline"),
            ("echo oops >&2\nexit 3\n", "30", "no-report"),
        ] {
            let script = stub_script(d.path(), body);
            let _ = std::fs::remove_file(target.join(CLEAN_REPORT));
            let e = run_clean(
                &script,
                &root,
                &target,
                &std::env::var("PATH").unwrap_or_default(),
                false,
                deadline,
            )
            .unwrap_err();
            let failed = clean_report(&target)
                .and_then(|r| r.failed)
                .expect("a failed clean leaves a report");
            assert_eq!(failed.step, step, "{e}");
            assert!(failed.error.contains("exited"), "{failed:?}");
            let report = clean_report(&target).unwrap();
            l.dir = target.clone();
            l.note_clean(&report);
            assert!(
                matches!(l.report("sp-a").state, LeaseState::CleanFailed { step: ref s, .. } if s == step)
            );
        }
    }

    #[test_id(t3vcu7b)]
    #[test]
    fn first_build_seconds_are_the_first_noted_build_of_this_lease_and_none_without_one() {
        let d = testkit::TempDir::new("bdir-first-build");
        let base = d.path().join("base");
        let first = lease(std::slice::from_ref(&base), "sp-a").unwrap();
        let dir = first.dir().to_path_buf();
        assert_eq!(first.report("sp-a").first_build_secs, None);
        note_first_build(&dir.join("debug"), Duration::from_secs(12));
        let noted = std::fs::File::options()
            .write(true)
            .open(dir.join("debug").join(FIRST_BUILD))
            .unwrap();
        noted
            .set_modified(first.started() + Duration::from_secs(300))
            .unwrap();
        assert_eq!(
            first.report("sp-a").first_build_secs,
            Some(12),
            "the file's content, not its time"
        );
        note_first_build(&dir.join("debug"), Duration::from_secs(40));
        assert_eq!(
            first.report("sp-a").first_build_secs,
            Some(12),
            "the first build wins"
        );
        first.release();
        let next = lease(std::slice::from_ref(&base), "sp-b").unwrap();
        assert_eq!(
            next.report("sp-b").first_build_secs,
            None,
            "an earlier lease's build is not this one's"
        );
        note_first_build(&dir.join("release"), Duration::from_secs(7));
        assert_eq!(next.report("sp-b").first_build_secs, Some(7));
        next.release();
        let last = lease(std::slice::from_ref(&base), "sp-c").unwrap();
        assert_eq!(
            last.report("sp-c").first_build_secs,
            None,
            "release/ is cleared too"
        );
    }

    #[test_id(tdv17az)]
    #[test]
    fn a_build_input_wipe_names_the_inputs_on_its_clean_series_lease_line_and_lease_sample() {
        let d = testkit::TempDir::new("bdir-wipe-inputs");
        let base = d.path().join("base");
        let mut l = lease(std::slice::from_ref(&base), "sp-a").unwrap();
        l.reused = true;
        for (inputs, label, line) in [
            (
                r#"[".cargo/config.toml"]"#,
                ".cargo/config.toml",
                ".cargo/config.toml",
            ),
            (
                r#"[".cargo/config.toml",".cargo/config"]"#,
                ".cargo/config.toml .cargo/config",
                ".cargo/config.toml,.cargo/config",
            ),
        ] {
            let r = report_of(&format!(
                r#"{{"at":"2026-09-29T19:18:40.000000000Z","rc":0,"acts":[{{"branch":"whole-workspace","cause":"build-input-changed","inputs":{inputs},"crates":[],"bytes":9,"files":1}}]}}"#
            ));
            let series = clean_series(&r, Path::new("pool/dir.7"), "lease", "sp-a", Some("spira"));
            assert_eq!(series.len(), 3, "{series:?}");
            for s in &series {
                assert!(
                    s.labels
                        .contains(&("inputs".to_string(), label.to_string())),
                    "{s:?}"
                );
            }
            l.note_clean(&r);
            let report = l.report("sp-a");
            let said = report.to_string();
            assert!(
                said.contains(&format!(
                    " state:wiped cause:build-input-changed inputs:{line} first_build_secs:"
                )),
                "{said}"
            );
            let sample = &report_samples(&report)[0];
            assert_eq!(sample.name, "build_dir_lease");
            assert!(
                sample.labels.contains(&("inputs", label.to_string())),
                "{:?}",
                sample.labels
            );
        }
    }

    fn wiped_report(first_build_secs: Option<u64>) -> LeaseReport {
        LeaseReport {
            item: "sp-a".into(),
            repo: "spira".into(),
            folder: PathBuf::from("pool/spira/1"),
            state: LeaseState::Wiped {
                cause: "missing-record".into(),
                inputs: Vec::new(),
            },
            first_build_secs,
        }
    }

    #[test_id(tai517f)]
    #[test]
    fn the_report_line_names_the_folder_repository_item_state_cause_and_first_build() {
        assert_eq!(wiped_report(Some(12)).to_string(), "build folder pool/spira/1 repo:spira item:sp-a state:wiped cause:missing-record first_build_secs:12");
        let warm = LeaseReport {
            state: LeaseState::Warm,
            ..wiped_report(None)
        };
        assert_eq!(
            warm.to_string(),
            "build folder pool/spira/1 repo:spira item:sp-a state:warm first_build_secs:none"
        );
    }

    #[test_id(tacak0t)]
    #[test]
    fn a_report_samples_the_lease_with_every_label_and_a_first_build_only_when_known() {
        let labels = |s: &Sample| {
            s.labels
                .iter()
                .map(|(k, v)| format!("{k}={v}"))
                .collect::<Vec<_>>()
        };
        let without = report_samples(&wiped_report(None));
        assert_eq!(without.len(), 1, "{without:?}");
        assert_eq!(
            (without[0].name, without[0].value),
            ("build_dir_lease", 1.0)
        );
        assert_eq!(
            labels(&without[0]),
            [
                "item=sp-a",
                "repo=spira",
                "folder=pool/spira/1",
                "state=wiped",
                "cause=missing-record",
                "inputs="
            ]
        );
        let with = report_samples(&wiped_report(Some(7)));
        assert_eq!(
            (with[1].name, with[1].value),
            ("build_dir_first_build_seconds", 7.0)
        );
        assert_eq!(labels(&with[1]), ["repo=spira", "state=wiped"]);
    }

    #[test_id(thyokew)]
    #[test]
    fn a_pushed_lease_report_reaches_the_endpoint_with_its_repository() {
        let (addr, h) = spira_otel::metrics::fixture::fixture_sink();
        let sink = spira_otel::metrics::MetricsSink::new(
            Some(&addr),
            "build-dir",
            std::time::Duration::from_secs(2),
        );
        push(&sink, &report_samples(&wiped_report(None)));
        let body = h.join().unwrap();
        for want in ["build_dir_lease", "repo", "spira", "build-dir"] {
            assert!(body.contains(want), "{want} missing from the push");
        }
    }

    #[test_id(tljqvps)]
    #[test]
    fn the_lease_panels_run_their_pinned_expressions() {
        let dash: serde_json::Value = serde_json::from_str(include_str!(
            "../../spira/metrics/grafana/dashboards/gate-tooling.json"
        ))
        .unwrap();
        for (title, expr) in [
            (
                "build folders: leases per day by repository and state",
                PANEL_LEASES_BY_REPO_STATE,
            ),
            (
                "build folders: wipes per day by repository and cause",
                PANEL_WIPES_BY_CAUSE,
            ),
            (
                "build folders: median first unit-test or release build seconds by repository",
                PANEL_FIRST_BUILD_BY_REPO,
            ),
        ] {
            let panel = dash["panels"]
                .as_array()
                .unwrap()
                .iter()
                .find(|p| p["title"] == title)
                .expect(title);
            assert_eq!(panel["targets"][0]["expr"], expr, "{title}");
        }
    }

    #[test_id(t4fy3pn)]
    #[test]
    fn eviction_reclaims_a_non_slot_directory_by_age_and_spares_a_live_slot_and_a_recent_one() {
        let d = testkit::TempDir::new("bdir-nonslot");
        let base = d.path().join("base");
        let live = lease(std::slice::from_ref(&base), "sp-live").unwrap();
        fill(&live.dir().join("debug/x"), 1);
        let stale = base.join("hand.1");
        let recent = base.join("hand.2");
        touch(&stale.join("debug/x"), 4 * 86400, 4 * 86400);
        touch(&recent.join("debug/x"), 0, 0);
        let held = |p: &Path| {
            if p.join("debug/x").exists() || holds_anything(p) {
                100
            } else {
                0
            }
        };
        let gone = evict_idle_in(std::slice::from_ref(&base), 250, &held);
        assert_eq!(
            gone,
            vec![stale.clone()],
            "the stale non-slot directory goes, counted against the budget"
        );
        assert!(!stale.exists());
        assert!(
            recent.join("debug/x").exists(),
            "a directory written within the idle window stays"
        );
        assert!(
            live.dir().join("debug/x").exists(),
            "a live slot is left alone"
        );
    }

    #[test_id(tkv3w8e)]
    #[test]
    fn a_stray_written_within_the_idle_window_is_kept_and_removed_once_aged_past_it() {
        let d = testkit::TempDir::new("bdir-stray-recent");
        let base = d.path().join("base");
        let recent = base.join("hand.1");
        let old = base.join("hand.2");
        touch(&recent.join("x"), 60, 60);
        touch(&old.join("x"), 4 * 86400, 4 * 86400);
        let held = |p: &Path| u64::from(holds_anything(p)) * 100;
        assert_eq!(
            evict_idle_in(std::slice::from_ref(&base), 0, &held),
            vec![old.clone()]
        );
        assert!(recent.exists());
        touch(&recent.join("x"), 7 * H, 7 * H);
        assert_eq!(
            evict_idle_in(std::slice::from_ref(&base), 0, &held),
            vec![recent],
            "positive control: aged past the window"
        );
    }

    #[test_id(tn5r2cj)]
    #[test]
    fn a_stray_whose_lease_lock_is_held_is_kept_and_removed_once_the_lock_is_dropped() {
        let d = testkit::TempDir::new("bdir-stray-locked");
        let base = d.path().join("base");
        let stray = base.join("hand.1");
        touch(&stray.join("x"), 4 * 86400, 4 * 86400);
        std::fs::write(side(&stray, "lock"), "").unwrap();
        let held = |p: &Path| u64::from(holds_anything(p)) * 100;
        let lock = try_lock(&stray).expect("the test takes the lock");
        assert!(evict_idle_in(std::slice::from_ref(&base), 0, &held).is_empty());
        drop(lock);
        assert_eq!(
            evict_idle_in(std::slice::from_ref(&base), 0, &held),
            vec![stray]
        );
    }

    #[test_id(tx8m4pa)]
    #[test]
    fn budget_eviction_reads_only_the_files_it_measures() {
        let d = testkit::TempDir::new("bdir-no-proc");
        let base = d.path().join("base");
        let stray = base.join("hand.1");
        touch(&stray.join("x"), 4 * 86400, 4 * 86400);
        let before = ports::thread_read_calls().expect("syscr is readable");
        let gone = evict_idle_in(std::slice::from_ref(&base), 0, &crate::build::size_of);
        let reads = ports::read_calls_since(before).unwrap();
        assert_eq!(gone.len(), 1);
        assert!(reads <= 2, "{reads} reads: eviction of one stray reads no more than the fixture's own files, never /proc");
    }

    #[test_id(txstu49)]
    #[test]
    fn the_public_eviction_counts_a_non_slot_directory_against_the_budget() {
        let d = testkit::TempDir::new("bdir-nonslot-public");
        let base = d.path().join("base");
        let stray = base.join("hand.1");
        touch(&stray.join("x"), 3 * 86400, 3 * 86400);
        let held = |p: &Path| u64::from(holds_anything(p)) * 100;
        assert_eq!(
            evict_idle_in(std::slice::from_ref(&base), 0, &held),
            vec![stray]
        );
    }

    #[test_id(t9owcz6)]
    #[test]
    fn the_real_eviction_measures_bytes_on_disk_and_reclaims_a_stray_beside_a_live_slot() {
        let d = testkit::TempDir::new("bdir-nonslot-real");
        let base = d.path().join("base");
        let live = lease(std::slice::from_ref(&base), "sp-live").unwrap();
        fill(&live.dir().join("debug/x"), 64);
        let stray = base.join("hand.1");
        fill(&stray.join("debug/x"), 64);
        touch(&stray.join("debug/x"), 3 * 86400, 3 * 86400);
        let budget = crate::build::size_of(live.dir()) + 1024;
        assert_eq!(
            evict_idle_in(std::slice::from_ref(&base), budget, &crate::build::size_of),
            vec![stray.clone()]
        );
        assert!(!stray.exists());
        assert!(live.dir().join("debug/x").exists());
    }

    fn at(secs: u64) -> SystemTime {
        SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(secs)
    }

    const DAY: u64 = 86400;

    fn slot(base: usize, n: u64, bytes: u64, age_days: u64) -> Candidate {
        Candidate {
            path: PathBuf::from(format!("b{base}/r/{n}")),
            kind: Kind::Slot,
            bytes,
            age: at(100 * DAY - age_days * DAY),
        }
    }

    fn stray(name: &str, bytes: u64, age_days: u64) -> Candidate {
        Candidate {
            path: PathBuf::from(format!("b0/{name}")),
            kind: Kind::Stray,
            bytes,
            age: at(100 * DAY - age_days * DAY),
        }
    }

    #[test_id(tq4rp4d)]
    #[test]
    fn an_evicted_folder_leaves_no_repository_record() {
        let d = testkit::TempDir::new("bdir-repo-evict");
        let bases = vec![d.path().join("base")];
        let one = lease(&bases, "a").unwrap();
        fill(&one.dir().join("x"), 8);
        one.release();
        let gone = evict_idle_in(&bases, 0, &|p| u64::from(p.is_dir()) << 20);
        assert_eq!(gone.len(), 1);
        assert!(!bases[0].join("spira/1.json").exists());
    }

    /// [`evict_walk`] over candidates that are every folder their repositories have.
    fn walk(
        cs: Vec<Candidate>,
        budget: u64,
        remove: &mut dyn FnMut(&Candidate) -> bool,
    ) -> Vec<PathBuf> {
        let mut folders = Folders::new();
        cs.iter()
            .filter_map(Candidate::repo)
            .for_each(|r| *folders.entry(r.to_string()).or_default() += 1);
        evict_walk(cs, &folders, 0, budget, remove)
            .into_iter()
            .map(|c| c.path)
            .collect()
    }

    #[test_id(tz0onm6)]
    #[test]
    fn a_budget_of_zero_with_one_idle_directory_removes_it() {
        assert_eq!(
            walk(vec![slot(0, 1, 100, 3)], 0, &mut |_| true),
            [PathBuf::from("b0/r/1")]
        );
    }

    #[test_id(t93nt7o)]
    #[test]
    fn each_deletion_is_one_event_naming_its_directory_repository_and_reason_and_a_log_line_saying_why(
    ) {
        let of = |repo: Option<&str>, why: Why| Deleted {
            dir: "b0/r/1".into(),
            repo: repo.map(str::to_string),
            why,
        };
        let cases = [
            (
                of(Some("r"), Why::OverBudget { gib: 7 }),
                "r",
                "budget",
                "(over the 7 GiB budget)",
            ),
            (
                of(Some("r"), Why::Unregistered),
                "r",
                "unregistered",
                "(repo:r is no longer registered)",
            ),
            (
                of(Some("r"), Why::Surplus { keep: 3 }),
                "r",
                "surplus",
                "(back to repo:r's 3 folders)",
            ),
            (
                of(None, Why::OverBudget { gib: 7 }),
                "",
                "budget",
                "(over the 7 GiB budget)",
            ),
        ];
        for (deleted, repo, why, reason) in cases {
            assert_eq!(
                deleted.to_string(),
                format!("evicted idle build directory b0/r/1 {reason}")
            );
            let samples = eviction_samples(std::slice::from_ref(&deleted));
            assert_eq!(samples.len(), 1);
            let want =
                [("dir", "b0/r/1"), ("repo", repo), ("why", why)].map(|(k, v)| (k, v.to_string()));
            assert_eq!(
                (samples[0].name, &samples[0].labels[..]),
                ("build_dir_evicted", &want[..])
            );
        }
    }

    #[test_id(tpiriqa)]
    #[test]
    fn strays_go_before_every_folder_oldest_first() {
        let cs = vec![
            slot(0, 2, 10, 1),
            stray("hand.2", 10, 2),
            slot(0, 1, 10, 5),
            stray("hand.1", 10, 3),
        ];
        let gone = walk(cs, 0, &mut |_| true);
        assert_eq!(
            gone,
            ["b0/hand.1", "b0/hand.2", "b0/r/1", "b0/r/2"].map(PathBuf::from)
        );
    }

    #[test_id(tmg4e8j)]
    #[test]
    fn eviction_removes_least_recently_used_first_never_a_refused_live_one_and_stops_once_under_budget(
    ) {
        let cs = vec![
            slot(0, 4, 100, 1),
            slot(0, 1, 100, 9),
            slot(0, 2, 100, 5),
            slot(0, 3, 100, 3),
        ];
        let gone = walk(cs, 100, &mut |c| c.path != Path::new("b0/r/1"));
        assert_eq!(
            gone,
            [
                PathBuf::from("b0/r/2"),
                PathBuf::from("b0/r/3"),
                PathBuf::from("b0/r/4")
            ]
        );
        let cs = vec![slot(0, 1, 100, 9), slot(0, 2, 100, 5), slot(0, 3, 100, 3)];
        assert_eq!(
            walk(cs, 150, &mut |_| true),
            [PathBuf::from("b0/r/1"), PathBuf::from("b0/r/2")],
            "folder 3 stays: the total is under budget"
        );
    }

    #[test_id(tguthyx)]
    #[test]
    fn an_eviction_within_budget_removes_nothing_and_empty_directories_are_never_candidates() {
        assert!(walk(vec![slot(0, 1, 100, 9)], 100, &mut |_| panic!(
            "under budget"
        ))
        .is_empty());
        let cs = vec![slot(0, 1, 0, 9), slot(0, 2, 100, 1)];
        assert_eq!(walk(cs, 0, &mut |_| true), [PathBuf::from("b0/r/2")]);
    }

    #[test_id(t88ueyg)]
    #[test]
    fn eviction_counts_every_base_against_one_budget() {
        let cs = vec![slot(0, 1, 100, 2), slot(1, 1, 100, 1)];
        assert_eq!(walk(cs, 100, &mut |_| true), [PathBuf::from("b0/r/1")]);
    }

    #[test_id(tgmhi63)]
    #[test]
    fn evicting_the_only_idle_folder_deletes_its_directory_and_its_lock() {
        let d = testkit::TempDir::new("bdir-evict-slot");
        let base = d.path().join("base");
        let slot = base.join("spira/1");
        fill(&slot.join("debug/x"), 64);
        std::fs::write(base.join("spira/1.lock"), "").unwrap();
        let gone = evict_idle_in(std::slice::from_ref(&base), 0, &crate::build::size_of);
        assert_eq!(gone, std::slice::from_ref(&slot));
        assert!(!slot.exists() && !base.join("spira/1.lock").exists());
    }

    #[test_id(tm0bptj)]
    #[test]
    fn a_base_value_lists_directories_separated_by_whitespace() {
        assert_eq!(
            parse_bases(" x/b\ny/c "),
            [PathBuf::from("x/b"), PathBuf::from("y/c")]
        );
        assert!(parse_bases("  ").is_empty());
    }

    #[test_id(tlpdohc)]
    #[test]
    fn a_lease_with_its_repositorys_folders_all_leased_makes_the_next_one_and_never_takes_anothers()
    {
        let d = testkit::TempDir::new("bdir-own-repo");
        let bases = vec![d.path().join("base")];
        let held = [lease_in(&bases, "a1", "A"), lease_in(&bases, "a2", "A")];
        let b = lease_in(&bases, "b1", "B");
        let theirs = b.dir().to_path_buf();
        fill(&theirs.join("debug/deps/libb.rlib"), 8);
        b.release();
        let record = std::fs::read(side(&theirs, "json")).unwrap();
        let got = lease_in(&bases, "a3", "A");
        assert_eq!(
            got.dir(),
            bases[0].join("A/3"),
            "A's next folder, though B's is free"
        );
        assert!(
            theirs.join("debug/deps/libb.rlib").is_file(),
            "B's folder keeps its build"
        );
        assert_eq!(
            std::fs::read(side(&theirs, "json")).unwrap(),
            record,
            "and its record"
        );
        assert_eq!(held.len(), 2);
    }

    #[test_id(t8dpbfr)]
    #[test]
    fn a_repositorys_first_lease_makes_its_folder_one_with_a_lock_and_a_record_naming_it() {
        let d = testkit::TempDir::new("bdir-first");
        let bases = vec![d.path().join("base")];
        let got = lease_in(&bases, "a", "dumpstar");
        assert_eq!(got.dir(), bases[0].join("dumpstar/1"));
        assert!(bases[0].join("dumpstar/1.lock").is_file());
        let text = std::fs::read_to_string(bases[0].join("dumpstar/1.json")).unwrap();
        let record: FolderRecord = serde_json::from_str(&text).unwrap();
        assert_eq!(
            (record.version, record.repository.as_str()),
            (RECORD_VERSION, "dumpstar"),
            "written at the take, so a holder that dies leaves it"
        );
        assert_eq!(got.start(), "new");
    }

    #[test_id(t2bib8z)]
    #[test]
    fn a_lease_past_the_ceiling_is_refused_naming_the_repository_and_the_key_while_another_repository_leases(
    ) {
        let d = testkit::TempDir::new("bdir-ceiling");
        let bases = vec![d.path().join("base")];
        let _held = [
            lease_for(&bases, "a1", "A", 2, HolderKind::Hand).unwrap(),
            lease_for(&bases, "a2", "A", 2, HolderKind::Hand).unwrap(),
        ];
        let refused = lease_for(&bases, "a3", "A", 2, HolderKind::Hand).unwrap_err();
        assert!(
            matches!(refused, LeaseError::Ceiling { ceiling: 2, .. }),
            "{refused:?}"
        );
        let text = refused.to_string();
        assert_eq!(text, "repo:A already has 2 build folders leased, the most builds that can run at once (SPIRA_DWARF_BUILD_FOLDERS_PER_REPO)");
        assert!(
            !bases[0].join("A/3.lock").exists(),
            "a refusal makes no folder"
        );
        assert!(lease_for(&bases, "b1", "B", 2, HolderKind::Hand).is_ok());
    }

    #[test_id(ttf8e5h)]
    #[test]
    fn a_repository_whose_folders_builders_and_gates_hold_to_the_ceiling_is_full_until_one_is_released(
    ) {
        let d = testkit::TempDir::new("bdir-full");
        let bases = vec![d.path().join("base"), d.path().join("absent")];
        let _builder = lease_for(&bases, "sp-b", "spira", 2, HolderKind::Hand).unwrap();
        let gate = lease_for(&bases, "gate sp-g.1", "spira", 2, HolderKind::Hand).unwrap();
        let _other = lease_for(&bases, "sp-o", "other", 2, HolderKind::Hand).unwrap();
        assert_eq!(full_repositories(&bases, 2).unwrap(), ["spira"]);
        gate.release();
        assert!(full_repositories(&bases, 2).unwrap().is_empty());
        // The mark is the record: an idle-marked folder's lock is not opened to ask.
        std::fs::remove_file(_builder.dir().with_extension("live")).unwrap();
        assert!(full_repositories(&bases, 1).unwrap() == ["other"]);
    }

    #[test_id(t9eljjc)]
    #[test]
    fn counting_full_repositories_makes_nothing_and_refuses_a_base_it_cannot_read() {
        let d = testkit::TempDir::new("bdir-full-bare");
        let absent = d.path().join("absent");
        assert!(full_repositories(std::slice::from_ref(&absent), 0)
            .unwrap()
            .is_empty());
        assert!(!absent.exists());
        std::fs::create_dir_all(d.path().join("base/empty")).unwrap();
        std::fs::write(d.path().join("base/empty/.alloc.lock"), "").unwrap();
        assert!(
            full_repositories(&[d.path().join("base")], 0)
                .unwrap()
                .is_empty(),
            "a repository with no folders is never full"
        );
        let file = d.path().join("not-a-dir");
        std::fs::write(&file, "").unwrap();
        let e = full_repositories(std::slice::from_ref(&file), 1)
            .unwrap_err()
            .to_string();
        assert!(e.contains(&file.display().to_string()), "{e}");
    }

    #[test_id(tbelzkm)]
    #[test]
    fn a_folder_released_or_left_by_a_dead_holder_does_not_count_against_the_ceiling() {
        let d = testkit::TempDir::new("bdir-ceiling-idle");
        let bases = vec![d.path().join("base")];
        lease_for(&bases, "a1", "A", 1, HolderKind::Hand)
            .unwrap()
            .release();
        drop(lease_for(&bases, "a2", "A", 1, HolderKind::Hand).unwrap());
        assert_eq!(
            lease_for(&bases, "a3", "A", 1, HolderKind::Hand)
                .unwrap()
                .dir(),
            bases[0].join("A/1")
        );
    }

    #[test_id(tpus68s)]
    #[test]
    fn a_folder_whose_record_cannot_be_trusted_is_emptied_and_leased_as_new() {
        let good = r#"{"version":1,"repository":"spira","tree":null,"toolchain":null,"last_used":"2026-09-29T19:18:40.000000000Z"}"#;
        let bad = [
            ("garbage", Some("not json".to_string()), "1.json"),
            (
                "version 2",
                Some(good.replace("\"version\":1", "\"version\":2")),
                "version 2",
            ),
            (
                "unknown field",
                Some(good.replace("{\"version\"", "{\"extra\":0,\"version\"")),
                "extra",
            ),
            (
                "another repository",
                Some(good.replace("\"spira\"", "\"dumpstar\"")),
                "dumpstar",
            ),
            ("missing", None, "1.json"),
        ];
        for (name, record, why) in bad {
            let d = testkit::TempDir::new("bdir-bad-record");
            let bases = vec![d.path().join("base")];
            let first = lease(&bases, "a").unwrap();
            let dir = first.dir().to_path_buf();
            fill(&dir.join("debug/x"), 1);
            first.release();
            match &record {
                Some(text) => std::fs::write(side(&dir, "json"), text).unwrap(),
                None => std::fs::remove_file(side(&dir, "json")).unwrap(),
            }
            let got = lease(&bases, "b").unwrap();
            assert_eq!(got.dir(), dir, "{name}");
            assert!(!got.reused, "{name}");
            assert!(!holds_anything(&dir), "{name}: emptied");
            let line = got.start();
            assert!(
                line.starts_with("new (record unreadable: ") && line.contains(why),
                "{name}: {line}"
            );
            assert_eq!(read_record(&dir).unwrap().repository, "spira", "{name}");
        }
        let d = testkit::TempDir::new("bdir-good-record");
        let bases = vec![d.path().join("base")];
        let first = lease(&bases, "a").unwrap();
        fill(&first.dir().join("debug/x"), 1);
        std::fs::write(side(first.dir(), "json"), good).unwrap();
        drop(first);
        let got = lease(&bases, "b").unwrap();
        assert_eq!(
            (got.reused, got.start().as_str()),
            (true, "warm"),
            "positive control: a sound record is reused"
        );
        assert!(got.dir().join("debug/x").is_file());
    }

    #[test_id(tbj8bxf)]
    #[test]
    fn the_most_recently_used_folder_by_its_record_is_leased_first() {
        let d = testkit::TempDir::new("bdir-mru");
        let bases = vec![d.path().join("base")];
        let held: Vec<Lease> = ["a", "b", "c"].map(|w| lease(&bases, w).unwrap()).into();
        let paths: Vec<PathBuf> = held.iter().map(|l| l.dir().to_path_buf()).collect();
        held.into_iter().for_each(|l| {
            l.release();
        });
        for (dir, secs) in paths.iter().zip([20, 30, 10]) {
            set_last_used(dir, secs);
        }
        let got: Vec<Lease> = ["d", "e", "f"].map(|w| lease(&bases, w).unwrap()).into();
        let taken: Vec<&Path> = got.iter().map(Lease::dir).collect();
        assert_eq!(taken, [&paths[1], &paths[0], &paths[2]]);
    }

    #[test_id(tnqbt91)]
    #[test]
    fn a_name_that_is_not_one_visible_path_component_is_refused_by_name() {
        let d = testkit::TempDir::new("bdir-bad-name");
        let bases = vec![d.path().join("base")];
        for name in ["", "a/b", ".hidden", ".."] {
            let refused = lease_for(&bases, "a", name, 64, HolderKind::Hand).unwrap_err();
            assert!(
                matches!(&refused, LeaseError::BadRepository(r) if r == name),
                "{name:?}: {refused:?}"
            );
            assert!(
                refused.to_string().contains(&format!("{name:?}")),
                "{refused}"
            );
        }
        assert!(!bases[0].exists(), "nothing is made for a refused name");
    }

    #[test_id(tlg2brq)]
    #[test]
    fn folder_numbers_are_a_repositorys_own_and_unique_across_the_bases() {
        let d = testkit::TempDir::new("bdir-numbers");
        let bases = vec![d.path().join("b"), d.path().join("c")];
        let held = [
            lease_in(&bases, "1", "A"),
            lease_in(&bases, "2", "A"),
            lease_in(&bases, "3", "A"),
            lease_in(&bases, "4", "B"),
        ];
        let under: Vec<PathBuf> = held
            .iter()
            .map(|l| l.dir().strip_prefix(d.path()).unwrap().to_path_buf())
            .collect();
        assert_eq!(
            under,
            ["b/A/1", "c/A/2", "b/A/3", "c/B/1"].map(PathBuf::from)
        );
    }

    fn flat(base: &Path, n: u64, repo: Option<&str>) -> PathBuf {
        let dir = base.join(format!("dir.{n}"));
        fill(&dir.join("debug/kept"), 1);
        std::fs::write(side(&dir, "lock"), "").unwrap();
        for ext in ["gate", "gitconfig"] {
            std::fs::write(side(&dir, ext), "x").unwrap();
        }
        if let Some(repo) = repo {
            std::fs::write(side(&dir, "repo"), repo).unwrap();
        }
        dir
    }

    #[test_id(tpjjieb)]
    #[test]
    fn a_flat_folder_moves_to_the_repository_it_records_one_without_a_record_goes_and_a_held_one_stays(
    ) {
        let d = testkit::TempDir::new("bdir-migrate");
        let base = d.path().join("base");
        let (five, seven, nine) = (
            flat(&base, 5, Some("spira")),
            flat(&base, 7, Some("spira")),
            flat(&base, 9, None),
        );
        let held = try_lock(&seven).unwrap();
        let bases = vec![base.clone()];
        let mut done = migrate_flat(&bases);
        done.sort();
        assert_eq!(
            done,
            [
                (five.clone(), Some(base.join("spira/1"))),
                (nine.clone(), None)
            ]
        );
        assert!(base.join("spira/1/debug/kept").is_file());
        assert_eq!(
            read_record(&base.join("spira/1")).unwrap(),
            FolderRecord {
                tree: None,
                ..read_record(&base.join("spira/1")).unwrap()
            }
        );
        assert_eq!(
            read_record(&base.join("spira/1")).unwrap().repository,
            "spira"
        );
        assert!(!nine.exists());
        let left: Vec<String> = names(&base)
            .into_iter()
            .filter(|n| n.starts_with("dir.5") || n.starts_with("dir.9"))
            .collect();
        assert_eq!(left, Vec::<String>::new());
        assert!(
            seven.join("debug/kept").is_file() && side(&seven, "repo").is_file(),
            "a held folder is untouched"
        );
        drop(held);
        assert_eq!(
            migrate_flat(&bases),
            [(seven, Some(base.join("spira/2")))],
            "and moves once idle"
        );
    }

    #[test_id(t4c4e9c)]
    #[test]
    fn the_first_lease_moves_the_flat_pool_and_takes_the_moved_folder_warm() {
        let d = testkit::TempDir::new("bdir-migrate-lease");
        let base = d.path().join("base");
        flat(&base, 5, Some("spira"));
        let got = lease(std::slice::from_ref(&base), "a").unwrap();
        assert_eq!(
            (got.dir(), got.reused),
            (base.join("spira/1").as_path(), true)
        );
        assert!(got.dir().join("debug/kept").is_file());
    }

    #[test_id(txmfnqy)]
    #[test]
    fn eviction_spares_a_flat_folder_still_leased() {
        let d = testkit::TempDir::new("bdir-evict-flat");
        let base = d.path().join("base");
        let one = flat(&base, 1, Some("spira"));
        touch(&one.join("debug/kept"), 4 * 86400, 4 * 86400);
        let held = try_lock(&one).unwrap();
        assert!(evict_idle_in(std::slice::from_ref(&base), 0, &crate::build::size_of).is_empty());
        drop(held);
        assert_eq!(
            evict_idle_in(std::slice::from_ref(&base), 0, &crate::build::size_of),
            [one],
            "positive control"
        );
    }

    #[test_id(tj7ub79)]
    #[test]
    fn lease_dir_takes_a_repositorys_folder_and_refuses_a_flat_one() {
        let d = testkit::TempDir::new("bdir-lease-dir-layout");
        let base = d.path().join("base");
        let bases = vec![base.clone()];
        lease(&bases, "a").unwrap().release();
        let old = base.join("dir.1");
        std::fs::create_dir_all(&old).unwrap();
        std::fs::write(side(&old, "lock"), "").unwrap();
        let take = |p: &Path| {
            lease_dir(
                &bases,
                p,
                "gate",
                HolderKind::Gate,
                "",
                std::time::Duration::ZERO,
            )
            .unwrap()
            .map(drop)
        };
        assert_eq!(take(&base.join("spira/1")), Ok(()));
        assert_eq!(take(&old), Err(Refused::NotASlot));
    }

    #[test_id(tmifdak)]
    #[test]
    fn concurrent_leases_never_pass_the_ceiling_or_share_a_folder() {
        const CEILING: usize = 3;
        for _ in 0..20 {
            let d = testkit::TempDir::new("bdir-concurrent");
            let bases = vec![d.path().join("b"), d.path().join("c")];
            let start = std::sync::Barrier::new(8);
            let got: Vec<Result<Lease, LeaseError>> = std::thread::scope(|s| {
                let asked: Vec<_> = (0..8)
                    .map(|i| {
                        let (bases, start) = (&bases, &start);
                        s.spawn(move || {
                            start.wait();
                            lease_for(
                                bases,
                                &format!("sp-{i}"),
                                "spira",
                                CEILING,
                                HolderKind::Hand,
                            )
                        })
                    })
                    .collect();
                asked.into_iter().map(|t| t.join().unwrap()).collect()
            });
            let (held, refused): (Vec<_>, Vec<_>) = got.into_iter().partition(Result::is_ok);
            assert_eq!(held.len(), CEILING);
            assert!(
                refused
                    .iter()
                    .all(|r| matches!(r, Err(LeaseError::Ceiling { .. }))),
                "{refused:?}"
            );
            let mut numbers: Vec<String> = held
                .iter()
                .flatten()
                .map(|l| l.dir().file_name().unwrap().to_string_lossy().into_owned())
                .collect();
            numbers.sort();
            assert_eq!(numbers, ["1", "2", "3"]);
        }
    }

    /// 10 units for a folder holding `x`, nothing for anything else.
    fn ten(p: &Path) -> u64 {
        u64::from(p.join("x").exists()) * 10
    }

    /// `count` folders of `repo`, leased at once, filled and released.
    fn idle_folders(bases: &[PathBuf], repo: &str, count: usize) -> Vec<PathBuf> {
        let held: Vec<Lease> = (0..count)
            .map(|i| lease_in(bases, &format!("{repo}-{i}"), repo))
            .collect();
        held.into_iter()
            .map(|l| {
                let dir = l.dir().to_path_buf();
                fill(&dir.join("x"), 1);
                l.release();
                dir
            })
            .collect()
    }

    #[test_id(t9g79m7)]
    #[test]
    fn over_budget_the_repository_with_the_most_idle_folders_loses_its_least_recently_used_first() {
        let d = testkit::TempDir::new("bdir-fair");
        let bases = vec![d.path().join("base")];
        let a = idle_folders(&bases, "A", 5);
        let b = idle_folders(&bases, "B", 1);
        for (dir, secs) in a.iter().zip([50, 20, 40, 10, 30]) {
            set_last_used(dir, secs);
        }
        set_last_used(&b[0], 1);
        let gone = evict_idle_in(&bases, 60 - 25, &ten);
        assert_eq!(gone, [a[3].clone(), a[1].clone(), a[4].clone()]);
        assert!(
            b[0].join("x").exists(),
            "a quiet repository keeps its only folder, though it is the oldest in the pool"
        );
    }

    #[test_id(t0e7jka)]
    #[test]
    fn a_repositorys_last_folder_goes_only_when_every_repository_is_down_to_one() {
        let d = testkit::TempDir::new("bdir-last");
        let bases = vec![d.path().join("base")];
        let a = idle_folders(&bases, "A", 1);
        let b = idle_folders(&bases, "B", 1);
        set_last_used(&a[0], 2);
        set_last_used(&b[0], 1);
        assert_eq!(evict_idle_in(&bases, 5, &ten), [b[0].clone(), a[0].clone()]);

        let d = testkit::TempDir::new("bdir-last-counted");
        let bases = vec![d.path().join("base")];
        let a = idle_folders(&bases, "A", 2);
        let b = idle_folders(&bases, "B", 1);
        set_last_used(&a[0], 3);
        set_last_used(&a[1], 4);
        set_last_used(&b[0], 1);
        let _live = lease_in(&bases, "a-live", "A");
        let idle_a = if _live.dir() == a[0] {
            a[1].clone()
        } else {
            a[0].clone()
        };
        let gone = evict_idle_in(&bases, 0, &ten);
        assert_eq!(
            gone,
            [idle_a, b[0].clone()],
            "A's second folder goes before B's only one: leased folders count"
        );
    }

    #[test_id(tyghwb7)]
    #[test]
    fn a_repository_holding_two_leased_folders_keeps_every_other_repositorys_last_one() {
        let d = testkit::TempDir::new("bdir-last-two-leased");
        let bases = vec![d.path().join("base")];
        let _live = [lease_in(&bases, "a1", "A"), lease_in(&bases, "a2", "A")];
        let b = idle_folders(&bases, "B", 1);
        assert!(evict_idle_in(&bases, 0, &ten).is_empty());
        assert!(b[0].join("x").exists());
    }

    #[test_id(tp04vus)]
    #[test]
    fn a_leased_folder_over_the_budget_stays_and_no_lease_is_refused_for_space() {
        let d = testkit::TempDir::new("bdir-no-refusal");
        let bases = vec![d.path().join("base")];
        let a = lease_in(&bases, "a1", "A");
        fill(&a.dir().join("x"), 1);
        assert!(evict_idle_in(&bases, 0, &ten).is_empty());
        assert!(a.dir().join("x").exists());
        assert!(lease_for(&bases, "b1", "B", 64, HolderKind::Hand).is_ok());
    }

    fn folders_of(base: &Path, repo: &str) -> Vec<u64> {
        slots(&base.join(repo))
    }

    fn write_peaks(base: &Path, repo: &str, entries: &[(&str, usize)]) {
        let rows: Vec<String> = entries
            .iter()
            .map(|(at, live)| format!(r#"{{"at":"{at}","live":{live}}}"#))
            .collect();
        std::fs::write(
            base.join(repo).join("peaks.json"),
            format!(r#"{{"version":1,"peaks":[{}]}}"#, rows.join(",")),
        )
        .unwrap();
    }

    #[test_id(t2tkdb4)]
    #[test]
    fn a_release_cuts_a_repository_back_to_the_most_folders_it_leased_at_once_in_its_last_day() {
        let d = testkit::TempDir::new("bdir-surplus");
        let base = d.path().join("base");
        let bases = vec![base.clone()];
        let a = idle_folders(&bases, "A", 3);
        assert_eq!(
            folders_of(&base, "A"),
            [1, 2, 3],
            "three leased at once: three are normal"
        );

        // A quiet repository: its last day is the day ending at its own newest build.
        write_peaks(&base, "A", &[("2000-01-01T00:00:00.000000000Z", 3)]);
        assert!(
            delete_surplus(&bases, "A").is_empty(),
            "no age rule: however old, the day is the repository's own"
        );

        for (dir, secs) in a.iter().zip([20, 10, 30]) {
            set_last_used(dir, secs);
        }
        let one = lease_in(&bases, "a-again", "A");
        assert_eq!(one.dir(), a[2]);
        one.release();
        delete_surplus(&bases, "A");
        assert_eq!(
            folders_of(&base, "A"),
            [3],
            "the older peak is over a day before the newest lease"
        );
        assert!(a[2].join("x").exists());
    }

    #[test_id(tapa7k4)]
    #[test]
    fn a_release_deletes_the_least_recently_used_idle_folder_first() {
        let d = testkit::TempDir::new("bdir-surplus-lru");
        let base = d.path().join("base");
        let bases = vec![base.clone()];
        let a = idle_folders(&bases, "A", 3);
        for (dir, secs) in a.iter().zip([20, 10, 30]) {
            set_last_used(dir, secs);
        }
        write_peaks(&base, "A", &[("2999-01-01T00:00:00.000000000Z", 2)]);
        lease_dir(
            &bases,
            &a[2],
            "gate",
            HolderKind::Gate,
            "",
            std::time::Duration::ZERO,
        )
        .unwrap()
        .unwrap()
        .release();
        delete_surplus(&bases, "A");
        assert_eq!(folders_of(&base, "A"), [1, 3]);
    }

    #[test_id(t1oeu3s)]
    #[test]
    fn a_release_that_cannot_read_the_peaks_record_deletes_nothing() {
        let good = r#"{"version":1,"peaks":[{"at":"2026-09-29T19:18:40.000000000Z","live":1}]}"#;
        let cases = [
            ("garbage", Some("not json".to_string())),
            (
                "version 2",
                Some(good.replace("\"version\":1", "\"version\":2")),
            ),
            (
                "unknown field",
                Some(good.replace("{\"version\"", "{\"extra\":0,\"version\"")),
            ),
            ("missing", None),
            ("sound", Some(good.to_string())),
        ];
        for (name, text) in cases {
            let d = testkit::TempDir::new("bdir-peaks-bad");
            let base = d.path().join("base");
            let bases = vec![base.clone()];
            let a = idle_folders(&bases, "A", 2);
            match text {
                Some(t) => std::fs::write(base.join("A/peaks.json"), t).unwrap(),
                None => std::fs::remove_file(base.join("A/peaks.json")).unwrap(),
            }
            lease_dir(
                &bases,
                &a[0],
                "gate",
                HolderKind::Gate,
                "",
                std::time::Duration::ZERO,
            )
            .unwrap()
            .unwrap()
            .release();
            delete_surplus(&bases, "A");
            let want: &[u64] = if name == "sound" { &[1] } else { &[1, 2] };
            assert_eq!(folders_of(&base, "A"), want, "{name}");
        }
    }

    #[test_id(tv23v7o)]
    #[test]
    fn an_evicted_folder_leaves_its_path_at_once_and_its_bytes_wait_in_the_reap_directory() {
        let d = testkit::TempDir::new("bdir-rename");
        let base = d.path().join("base");
        let bases = vec![base.clone()];
        let a = idle_folders(&bases, "A", 1);
        let live = lease_in(&bases, "b1", "B");
        assert_eq!(evict_idle_in(&bases, 0, &ten), [a[0].clone()]);
        for left in ["A/1", "A/1.lock", "A/1.json", "A/1.gate"] {
            assert!(!base.join(left).exists(), "{left}");
        }
        assert!(
            children(&base.join(".reap"))
                .iter()
                .any(|c| c.join("x").exists()),
            "renamed, not yet removed"
        );
        reap(&bases);
        assert!(children(&base.join(".reap")).is_empty());
        assert!(live.dir().is_dir());
    }

    #[test_id(tfgdqij)]
    #[test]
    fn bytes_a_finished_reap_left_count_against_the_budget_and_are_no_candidate() {
        let d = testkit::TempDir::new("bdir-reap-counts");
        let base = d.path().join("base");
        let bases = vec![base.clone()];
        let a = idle_folders(&bases, "A", 1);
        let waiting = base.join(".reap/B.1.7");
        fill(&waiting.join("x"), 1);
        record_reap(&base, 8);
        assert!(
            evict_idle_in(&bases, 20, &ten).is_empty(),
            "positive control: within budget"
        );
        assert_eq!(evict_idle_in(&bases, 19, &ten), [a[0].clone()]);
        assert!(
            waiting.join("x").exists(),
            "eviction leaves it to the reaper"
        );
    }

    #[test_id(t42hkq1)]
    #[test]
    fn bytes_still_on_their_way_out_delete_nothing_until_a_reap_that_began_after_them_has_left_them(
    ) {
        let d = testkit::TempDir::new("bdir-reap-pending");
        let base = d.path().join("base");
        let bases = vec![base.clone()];
        let a = idle_folders(&bases, "A", 1);
        let waiting = base.join(".reap/B.v2.1.7");
        fill(&waiting.join("x"), 1);
        assert!(
            evict_idle_in(&bases, 19, &ten).is_empty(),
            "no reap has finished"
        );
        for started in [6, 7] {
            record_reap(&base, started);
            assert!(
                evict_idle_in(&bases, 19, &ten).is_empty(),
                "the reap that began at {started} did not begin after the arrival"
            );
        }
        record_reap(&base, 8);
        assert_eq!(evict_idle_in(&bases, 19, &ten), [a[0].clone()]);
    }

    #[test_id(t7m30a6)]
    #[test]
    fn what_waits_with_no_arrival_in_its_name_counts_at_once() {
        for name in ["B.1.7.json", "B.1.7.gate", "hand-made"] {
            let d = testkit::TempDir::new("bdir-reap-no-arrival");
            let base = d.path().join("base");
            let bases = vec![base.clone()];
            let a = idle_folders(&bases, "A", 1);
            fill(&base.join(".reap").join(name).join("x"), 1);
            assert_eq!(evict_idle_in(&bases, 19, &ten), [a[0].clone()], "{name}");
        }
    }

    #[test_id(tt0g6sc)]
    #[test]
    fn a_finished_reap_records_when_it_began_and_an_earlier_one_never_moves_the_record_back() {
        let d = testkit::TempDir::new("bdir-reap-record");
        let base = d.path().join("base");
        std::fs::create_dir_all(&base).unwrap();
        assert_eq!(reaped_through(&base), None);
        let called = epoch_nanos();
        reap(std::slice::from_ref(&base));
        let recorded = reaped_through(&base).expect("a finished reap is recorded");
        assert!(recorded >= called, "{recorded} is before {called}");
        record_reap(&base, recorded - 1);
        assert_eq!(reaped_through(&base), Some(recorded));
        record_reap(&base, recorded + 1);
        assert_eq!(
            reaped_through(&base),
            Some(recorded + 1),
            "positive control: a later one does"
        );
    }

    #[test_id(tpqq1c1)]
    #[test]
    fn an_arrival_and_a_reaps_start_are_both_stamped_under_the_bases_reap_lock() {
        let d = testkit::TempDir::new("bdir-reap-lock");
        let base = d.path().join("base");
        std::fs::create_dir_all(base.join(".reap")).unwrap();
        fill(&base.join("A/1/x"), 1);
        let free = || {
            let f = std::fs::OpenOptions::new()
                .create(true)
                .truncate(false)
                .write(true)
                .open(base.join(REAP_LOCK))
                .unwrap();
            // SAFETY: flock on a descriptor we own; closing it releases what was taken.
            unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) == 0 }
        };
        assert!(free(), "positive control");
        let stamp = || {
            assert!(!free(), "stamped outside the lock");
            7
        };
        let to = arrive(&base, &base.join("A/1"), "A.1", &stamp).unwrap();
        assert!(to.join("x").exists());
        assert_eq!(begin_reap(&base, &stamp).unwrap().waiting, [to]);
        assert!(free(), "and let go before anything is removed");
    }

    #[test_id(tojme4t)]
    #[test]
    fn an_unregistered_repositorys_idle_folders_go_and_its_leased_one_stays() {
        let d = testkit::TempDir::new("bdir-unregistered");
        let base = d.path().join("base");
        let bases = vec![base.clone(), d.path().join("second")];
        let home = idle_folders(&bases, "home", 1);
        let a = idle_folders(&bases, "A", 1);
        let b = idle_folders(&bases, "B", 2);
        let c = idle_folders(&bases, "C", 2);
        let live = lease_dir(
            &bases,
            &b[0],
            "b-live",
            HolderKind::Gate,
            "",
            std::time::Duration::ZERO,
        )
        .unwrap()
        .unwrap();
        let registered = ["home", "A"].map(String::from);
        let mut gone = evict_unregistered(&bases, "home", &registered).unwrap();
        gone.sort_by(|x, y| x.dir.cmp(&y.dir));
        let mut want: Vec<Deleted> = [(&b[1], "B"), (&c[0], "C"), (&c[1], "C")]
            .map(|(dir, repo)| Deleted {
                dir: dir.clone(),
                repo: Some(repo.into()),
                why: Why::Unregistered,
            })
            .into();
        want.sort_by(|x, y| x.dir.cmp(&y.dir));
        assert_eq!(gone, want);
        assert!(live.dir().join("x").exists(), "a leased folder stays");
        assert!(
            home[0].join("x").exists() && a[0].join("x").exists(),
            "registered repositories keep theirs"
        );
        assert!(
            bases.iter().all(|b| !b.join("C").exists()),
            "an emptied repository's directories go"
        );
    }

    #[test_id(tfjyykl)]
    #[test]
    fn a_registry_that_does_not_name_the_home_repository_deletes_nothing_and_says_why() {
        let d = testkit::TempDir::new("bdir-unregistered-refused");
        let bases = vec![d.path().join("base")];
        let b = idle_folders(&bases, "B", 1);
        for registered in [vec![], vec!["A".to_string()]] {
            let refused = evict_unregistered(&bases, "home", &registered).unwrap_err();
            assert!(
                refused.contains("does not name the home repository \"home\""),
                "{refused}"
            );
            assert!(b[0].join("x").exists());
        }
        assert_eq!(
            evict_unregistered(&bases, "home", &["home".to_string()])
                .unwrap()
                .len(),
            1,
            "positive control"
        );
        let boxed = idle_folders(&bases, &boxed_pool("home"), 1);
        evict_unregistered(&bases, "home", &["home".to_string()]).unwrap();
        assert!(
            boxed[0].join("x").exists(),
            "a registered repository's box pool stays"
        );
    }

    #[test_id(t3qkocu)]
    #[test]
    fn the_registered_repositories_are_the_maps_rows_and_none_without_a_map() {
        let env = BTreeMap::from([("SPIRA_HOME_REPO".to_string(), "home".to_string())]);
        let registry = |map| crate::repos::Registry::new(map, &env, Path::new("x"));
        assert_eq!(
            registered_repos(&registry(Some("home|x\nA|y\n"))),
            ["home", "A"]
        );
        assert!(
            registered_repos(&registry(None)).is_empty(),
            "the home name alone is not a registry"
        );
    }

    #[test_id(t1uqbje)]
    #[test]
    fn lease_dir_waiting_on_a_folder_that_is_then_deleted_says_it_is_gone() {
        let d = testkit::TempDir::new("bdir-gone-while-waiting");
        let base = d.path().join("base");
        let bases = vec![base.clone()];
        let a = idle_folders(&bases, "A", 1);
        // A deletion in progress: the folder's lock is held under no name.
        let alloc = alloc_lock(&bases, "A").unwrap();
        let held = try_lock(&a[0]).unwrap();
        held.0.set_len(0).unwrap();
        let waiter = {
            let (b, dir) = (bases.clone(), a[0].clone());
            std::thread::spawn(move || {
                lease_dir(
                    &b,
                    &dir,
                    "gate",
                    HolderKind::Gate,
                    "builder",
                    std::time::Duration::from_secs(10),
                )
                .unwrap()
                .map(drop)
            })
        };
        assert!(discard(&a[0], held));
        drop(alloc);
        assert_eq!(waiter.join().unwrap(), Err(Refused::Gone));
    }

    #[test_id(t82h6no)]
    #[test]
    fn a_lease_with_no_trustworthy_history_keeps_every_folder_the_repository_has() {
        for (name, damage) in [
            ("missing", None),
            ("garbage", Some("not json")),
            ("version 2", Some(r#"{"version":2,"peaks":[]}"#)),
        ] {
            let d = testkit::TempDir::new("bdir-peaks-lost");
            let base = d.path().join("base");
            let bases = vec![base.clone()];
            idle_folders(&bases, "A", 3);
            match damage {
                Some(text) => std::fs::write(base.join("A/peaks.json"), text).unwrap(),
                None => std::fs::remove_file(base.join("A/peaks.json")).unwrap(),
            }
            lease_in(&bases, "one", "A").release();
            delete_surplus(&bases, "A");
            assert_eq!(
                folders_of(&base, "A"),
                [1, 2, 3],
                "{name}: a count nobody recorded is not a count of one"
            );
        }
    }

    #[test_id(tjsud68)]
    #[test]
    fn a_folder_reserved_while_a_gate_holds_another_of_the_repository_survives_its_release() {
        let d = testkit::TempDir::new("bdir-gate-peak");
        let base = d.path().join("base");
        let bases = vec![base.clone()];
        let a = idle_folders(&bases, "A", 2);
        std::fs::remove_file(base.join("A/peaks.json")).unwrap();
        set_last_used(&a[0], 1);
        write_peaks(&base, "A", &[("2000-01-01T00:00:00.000000000Z", 1)]);
        let builder = lease_in(&bases, "sp-a", "A");
        assert_eq!(builder.dir(), a[1]);
        let _gate = lease_dir(
            &bases,
            &a[0],
            "gate",
            HolderKind::Gate,
            "",
            std::time::Duration::ZERO,
        )
        .unwrap()
        .unwrap();
        builder.release_reserved("sp-a").unwrap();
        delete_surplus(&bases, "A");
        assert_eq!(folders_of(&base, "A"), [1, 2], "two were leased at once");
    }

    #[test_id(ta0rkc0)]
    #[test]
    fn an_idle_folder_holding_nothing_does_not_count_as_one_its_repository_holds() {
        let d = testkit::TempDir::new("bdir-empty-beside-warm");
        let bases = vec![d.path().join("base")];
        let a = idle_folders(&bases, "A", 2);
        std::fs::remove_file(a[0].join("x")).unwrap();
        let b = idle_folders(&bases, "B", 1);
        set_last_used(&a[1], 2);
        set_last_used(&b[0], 1);
        assert_eq!(
            evict_idle_in(&bases, 10, &ten),
            [b[0].clone()],
            "A's one warm folder is its last: B's older one goes first"
        );

        let d = testkit::TempDir::new("bdir-all-empty");
        let bases = vec![d.path().join("base")];
        for dir in idle_folders(&bases, "A", 2) {
            std::fs::remove_file(dir.join("x")).unwrap();
        }
        let b = idle_folders(&bases, "B", 1);
        assert_eq!(
            evict_idle_in(&bases, 0, &ten),
            [b[0].clone()],
            "two empty folders protect nobody"
        );
    }

    #[test_id(tu98tce)]
    #[test]
    fn a_folder_another_eviction_took_since_the_count_leaves_the_repositorys_last_one() {
        let d = testkit::TempDir::new("bdir-two-evictions");
        let base = d.path().join("base");
        let bases = vec![base.clone()];
        let a = idle_folders(&bases, "A", 2);
        let b = idle_folders(&bases, "B", 1);
        let stray = base.join("zz");
        std::fs::create_dir_all(&stray).unwrap();
        // Strays are sized after every folder is listed: the other eviction lands between the two.
        let size = |p: &Path| {
            if p == stray {
                let alloc = alloc_lock(&bases, "A").unwrap();
                assert!(discard(&a[0], try_lock(&a[0]).unwrap()));
                drop(alloc);
            }
            if p == a[0] {
                10
            } else {
                ten(p)
            }
        };
        assert!(evict_idle_in(&bases, 0, &size).is_empty());
        assert!(a[1].join("x").exists() && b[0].join("x").exists());
    }

    #[test_id(tu291h4)]
    #[test]
    fn a_directory_in_a_repositorys_directory_that_is_no_folder_is_evicted_as_a_stray() {
        let d = testkit::TempDir::new("bdir-repo-stray");
        let base = d.path().join("base");
        let live = lease(std::slice::from_ref(&base), "sp-live").unwrap();
        fill(&live.dir().join("debug/x"), 1);
        let junk = base.join("spira/junk");
        touch(&junk.join("x"), 4 * 86400, 4 * 86400);
        let gone = evict_idle_in(std::slice::from_ref(&base), 0, &crate::build::size_of);
        assert_eq!(gone, std::slice::from_ref(&junk));
        assert!(live.dir().join("debug/x").is_file());
    }

    #[test_id(ty0qodw)]
    #[test]
    fn glob_members_with_an_exclude_name_the_packages_cargo_names() {
        let t = testkit::TempDir::new("bdir-members-glob");
        let root = t.path();
        std::fs::write(
            root.join("Cargo.toml"),
            "[workspace]\nmembers = [\"*\", \"cockpit/*\"]\nexclude = [\"skip\"]\n",
        )
        .unwrap();
        for (d, name) in [
            ("a", "crate-a"),
            ("cockpit/ops", "ops"),
            ("skip", "skipped"),
        ] {
            std::fs::create_dir_all(root.join(d)).unwrap();
            std::fs::write(
                root.join(d).join("Cargo.toml"),
                format!("[package]\nname = \"{name}\"\n"),
            )
            .unwrap();
        }
        std::fs::create_dir_all(root.join("nodir")).unwrap();
        assert_eq!(member_names(root), ["crate-a", "ops"]);
        std::fs::write(
            root.join("Cargo.toml"),
            "[workspace]\nmembers = [\"a\", \"cockpit/ops\"]\n",
        )
        .unwrap();
        assert_eq!(member_names(root), ["crate-a", "ops"]);
    }
}
