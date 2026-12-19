//! `dwarf ship-pass`: uploads every finished session the bucket lacks, and the record of every
//! shipped job that has settled. Woken by a session's end; nothing else starts it.
//!
//! The shipped list, `<run>/ship/shipped`, is the only memory of what went up: the uploader can
//! only add objects, so the bucket is never listed. A failed upload leaves no entry and is tried
//! by the next pass.

use std::collections::{BTreeMap, HashSet};
use std::io::Write;
use std::path::{Path, PathBuf};

use serde_json::Value;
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
    pub uploader: Uploader,
    /// Repository of an item with no `repo:` label.
    pub home_repo: String,
    /// `spira-lc content show <id> --json`'s text: the item's labels live there, not in `Show`.
    pub content: Content,
    /// The size of the object at a key in the bucket, read with the lake reader's key.
    pub size: Size,
}

pub type Size = Box<dyn Fn(&str) -> Result<Option<u64>, String>>;

pub type Content = Box<dyn Fn(&str) -> Result<Option<String>, String>>;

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
        line
    }
}

/// The store's answer for a job: `spira-lc show`'s text, `None` when the store has no row.
pub type Show<'a> = &'a dyn Fn(&str) -> Result<Option<String>, String>;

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

fn review_sessions(run: &Path, bead: &str) -> Vec<Attempt> {
    let head = format!("{bead}.review-");
    let mut nums: Vec<u32> = std::fs::read_dir(run)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let f = e.file_name().into_string().ok()?;
            let (n, ext) = f.strip_prefix(&head)?.split_once('.')?;
            matches!(ext, "saga" | "jsonl").then(|| n.parse().ok())?
        })
        .collect();
    nums.sort_unstable();
    nums.dedup();
    nums.into_iter()
        .map(|n| {
            let raw = std::fs::read_to_string(run.join(format!("{bead}.review-{n}.jsonl")));
            Attempt {
                session: format!("{bead}.review-{n}"),
                finished: raw.is_ok_and(|t| t.lines().any(has_result)),
                day: None,
            }
        })
        .collect()
}

/// Jobs with a saga in the run folder, and jobs the conversion listed as old.
fn beads(host: &Host) -> Vec<String> {
    let mut ids: Vec<String> = std::fs::read_dir(&host.run)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let f = e.file_name().into_string().ok()?;
            let stem = f.strip_suffix(".saga")?;
            let id = stem.split('.').next()?;
            bead::looks_like_bead_id(&host.prefix, id).then(|| id.to_string())
        })
        .collect();
    ids.extend(
        load(&host.run.join(DIR).join(OLD))
            .iter()
            .filter_map(|s| s.split('.').next())
            .filter(|id| bead::looks_like_bead_id(&host.prefix, id))
            .map(str::to_string),
    );
    ids.sort();
    ids.dedup();
    ids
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

/// One scan of the run folder: the object-sets shipped (sessions and jobs), and what was refused.
pub fn pass(host: &Host, show: Show, err: &mut dyn Write) -> Pass {
    let mut out = Pass::default();
    let dir = host.run.join(DIR);
    let _ = std::fs::create_dir_all(&dir);
    let state = dir.join(SHIPPED);
    let done = load(&state);
    let old = load(&dir.join(OLD));
    let old_beads: HashSet<&str> = old.iter().filter_map(|s| s.split('.').next()).collect();
    let mut old_used = 0;
    for bead in beads(host) {
        let is_old = old_beads.contains(bead.as_str());
        let log = std::fs::read_to_string(host.run.join(format!("{bead}.log")))
            .map(|t| attempts(&t, &host.mark, &bead))
            .unwrap_or_default();
        let (mut sessions, day) = log;
        sessions.extend(review_sessions(&host.run, &bead));
        let job_done = done.contains(&format!("job {bead}"));
        let wanted: Vec<&Attempt> = sessions
            .iter()
            .filter(|a| a.finished && !done.contains(&format!("session {}", a.session)))
            .collect();
        let held = sessions
            .iter()
            .any(|a| done.contains(&format!("session {}", a.session)));
        if wanted.is_empty() && (job_done || !held) {
            continue;
        }
        if is_old && !wanted.is_empty() && old_used >= host.old_per_pass {
            continue;
        }
        out.candidates += 1;
        let mut refuse = |why: String| {
            writeln!(err, "ship-pass: {bead}: {why}").ok();
            out.refused.push(why);
        };
        let Some(day) = day else {
            refuse("no attempt mark in its log, so no date".into());
            continue;
        };
        let shown = match show(&bead) {
            Ok(Some(t)) => t,
            Ok(None) => {
                refuse("the store has no row for it".into());
                continue;
            }
            Err(e) => {
                refuse(e);
                continue;
            }
        };
        let found = settled(&shown).and_then(|settled| {
            let content = (host.content)(&bead)?.ok_or("the store has no content for it")?;
            Ok((repo_of(&content, &host.home_repo)?, settled))
        });
        let (repo, settled) = match found {
            Ok(p) => p,
            Err(e) => {
                refuse(e);
                continue;
            }
        };
        if !wanted.is_empty() {
            let n = ship_bead(host, &bead, &repo, &day, &wanted, &mut out, err);
            out.shipped += n;
            old_used += usize::from(is_old);
        }
        let held_now = held || !wanted.is_empty();
        if settled && !job_done && held_now {
            let tmp = dir.join(format!(".{bead}.json"));
            let key = format!("jobs/date={day}/{bead}.json");
            let sent = std::fs::write(&tmp, shown.trim_end().to_string() + "\n")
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
    }
    if out.dropped_lines > 0 {
        writeln!(
            err,
            "ship-pass: {} lines that are not JSON dropped from raw logs",
            out.dropped_lines
        )
        .ok();
    }
    if out.tried() > 0 {
        writeln!(err, "{}", out.counts()).ok();
    }
    crate::ship_remove::run(host, show, &mut out, err);
    out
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
