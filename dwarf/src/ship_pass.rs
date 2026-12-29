//! `dwarf ship-pass`: uploads every finished session the bucket lacks, and the record of every
//! shipped job that has settled. Woken by a session's end; nothing else starts it.
//!
//! The shipped list, `<run>/ship/shipped`, is the only memory of what went up: the uploader can
//! only add objects, so the bucket is never listed. A failed upload leaves no entry and is tried
//! by the next pass.

use std::cell::Cell;
use std::collections::{BTreeMap, HashSet};
use std::io::Write;
use std::path::{Path, PathBuf};

use serde_json::Value;
use spira_config::history;
use state_store_sqlite::durability::put::{PutNew, Uploader};

pub const DIR: &str = "ship";
pub(crate) const SHIPPED: &str = "shipped";
const LOCK: &str = "pass.lock";
pub const OLD: &str = "old";
const WAKE: &str = "wake";
pub(crate) const STAGE: &str = "stage";

pub struct Host {
    pub run: PathBuf,
    pub mark: String,
    pub prefix: String,
    /// Most old jobs (converted logs) one pass uploads.
    pub old_per_pass: usize,
    /// Most raw logs one pass removes.
    pub remove_per_pass: usize,
    /// Set by a signal: the removal step stops and the pass still prints its counts.
    pub stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
    pub uploader: Uploader,
    /// Repository of an item with no `repo:` label.
    pub home_repo: String,
    /// The size of the object at a key in the bucket, read with the lake reader's key.
    pub size: Size,
}

pub type Size = Box<dyn Fn(&str) -> Result<Option<u64>, String>>;

thread_local! {
    static READ: Cell<(usize, u64)> = const { Cell::new((0, 0)) };
}

/// Every file the pass reads goes through here, so the counts line can say how much it read.
pub(crate) fn read(path: &Path) -> std::io::Result<Vec<u8>> {
    let b = std::fs::read(path)?;
    READ.with(|r| {
        let (n, t) = r.get();
        r.set((n + 1, t + b.len() as u64));
    });
    Ok(b)
}

pub(crate) fn read_to_string(path: &Path) -> std::io::Result<String> {
    String::from_utf8(read(path)?)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))
}

#[derive(Default)]
pub struct Pass {
    pub shipped: usize,
    pub candidates: usize,
    pub refused: Vec<String>,
    pub dropped_lines: usize,
    pub uploaded: usize,
    pub already_there: usize,
    pub withheld: BTreeMap<&'static str, usize>,
    pub removed: usize,
    pub kept: BTreeMap<&'static str, usize>,
    pub files_read: usize,
    pub bytes_read: u64,
}

impl Pass {
    /// Something was due, none of it shipped, and every refusal gave the same reason.
    pub fn failed(&self) -> bool {
        self.shipped == 0
            && self.candidates > 0
            && self.refused.len() == self.candidates
            && self.refused.windows(2).all(|w| w[0] == w[1])
    }
}

impl Pass {
    fn stored(&mut self, new: bool) {
        if new {
            self.uploaded += 1;
        } else {
            self.already_there += 1;
        }
    }

    fn withhold(&mut self, cause: &'static str) {
        *self.withheld.entry(cause).or_default() += 1;
    }

    pub(crate) fn keep(
        &mut self,
        reason: &'static str,
        file: &str,
        why: &str,
        err: &mut dyn Write,
    ) {
        let said = if why.is_empty() {
            String::new()
        } else {
            format!(": {why}")
        };
        writeln!(err, "ship-pass: kept {file}: {reason}{said}").ok();
        *self.kept.entry(reason).or_default() += 1;
    }

    pub(crate) fn removal_counts(&self) -> Option<String> {
        let kept: usize = self.kept.values().sum();
        if self.removed + kept == 0 {
            return None;
        }
        let by: Vec<String> = self.kept.iter().map(|(c, n)| format!("{c} {n}")).collect();
        let mut line = format!("ship-pass: raw logs removed {}, kept {kept}", self.removed);
        if !by.is_empty() {
            line += &format!(" ({})", by.join(", "));
        }
        Some(line)
    }

    fn tried(&self) -> usize {
        self.uploaded + self.already_there + self.withheld.values().sum::<usize>()
    }

    fn counts(&self) -> String {
        let by: Vec<String> = self
            .withheld
            .iter()
            .map(|(c, n)| format!("{c} {n}"))
            .collect();
        let withheld: usize = self.withheld.values().sum();
        let mut line = format!(
            "ship-pass: uploaded {}, already there {}, withheld {withheld}",
            self.uploaded, self.already_there
        );
        if !by.is_empty() {
            line += &format!(" ({})", by.join(", "));
        }
        line += &format!(
            ", files read {}, bytes read {}",
            self.files_read, self.bytes_read
        );
        line
    }
}

/// What the store says of a job: `spira-lc show`'s text, and `spira-lc content show --json`'s
/// text (the item's labels live there), `None` when it has none.
pub struct Job {
    pub show: String,
    pub content: Option<String>,
}

/// One read of the store for many jobs; a job the store has no row for is absent from the answer.
pub type Show<'a> = &'a dyn Fn(&[String]) -> Result<BTreeMap<String, Job>, String>;

/// Most ids one store read carries: a read of thousands outgrows the store's deadline.
pub const PAGE: usize = 100;

/// The store's answers so far this pass: a job is asked about once.
pub(crate) struct Jobs<'a> {
    store: Show<'a>,
    got: BTreeMap<String, Result<Option<Job>, String>>,
}

impl<'a> Jobs<'a> {
    pub(crate) fn new(store: Show<'a>) -> Self {
        Jobs {
            store,
            got: BTreeMap::new(),
        }
    }

    /// Asks the store, a page of ids a read, for the jobs of `ids` it has not answered yet. A page
    /// that fails marks only its own jobs.
    pub(crate) fn load(&mut self, ids: &[String]) {
        let want: Vec<String> = ids
            .iter()
            .filter(|i| !self.got.contains_key(*i))
            .cloned()
            .collect();
        if want.is_empty() {
            return;
        }
        for page in want.chunks(PAGE) {
            match (self.store)(page) {
                Ok(mut rows) => {
                    for id in page {
                        let row = rows.remove(id);
                        self.got.insert(id.clone(), Ok(row));
                    }
                }
                Err(e) => {
                    for id in page {
                        self.got.insert(id.clone(), Err(e.clone()));
                    }
                }
            }
        }
    }

    pub(crate) fn get(&self, id: &str) -> Option<&Result<Option<Job>, String>> {
        self.got.get(id)
    }
}

pub(crate) struct Attempt {
    pub session: String,
    pub finished: bool,
    pub day: Option<String>,
}

fn has_result(line: &str) -> bool {
    line.contains("\"result\"")
        && serde_json::from_str::<Value>(line).is_ok_and(|v| v["type"] == "result")
}

/// The attempts of `<bead>.log` in order, and the day of the first mark.
pub(crate) fn attempts(log: &str, mark: &str, bead: &str) -> (Vec<Attempt>, Option<String>) {
    let prefix = format!("{mark} ");
    let mut out: Vec<Attempt> = vec![];
    let mut day = None;
    for line in log.lines() {
        if let Some(rest) = line.strip_prefix(&prefix) {
            let n = rest.split_whitespace().next().unwrap_or("0");
            let own = rest
                .split_whitespace()
                .find_map(|w| w.strip_prefix("at="))
                .and_then(|t| t.get(..10))
                .map(str::to_string);
            if day.is_none() {
                day.clone_from(&own);
            }
            if let Some(last) = out.last_mut() {
                last.finished = true;
            }
            out.push(Attempt {
                session: format!("{bead}.attempt-{n}"),
                finished: false,
                day: own,
            });
        } else if let Some(last) = out.last_mut() {
            if !last.finished && has_result(line) {
                last.finished = true;
            }
        }
    }
    (out, day)
}

/// Jobs with a saga in the run folder, and jobs the conversion listed as old; with each job's
/// reviewer numbers, from the one listing.
fn beads(host: &Host) -> BTreeMap<String, Vec<u32>> {
    let mut ids: BTreeMap<String, Vec<u32>> = BTreeMap::new();
    let mut reviews: Vec<(String, u32)> = vec![];
    for e in std::fs::read_dir(&host.run).into_iter().flatten().flatten() {
        let Ok(f) = e.file_name().into_string() else {
            continue;
        };
        let Some((stem, ext)) = f.rsplit_once('.') else {
            continue;
        };
        let Some(id) = stem.split('.').next() else {
            continue;
        };
        if !bead::looks_like_bead_id(&host.prefix, id) {
            continue;
        }
        if ext == "saga" {
            ids.entry(id.to_string()).or_default();
        }
        if matches!(ext, "saga" | "jsonl") {
            if let Some(n) = stem
                .strip_prefix(id)
                .and_then(|r| r.strip_prefix(".review-"))
                .and_then(|n| n.parse().ok())
            {
                reviews.push((id.to_string(), n));
            }
        }
    }
    for (id, n) in reviews {
        if let Some(v) = ids.get_mut(&id) {
            v.push(n);
        }
    }
    for id in load(&host.run.join(DIR).join(OLD))
        .iter()
        .filter_map(|s| s.split('.').next())
        .filter(|id| bead::looks_like_bead_id(&host.prefix, id))
    {
        ids.entry(id.to_string()).or_default();
    }
    for v in ids.values_mut() {
        v.sort_unstable();
        v.dedup();
    }
    ids
}

fn review_sessions(run: &Path, bead: &str, nums: &[u32]) -> Vec<Attempt> {
    nums.iter()
        .map(|n| {
            let raw = read_to_string(&run.join(format!("{bead}.review-{n}.jsonl")));
            Attempt {
                session: format!("{bead}.review-{n}"),
                finished: raw.is_ok_and(|t| t.lines().any(has_result)),
                day: None,
            }
        })
        .collect()
}

pub(crate) fn load(path: &Path) -> HashSet<String> {
    std::fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .map(str::to_string)
        .collect()
}

pub(crate) fn record(path: &Path, line: &str) -> std::io::Result<()> {
    let mut f = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)?;
    writeln!(f, "{line}")
}

/// The object is stored: `true` uploaded now, `false` already there.
fn put(up: &Uploader, file: &Path, key: &str) -> Result<bool, String> {
    match up.put_new(file, key) {
        Ok(()) => Ok(true),
        Err(PutNew::Exists) => Ok(false),
        Err(PutNew::Failed(e)) => Err(e),
    }
}

fn session_files(session: &str) -> [String; 2] {
    [format!("{session}.saga.zst"), format!("{session}.raw.zst")]
}

/// The file stem of the saga that holds a session: a job's attempts share `<job>.saga`.
fn saga_stem<'a>(session: &'a str, bead: &'a str) -> &'a str {
    if session.contains(".review-") {
        session
    } else {
        bead
    }
}

fn ship_bead(
    host: &Host,
    bead: &str,
    repo: &str,
    first_day: &str,
    wanted: &[&Attempt],
    tally: &mut Pass,
    err: &mut dyn Write,
) -> usize {
    let state = host.run.join(DIR).join(SHIPPED);
    let stage = host.run.join(DIR).join(STAGE).join(bead);
    let _ = std::fs::remove_dir_all(&stage);
    let crate::ship_files::Produced {
        dropped, faults, ..
    } = crate::ship_files::produce(&files_host(host), bead, &stage);
    tally.dropped_lines += dropped;
    let mut shipped = 0;
    for a in wanted {
        let kind = a.session.split_once('.').map_or("", |(_, k)| k);
        let mut ok = true;
        let day = a.day.as_deref().unwrap_or(first_day);
        let has_saga = host
            .run
            .join(format!("{}.saga", saga_stem(&a.session, bead)))
            .is_file();
        for name in session_files(&a.session) {
            if name.ends_with(".saga.zst") && !has_saga {
                continue;
            }
            let file = stage.join(&name);
            let suffix = name
                .rsplitn(3, '.')
                .take(2)
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
                .collect::<Vec<_>>()
                .join(".");
            if !file.is_file() {
                let input = if suffix == "saga.zst" {
                    format!("{}.saga", saga_stem(&a.session, bead))
                } else if a.session.contains(".review-") {
                    format!("{}.jsonl", a.session)
                } else {
                    format!("{bead}.log")
                };
                let fault = faults.iter().find(|f| f.file.is_empty() || f.file == input);
                let (cause, said) = match fault {
                    None => ("no input", format!("no input: {input} has no {kind}")),
                    Some(f) if f.refused => ("refused", format!("refused: {}", f.why)),
                    Some(f) => ("failed", format!("failed: {}", f.why)),
                };
                writeln!(err, "ship-pass: {bead} {kind}: {suffix} withheld, {said}").ok();
                tally.withhold(cause);
                ok = false;
                continue;
            }
            let key = format!("sessions/repo={repo}/date={day}/{bead}/{kind}.{suffix}");
            match put(&host.uploader, &file, &key) {
                Ok(new) => tally.stored(new),
                Err(e) => {
                    writeln!(err, "ship-pass: {bead} {kind}: {key}: {e}").ok();
                    tally.withhold("upload failed");
                    ok = false;
                }
            }
        }
        if ok && record(&state, &format!("session {}", a.session)).is_ok() {
            shipped += 1;
        }
    }
    let _ = std::fs::remove_dir_all(&stage);
    shipped
}

pub(crate) fn files_host(host: &Host) -> crate::ship_files::Host {
    crate::ship_files::Host {
        run: host.run.clone(),
        mark: host.mark.clone(),
        prefix: host.prefix.clone(),
    }
}

pub(crate) fn repo_of(content: &str, home: &str) -> Result<String, String> {
    let v: Value = serde_json::from_str(content.trim()).map_err(|e| format!("not JSON: {e}"))?;
    let item = v.get(0).unwrap_or(&v);
    Ok(item["labels"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .find_map(|l| l.strip_prefix("repo:"))
        .filter(|r| !r.is_empty())
        .unwrap_or(home)
        .to_string())
}

pub(crate) fn settled(text: &str) -> Result<bool, String> {
    Ok(spira_store::lc_state::parse_show(text)?.is_some_and(|r| r.terminal()))
}

pub fn scan(host: &Host, show: Show, err: &mut dyn Write) -> usize {
    pass(host, show, err).shipped
}

struct Cand {
    bead: String,
    is_old: bool,
    day: Option<String>,
    wanted: Vec<Attempt>,
    held: bool,
    job_done: bool,
}

fn decide(
    host: &Host,
    bead: &str,
    nums: &[u32],
    is_old: bool,
    done: &HashSet<String>,
) -> Option<Cand> {
    let (mut sessions, day) = read_to_string(&host.run.join(format!("{bead}.log")))
        .map(|t| attempts(&t, &host.mark, bead))
        .unwrap_or_default();
    sessions.extend(review_sessions(&host.run, bead, nums));
    let job_done = done.contains(&format!("job {bead}"));
    let held = sessions
        .iter()
        .any(|a| done.contains(&format!("session {}", a.session)));
    let wanted: Vec<Attempt> = sessions
        .into_iter()
        .filter(|a| a.finished && !done.contains(&format!("session {}", a.session)))
        .collect();
    if wanted.is_empty() && (job_done || !held) {
        return None;
    }
    Some(Cand {
        bead: bead.to_string(),
        is_old,
        day,
        wanted,
        held,
        job_done,
    })
}

/// One scan of the run folder: the object-sets shipped (sessions and jobs), and what was refused.
/// A job whose record is shipped is not opened again; the store is asked once for the jobs the
/// pass decides on, in rounds only when old jobs it refused leave room under the bound.
pub fn pass(host: &Host, show: Show, err: &mut dyn Write) -> Pass {
    let mut out = Pass::default();
    READ.with(|r| r.set((0, 0)));
    let dir = host.run.join(DIR);
    let _ = std::fs::create_dir_all(&dir);
    let state = dir.join(SHIPPED);
    let done = load(&state);
    let old = load(&dir.join(OLD));
    let old_beads: HashSet<&str> = old.iter().filter_map(|s| s.split('.').next()).collect();
    let held_beads: HashSet<&str> = done
        .iter()
        .filter_map(|l| l.strip_prefix("session "))
        .filter_map(|s| s.split('.').next())
        .collect();
    let mut jobs = Jobs::new(show);
    let mut round: Vec<Cand> = vec![];
    let mut old_queue: Vec<(String, Vec<u32>)> = vec![];
    for (bead, nums) in beads(host) {
        if done.contains(&format!("job {bead}")) {
            continue;
        }
        if old_beads.contains(bead.as_str()) {
            old_queue.push((bead, nums));
        } else {
            round.extend(decide(host, &bead, &nums, false, &done));
        }
    }
    old_queue.sort_by_key(|(b, _)| !held_beads.contains(b.as_str()));
    let mut old_queue = old_queue.into_iter();
    let mut old_used = 0;
    loop {
        let mut room = host.old_per_pass.saturating_sub(old_used);
        while room > 0 {
            let Some((bead, nums)) = old_queue.next() else {
                break;
            };
            if let Some(c) = decide(host, &bead, &nums, true, &done) {
                room -= usize::from(!c.wanted.is_empty());
                round.push(c);
            }
        }
        if round.is_empty() {
            break;
        }
        let ids: Vec<String> = round.iter().map(|c| c.bead.clone()).collect();
        jobs.load(&ids);
        for c in std::mem::take(&mut round) {
            old_used += settle(host, &mut jobs, &c, &dir, &mut out, err);
        }
        if old_used >= host.old_per_pass {
            break;
        }
    }
    if out.dropped_lines > 0 {
        writeln!(
            err,
            "ship-pass: {} lines that are not JSON dropped from raw logs",
            out.dropped_lines
        )
        .ok();
    }
    let mut kept = Vec::new();
    crate::ship_remove::run(host, &mut jobs, &mut out, &mut kept);
    retire(host, &mut jobs, &load(&state), &mut out, &mut kept);
    let (files, bytes) = READ.with(Cell::get);
    out.files_read = files;
    out.bytes_read = bytes;
    if out.tried() > 0 {
        writeln!(err, "{}", out.counts()).ok();
    }
    err.write_all(&kept).ok();
    if let Some(line) = out.removal_counts() {
        writeln!(err, "{line}").ok();
    }
    out
}

/// An item leaves the run folder once its job's record is shipped and no raw log of it is left to
/// remove; one with no session has nothing to ship and leaves when it is finished.
fn retire(
    host: &Host,
    jobs: &mut Jobs,
    done: &HashSet<String>,
    out: &mut Pass,
    err: &mut dyn Write,
) {
    let Ok(items) = history::by_item(&host.run, &host.prefix) else {
        return;
    };
    let bare: Vec<String> = items
        .iter()
        .filter(|(_, files)| !history::has_session(files))
        .map(|(id, _)| id.clone())
        .collect();
    jobs.load(&bare);
    for (id, files) in items {
        let due = if history::has_session(&files) {
            done.contains(&format!("job {id}")) && !history::has_raw_log(&id, &files)
        } else {
            matches!(jobs.get(&id), Some(Ok(Some(j))) if settled(&j.show) == Ok(true))
        };
        if !due || history::has_holder_record(&files) && strand::probe::holder_alive(&host.run, &id)
        {
            continue;
        }
        if let Err(e) = history::retire(&host.run, &id, &files) {
            out.keep("not retired", &id, &e.to_string(), err);
        }
    }
}

/// Ships what is due of one job; 1 when it was an old job that shipped, else 0.
fn settle(
    host: &Host,
    jobs: &mut Jobs,
    c: &Cand,
    dir: &Path,
    out: &mut Pass,
    err: &mut dyn Write,
) -> usize {
    let (bead, state) = (&c.bead, dir.join(SHIPPED));
    out.candidates += 1;
    let mut refuse = |why: String| {
        writeln!(err, "ship-pass: {bead}: {why}").ok();
        out.refused.push(why);
    };
    let Some(day) = &c.day else {
        refuse("no attempt mark in its log, so no date".into());
        return 0;
    };
    let job = match jobs.get(bead) {
        Some(Ok(Some(j))) => j,
        Some(Ok(None)) | None => {
            refuse("the store has no row for it".into());
            return 0;
        }
        Some(Err(e)) => {
            refuse(e.clone());
            return 0;
        }
    };
    let found = settled(&job.show).and_then(|settled| {
        let content = job
            .content
            .as_deref()
            .ok_or("the store has no content for it")?;
        Ok((repo_of(content, &host.home_repo)?, settled))
    });
    let (repo, settled) = match found {
        Ok(p) => p,
        Err(e) => {
            refuse(e);
            return 0;
        }
    };
    let mut old_shipped = 0;
    if !c.wanted.is_empty() {
        let wanted: Vec<&Attempt> = c.wanted.iter().collect();
        let n = ship_bead(host, bead, &repo, day, &wanted, out, err);
        out.shipped += n;
        old_shipped = usize::from(c.is_old);
    }
    let held_now = c.held || !c.wanted.is_empty();
    if settled && !c.job_done && held_now {
        let tmp = dir.join(format!(".{bead}.json"));
        let key = format!("jobs/date={day}/{bead}.json");
        let sent = std::fs::write(&tmp, job.show.trim_end().to_string() + "\n")
            .map_err(|e| e.to_string())
            .and_then(|()| put(&host.uploader, &tmp, &key));
        let _ = std::fs::remove_file(&tmp);
        match sent {
            Ok(new) => {
                out.stored(new);
                if record(&state, &format!("job {bead}")).is_ok() {
                    out.shipped += 1;
                }
            }
            Err(e) => {
                writeln!(err, "ship-pass: {bead}: {key}: {e}").ok();
                out.withhold("upload failed");
            }
        }
    }
    old_shipped
}

/// Wakes are not queued: a wake that finds a pass running leaves a mark, and the running pass
/// scans again once it lets go of the lock, so a session that ended mid-pass is shipped too.
pub fn run(host: &Host, show: Show, err: &mut dyn Write) -> i32 {
    let dir = host.run.join(DIR);
    if let Err(e) = std::fs::create_dir_all(&dir) {
        writeln!(err, "ship-pass: {}: {e}", dir.display()).ok();
        return 1;
    }
    let wake = dir.join(WAKE);
    let _ = std::fs::write(&wake, "");
    let Ok(lockfile) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir.join(LOCK))
    else {
        return 1;
    };
    loop {
        let fd = std::os::fd::AsRawFd::as_raw_fd(&lockfile);
        // SAFETY: fd is open for as long as lockfile lives.
        if unsafe { libc::flock(fd, libc::LOCK_EX | libc::LOCK_NB) } != 0 {
            return 0;
        }
        let _ = std::fs::remove_file(&wake);
        let p = pass(host, show, err);
        let failed = p.failed();
        // SAFETY: as above.
        unsafe { libc::flock(fd, libc::LOCK_UN) };
        if !wake.exists() {
            return i32::from(failed);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MARK: &str = "=== spira attempt";

    #[test_id(t6shp01)]
    #[test]
    fn an_attempt_is_finished_by_its_result_line_or_a_later_attempt() {
        let log = format!(
            "{MARK} 1 dwarf=a at=2026-12-17T01:02:03Z kept=0\n{{\"type\":\"assistant\"}}\n{MARK} 2 dwarf=a at=2026-12-18T00:00:00Z kept=9\n{{\"type\":\"result\"}}\n{MARK} 3 dwarf=a at=x kept=1\n{{\"type\":\"assistant\"}}\n"
        );
        let (a, day) = attempts(&log, MARK, "sp-x");
        let got: Vec<_> = a.iter().map(|a| (a.session.as_str(), a.finished)).collect();
        assert_eq!(
            got,
            [
                ("sp-x.attempt-1", true),
                ("sp-x.attempt-2", true),
                ("sp-x.attempt-3", false)
            ]
        );
        assert_eq!(day.as_deref(), Some("2026-12-17"));
    }
}
