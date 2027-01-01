//! The pool's service side: the one place that reads free space, sizes folders, trims and deletes.
//! The host's `sweep.pool` task runs [`sweep`] on a release or a low-space signal. No builder
//! program calls it.
//!
//! Sizes are kept in `<first base>/.pool.json`. The pool can have grown by no more than its disks
//! have since, so nothing is walked while that bound is within budget and no disk is short.

use super::*;
use std::os::unix::fs::MetadataExt;

/// Under a base: one file per release not yet trimmed.
pub const RELEASED_DIR: &str = ".released";
const LOW_SPACE: &str = "low-space";
/// Under a base: why the service has no room for another folder there.
pub const NO_ROOM: &str = ".no-room";
const LEDGER: &str = ".pool.json";
const LEDGER_VERSION: u32 = 1;

#[derive(Debug, serde::Serialize, serde::Deserialize)]
struct Released {
    dir: PathBuf,
    #[serde(serialize_with = "write_utc_stamp", deserialize_with = "utc_stamp")]
    started: SystemTime,
}

#[derive(Debug, Default, serde::Serialize, serde::Deserialize)]
struct Ledger {
    version: u32,
    sizes: BTreeMap<PathBuf, Size>,
    /// Bytes each disk held when the sizes were last complete, by device.
    used: BTreeMap<u64, u64>,
}

#[derive(Debug, Clone, Copy, serde::Serialize, serde::Deserialize)]
struct Size {
    bytes: u64,
    /// Nanoseconds since the epoch; 0 once the folder has changed.
    at: u128,
}

fn nanos(t: SystemTime) -> u128 {
    t.duration_since(SystemTime::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos()
}

/// Leave the release of `dir` for the service.
pub(super) fn mark_released(dir: &Path, started: SystemTime) -> std::io::Result<()> {
    let parts = || {
        let repo_dir = dir.parent()?;
        Some((
            repo_dir.parent()?,
            repo_dir.file_name()?.to_str()?,
            dir.file_name()?.to_str()?,
        ))
    };
    let (base, repo, n) = parts().ok_or_else(|| std::io::Error::other("not a pool folder"))?;
    let marks = base.join(RELEASED_DIR);
    let text = serde_json::to_string(&Released {
        dir: dir.to_path_buf(),
        started,
    })?;
    let mark = marks.join(format!("{repo}.{n}"));
    crate::write_atomic(&mark, &text).or_else(|_| {
        std::fs::create_dir_all(&marks)?;
        crate::write_atomic(&mark, &text)
    })
}

/// The service's statement, beside a folder it has locked, that it is trimming it: a lease waits
/// for such a folder rather than start a cold one.
struct Trimming {
    held: Option<SlotLock>,
    mark: PathBuf,
    /// The mark's content: which trim wrote it.
    token: String,
}

impl Trimming {
    fn begin(dir: &Path, held: SlotLock) -> Trimming {
        let mark = side(dir, "trim");
        let token = format!("{}.{}", std::process::id(), nanos(SystemTime::now()));
        let _ = std::fs::write(&mark, &token);
        Trimming {
            held: Some(held),
            mark,
            token,
        }
    }

    /// The lock goes before the mark does (see [`probe`]); a mark a later trim wrote stays.
    fn end(&mut self, unlocked: impl FnOnce()) {
        if self.held.take().is_none() {
            return;
        }
        unlocked();
        if std::fs::read_to_string(&self.mark).is_ok_and(|m| m == self.token) {
            let _ = std::fs::remove_file(&self.mark);
        }
    }
}

impl Drop for Trimming {
    fn drop(&mut self) {
        self.end(|| {});
    }
}

/// Tell the service a disk is short.
pub fn signal_low_space(bases: &[PathBuf]) -> std::io::Result<()> {
    for base in bases.iter().filter(|b| b.is_dir()) {
        let marks = base.join(RELEASED_DIR);
        std::fs::create_dir_all(&marks)?;
        crate::write_atomic(&marks.join(LOW_SPACE), "")?;
    }
    Ok(())
}

/// Wake the service while it is saying there is no room: space can come back with nothing else
/// to tell it so.
pub fn recheck_room(bases: &[PathBuf]) -> std::io::Result<()> {
    if bases.iter().any(|b| no_room(b).is_some()) {
        signal_low_space(bases)?;
    }
    Ok(())
}

/// Bytes a disk is short of the floor.
fn wanted(k: &Disk, floor_pct: u64) -> u64 {
    (k.total / 100 * floor_pct).saturating_sub(k.free)
}

/// The service's word on room, per base. A deferred pass could delete nothing, so it only
/// refreshes or withdraws what was already said.
fn say_room(
    bases: &[PathBuf],
    floor_pct: u64,
    disk: &dyn Fn(&Path) -> Option<Disk>,
    pass: &mut Pass,
) {
    let left = if pass.deferred {
        "nothing is deleted while a landing round builds"
    } else {
        "nothing idle is left to delete"
    };
    for base in bases {
        match disk(base).filter(|k| wanted(k, floor_pct) > 0) {
            Some(k) => {
                if pass.deferred && no_room(base).is_none() {
                    continue;
                }
                let why = format!(
                    "{} has {} bytes free, under the {floor_pct}% floor, and {left}",
                    base.display(),
                    k.free,
                );
                if let Err(e) = crate::write_atomic(&base.join(NO_ROOM), &why) {
                    pass.notes.push(format!("cannot say there is no room: {e}"));
                }
                pass.no_room = Some(why);
            }
            None => {
                let _ = std::fs::remove_file(base.join(NO_ROOM));
            }
        }
    }
}

/// The service's statement that `base` has no room for another folder.
pub fn no_room(base: &Path) -> Option<String> {
    std::fs::read_to_string(base.join(NO_ROOM)).ok()
}

/// What one disk holds, in bytes.
#[derive(Debug, Clone, Copy)]
pub struct Disk {
    pub used: u64,
    pub free: u64,
    pub total: u64,
}

/// The disk holding `p`, as `statvfs` says.
pub fn statvfs(p: &Path) -> Option<Disk> {
    let c = std::ffi::CString::new(p.as_os_str().as_encoded_bytes()).ok()?;
    // SAFETY: statvfs into a zeroed struct we own, on a NUL-terminated path.
    let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
    // SAFETY: as above.
    if unsafe { libc::statvfs(c.as_ptr(), &mut st) } != 0 {
        return None;
    }
    #[allow(clippy::unnecessary_cast)]
    let (unit, blocks, bfree, avail) = (
        st.f_frsize as u64,
        st.f_blocks as u64,
        st.f_bfree as u64,
        st.f_bavail as u64,
    );
    Some(Disk {
        used: blocks.saturating_sub(bfree) * unit,
        free: avail * unit,
        total: blocks * unit,
    })
}

/// Whether some process holds the lock on the file `path`. Opened to read, so the probe is no
/// write a watcher would hear.
pub fn lock_held(path: &Path) -> bool {
    let Ok(f) = std::fs::File::open(path) else {
        return false;
    };
    // SAFETY: flock on a descriptor we own; closing it releases what was taken.
    unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) != 0 }
}

/// Whether a release build of a landing holds a folder of the pool.
pub fn release_build_running(bases: &[PathBuf]) -> bool {
    held(bases).iter().any(|l| l.kind == HolderKind::Queue)
}

pub struct Limits<'a> {
    pub budget_bytes: u64,
    /// The percentage of each disk to keep free.
    pub floor_pct: u64,
    pub registry: &'a crate::repos::Registry,
}

/// What one pass did.
#[derive(Debug, Default)]
pub struct Pass {
    /// A landing round is building: nothing more was touched.
    pub deferred: bool,
    pub trimmed: Vec<(PathBuf, Trimmed)>,
    pub deleted: Vec<Deleted>,
    pub notes: Vec<String>,
    pub no_room: Option<String>,
    pub samples: Vec<Sample>,
}

fn read_ledger(path: &Path) -> Option<Ledger> {
    read_versioned(path, LEDGER_VERSION).ok()
}

/// Every slot and stray under the bases.
pub(super) fn pool_dirs(bases: &[PathBuf]) -> (Vec<PathBuf>, Vec<PathBuf>) {
    let (mut slots, mut strays) = (Vec::new(), Vec::new());
    for b in bases {
        let repos = repo_dirs(b);
        slots.extend(base_slots(b));
        strays.extend(dirs(b).into_iter().filter(|p| {
            !repos.contains(p) && *p != b.join(REAP_DIR) && *p != b.join(RELEASED_DIR)
        }));
        strays.extend(
            repos
                .iter()
                .flat_map(|r| dirs(r).into_iter().filter(|d| !is_slot(d))),
        );
    }
    (slots, strays)
}

/// Trim what was released, delete what is surplus, unregistered or over budget, and say whether
/// there is room. One directory at a time, never a leased one, and none once `building` says a
/// round is; the word on room is kept current all the same.
pub fn sweep(
    bases: &[PathBuf],
    limits: &Limits,
    building: &dyn Fn() -> bool,
    now: SystemTime,
    disk: &dyn Fn(&Path) -> Option<Disk>,
    size: &dyn Fn(&Path) -> u64,
) -> Pass {
    let mut pass = Pass::default();
    let stopped = std::cell::Cell::new(false);
    let stop = || {
        stopped.set(stopped.get() || building());
        stopped.get()
    };
    let Some(first) = bases.first() else {
        return pass;
    };
    for b in bases {
        let _ = std::fs::create_dir_all(b.join(RELEASED_DIR));
    }
    let repos: BTreeSet<String> = bases
        .iter()
        .flat_map(|b| repo_dirs(b))
        .filter_map(|d| d.file_name()?.to_str().map(str::to_string))
        .collect();
    for repo in &repos {
        if let Ok(_alloc) = alloc_lock(bases, repo) {
            reindex(bases, repo);
        }
    }
    if stop() {
        pass.deferred = true;
        say_room(bases, limits.floor_pct, disk, &mut pass);
        return pass;
    }
    let path = first.join(LEDGER);
    let known = read_ledger(&path);
    let complete = known.is_some();
    let mut ledger = known.unwrap_or_default();
    ledger.version = LEDGER_VERSION;
    let device = |p: &Path| std::fs::metadata(p).map(|m| m.dev()).unwrap_or_default();

    let mut released = BTreeSet::new();
    for base in bases {
        let marks = base.join(RELEASED_DIR);
        let _ = std::fs::remove_file(marks.join(LOW_SPACE));
        for mark in children(&marks) {
            let Some(r) = std::fs::read(&mark)
                .ok()
                .and_then(|b| serde_json::from_slice::<Released>(&b).ok())
            else {
                continue;
            };
            let Some(repo) = r
                .dir
                .parent()
                .and_then(|p| p.file_name())
                .and_then(|n| n.to_str())
                .map(str::to_string)
            else {
                continue;
            };
            released.insert(repo.clone());
            if !r.dir.is_dir() {
                let _ = std::fs::remove_file(&mark);
                continue;
            }
            // A reserved folder waits for its gate's own release.
            if reserved(&r.dir, now) || stop() {
                continue;
            }
            let lock = {
                let Ok(_alloc) = alloc_lock(bases, &repo) else {
                    continue;
                };
                try_lock(&r.dir).map(|held| Trimming::begin(&r.dir, held))
            };
            let Some(_trimming) = lock else {
                continue;
            };
            // Before the trim: a release after this one marks it again.
            let _ = std::fs::remove_file(&mark);
            let t = trim(&r.dir, r.started, now);
            if let Some(s) = ledger.sizes.get_mut(&r.dir) {
                let gone = t.bytes().min(s.bytes);
                s.bytes -= gone;
                s.at = 0;
                if let Some(used) = ledger.used.get_mut(&device(base)) {
                    *used = used.saturating_sub(gone);
                }
            }
            pass.trimmed.push((r.dir, t));
        }
    }

    if !stop() {
        match evict_unregistered(
            bases,
            limits.registry.home_repo(),
            &registered_repos(limits.registry),
        ) {
            Ok(gone) => pass.deleted.extend(gone),
            Err(refused) => pass.notes.push(refused),
        }
    }
    for repo in &released {
        if !stop() {
            pass.deleted.extend(delete_surplus(bases, repo));
        }
    }
    for gone in &pass.deleted {
        if let Some(s) = ledger.sizes.remove(&gone.dir) {
            if let Some(used) = gone
                .dir
                .parent()
                .and_then(Path::parent)
                .and_then(|b| ledger.used.get_mut(&device(b)))
            {
                *used = used.saturating_sub(s.bytes);
            }
        }
    }
    if !stop() {
        reap(bases);
    }
    ledger.sizes.retain(|d, _| d.is_dir());

    let disks: Vec<(PathBuf, u64, Disk)> = bases
        .iter()
        .filter_map(|b| Some((b.clone(), device(b), disk(b)?)))
        .collect();
    let by_device: BTreeMap<u64, Disk> = disks.iter().map(|(_, d, k)| (*d, *k)).collect();
    let shortfall: u64 = by_device
        .values()
        .map(|k| wanted(k, limits.floor_pct))
        .sum();
    let growth: u64 = by_device
        .iter()
        .map(|(d, k)| {
            // The lowest seen since: space another frees must not hide the pool's growth.
            let base = ledger.used.entry(*d).or_insert(k.used);
            *base = (*base).min(k.used);
            k.used - *base
        })
        .sum();
    let recorded: u64 = ledger.sizes.values().map(|s| s.bytes).sum();

    // A released folder never sized is growth another's freed space could hide.
    let unsized_release = pool_dirs(bases)
        .0
        .iter()
        .any(|d| !ledger.sizes.contains_key(d) && holder_of(d).is_empty());
    if !complete || unsized_release || shortfall > 0 || recorded + growth > limits.budget_bytes {
        let ledger_cell = std::cell::RefCell::new(&mut ledger);
        let walked = std::cell::RefCell::new(BTreeMap::<PathBuf, u64>::new());
        let measure = |p: &Path| {
            if let Some(bytes) = walked.borrow().get(p) {
                return *bytes;
            }
            let used_at = read_record(p).ok().map(|r| nanos(r.last_used));
            let fresh = ledger_cell
                .borrow()
                .sizes
                .get(p)
                .copied()
                .filter(|s| used_at.is_some_and(|u| s.at >= u) && holder_of(p).is_empty());
            if let Some(s) = fresh {
                return s.bytes;
            }
            // The walk is the disk load a round must not meet; nothing is removed once stopped.
            if stop() {
                return 0;
            }
            let bytes = size(p);
            walked.borrow_mut().insert(p.to_path_buf(), bytes);
            let at = nanos(SystemTime::now());
            ledger_cell
                .borrow_mut()
                .sizes
                .insert(p.to_path_buf(), Size { bytes, at });
            bytes
        };
        let (slots, strays) = pool_dirs(bases);
        let in_slots: u64 = slots.iter().map(|d| measure(d)).sum();
        let in_strays: u64 = strays.iter().map(|d| measure(d)).sum();
        let waiting: u64 = bases.iter().flat_map(|b| stuck(b)).map(|d| size(&d)).sum();
        let total = in_slots + in_strays + waiting;
        let mut gone = evict_budget(bases, limits.budget_bytes, &measure, &|_| true, &stop);
        let mut freed: u64 = gone.iter().map(|c| c.bytes).sum();
        // Then each short disk, from the folders on that disk alone.
        for (b, d, k) in &disks {
            if wanted(k, limits.floor_pct) == 0 || stop() {
                continue;
            }
            reap(bases);
            let need = wanted(&disk(b).unwrap_or(*k), limits.floor_pct);
            if need == 0 {
                continue;
            }
            let target = total.saturating_sub(freed).saturating_sub(need);
            let more = evict_budget(bases, target, &measure, &|p| device(p) == *d, &stop);
            freed += more.iter().map(|c| c.bytes).sum::<u64>();
            gone.extend(more);
        }
        let why = Why::OverBudget {
            gib: limits.budget_bytes >> 30,
        };
        pass.deleted.extend(gone.into_iter().map(|c| Deleted {
            repo: c.repo().map(str::to_string),
            dir: c.path,
            why: why.clone(),
        }));
        if !stop() {
            reap(bases);
        }
        ledger.sizes.retain(|d, _| d.is_dir());
        let left = total.saturating_sub(freed);
        for (b, d, _) in &disks {
            // Zero after a walk cut short: the next pass reads it as growth and walks again.
            if let Some(k) = disk(b) {
                let used = if stopped.get() { 0 } else { k.used };
                ledger.used.insert(*d, used);
            }
        }
        if !stopped.get() {
            if left > limits.budget_bytes {
                pass.notes.push(format!(
                    "the pool holds {left} bytes of a {} byte budget and nothing idle is left to delete",
                    limits.budget_bytes
                ));
            }
            pass.samples.extend([
                sample("build_dir_reap_bytes", waiting, None),
                sample("build_dir_base_bytes", left, None),
            ]);
        }
    }

    pass.deferred = stopped.get();
    say_room(bases, limits.floor_pct, disk, &mut pass);

    let pooled: u64 = ledger
        .sizes
        .iter()
        .filter(|(d, _)| is_slot(d))
        .map(|(_, s)| s.bytes)
        .sum();
    pass.samples.extend([
        sample("build_dir_pool_bytes", pooled, None),
        sample("build_dir_budget_bytes", limits.budget_bytes, None),
    ]);
    pass.samples
        .extend(pass.trimmed.iter().filter_map(|(d, _)| {
            let s = ledger.sizes.get(d)?;
            Some(sample(
                "build_dir_bytes",
                s.bytes,
                Some(d.display().to_string()),
            ))
        }));
    pass.samples.extend(eviction_samples(&pass.deleted));
    let written = serde_json::to_string(&ledger)
        .map_err(std::io::Error::other)
        .and_then(|t| crate::write_atomic(&path, &t));
    if let Err(e) = written {
        let _ = std::fs::remove_file(&path);
        pass.notes
            .push(format!("cannot keep the pool's sizes: {e}"));
    }
    pass
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lease(base: &Path, who: &str) -> Lease {
        lease_for(&[base.to_path_buf()], who, "spira", 9, HolderKind::Hand).unwrap()
    }

    fn fill(p: &Path) {
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, [1u8; 64]).unwrap();
    }

    fn roomy(_: &Path) -> Option<Disk> {
        Some(Disk {
            used: 0,
            free: 100,
            total: 100,
        })
    }

    fn pass(
        base: &Path,
        budget_bytes: u64,
        building: bool,
        size: &dyn Fn(&Path) -> u64,
        disk: &dyn Fn(&Path) -> Option<Disk>,
    ) -> Pass {
        let env = BTreeMap::from([("SPIRA_HOME_REPO".to_string(), "spira".to_string())]);
        let registry = crate::repos::Registry::new(Some("spira|x\n"), &env, Path::new("x"));
        let limits = Limits {
            budget_bytes,
            floor_pct: 10,
            registry: &registry,
        };
        let now = SystemTime::now();
        let base = [base.to_path_buf()];
        sweep(&base, &limits, &|| building, now, disk, size)
    }

    fn ten(p: &Path) -> u64 {
        u64::from(p.is_dir()) * 10
    }

    #[test_id(tq8m2vd)]
    #[test]
    fn a_release_is_trimmed_by_the_pass_and_not_while_a_round_builds() {
        let d = testkit::TempDir::new("pool-trim");
        let base = d.path().join("base");
        let l = lease(&base, "a");
        let dir = l.dir().to_path_buf();
        let orphan = dir.join("debug/deps/libx-00000000000000bb.rlib");
        fill(&orphan);
        fill(&dir.join("debug/.fingerprint/y-00000000000000aa/lib-y"));
        l.release();
        assert!(orphan.exists(), "a release removes nothing");
        let held = pass(&base, 1 << 30, true, &ten, &roomy);
        assert!(held.deferred && held.trimmed.is_empty() && orphan.exists());
        let done = pass(&base, 1 << 30, false, &ten, &roomy);
        assert!(!orphan.exists());
        assert!(done.trimmed[0].1.orphaned > 0, "{done:?}");
        assert!(pass(&base, 1 << 30, false, &ten, &roomy).trimmed.is_empty());
    }

    #[test_id(tr5n8wd)]
    #[test]
    fn a_round_that_starts_during_a_pass_stops_it_before_the_next_folder() {
        let d = testkit::TempDir::new("pool-round-starts");
        let base = d.path().join("base");
        let leases = [lease(&base, "a"), lease(&base, "b")];
        let orphans: Vec<PathBuf> = leases
            .iter()
            .map(|l| l.dir().join("debug/deps/libx-00000000000000bb.rlib"))
            .collect();
        for l in &leases {
            fill(&l.dir().join("debug/.fingerprint/y-00000000000000aa/lib-y"));
        }
        orphans.iter().for_each(|o| fill(o));
        leases.into_iter().for_each(Lease::release);
        let env = BTreeMap::from([("SPIRA_HOME_REPO".to_string(), "spira".to_string())]);
        let registry = crate::repos::Registry::new(Some("spira|x\n"), &env, Path::new("x"));
        let limits = Limits {
            budget_bytes: 0,
            floor_pct: 10,
            registry: &registry,
        };
        let starts_after_one = || !orphans.iter().all(|o| o.exists());
        let now = SystemTime::now();
        let bases = std::slice::from_ref(&base);
        let cut = sweep(bases, &limits, &starts_after_one, now, &roomy, &ten);
        assert!(cut.deferred, "{cut:?}");
        assert_eq!(cut.trimmed.len(), 1, "{cut:?}");
        assert!(cut.deleted.is_empty() && cut.no_room.is_none(), "{cut:?}");
        assert_eq!(orphans.iter().filter(|o| o.exists()).count(), 1);
    }

    /// A released folder under a trim, as a pass holds it.
    fn being_trimmed(base: &Path) -> (PathBuf, Trimming) {
        let first = lease(base, "a");
        let dir = first.dir().to_path_buf();
        first.release();
        let trimming = Trimming::begin(&dir, try_lock(&dir).unwrap());
        (dir, trimming)
    }

    /// The folder a lease gets when `trimming` ends as the lease reaches `at`.
    fn leased_when_the_trim_ends(base: &Path, trimming: Trimming, at: Step) -> PathBuf {
        let mut trimming = Some(trimming);
        let bases = [base.to_path_buf()];
        let got = lease_noting(&bases, "b", "spira", 9, HolderKind::Hand, None, &mut |s| {
            if s == at {
                trimming.take();
            }
        })
        .unwrap();
        assert!(trimming.is_none(), "the lease never got that far");
        got.dir().to_path_buf()
    }

    #[test_id(tm2c7hq)]
    #[test]
    fn a_lease_waits_for_a_folder_being_trimmed_rather_than_start_a_cold_one() {
        let d = testkit::TempDir::new("pool-trim-wait");
        let base = d.path().join("base");
        let (dir, trimming) = being_trimmed(&base);
        let got = leased_when_the_trim_ends(&base, trimming, Step::Waiting);
        assert_eq!(got, dir);
    }

    #[test_id(tw4k9rb)]
    #[test]
    fn a_lease_takes_a_folder_whose_trim_ends_just_after_its_lock_was_found_held() {
        let d = testkit::TempDir::new("pool-trim-ends");
        let base = d.path().join("base");
        let (dir, trimming) = being_trimmed(&base);
        let got = leased_when_the_trim_ends(&base, trimming, Step::FoundHeld);
        assert_eq!(got, dir);
    }

    #[test_id(td3n7vk)]
    #[test]
    fn a_named_lease_out_of_time_takes_a_folder_whose_trim_ends_as_it_is_found_held() {
        let d = testkit::TempDir::new("pool-trim-named");
        let base = d.path().join("base");
        let (dir, trimming) = being_trimmed(&base);
        let mut trimming = Some(trimming);
        let got = lease_dir_stepping(
            std::slice::from_ref(&base),
            &dir,
            "b",
            HolderKind::Hand,
            "a",
            std::time::Duration::ZERO,
            &mut |s| {
                if s == Step::FoundHeld {
                    trimming.take();
                }
            },
        );
        assert_eq!(got.unwrap().unwrap().dir(), dir);
    }

    #[test_id(tf2x8jr)]
    #[test]
    fn a_folder_whose_trim_ends_as_it_is_found_held_is_not_counted_against_room() {
        let d = testkit::TempDir::new("pool-trim-room");
        let base = d.path().join("base");
        let (dir, trimming) = being_trimmed(&base);
        let mut trimming = Some(trimming);
        assert!(takeable_by_a_lease(&dir, &mut |_| {
            trimming.take();
        }));
        assert!(trimming.is_none(), "the folder was never found held");
    }

    #[test_id(tn6c3xf)]
    #[test]
    fn a_trim_half_ended_has_a_folder_a_lease_can_take() {
        let d = testkit::TempDir::new("pool-trim-half");
        let base = d.path().join("base");
        let (dir, mut trimming) = being_trimmed(&base);
        trimming.end(|| {
            assert!(side(&dir, "trim").exists(), "the lock goes first");
            assert_eq!(lease(&base, "b").dir(), dir);
        });
        assert!(!side(&dir, "trim").exists());
    }

    #[test_id(tb8h5qm)]
    #[test]
    fn a_trim_ending_leaves_the_mark_a_later_trim_wrote() {
        let d = testkit::TempDir::new("pool-trim-later");
        let base = d.path().join("base");
        let (dir, mut first) = being_trimmed(&base);
        let mut later = None;
        first.end(|| later = Some(Trimming::begin(&dir, try_lock(&dir).unwrap())));
        assert!(side(&dir, "trim").exists());
        drop(later);
        assert!(!side(&dir, "trim").exists());
    }

    #[test_id(ti6w2kp)]
    #[test]
    fn a_pass_makes_a_dead_holders_folder_and_an_unmarked_one_leasable_again() {
        let d = testkit::TempDir::new("pool-reindex");
        let base = d.path().join("base");
        let folders = [lease(&base, "a"), lease(&base, "b")];
        let dirs = [
            folders[0].dir().to_path_buf(),
            folders[1].dir().to_path_buf(),
        ];
        folders.into_iter().for_each(Lease::release);
        let repo = base.join("spira");
        unmark(&Index::read(&repo), &dirs[0]);
        unmark(&Index::read(&repo), &dirs[1]);
        std::fs::write(side(&dirs[1], "live"), "").unwrap();
        pass(&base, 1000, false, &ten, &roomy);
        let again = [lease(&base, "c"), lease(&base, "e")];
        assert!(again.iter().all(|l| dirs.iter().any(|d| d == l.dir())));
    }

    #[test_id(tu3m8sb)]
    #[test]
    fn a_pass_deletes_unregistered_and_surplus_folders_and_reports_what_it_did() {
        let d = testkit::TempDir::new("pool-gone");
        let base = d.path().join("base");
        let bases = [base.clone()];
        let one = lease(&base, "a");
        let two = lease(&base, "b");
        let other = lease_for(&bases, "c", "gone", 9, HolderKind::Hand).unwrap();
        let stranger = other.dir().to_path_buf();
        other.release();
        let surplus = two.dir().to_path_buf();
        two.release();
        one.release();
        let repo = base.join("spira");
        let peaks = r#"{"version":1,"peaks":[{"at":"2026-01-01T00:00:00.000000000Z","live":1}]}"#;
        std::fs::write(repo.join(PEAKS_FILE), peaks).unwrap();
        let done = pass(&base, 1000, false, &ten, &roomy);
        let why: Vec<_> = done
            .deleted
            .iter()
            .map(|g| (g.dir.clone(), g.why_label()))
            .collect();
        assert_eq!(why.len(), 2, "{why:?}");
        assert!(why.contains(&(stranger, "unregistered")), "{why:?}");
        assert!(why.contains(&(surplus, "surplus")), "{why:?}");
        let named: BTreeSet<&str> = done.samples.iter().map(|s| s.name).collect();
        for name in [
            "build_dir_pool_bytes",
            "build_dir_budget_bytes",
            "build_dir_base_bytes",
            "build_dir_reap_bytes",
            "build_dir_evicted",
        ] {
            assert!(named.contains(name), "{name}: {named:?}");
        }
    }

    #[test_id(tg5r1cz)]
    #[test]
    fn a_round_starting_during_the_walk_stops_it_and_the_next_pass_walks_again() {
        let d = testkit::TempDir::new("pool-walk-stops");
        let base = d.path().join("base");
        let leases = [lease(&base, "a"), lease(&base, "b")];
        leases.into_iter().for_each(Lease::release);
        let walks = std::cell::Cell::new(0);
        let size = |p: &Path| {
            walks.set(walks.get() + 1);
            ten(p)
        };
        let env = BTreeMap::from([("SPIRA_HOME_REPO".to_string(), "spira".to_string())]);
        let registry = crate::repos::Registry::new(Some("spira|x\n"), &env, Path::new("x"));
        let limits = Limits {
            budget_bytes: 1000,
            floor_pct: 10,
            registry: &registry,
        };
        let building = || walks.get() > 0;
        let bases = std::slice::from_ref(&base);
        let now = SystemTime::now();
        let used = |_: &Path| {
            Some(Disk {
                used: 50,
                free: 50,
                total: 100,
            })
        };
        let cut = sweep(bases, &limits, &building, now, &used, &size);
        assert!(cut.deferred && cut.deleted.is_empty(), "{cut:?}");
        assert_eq!(walks.get(), 1);
        pass(&base, 40, false, &size, &used);
        assert!(walks.get() > 1, "the folder left unsized is walked");
    }

    #[test_id(to9b4hn)]
    #[test]
    fn a_pool_over_budget_on_a_roomy_disk_refuses_no_folder() {
        let d = testkit::TempDir::new("pool-over");
        let base = d.path().join("base");
        let held = lease(&base, "a");
        let done = pass(&base, 1, false, &ten, &roomy);
        assert!(done.no_room.is_none(), "{done:?}");
        assert!(done.notes.iter().any(|n| n.contains("budget")), "{done:?}");
        lease(&base, "b");
        drop(held);
    }

    #[test_id(tk8d3rv)]
    #[test]
    fn a_short_disk_is_relieved_by_deleting_from_that_disk_and_a_new_folders_size_is_learnt() {
        let d = testkit::TempDir::new("pool-short");
        let base = d.path().join("base");
        let first = lease(&base, "a");
        pass(&base, 1000, false, &ten, &roomy);
        let second = lease(&base, "b");
        let dirs = [first.dir().to_path_buf(), second.dir().to_path_buf()];
        dirs.iter().for_each(|f| fill(&f.join("x")));
        first.release();
        second.release();
        let walked = std::cell::RefCell::new(Vec::new());
        let size = |p: &Path| {
            walked.borrow_mut().push(p.to_path_buf());
            ten(p)
        };
        pass(&base, 1000, false, &size, &roomy);
        assert!(walked.borrow().contains(&dirs[1]), "{walked:?}");
        let short = |_: &Path| {
            Some(Disk {
                used: 95,
                free: 5,
                total: 100,
            })
        };
        let gone = pass(&base, 1000, false, &ten, &short).deleted;
        assert_eq!(gone.len(), 1, "{gone:?}");
    }

    #[test_id(tw3k9fe)]
    #[test]
    fn nothing_is_walked_within_budget_and_eviction_stops_once_enough_is_freed() {
        let d = testkit::TempDir::new("pool-budget");
        let base = d.path().join("base");
        let leases = [lease(&base, "a"), lease(&base, "b"), lease(&base, "c")];
        let folders: Vec<PathBuf> = leases.iter().map(|l| l.dir().to_path_buf()).collect();
        folders.iter().for_each(|f| fill(&f.join("x")));
        let [a, b, live] = leases;
        a.release();
        b.release();
        let walks = std::cell::Cell::new(0);
        let size = |p: &Path| {
            walks.set(walks.get() + 1);
            ten(p)
        };
        pass(&base, 1000, false, &size, &roomy);
        assert!(walks.get() > 0, "the first pass learns the sizes");
        walks.set(0);
        pass(&base, 1000, false, &size, &roomy);
        assert_eq!(walks.get(), 0);
        let gone = pass(&base, 25, false, &size, &roomy).deleted;
        assert_eq!(gone.len(), 1, "one of the two idle ones: {gone:?}");
        assert!(folders[2].join("x").exists(), "the live one stays");
        drop(live);
    }

    #[test_id(tb7r4xn)]
    #[test]
    fn with_nothing_idle_to_delete_the_service_says_why_and_a_new_folder_is_refused() {
        let d = testkit::TempDir::new("pool-no-room");
        let base = d.path().join("base");
        let held = lease(&base, "a");
        let full = |_: &Path| {
            Some(Disk {
                used: 100,
                free: 1,
                total: 100,
            })
        };
        let said = pass(&base, 1000, false, &ten, &full).no_room.unwrap();
        assert!(said.contains("10% floor"), "{said}");
        let refused = lease_for(
            std::slice::from_ref(&base),
            "b",
            "spira",
            9,
            HolderKind::Hand,
        )
        .unwrap_err();
        assert!(
            matches!(refused, LeaseError::NoRoom(ref why) if *why == said),
            "{refused}"
        );
        assert!(held.dir().is_dir());
        assert!(
            base.join(RELEASED_DIR).join(LOW_SPACE).exists(),
            "the refusal wakes the service"
        );
        pass(&base, 1000, false, &ten, &roomy);
        lease(&base, "b");
    }

    fn short(free: u64) -> impl Fn(&Path) -> Option<Disk> {
        move |_| {
            Some(Disk {
                used: 100 - free,
                free,
                total: 100,
            })
        }
    }

    #[test_id(tv6c2ma)]
    #[test]
    fn while_a_round_builds_the_word_on_room_follows_the_disk_and_the_next_lease_succeeds() {
        let d = testkit::TempDir::new("pool-round-room");
        let base = d.path().join("base");
        let bases = std::slice::from_ref(&base);
        let _held = lease(&base, "a");
        let second = || lease_for(bases, "b", "spira", 9, HolderKind::Hand);
        pass(&base, 1000, true, &ten, &short(1));
        assert!(
            no_room(&base).is_none(),
            "a round can delete nothing to tell"
        );
        pass(&base, 1000, false, &ten, &short(1));
        let still = pass(&base, 1000, true, &ten, &short(2));
        assert!(still.deferred, "{still:?}");
        let said = second().unwrap_err().to_string();
        assert!(said.contains("has 2 bytes free"), "{said}");
        pass(&base, 1000, true, &ten, &roomy);
        second().unwrap();
    }

    #[test_id(th8w3qr)]
    #[test]
    fn the_service_is_woken_to_look_again_only_while_it_says_there_is_no_room() {
        let d = testkit::TempDir::new("pool-recheck");
        let base = d.path().join("base");
        let bases = std::slice::from_ref(&base);
        let mark = base.join(RELEASED_DIR).join(LOW_SPACE);
        pass(&base, 1000, false, &ten, &roomy);
        recheck_room(bases).unwrap();
        assert!(!mark.exists());
        pass(&base, 1000, false, &ten, &short(1));
        recheck_room(bases).unwrap();
        assert!(mark.exists());
    }

    #[test_id(tn3f9kd)]
    #[test]
    fn a_repository_is_refused_for_room_only_with_no_folder_it_may_take() {
        let d = testkit::TempDir::new("pool-refused");
        let base = d.path().join("base");
        let bases = std::slice::from_ref(&base);
        let refused = |repo| refused_for_room(bases, repo).unwrap();
        let held = lease(&base, "a");
        assert!(!refused("spira"), "nothing is said yet");
        pass(&base, 1000, false, &ten, &short(1));
        assert!(refused("spira") && refused("other"));
        assert!(!base.join("other").exists());
        held.release();
        assert!(!refused("spira"), "an idle folder is there to take");
        lease(&base, "b").release_reserved("sp-g").unwrap();
        assert!(refused("spira"), "a gate's folder is not");
    }

    #[test_id(te5j8wt)]
    #[test]
    fn a_directory_that_cannot_be_removed_is_not_reported_evicted() {
        use std::os::unix::fs::PermissionsExt;
        let d = testkit::TempDir::new("pool-unremovable");
        let base = d.path().join("base");
        let stray = base.join("leftover");
        let sealed = stray.join("sealed");
        fill(&sealed.join("x"));
        let old = SystemTime::now() - PROFILE_IDLE_AFTER * 2;
        for p in [sealed.join("x"), sealed.clone(), stray.clone()] {
            std::fs::File::open(p).unwrap().set_modified(old).unwrap();
        }
        let set = |mode| {
            std::fs::set_permissions(&sealed, std::fs::Permissions::from_mode(mode)).unwrap()
        };
        set(0o555);
        let done = pass(&base, 1, false, &ten, &roomy);
        let kept = stray.is_dir();
        set(0o755);
        assert!(kept, "the directory could be removed after all");
        assert!(done.deleted.is_empty(), "{done:?}");
        assert!(done.notes.iter().any(|n| n.contains("budget")), "{done:?}");
    }

    #[cfg(target_os = "linux")]
    static STATFS_CALLS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

    #[cfg(target_os = "linux")]
    extern "C" fn count_statfs(_: libc::c_int) {
        STATFS_CALLS.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }

    /// Trap every `statfs` and `fstatfs` this thread makes from now on, and count it.
    #[cfg(target_os = "linux")]
    fn trap_statfs() {
        let stmt = |code: u32, k: u32| libc::sock_filter {
            code: code as u16,
            jt: 0,
            jf: 0,
            k,
        };
        let jeq = |k: libc::c_long, jt: u8| libc::sock_filter {
            code: (libc::BPF_JMP | libc::BPF_JEQ | libc::BPF_K) as u16,
            jt,
            jf: 0,
            k: k as u32,
        };
        let ret = libc::BPF_RET | libc::BPF_K;
        let mut filter = [
            stmt(libc::BPF_LD | libc::BPF_W | libc::BPF_ABS, 0),
            jeq(libc::SYS_statfs, 2),
            jeq(libc::SYS_fstatfs, 1),
            stmt(ret, libc::SECCOMP_RET_ALLOW),
            stmt(ret, libc::SECCOMP_RET_TRAP),
        ];
        let prog = libc::sock_fprog {
            len: filter.len() as u16,
            filter: filter.as_mut_ptr(),
        };
        // SAFETY: the handler only adds to an atomic; the filter outlives both calls.
        unsafe {
            libc::signal(
                libc::SIGSYS,
                count_statfs as *const () as libc::sighandler_t,
            );
            assert_eq!(libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0), 0);
            let set = libc::prctl(libc::PR_SET_SECCOMP, libc::SECCOMP_MODE_FILTER, &prog);
            assert_eq!(set, 0, "{}", std::io::Error::last_os_error());
        }
    }

    /// How many times a directory under `root` was opened while `run` ran.
    #[cfg(target_os = "linux")]
    fn directory_reads(root: &Path, run: impl FnOnce()) -> usize {
        let fd = unsafe { libc::inotify_init1(libc::IN_NONBLOCK) };
        assert!(fd >= 0);
        let mut todo = vec![root.to_path_buf()];
        while let Some(d) = todo.pop() {
            todo.extend(dirs(&d));
            let c = std::ffi::CString::new(d.as_os_str().as_encoded_bytes()).unwrap();
            // SAFETY: a NUL-terminated path on a descriptor we own.
            assert!(unsafe { libc::inotify_add_watch(fd, c.as_ptr(), libc::IN_OPEN) } >= 0);
        }
        run();
        let (mut reads, mut buf) = (0, [0u8; 8192]);
        loop {
            // SAFETY: reading into a buffer we own, of the length given.
            let n = unsafe { libc::read(fd, buf.as_mut_ptr().cast(), buf.len()) };
            if n <= 0 {
                break;
            }
            let mut at = 0;
            while at < n as usize {
                let word =
                    |o: usize| u32::from_ne_bytes(buf[at + o..at + o + 4].try_into().unwrap());
                // A watched directory reports its own open with no name; its parent's names it.
                if word(4) & libc::IN_ISDIR != 0 && word(12) == 0 {
                    reads += 1;
                }
                at += 16 + word(12) as usize;
            }
        }
        // SAFETY: closing our own descriptor.
        unsafe { libc::close(fd) };
        reads
    }

    #[cfg(target_os = "linux")]
    #[test_id(td5j1ha)]
    #[test]
    fn a_lease_and_a_release_read_a_few_directories_and_no_free_space() {
        let d = testkit::TempDir::new("pool-count");
        let base = d.path().join("base");
        let folders = [lease(&base, "a"), lease(&base, "b")];
        for l in &folders {
            for i in 0..200 {
                fill(&l.dir().join(format!("debug/deps/u{i}/f")));
            }
        }
        folders.into_iter().for_each(Lease::release);
        let all = directory_reads(&base, || {
            crate::build::size_of(&base);
        });
        assert!(all > 400, "positive control: {all}");
        std::thread::scope(|s| {
            s.spawn(|| {
                trap_statfs();
                let reads = directory_reads(&base, || lease(&base, "c").release());
                assert!(reads <= 24, "{reads} directory reads");
                assert_eq!(STATFS_CALLS.load(std::sync::atomic::Ordering::SeqCst), 0);
                // The trapped call fills nothing in, so no arithmetic may follow it.
                let c = std::ffi::CString::new(base.as_os_str().as_encoded_bytes()).unwrap();
                // SAFETY: a NUL-terminated path and a zeroed struct we own.
                unsafe { libc::statvfs(c.as_ptr(), &mut std::mem::zeroed()) };
                assert_eq!(
                    STATFS_CALLS.load(std::sync::atomic::Ordering::SeqCst),
                    1,
                    "positive control"
                );
            });
        });
    }
}
