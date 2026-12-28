//! The destruction chokepoint (wave 4.20, sp-9envm): every removal of a bead's worktree or
//! branch goes through this module, and nothing outside it may call `git worktree remove`,
//! `git branch -D` or `rm -rf` on a tree. Ported from lib.sh's DESTRUCTION section
//! (`spira_destroy_worktree`, `spira_destroy_branch`, `spira_reap_landed_branch`,
//! `spira_prune_worktrees`, `salvage`, `hold_alive`, `holder_alive`,
//! `spira_holder_witnesses`, `worktree_of`, `spira_caller`, `spira_reaplog`), which become
//! one-line shims in lib.sh calling this crate's `hel` binary (`destroy-worktree`,
//! `destroy-branch`, `prune`, `salvage`, plus the smaller plumbing verbs the shims need).
//!
//! WHY IT IS ONE SITE, and what it unconditionally refuses: see lib.sh's own DESTRUCTION
//! header (preserved there) — it is reproduced in full in `hel/DESIGN.md` §5 and is not
//! repeated here. In short: only paths under `$SPIRA_RUN/worktree/` may be removed; two
//! liveness witnesses are required (a live process, and the bead's own status, the latter
//! proved reachable before its absence counts); salvage runs first and its failure aborts
//! the removal; the content fence asks `content_on_base`, never a tip comparison; and every
//! decision is logged to the reap log, naming the bead and the calling program.
//!
//! lib.sh functions this module does NOT absorb, because they belong to families that have
//! not moved to Rust yet and stay exactly as they are: `spira_landref`/`ref_remote` (family
//! W — base refs). The claim witness is the lifecycle row's, reached through this module's
//! `ClaimProbe` trait (one implementor per crate, wired to `spira-lc`; sp-mve9i retired the
//! bd status witness), and the base through an explicit `base`/`remote` parameter the caller
//! resolves however it already does.

use spira_config::bounded::{bounded_for, Counted as _};
use spira_config::scratch_tree;
use std::ffi::OsStr;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use crate::git::{Git, LockVerdict};

/// `date -u +%Y-%m-%dT%H:%M:%SZ`, duplicated from real.rs's own copy because both need it
/// with no clock dependency injected (lib.sh's `date -u` is likewise a bare call).
pub fn utc_now() -> String {
    let t = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let (days, secs) = (t.div_euclid(86_400), t.rem_euclid(86_400));
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let mo = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(mo <= 2);
    format!(
        "{y:04}-{mo:02}-{d:02}T{:02}:{:02}:{:02}Z",
        secs / 3600,
        (secs % 3600) / 60,
        secs % 60
    )
}

/// lib.sh `spira_caller`: the program that reached the chokepoint, read from `/proc` rather
/// than matched against a command line (a pattern matches the searcher's own argv, which is
/// how `pgrep -f` once reported a collector healthy by finding the shell that was killing
/// it). Walks the ancestor chain up to 6 levels; the interesting name is rarely the
/// immediate one (`hel.sh` tells you nothing, `test-repo.sh -> hel.sh` tells you
/// everything).
pub fn spira_caller() -> Option<String> {
    let mut out: Vec<String> = Vec::new();
    let mut pid = std::process::id();
    for _ in 0..6 {
        if pid == 1 {
            break;
        }
        let Ok(raw) = spira_config::proc_table::cmdline(pid) else {
            break;
        };
        let cmd: Vec<String> = raw
            .split(|&b| b == 0)
            .filter(|s| !s.is_empty())
            .map(|s| String::from_utf8_lossy(s).into_owned())
            .collect();
        let first = cmd
            .iter()
            .filter(|t| !t.starts_with('-'))
            .take(3)
            .find(|t| t.ends_with(".sh") || t.ends_with(".py"))
            .map(|t| {
                Path::new(t)
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| t.clone())
            });
        if let Some(name) = first {
            out.push(name);
        }
        let Some(seen) = spira_config::proc_table::info(pid) else {
            break;
        };
        pid = seen.parent;
    }
    if out.is_empty() {
        None
    } else {
        // Names were collected innermost-first; the shell built the chain outermost-first
        // ("a -> b -> hel.seam.sh"), so reverse.
        out.reverse();
        Some(out.join(" -> "))
    }
}

thread_local! {
    static ACTOR: std::cell::RefCell<Option<String>> = const { std::cell::RefCell::new(None) };
}

/// Runs `f` with `name` as the actor every `reaplog` on this thread writes; the previous actor returns afterwards.
pub fn with_actor<T>(name: &str, f: impl FnOnce() -> T) -> T {
    struct Restore(Option<String>);
    impl Drop for Restore {
        fn drop(&mut self) {
            ACTOR.with(|a| *a.borrow_mut() = self.0.take());
        }
    }
    let _restore = Restore(ACTOR.with(|a| a.borrow_mut().replace(name.to_string())));
    f()
}

/// The writer of a reap-log line: a caller-set actor, else the script chain, else the executable's file name.
pub fn actor() -> String {
    ACTOR
        .with(|a| a.borrow().clone())
        .or_else(spira_caller)
        .or_else(|| {
            std::env::current_exe()
                .ok()
                .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
        })
        .unwrap_or_else(|| env!("CARGO_PKG_NAME").to_string())
}

/// lib.sh `spira_reaplog <verb> <id> <detail>`: one line, appended, never fatal.
pub fn reaplog(path: &Path, verb: &str, id: &str, detail: &str) {
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let line = format!(
        "{} {:<9} {:<22} {} [by {}]\n",
        utc_now(),
        verb,
        id,
        detail,
        actor()
    );
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
    {
        let _ = f.write_all(line.as_bytes());
    }
}

/// lib.sh `worktree_of <branch> [repo]`: the registered worktree path holding it.
pub fn worktree_of(repo: &Path, br: &str) -> Option<PathBuf> {
    Git(repo).worktree_of(br)
}

fn pid_alive(pid: &str) -> bool {
    spira_config::proc_table::exists_named(pid.trim())
}

/// lib.sh `hold_alive <pidfile>`: 0 if the recorded pid is a live process. Unlike
/// `dwarf_alive` this does NOT check argv, because the holder can be any process — a brain
/// session, the concierge, a hand-run tool.
pub fn hold_alive(pf: &Path) -> bool {
    let Ok(pid) = std::fs::read_to_string(pf) else {
        return false;
    };
    pid_alive(&pid)
}

/// The sibling lease of a dwarf identity pidfile: the dwarf writes a deadline (epoch seconds)
/// at birth and renews it every beat, and removes it with the pidfile at teardown.
pub fn lease_file(pidfile: &Path) -> PathBuf {
    pidfile.with_extension("lease")
}

/// The sibling session record of a dwarf identity pidfile (`<name>@<pid>.<starttime>`).
pub fn session_file(pidfile: &Path) -> PathBuf {
    pidfile.with_extension("session")
}

/// Lease-only liveness: the recorded deadline is still ahead of `now`. Used as the fallback for
/// a dwarf identity written without a `.session` record.
pub fn lease_live(pidfile: &Path, now: i64) -> bool {
    std::fs::read_to_string(lease_file(pidfile))
        .ok()
        .and_then(|t| t.trim().parse::<i64>().ok())
        .is_some_and(|d| d > now)
}

/// The stop request for `bead`'s dwarf: bound to the session whose pidfile it was made against.
pub fn stop_request_file(run: &Path, bead: &str) -> PathBuf {
    run.join("dwarf").join(format!("{bead}.stop"))
}

/// Record a stop request bound to the session named by `pidfile`'s pid.
pub fn write_stop_request(
    run: &Path,
    bead: &str,
    pidfile: &Path,
    why: &str,
) -> std::io::Result<()> {
    let f = stop_request_file(run, bead);
    if let Some(d) = f.parent() {
        std::fs::create_dir_all(d)?;
    }
    let session = std::fs::read_to_string(pidfile).unwrap_or_default();
    std::fs::write(f, format!("{SESSION_PREFIX}{}\n{why}\n", session.trim()))
}

const SESSION_PREFIX: &str = "session: ";

/// A request's bound session (none for an unbound one) and its reason.
pub fn parse_stop_request(text: &str) -> (Option<String>, String) {
    match text
        .strip_prefix(SESSION_PREFIX)
        .and_then(|r| r.split_once('\n'))
    {
        Some((s, why)) => (
            Some(s.trim().to_string()).filter(|s| !s.is_empty()),
            why.trim().to_string(),
        ),
        None => (None, text.trim().to_string()),
    }
}

/// Dwarf liveness: when the sibling `.session` record names a session (`<name>@<pid>.<starttime>`),
/// liveness is that process identity in `procs` (same check as `spira_config::session::session_gone`),
/// so a recycled pid never resurrects a dead dwarf and argv is never read. Falls back to `.lease`
/// when no `.session` record is present.
pub fn dwarf_alive_with(pf: &Path, now: i64, procs: &dyn spira_config::admission::Procs) -> bool {
    if let Ok(raw) = std::fs::read_to_string(session_file(pf)) {
        if let Some(s) = spira_config::session::parse(raw.trim()) {
            return procs.start_of(s.pid) == Some(s.start);
        }
    }
    lease_live(pf, now)
}

pub fn dwarf_alive_at(pf: &Path, now: i64) -> bool {
    dwarf_alive_with(pf, now, &spira_config::admission::RealProcs)
}

pub fn dwarf_alive(pf: &Path) -> bool {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    dwarf_alive_at(pf, now)
}

/// A `hold-<name>.unit` record (unit name, then its cgroup directory) holds while that
/// directory exists: systemd removes it when the unit stops. An unparseable record holds.
pub fn unit_hold_alive(record: &Path) -> bool {
    if !record.exists() {
        return false;
    }
    let Ok(text) = std::fs::read_to_string(record) else {
        return true;
    };
    let mut lines = text.lines();
    let (Some(_unit), Some(dir)) = (lines.next(), lines.next()) else {
        return true;
    };
    let dir = Path::new(dir.trim());
    !dir.is_absolute() || dir.is_dir()
}

/// A directory's mtime has the kernel's coarse clock granularity, so a record created in the
/// same tick as a listing leaves it equal. A held listing is trusted only when its mtime is older
/// than the listing's start by this much; a filesystem-clock bound, not a tuning value.
const MTIME_RACE_MARGIN: std::time::Duration = std::time::Duration::from_secs(2);

struct HeldNames {
    ino: u64,
    mtime: std::time::SystemTime,
    began: std::time::SystemTime,
    names: std::sync::Arc<Vec<String>>,
}

static HELD_NAMES: std::sync::Mutex<Option<std::collections::HashMap<PathBuf, HeldNames>>> =
    std::sync::Mutex::new(None);

#[cfg(test)]
static LISTINGS: std::sync::Mutex<Option<std::collections::HashMap<PathBuf, usize>>> =
    std::sync::Mutex::new(None);

/// The names of the holder records directly under the run directory.
pub const HOLDER_RECORDS: [&str; 3] = ["dwarf-*.pid", "hold-*.pid", "hold-*.unit"];

fn is_holder_name(n: &str) -> bool {
    HOLDER_RECORDS
        .iter()
        .filter_map(|p| p.split_once('*'))
        .any(|(head, tail)| n.starts_with(head) && n.ends_with(tail))
}

/// The holder record names in `run` (`dwarf-*.pid`, `hold-*.pid`, `hold-*.unit`), listed again only
/// when the directory's inode or mtime moved or its mtime is within [`MTIME_RACE_MARGIN`] of the
/// held listing. `None` when the directory cannot be listed. Liveness is the caller's, per record.
pub fn holder_names(run: &Path) -> Option<std::sync::Arc<Vec<String>>> {
    use std::os::unix::fs::MetadataExt as _;
    let stamp = std::fs::metadata(run)
        .ok()
        .and_then(|m| m.modified().ok().map(|t| (m.ino(), t)));
    let mut held = HELD_NAMES.lock().unwrap_or_else(|p| p.into_inner());
    let held = held.get_or_insert_with(Default::default);
    if let (Some((ino, mtime)), Some(h)) = (stamp, held.get(run)) {
        let settled = h
            .began
            .duration_since(mtime)
            .is_ok_and(|age| age > MTIME_RACE_MARGIN);
        if h.ino == ino && h.mtime == mtime && settled {
            return Some(h.names.clone());
        }
    }
    let began = std::time::SystemTime::now();
    #[cfg(test)]
    {
        *LISTINGS
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get_or_insert_with(Default::default)
            .entry(run.to_path_buf())
            .or_default() += 1;
    }
    let mut names = Vec::new();
    for e in std::fs::read_dir(run).ok()?.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        if is_holder_name(&name) {
            names.push(name);
        }
    }
    let names = std::sync::Arc::new(names);
    match stamp {
        Some((ino, mtime)) => held.insert(
            run.to_path_buf(),
            HeldNames {
                ino,
                mtime,
                began,
                names: names.clone(),
            },
        ),
        None => held.remove(run),
    };
    Some(names)
}

/// Why a worktree is held when the holder records cannot be listed: with none readable, none is known dead.
pub const HOLDERS_UNREADABLE: &str = "holder records unreadable";

/// lib.sh `holder_alive <id>`: a live process is working this bead — a hold pidfile (pid
/// only, the holder can be anything), a hold unit record whose unit lives, OR a dwarf whose
/// lease is still running. All satisfy the SAME predicate the reaper reads.
pub fn holder_alive(run: &Path, id: &str) -> bool {
    if hold_alive(&run.join(format!("hold-{id}.pid")))
        || unit_hold_alive(&run.join(format!("hold-{id}.unit")))
    {
        return true;
    }
    let Some(names) = holder_names(run) else {
        return false;
    };
    let suffix = format!("-{id}.pid");
    names
        .iter()
        .any(|n| n.starts_with("dwarf-") && n.ends_with(&suffix) && dwarf_alive(&run.join(n)))
}

/// What [`holder_alive`] can read under `run`: each holder pidfile's name, mtime and whether it
/// holds, so a holder that dies or lets its lease run out moves this with no file written.
pub fn holders_stamp(run: &Path) -> Option<String> {
    let mut held = Vec::new();
    for name in holder_names(run)?.iter() {
        let path = run.join(name);
        let alive = if name.ends_with(".unit") {
            unit_hold_alive(&path)
        } else if name.starts_with("hold-") {
            hold_alive(&path)
        } else {
            dwarf_alive(&path)
        };
        held.push(format!(
            "{name}:{:?}:{alive}",
            std::fs::metadata(&path).and_then(|m| m.modified()).ok()
        ));
    }
    held.sort();
    Some(held.join(","))
}

/// What this module still cannot answer itself: who holds the bead's claim, which is the
/// lifecycle row's (design §3.4: bd status is inert for work beads — sp-mve9i retired the bd
/// `in_progress` witness this probe used to carry). `Ok(None)`: the machine answered and has
/// no row; `Err`: it did not answer.
pub trait ClaimProbe {
    fn probe(&self, id: &str) -> Result<Option<spira_store::lc_state::Row>, String>;
    /// Append a note to the item.
    fn note(&self, id: &str, text: &str) -> Result<(), String> {
        let _ = (id, text);
        Ok(())
    }
}

fn is_queued_state(state: &str) -> bool {
    matches!(state, "CERTIFIED" | "IN_DELIVERY")
}

/// The store's `state <id>`, in-process over the lifecycle socket: `Some(state)` on an
/// answer, `None` otherwise (lifecycle off, store down, not yet classified — every one of
/// those must be able to make this call LESS restrictive, never more, so a failure here
/// falls through to bd's own signal, exactly as lib.sh's `|| true` chain does).
pub fn lc_state(id: &str) -> Option<String> {
    lc_state_on(&spira_store::lc_call::LcClient::configured().ok()?, id)
}

/// [`lc_state`] through `c`.
pub fn lc_state_on(c: &spira_store::lc_call::LcClient, id: &str) -> Option<String> {
    let s = c
        .within(std::time::Duration::from_secs(5))
        .answer(&["state", id])
        .ok()?
        .trim()
        .to_string();
    (!s.is_empty()).then_some(s)
}

/// lib.sh `spira_holder_witnesses <id>`: `Some(why)` when somebody may be home, `None` when
/// nobody is. The claim is the lifecycle row's: WORKING is somebody home, any other state is
/// the claim gone (sp-mve9i — bd's `in_progress` is not read), and no row is no claim at all
/// (a rowless bead can never be claimed). THE POSITIVE CONTROL: a machine that did not answer
/// cannot say the claim is gone, and that must never read as permission — so it counts as
/// "somebody may be home", not as absence.
pub fn holder_witnesses(run: &Path, id: &str, lc: &dyn ClaimProbe) -> Option<String> {
    if holder_alive(run, id) {
        return Some("a live process holds it".to_string());
    }
    match lc.probe(id) {
        Err(_) => Some(LIFECYCLE_SILENT.to_string()),
        // No row: the machine answered that it has none, and a bead with no lifecycle row can
        // never be claimed — nobody is home (as for a branch whose bead never existed).
        Ok(None) => None,
        Ok(Some(row)) if row.manually_held() => {
            Some("a manual hold — a steward is working it outside the loop".to_string())
        }
        Ok(Some(row)) if row.working() => {
            Some("WORKING — the lease has not been released".to_string())
        }
        Ok(Some(_)) => None,
    }
}

/// Salvage before destroying, and REFUSE TO DESTROY IF IT FAILS. `Ok(None)`: nothing to
/// save (a clean tree). `Ok(Some(path))`: the patch written. `Err(why)`: salvage failed — the
/// removal must not proceed. Untracked files are carried by CONTENT, not by name, in a tar
/// beside the patch; the filename carries a timestamp so a second reap of the same bead does
/// not destroy the first salvage.
pub fn salvage(
    run: &Path,
    reaplog_path: &Path,
    id: &str,
    w: &Path,
) -> Result<Option<PathBuf>, String> {
    let g = Git(w);
    // A worktree whose status cannot be read is not a clean one; it is a question. Fail
    // closed — the caller aborts its removal.
    let Some(dirty) = g.status_porcelain() else {
        let msg = format!(
            "cannot read the status of {} — refusing to call it clean",
            w.display()
        );
        reaplog(reaplog_path, "SALVAGE", id, &msg);
        return Err(msg);
    };
    if dirty.trim().is_empty() {
        return Ok(None);
    }
    let out_dir = run.join("reaped");
    if let Err(e) = std::fs::create_dir_all(&out_dir) {
        let msg = format!("cannot create {}: {e}", out_dir.display());
        reaplog(reaplog_path, "SALVAGE", id, &msg);
        return Err(msg);
    }
    // %Y%m%dT%H%M%SZ — `date -u +%Y%m%dT%H%M%SZ`, built from the same clock read as
    // `utc_now` (YYYY-MM-DDTHH:MM:SSZ) with the punctuation stripped.
    let s = utc_now();
    let stamp = format!(
        "{}{}{}T{}{}{}Z",
        &s[0..4],
        &s[5..7],
        &s[8..10],
        &s[11..13],
        &s[14..16],
        &s[17..19]
    );
    let base = out_dir.join(format!("{id}.{stamp}"));
    let patch_path = PathBuf::from(format!("{}.patch", base.display()));
    let untracked_name = format!("{id}.{stamp}.untracked.tar");

    let mut body = String::new();
    body.push_str(&format!(
        "# {id} — uncommitted at reap time, {}\n",
        utc_now()
    ));
    body.push_str(&format!(
        "# tracked changes are below; untracked file CONTENT is in {untracked_name}\n"
    ));
    body.push_str(&dirty);
    body.push_str("\n\n");
    body.push_str(&g.diff_head().unwrap_or_default());

    let mut failed: Option<String> = if body.trim().is_empty() {
        Some(format!(
            "FAILED to write {} (empty salvage) — the removal must not proceed",
            patch_path.display()
        ))
    } else {
        std::fs::write(&patch_path, &body).err().map(|e| {
            format!(
                "FAILED to write {}: {e} — the removal must not proceed",
                patch_path.display()
            )
        })
    };

    let untracked = g.ls_files_others_nul();
    let mut wrote_tar = false;
    if !untracked.is_empty() {
        let tar_path = PathBuf::from(format!("{}.untracked.tar", base.display()));
        wrote_tar = tar_create(w, &untracked, &tar_path)
            && tar_path.metadata().map(|m| m.len() > 0).unwrap_or(false);
        if !wrote_tar && failed.is_none() {
            failed = Some(format!(
                "FAILED to write {} — the removal must not proceed",
                tar_path.display()
            ));
        }
    }

    if let Some(msg) = failed {
        reaplog(reaplog_path, "SALVAGE", id, &msg);
        return Err(msg);
    }
    reaplog(
        reaplog_path,
        "SALVAGE",
        id,
        &format!(
            "wrote {}{}",
            patch_path.display(),
            if wrote_tar {
                format!(" and {}.untracked.tar", base.display())
            } else {
                String::new()
            }
        ),
    );
    println!("  salvaged uncommitted changes to {}", patch_path.display());
    Ok(Some(patch_path))
}

fn tar_create(repo: &Path, nul_list: &[u8], out_tar: &Path) -> bool {
    // batch-job: tar runs for as long as its work does
    let child = Command::new("tar")
        .arg("-C")
        .arg(repo)
        .args(["--null", "-T", "-", "-cf"])
        .arg(out_tar)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .counted()
        .spawn();
    let Ok(mut child) = child else { return false };
    if let Some(mut si) = child.stdin.take() {
        let _ = si.write_all(nul_list);
    }
    child.wait().map(|s| s.success()).unwrap_or(false)
}

/// lib.sh `spira_prune_worktrees <repo>`: `git worktree prune`, with the one case it gets
/// wrong — an entry is ALSO prunable when the worktree's `.git` file is missing while the
/// directory is entirely intact. Pruning that would free the branch for `git branch -D` and
/// leave a live tree registered nowhere. So: anything prune would drop whose directory still
/// exists is repaired instead, and if any live directory is STILL prunable after repair the
/// only safe move is not to prune at all.
pub fn prune_worktrees(reaplog_path: &Path, repo: &Path) -> bool {
    let g = Git(repo);
    let Some(common) = g.git_common_dir() else {
        return true;
    };
    clear_session_leftovers(reaplog_path, repo, &common);

    let prunable_path = |name: &str| -> Option<PathBuf> {
        let gd =
            std::fs::read_to_string(common.join("worktrees").join(name).join("gitdir")).ok()?;
        let p = gd.trim();
        let p = p.strip_suffix("/.git").unwrap_or(p);
        (!p.is_empty()).then(|| PathBuf::from(p))
    };
    let removing_names = |out: &str| -> Vec<String> {
        out.lines()
            .filter_map(|l| l.strip_prefix("Removing "))
            .map(|n| n.strip_prefix("worktrees/").unwrap_or(n))
            .map(|n| n.split(':').next().unwrap_or(n).to_string())
            .filter(|n| !n.is_empty())
            .collect()
    };

    for name in removing_names(&g.worktree_prune_dry()) {
        match prunable_path(&name) {
            Some(path) if path.is_dir() => {
                reaplog(reaplog_path, "REPAIRED", &name, &format!("prune would have dropped a worktree whose directory EXISTS at {} — repairing instead", path.display()));
                g.worktree_repair(&path);
            }
            _ => {
                reaplog(
                    reaplog_path,
                    "PRUNED",
                    &name,
                    "removed by git worktree prune",
                );
            }
        }
    }

    let mut still = false;
    for name in removing_names(&g.worktree_prune_dry()) {
        if let Some(path) = prunable_path(&name) {
            if path.is_dir() {
                reaplog(reaplog_path, "REFUSED", &name, &format!("still prunable with its directory intact at {} — skipping the prune entirely", path.display()));
                still = true;
            }
        }
    }
    if still {
        return false;
    }
    g.worktree_prune();
    true
}

/// Locked registrations a killed `worktree add` left under a finished session's scratch, which
/// prune skips. Reads files only until it finds one.
fn clear_session_leftovers(reaplog_path: &Path, repo: &Path, common: &Path) {
    let Ok(admins) = std::fs::read_dir(common.join("worktrees")) else {
        return;
    };
    let mut git = |args: &[&OsStr]| {
        let mut c = bounded_for("git", "0");
        c.arg("-C").arg(repo).args(args).stdin(Stdio::null());
        scratch_tree::answer(c.output())
    };
    for admin in admins.flatten().map(|e| e.path()) {
        if !admin.join("locked").exists() {
            continue;
        }
        let Ok(gitdir) = std::fs::read_to_string(admin.join("gitdir")) else {
            continue;
        };
        let Some(tree) = Path::new(gitdir.trim()).parent() else {
            continue;
        };
        if !left_by_finished_session(tree) {
            continue;
        }
        let name = tree.display().to_string();
        match scratch_tree::clear_broken(&mut git, tree) {
            Ok(true) => reaplog(
                reaplog_path,
                "PRUNED",
                &name,
                "cleared what a killed git worktree add left in a finished session",
            ),
            Ok(false) => {}
            Err(why) => reaplog(reaplog_path, "REFUSED", &name, &why),
        }
    }
}

/// Under a `session-tmp-<pid>` that is gone, or whose session is.
fn left_by_finished_session(tree: &Path) -> bool {
    tree.ancestors().any(|dir| {
        dir.file_name()
            .and_then(|n| n.to_str())
            .and_then(|n| n.strip_prefix(spira_config::SESSION_TMP_PREFIX))
            .and_then(|pid| pid.parse::<u32>().ok())
            .is_some_and(|pid| !dir.is_dir() || !spira_config::proc_table::exists(pid))
    })
}

/// The subjects of the commits of `br` whose patch is on no landing ref and no `spira/*`
/// branch; `None` when git could not say, which keeps the branch like any other unproven case.
fn unlanded_subjects(g: &Git, landrefs: &[String], br: &str) -> Option<Vec<String>> {
    if landrefs.is_empty() {
        return None;
    }
    let mut left: Option<Vec<String>> = None;
    for r in landrefs {
        let plus = g.cherry_unapplied_commits(r, br)?;
        left = Some(match left {
            None => plus,
            Some(l) => l.into_iter().filter(|c| plus.contains(c)).collect(),
        });
    }
    let mut left = left.unwrap_or_default();
    for sb in g.spira_branches() {
        if left.is_empty() {
            break;
        }
        let plus = g.cherry_unapplied_commits(&sb, br)?;
        left.retain(|c| plus.contains(c));
    }
    Some(left.iter().map(|c| g.subject_of(c)).collect())
}

/// Registered worktrees outside the sanctioned root on any branch outside `spira/*` (not only
/// Claude Code's agent trees), and `worktree-agent-*` branches with no tree, are reclaimed when that loses nothing: not locked,
/// clean, every patch on a landing ref or a `spira/*` branch. Anything else is kept and logged
/// once per path. A tree goes only by git's non-forced `worktree remove`.
pub fn reap_strays(run: &Path, reaplog_path: &Path, repo: &Path, landrefs: &[String]) {
    let g = Git(repo);
    let Some(entries) = g.worktree_entries() else {
        return;
    };
    let root = run.join("worktree");
    let repo_root = repo.canonicalize().unwrap_or_else(|_| repo.to_path_buf());
    let kept = |key: &str, id: &str, finding: String| {
        if !outside_logged(reaplog_path, key) {
            reaplog(reaplog_path, "OUTSIDE", id, &finding);
        }
    };
    let mut occupied: Vec<String> = Vec::new();
    for e in entries.iter().filter(|e| !e.prunable) {
        let Some(br) = e.branch.as_deref() else {
            continue;
        };
        occupied.push(br.to_string());
        let here = e.path.canonicalize().unwrap_or_else(|_| e.path.clone());
        if br.starts_with("spira/")
            || here == repo_root
            || inside_worktree_root(run, &e.path)
            || landrefs.iter().any(|l| l == br)
        {
            continue;
        }
        let key = format!("stray worktree {} on ", e.path.display());
        let w = Git(&e.path);
        let why = if e.locked {
            Some("it is locked".to_string())
        } else if !w
            .out(&["status", "--porcelain"])
            .is_some_and(|s| s.trim().is_empty())
        {
            Some("it has uncommitted changes".to_string())
        } else {
            match unlanded_subjects(&g, landrefs, br) {
                Some(s) if s.is_empty() => None,
                Some(s) => Some(format!(
                    "branch commits are on no other ref: {}",
                    s.join("; ")
                )),
                None => Some("whether its commits are landed could not be read".to_string()),
            }
        };
        if let Some(why) = why {
            let exit = if e.locked {
                "unlock it with `git worktree unlock` once its owner has ended, or leave it"
            } else {
                "commit or discard what it holds and land or delete the branch, then `git worktree remove` it"
            };
            kept(
                &key,
                br,
                format!(
                    "{key}{br} is outside {} and kept: {why}; {exit}",
                    root.display()
                ),
            );
            continue;
        }
        if !g.worktree_remove(&e.path) {
            kept(
                &key,
                br,
                format!(
                    "{key}{br} is outside {} and kept: git refused to remove it; see `git worktree remove {}`",
                    root.display(),
                    e.path.display()
                ),
            );
            continue;
        }
        reaplog(
            reaplog_path,
            "STRAYGONE",
            br,
            &format!(
                "removed stray worktree {} (clean, every patch landed)",
                e.path.display()
            ),
        );
        remove_empty_claude_worktrees(e.path.parent());
        delete_stray_branch(reaplog_path, &g, br);
    }
    for br in g.branches_matching(STRAY_BRANCHES) {
        if occupied.contains(&br) {
            continue;
        }
        match unlanded_subjects(&g, landrefs, &br) {
            Some(s) if s.is_empty() => delete_stray_branch(reaplog_path, &g, &br),
            other => {
                let why = match other {
                    Some(s) => format!("branch commits are on no other ref: {}", s.join("; ")),
                    None => "whether its commits are landed could not be read".to_string(),
                };
                let key = format!("stray branch {br} has no worktree");
                kept(
                    &key,
                    &br,
                    format!(
                        "{key} and is kept: {why}; land it or delete it with `git branch -D {br}`"
                    ),
                );
            }
        }
    }
    remove_empty_claude_worktrees(Some(&repo.join(STRAY_PARENT.0).join(STRAY_PARENT.1)));
}

const STRAY_BRANCHES: &str = "refs/heads/worktree-agent-*";
const STRAY_PARENT: (&str, &str) = (".claude", "worktrees");

fn delete_stray_branch(reaplog_path: &Path, g: &Git, br: &str) {
    let err = g.branch_delete_sanctioned(br);
    if g.branch_exists(br) {
        reaplog(
            reaplog_path,
            "FAILED",
            br,
            &format!("stray branch not deleted: {err}"),
        );
    } else {
        reaplog(
            reaplog_path,
            "STRAYGONE",
            br,
            "deleted stray branch (every patch landed)",
        );
    }
}

/// An empty `.claude/worktrees` directory goes; anything else stays, as does `.claude`.
fn remove_empty_claude_worktrees(dir: Option<&Path>) {
    let Some(dir) = dir else { return };
    let under_claude = dir
        .parent()
        .and_then(|p| p.file_name())
        .is_some_and(|n| n == STRAY_PARENT.0);
    if under_claude && dir.file_name().is_some_and(|n| n == STRAY_PARENT.1) {
        let _ = std::fs::remove_dir(dir);
    }
}

/// lib.sh `spira_destroy_worktree <id> <path> <repo> <why>`. `Ok(())`: removed, or nothing to
/// remove. `Err(why)`: refused or failed (the same reason written to the reap log).
pub fn destroy_worktree(
    run: &Path,
    reaplog_path: &Path,
    id: &str,
    w: &Path,
    repo: &Path,
    why: &str,
    bd: &dyn ClaimProbe,
) -> Result<(), String> {
    destroy_worktree_as(run, reaplog_path, id, w, repo, why, bd, false)
}

/// The two hold records of a hand tree.
pub(crate) fn hold_records(run: &Path, id: &str) -> [PathBuf; 2] {
    [
        run.join(format!("hold-{id}.pid")),
        run.join(format!("hold-{id}.unit")),
    ]
}

/// [`destroy_worktree`]; `released` skips only the refusal of a rowless tree with no holder
/// record (`hel hand-tree drop`): a live holder, the fence and salvage still apply.
#[allow(clippy::too_many_arguments)]
pub fn destroy_worktree_as(
    run: &Path,
    reaplog_path: &Path,
    id: &str,
    w: &Path,
    repo: &Path,
    why: &str,
    bd: &dyn ClaimProbe,
    released: bool,
) -> Result<(), String> {
    if w.as_os_str().is_empty() {
        return Ok(());
    }
    // ABSENT DIRECTORY FIRST — before the fence. Nothing on disk is left to remove; only a
    // dangling registration might remain, and `git worktree prune` touches nothing on disk,
    // so it is safe regardless of where the path points.
    if !w.exists() {
        prune_worktrees(reaplog_path, repo);
        return Ok(());
    }
    if let Some(msg) = refusal(run, id, w, bd, released) {
        reaplog(reaplog_path, "REFUSED", id, &msg);
        return Err(msg);
    }
    let path_id = dir_name(w);
    match salvage(run, reaplog_path, id, w) {
        Ok(None) => {}
        Ok(Some(patch)) => note_salvage(reaplog_path, &path_id, w, &patch, bd),
        Err(why) => {
            let msg = format!(
                "worktree {} — salvage failed ({why}), so the removal is abandoned",
                w.display()
            );
            reaplog(reaplog_path, "REFUSED", id, &msg);
            return Err(msg);
        }
    }
    // Logged BEFORE the act as well as after: a process killed between the two leaves a
    // record that it was about to delete this tree.
    reaplog(
        reaplog_path,
        "REMOVING",
        id,
        &format!("worktree {} ({why})", w.display()),
    );
    let g = Git(repo);
    let rm_err = if !g.worktree_remove_force(w) {
        let err = std::fs::remove_dir_all(w).err();
        prune_worktrees(reaplog_path, repo);
        err
    } else {
        None
    };
    if w.exists() {
        let msg = match rm_err {
            Some(e) => format!("worktree {} survived removal: {e}", w.display()),
            None => format!("worktree {} survived removal", w.display()),
        };
        reaplog(reaplog_path, "FAILED", id, &msg);
        return Err(msg);
    }
    for record in hold_records(run, id)
        .into_iter()
        .chain(hold_records(run, &path_id))
    {
        let _ = std::fs::remove_file(record);
    }
    reaplog(
        reaplog_path,
        "REMOVED",
        id,
        &format!("worktree {}", w.display()),
    );
    Ok(())
}

/// Tells an open item where its uncommitted work went, so its next builder finds it.
fn note_salvage(reaplog_path: &Path, id: &str, w: &Path, patch: &Path, bd: &dyn ClaimProbe) {
    if !matches!(bd.probe(id), Ok(Some(row)) if !row.terminal()) {
        return;
    }
    let text = format!(
        "Uncommitted work in {} was salvaged before the worktree was removed: {} (untracked files, if any, are in the .untracked.tar beside it).",
        w.display(),
        patch.display()
    );
    if let Err(e) = bd.note(id, &text) {
        reaplog(
            reaplog_path,
            "SALVAGE",
            id,
            &format!("note not written: {e}"),
        );
    }
}

fn dir_name(w: &Path) -> String {
    w.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// Why the tree at `w` is kept on purpose, or None when a removal may be attempted. A removal
/// that is attempted and goes wrong is not one of these.
pub fn refusal(
    run: &Path,
    id: &str,
    w: &Path,
    bd: &dyn ClaimProbe,
    released: bool,
) -> Option<String> {
    if w.as_os_str().is_empty() || !w.exists() {
        return None;
    }
    // THE FENCE.
    if !inside_worktree_root(run, w) {
        return Some(format!(
            "{} is not under {} — refusing to remove it",
            w.display(),
            run.join("worktree").display()
        ));
    }
    if let Some(held) = holder_witnesses(run, id, bd) {
        return Some(format!("worktree {} — {held}", w.display()));
    }
    // A WORKTREE PATH IS KEYED ON THE BEAD (its directory name), independent of whichever
    // branch happens to be checked out inside it: check the path's own id too whenever it
    // differs from the caller's.
    let path_id = dir_name(w);
    if path_id != id {
        if let Some(held) = holder_witnesses(run, &path_id, bd) {
            return Some(format!("worktree {} — {held} (as {path_id})", w.display()));
        }
    }
    (!released && unrecorded_rowless(run, id, &path_id, w, bd)).then(|| {
        format!("worktree {} — {UNRECORDED}, so who holds it cannot be read; record it with 'hel hand-tree hold {path_id} …' or remove it with 'hel hand-tree drop {path_id}'", w.display())
    })
}

pub const UNRECORDED: &str = "no bead row and no holder record";
/// The refusal that reports an outage rather than anything about the tree.
pub const LIFECYCLE_SILENT: &str =
    "the lifecycle machine did not answer, so the claim witness proves nothing";

/// No lifecycle row under either name, no hold record and no keep marker: nothing says who
/// the tree belongs to.
fn unrecorded_rowless(run: &Path, id: &str, path_id: &str, w: &Path, bd: &dyn ClaimProbe) -> bool {
    let recorded = |n: &str| hold_records(run, n).iter().any(|r| r.exists());
    !(recorded(id) || recorded(path_id) || w.join(crate::terminal::KEEP_MARKER).exists())
        && matches!(bd.probe(id), Ok(None))
        && (path_id == id || matches!(bd.probe(path_id), Ok(None)))
}

/// Why `destroy_branch` refused or failed; `CertifiedQueued` is the one callers branch on
/// (the batch/certify path, never bypassed).
pub enum DestroyBranchErr {
    Refused(String),
    CertifiedQueued,
    Failed(String),
}

/// lib.sh `spira_destroy_branch <id> <branch> <repo> <why> [caller]`. `caller` non-empty
/// (`"hel"`, `"slain"`, `"archived"`, or any other value a future caller uses) means the
/// caller has already verified safety by its own means and the content fence is skipped;
/// empty applies it. CONTENT, NOT ANCESTRY: the fence asks the same question the Hel's
/// own selector asks (`content_on_base`), never `merge-base --is-ancestor`, or the two sides
/// contradict on an empty-commit branch.
#[allow(clippy::too_many_arguments)]
pub fn destroy_branch(
    run: &Path,
    reaplog_path: &Path,
    id: &str,
    br: &str,
    repo: &Path,
    why: &str,
    caller: &str,
    base: Option<&str>,
    bd: &dyn ClaimProbe,
) -> Result<(), DestroyBranchErr> {
    destroy_branch_with_state(
        run,
        reaplog_path,
        id,
        br,
        repo,
        why,
        caller,
        base,
        bd,
        &lc_state,
    )
}

/// [`destroy_branch`] with the lifecycle `state` read injected.
#[allow(clippy::too_many_arguments)]
fn destroy_branch_with_state(
    run: &Path,
    reaplog_path: &Path,
    id: &str,
    br: &str,
    repo: &Path,
    why: &str,
    caller: &str,
    base: Option<&str>,
    bd: &dyn ClaimProbe,
    state_of: &dyn Fn(&str) -> Option<String>,
) -> Result<(), DestroyBranchErr> {
    let g = Git(repo);
    if !g.ok(&["rev-parse", "--git-dir"]) {
        let msg = format!(
            "{} is not a git repository, so branch {br} was not looked for",
            repo.display()
        );
        reaplog(reaplog_path, "REFUSED", id, &msg);
        return Err(DestroyBranchErr::Failed(msg));
    }
    if !g.branch_exists(br) {
        clear_counters(run, reaplog_path, id, br, repo);
        return Ok(());
    }
    // CERTIFIED/BATCHED GUARD. No caller bypass: even the Hel must not race verdict.sh's
    // LANDED write.
    if let Some(state) = state_of(id).filter(|s| is_queued_state(s)) {
        reaplog(
            reaplog_path,
            "REFUSED",
            id,
            &format!("branch {br} — lifecycle state is {state}; not deleting a queued branch"),
        );
        return Err(DestroyBranchErr::CertifiedQueued);
    }
    if let Some(held) = holder_witnesses(run, id, bd) {
        reaplog(
            reaplog_path,
            "REFUSED",
            id,
            &format!("branch {br} — {held}"),
        );
        return Err(DestroyBranchErr::Refused(held));
    }
    // A branch a worktree still holds is not deletable, and forcing the issue by pruning the
    // registration out from under it is how a live tree becomes an orphan.
    if let Some(wt) = g.worktree_of(br) {
        if wt.exists() {
            let msg = format!("branch {br} is checked out at {}", wt.display());
            reaplog(reaplog_path, "REFUSED", id, &msg);
            return Err(DestroyBranchErr::Refused(msg));
        }
    }
    // CONTENT FENCE. Fires only when the caller has not already verified safety, and only
    // when the base resolves — exactly as lib.sh's `&&` chain: an unresolvable base skips
    // the fence rather than refusing (a caller that could not even ask the question, not an
    // answer to it).
    if caller.is_empty() {
        if let Some(base) = base {
            if g.verify(base).is_some() && !g.content_on_base(br, base) {
                let msg = format!("branch {br} — content not on {base}, refusing to destroy unlanded work ({why})");
                reaplog(reaplog_path, "REFUSED", id, &msg);
                return Err(DestroyBranchErr::Refused(msg));
            }
        }
    }
    reaplog(
        reaplog_path,
        "REMOVING",
        id,
        &format!("branch {br} ({why})"),
    );
    // SPIRA_REF_SANCTIONED is what the reference-transaction hook reads, set ONLY on this
    // one command: every guard that makes this deletion safe has already run by this line.
    let repo_name = registered_name(repo);
    let mut err = String::new();
    let gone = deleting(repo_name.as_deref(), &format!("refs/heads/{br}"), || {
        err = delete_branch_recovering(&g, br, reaplog_path, id, lock_stale_secs());
        !g.branch_exists(br)
    });
    if !gone {
        reaplog(
            reaplog_path,
            "FAILED",
            id,
            &format!("branch {br} survived deletion: {err}"),
        );
        return Err(DestroyBranchErr::Failed(err));
    }
    reaplog(reaplog_path, "REMOVED", id, &format!("branch {br}"));
    clear_counters(run, reaplog_path, id, br, repo);
    Ok(())
}

fn clear_counters(run: &Path, reaplog_path: &Path, id: &str, br: &str, repo: &Path) {
    let to = spira_pub::report::Reporter::new("hel");
    if has_lapse_record(run, id) {
        to.say(&spira_pub::topics::lapsed(id), None);
    }
    let cleared = spira_pub::noverdict::clear(&to, run, || registered_name(repo), id, br);
    if !cleared.is_empty() {
        reaplog(
            reaplog_path,
            "COUNTERS",
            id,
            &format!(
                "branch {br} no-verdict counters removed: {}",
                cleared.join(" ")
            ),
        );
    }
}

/// Whether `<run>/lapsed` holds a `<id>-<timestamp>` record. The records stay for the sweep.
fn has_lapse_record(run: &Path, id: &str) -> bool {
    std::fs::read_dir(run.join("lapsed")).is_ok_and(|d| {
        d.filter_map(Result::ok).any(|e| {
            e.file_name()
                .to_str()
                .and_then(|n| n.rsplit_once('-'))
                .is_some_and(|(bead, _)| bead == id)
        })
    })
}

/// `delete`, clearing the `ref/` topic of `refname` once it has removed it. A checkout the registry
/// does not name has no topic.
fn deleting(repo_name: Option<&str>, refname: &str, delete: impl FnOnce() -> bool) -> bool {
    match repo_name {
        Some(name) => {
            spira_pub::refs::RefBus::configured("hel-refs").deleting(name, refname, delete)
        }
        None => delete(),
    }
}

/// The name the registry gives the checkout at `repo`.
fn registered_name(repo: &Path) -> Option<String> {
    let home = spira_config::resolve::locate_home_for_process().ok()?;
    let reg = spira_config::repos::Registry::from_env(std::env::vars().collect(), &home);
    reg.name_of_checkout(repo.to_str()?)
}

/// The checkout `destroy-branch` acts on: a registered name resolves to its root first (a bare
/// name must not meet a same-named directory in the cwd), else an existing directory is the path.
pub fn resolve_repo(reg: &spira_config::repos::Registry, arg: &str) -> Result<PathBuf, String> {
    if let Some(root) = reg.root(arg) {
        return Ok(PathBuf::from(root));
    }
    if Path::new(arg).is_dir() {
        return Ok(PathBuf::from(arg));
    }
    Err(format!(
        "{arg} is neither a registered repository nor a directory"
    ))
}

/// 0 (recovery off) when the key cannot be read: a lock is never moved on a guessed threshold.
fn lock_stale_secs() -> u64 {
    spira_config::process::cfg_parse::<u64>("SPIRA_GIT_LOCK_STALE_SECS").unwrap_or(0)
}

/// `branch -D`, and when it fails on a stale git lock, remove the lock (logged) and
/// retry once. A young lock or one a process holds open is reported and left, the error returned.
fn delete_branch_recovering(
    g: &Git,
    br: &str,
    reaplog_path: &Path,
    id: &str,
    stale_secs: u64,
) -> String {
    let err = g.branch_delete_sanctioned(br);
    if !g.branch_exists(br) {
        return err;
    }
    match g.recover_stale_lock(&err, stale_secs) {
        Some(LockVerdict::Removed(note)) => {
            reaplog(reaplog_path, "UNLOCKED", id, &note);
            g.branch_delete_sanctioned(br)
        }
        Some(LockVerdict::Kept(note)) => {
            reaplog(reaplog_path, "LOCKED", id, &note);
            err
        }
        None => err,
    }
}

/// The outcome of `reap_landed_branch`. Unlike `hel`'s own `World::send` (which rechecks
/// the witness in the same breath so nothing can claim the bead between the two, and so can
/// be `Held`), this function itself never reports held — a caller who wants that recheck
/// does it with `holder_witnesses` immediately before calling this.
pub enum ReapOutcome {
    Done,
    Queued,
    Failed(String),
}

fn inside_worktree_root(run: &Path, w: &Path) -> bool {
    let root = run.join("worktree");
    w.starts_with(&root) && w != root
}

fn outside_logged(reaplog_path: &Path, mark: &str) -> bool {
    std::fs::read_to_string(reaplog_path)
        .is_ok_and(|t| t.lines().any(|l| l.contains("OUTSIDE") && l.contains(mark)))
}

/// A worktree outside the sanctioned root is never removed here. The finding is logged once
/// per path, naming the exit. A terminal bead's clean tree is detached so the landed or
/// archived branch can go; any other tree keeps the branch, and that is the `Some` outcome.
fn release_outside_root(
    run: &Path,
    reaplog_path: &Path,
    id: &str,
    w: &Path,
    bd: &dyn ClaimProbe,
    log: &dyn Fn(&str),
) -> Option<ReapOutcome> {
    let root = run.join("worktree");
    let terminal = matches!(bd.probe(id), Ok(Some(row)) if row.terminal());
    let g = Git(w);
    let clean = g
        .out(&["status", "--porcelain"])
        .is_some_and(|s| s.trim().is_empty());
    let held = holder_witnesses(run, id, bd).is_some();
    let detached = terminal && clean && !held && g.ok(&["checkout", "-q", "--detach"]);
    let mark = format!("{} is outside {}", w.display(), root.display());
    if !outside_logged(reaplog_path, &mark) {
        let why = if detached {
            "its branch is sent and the tree is left detached"
        } else {
            "its branch is kept"
        };
        let finding = format!(
            "worktree {mark}; {why}; remove it with `git worktree remove {}` when it is clean",
            w.display()
        );
        reaplog(reaplog_path, "OUTSIDE", id, &finding);
        log(&format!("reap {id}: {finding}"));
    }
    (!detached).then(|| {
        ReapOutcome::Failed(format!(
            "worktree {} is outside {} and was not removed — see {}",
            w.display(),
            root.display(),
            reaplog_path.display()
        ))
    })
}

/// lib.sh `spira_reap_landed_branch <id> <branch> <repo> <why> [caller]`: the one sequence
/// every deleter of a landed branch shares — worktree first (git refuses to delete a branch
/// a worktree still holds), then the branch, then its remote counterpart, then the
/// `branch:<br>` label (law-branch-affinity-is-recorded: the label goes with the ref, or a
/// bead reopened after this is handed the name of a ref that no longer exists).
#[allow(clippy::too_many_arguments)]
pub fn reap_landed_branch(
    run: &Path,
    reaplog_path: &Path,
    id: &str,
    br: &str,
    repo: &Path,
    why: &str,
    caller: &str,
    base: Option<&str>,
    remote: Option<&str>,
    bd: &dyn ClaimProbe,
    log: &dyn Fn(&str),
    label_remove: &dyn Fn(&str, &str),
) -> ReapOutcome {
    let g = Git(repo);
    if let Some(w) = g.worktree_of(br) {
        if w.exists() && !inside_worktree_root(run, &w) {
            if let Some(failed) = release_outside_root(run, reaplog_path, id, &w, bd, log) {
                return failed;
            }
        } else if let Err(err) = destroy_worktree(run, reaplog_path, id, &w, repo, why, bd) {
            return ReapOutcome::Failed(format!(
                "worktree {} was not removed: {err} — see {}",
                w.display(),
                reaplog_path.display()
            ));
        }
    }
    match destroy_branch(run, reaplog_path, id, br, repo, why, caller, base, bd) {
        Err(DestroyBranchErr::CertifiedQueued) => return ReapOutcome::Queued,
        Err(DestroyBranchErr::Refused(m)) | Err(DestroyBranchErr::Failed(m)) => {
            let detail = if m.is_empty() {
                format!(
                    "refused — content not landed, held, or checked out; see {}",
                    reaplog_path.display()
                )
            } else {
                m
            };
            return ReapOutcome::Failed(format!("branch {br} not deleted: {detail}"));
        }
        Ok(()) => {}
    }
    if let Some(rem) = remote {
        let tracking = format!("refs/remotes/{rem}/{br}");
        if g.verify(&format!("{rem}/{br}")).is_some()
            && deleting(registered_name(repo).as_deref(), &tracking, || {
                g.push_delete(rem, br)
            })
        {
            log(&format!("reap {id}: deleted {rem}/{br}"));
        }
    }
    label_remove(id, &format!("branch:{br}"));
    ReapOutcome::Done
}

#[cfg(not(target_os = "macos"))]
fn cgroup_of(proc_root: &Path, pid: u32) -> String {
    std::fs::read_to_string(proc_root.join(pid.to_string()).join("cgroup")).unwrap_or_default()
}

/// macOS has no such folder of its own, so one that is there was given.
#[cfg(target_os = "macos")]
fn cgroup_of(proc_root: &Path, pid: u32) -> String {
    if proc_root.is_dir() {
        let given = proc_root.join(pid.to_string()).join("cgroup");
        return std::fs::read_to_string(given).unwrap_or_default();
    }
    runtime::units::cgroup_of(pid)
}

/// The dwarf units the given pids run under, from their cgroups, by either name
/// (`runtime::units::is_dwarf_unit`).
pub fn dwarf_units(proc_root: &Path, pids: &[u32]) -> Vec<String> {
    let mut units: Vec<String> = pids
        .iter()
        .map(|p| cgroup_of(proc_root, *p))
        .flat_map(|t| {
            runtime::units::dwarf_units_in_cgroup(&t)
                .into_iter()
                .map(str::to_string)
                .collect::<Vec<_>>()
        })
        .collect();
    units.sort();
    units.dedup();
    units
}

/// The pids the bead's holders recorded at start: `hold-<id>.pid` while that process lives, and
/// each `dwarf-*-<id>.pid` whose lease runs; the files and predicates [`holder_alive`] reads.
pub fn holder_pids(run: &Path, id: &str) -> Vec<u32> {
    let pid_in = |pf: &Path| std::fs::read_to_string(pf).ok()?.trim().parse::<u32>().ok();
    let mut pids: Vec<u32> = Vec::new();
    let hold = run.join(format!("hold-{id}.pid"));
    if hold_alive(&hold) {
        pids.extend(pid_in(&hold));
    }
    if let Ok(rd) = std::fs::read_dir(run) {
        let suffix = format!("-{id}.pid");
        for e in rd.flatten() {
            let n = e.file_name().to_string_lossy().into_owned();
            if n.starts_with("dwarf-") && n.ends_with(&suffix) && dwarf_alive(&e.path()) {
                pids.extend(pid_in(&e.path()));
            }
        }
    }
    pids.sort_unstable();
    pids.dedup();
    pids
}

/// Stop the unit of each holder the bead's pidfiles name, then wait until none is `live`;
/// `Err` carries the units still live.
pub fn stop_occupants(
    proc_root: &Path,
    run: &Path,
    id: &str,
    stop: &mut dyn FnMut(&str),
    live: &dyn Fn(&str) -> bool,
    tries: u32,
    settle: &dyn Fn(),
) -> Result<(), Vec<String>> {
    let units = dwarf_units(proc_root, &holder_pids(run, id));
    for unit in &units {
        stop(unit);
    }
    let mut remaining = units;
    for _ in 0..tries {
        remaining.retain(|u| live(u));
        if remaining.is_empty() {
            return Ok(());
        }
        settle();
    }
    remaining.retain(|u| live(u));
    if remaining.is_empty() {
        Ok(())
    } else {
        Err(remaining)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use testkit::TempDir;

    fn tempdir() -> TempDir {
        TempDir::new("hel-reap-test")
    }

    /// The lifecycle row's state for every bead (`None`: the machine did not answer; an
    /// empty state: no row).
    struct FakeBd {
        state: Option<String>,
    }
    impl ClaimProbe for FakeBd {
        fn probe(&self, id: &str) -> Result<Option<spira_store::lc_state::Row>, String> {
            match &self.state {
                None => Err("cannot tell".into()),
                Some(s) if s.is_empty() => Ok(None),
                Some(s) => Ok(Some(spira_store::lc_state::Row {
                    bead_id: id.into(),
                    state: s.clone(),
                    ..Default::default()
                })),
            }
        }
    }
    fn open() -> FakeBd {
        FakeBd {
            state: Some("READY".into()),
        }
    }

    // ---- hold_alive / holder_alive -----------------------------------------------------

    // covers: UC-ops-detection-remediation-34
    #[test_id(t3i6wcd)]
    #[test]
    fn hold_alive_sees_a_live_pid_and_rejects_dead_or_missing() {
        let t = tempdir();
        let live = t.join("live.pid");
        std::fs::write(&live, std::process::id().to_string()).unwrap();
        assert!(hold_alive(&live));

        let dead = t.join("dead.pid");
        std::fs::write(&dead, "999999999").unwrap();
        assert!(!hold_alive(&dead));

        assert!(!hold_alive(&t.join("missing.pid")));
    }

    // covers: UC-ops-detection-remediation-34
    #[test_id(tls83gw)]
    #[test]
    fn holder_alive_checks_the_hold_pidfile_by_pid_only() {
        let run = tempdir();
        std::fs::write(run.join("hold-sp-h1.pid"), std::process::id().to_string()).unwrap();
        assert!(holder_alive(&run, "sp-h1"));
        assert!(!holder_alive(&run, "sp-h2"));
    }

    #[test_id(t6oh8cz)]
    #[test]
    fn holder_alive_requires_dwarf_argv_for_an_dwarf_pidfile() {
        let run = tempdir();
        // A live pid whose argv is NOT a dwarf must not count — a recycled pid must not
        // resurrect a dead dwarf's claim.
        std::fs::write(
            run.join("dwarf-builder-sp-a1.pid"),
            std::process::id().to_string(),
        )
        .unwrap();
        assert!(!holder_alive(&run, "sp-a1"));
    }

    fn unit_record(run: &Path, name: &str, cgroup: &Path) {
        std::fs::write(
            run.join(format!("hold-{name}.unit")),
            format!("x.service\n{}\n", cgroup.display()),
        )
        .unwrap();
    }

    #[test_id(tj4q2ka)]
    #[test]
    fn destroy_worktree_refuses_a_rowless_tree_with_no_holder_record() {
        let run = tempdir();
        let w = run.join("worktree/concierge-x");
        std::fs::create_dir_all(&w).unwrap();
        let log = run.join("reap.log");
        let rowless = FakeBd {
            state: Some(String::new()),
        };
        let why =
            destroy_worktree(&run, &log, "concierge-x", &w, &run, "idle", &rowless).unwrap_err();
        assert!(why.contains("hel hand-tree drop concierge-x"), "{why}");
        assert!(w.exists());
        let last = std::fs::read_to_string(&log)
            .unwrap()
            .lines()
            .last()
            .unwrap()
            .to_string();
        assert!(
            last.contains("REFUSED") && last.contains("hel hand-tree drop concierge-x"),
            "{last}"
        );
    }

    #[test_id(tn8w5xe)]
    #[test]
    fn a_unit_record_holds_while_its_cgroup_directory_exists() {
        let run = tempdir();
        let cg = run.join("cgroup/app.slice/x.service");
        std::fs::create_dir_all(&cg).unwrap();
        unit_record(&run, "concierge-x", &cg);
        assert!(holder_alive(&run, "concierge-x"));
        let w = run.join("worktree/concierge-x");
        std::fs::create_dir_all(&w).unwrap();
        assert!(Command::new("git")
            .arg("-C")
            .arg(&w)
            .args(["init", "-q"])
            .status()
            .unwrap()
            .success());
        let log = run.join("reap.log");
        let rowless = FakeBd {
            state: Some(String::new()),
        };
        let why =
            destroy_worktree(&run, &log, "concierge-x", &w, &run, "idle", &rowless).unwrap_err();
        assert!(why.contains("a live process holds it"), "{why}");
        assert!(std::fs::read_to_string(&log)
            .unwrap()
            .contains("a live process holds it"));
        assert!(w.exists());

        std::fs::remove_dir_all(&cg).unwrap();
        assert!(!holder_alive(&run, "concierge-x"));

        std::fs::write(run.join("hold-concierge-y.unit"), "x.service\n").unwrap();
        assert!(
            holder_alive(&run, "concierge-y"),
            "an unparseable record fails closed"
        );

        assert!(destroy_worktree(&run, &log, "concierge-x", &w, &run, "idle", &rowless).is_ok());
        assert!(!w.exists());
        assert!(
            !run.join("hold-concierge-x.unit").exists()
                && !run.join("hold-concierge-x.pid").exists()
        );
    }

    fn set_dir_mtime(dir: &Path, t: std::time::SystemTime) {
        std::fs::File::open(dir).unwrap().set_modified(t).unwrap();
    }

    fn now_secs() -> i64 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs() as i64
    }

    fn listings(run: &Path) -> usize {
        LISTINGS
            .lock()
            .unwrap()
            .as_ref()
            .and_then(|m| m.get(run))
            .copied()
            .unwrap_or(0)
    }

    #[test_id(trlddtz)]
    #[test]
    fn holder_alive_lists_a_settled_run_dir_once() {
        let run = tempdir();
        for i in 0..1000 {
            std::fs::write(run.join(format!("ctx-operator.ptr.{i}")), "").unwrap();
        }
        let pf = run.join("dwarf-builder-sp-a1.pid");
        std::fs::write(&pf, "1").unwrap();
        std::fs::write(lease_file(&pf), (now_secs() + 100).to_string()).unwrap();
        set_dir_mtime(
            &run,
            std::time::SystemTime::now() - std::time::Duration::from_secs(10),
        );
        assert!(holder_alive(&run, "sp-a1"));
        assert!(holder_alive(&run, "sp-a1"));
        assert_eq!(listings(&run), 1);
    }

    #[test_id(t0nbbca)]
    #[test]
    fn holder_alive_sees_a_record_created_within_the_mtime_margin_and_an_expired_lease() {
        let run = tempdir();
        assert!(!holder_alive(&run, "sp-a2"));
        let before = std::fs::metadata(&run).unwrap().modified().unwrap();
        let pf = run.join("dwarf-builder-sp-a2.pid");
        std::fs::write(&pf, "1").unwrap();
        std::fs::write(lease_file(&pf), (now_secs() + 100).to_string()).unwrap();
        set_dir_mtime(&run, before);
        assert!(holder_alive(&run, "sp-a2"));
        set_dir_mtime(
            &run,
            std::time::SystemTime::now() - std::time::Duration::from_secs(10),
        );
        assert!(holder_alive(&run, "sp-a2"));
        std::fs::write(lease_file(&pf), (now_secs() - 1).to_string()).unwrap();
        assert!(!holder_alive(&run, "sp-a2"));
    }

    #[test_id(t631awn)]
    #[test]
    fn holder_alive_lists_again_when_the_run_dir_is_replaced_with_the_same_mtime() {
        let run = tempdir();
        let old = std::time::SystemTime::now() - std::time::Duration::from_secs(10);
        set_dir_mtime(&run, old);
        assert!(!holder_alive(&run, "sp-a3"));
        let moved = run.with_extension("old");
        std::fs::rename(&run, &moved).unwrap();
        std::fs::create_dir(&run).unwrap();
        let pf = run.join("dwarf-builder-sp-a3.pid");
        std::fs::write(&pf, "1").unwrap();
        std::fs::write(lease_file(&pf), (now_secs() + 100).to_string()).unwrap();
        set_dir_mtime(&run, old);
        assert!(holder_alive(&run, "sp-a3"));
    }

    #[test_id(tr3d9mb)]
    #[test]
    fn holders_stamp_moves_when_a_unit_holder_ends() {
        let run = tempdir();
        let cg = run.join("cgroup/x.service");
        std::fs::create_dir_all(&cg).unwrap();
        unit_record(&run, "concierge-x", &cg);
        let before = holders_stamp(&run);
        std::fs::remove_dir_all(&cg).unwrap();
        assert_ne!(holders_stamp(&run), before);
    }

    #[test_id(t7m4k9p)]
    #[test]
    fn a_dwarf_session_agrees_with_session_gone_across_live_killed_recycled_and_held_states() {
        use spira_config::admission::{Procs, RealProcs};
        use spira_config::session::{holder_for, session_gone};

        struct Kill(Option<std::process::Child>);
        impl Drop for Kill {
            fn drop(&mut self) {
                if let Some(mut c) = self.0.take() {
                    let _ = c.kill();
                    let _ = c.wait();
                }
            }
        }
        struct Table(std::collections::HashMap<u32, u64>);
        impl Procs for Table {
            fn start_of(&self, pid: u32) -> Option<u64> {
                self.0.get(&pid).copied()
            }
            fn ppid_of(&self, _: u32) -> Option<u32> {
                None
            }
        }

        let run = tempdir();
        let mut child = Kill(Some(
            Command::new("cat")
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .unwrap(),
        ));
        let pid = child.0.as_ref().unwrap().id();
        let holder = holder_for("dwarf-a", pid, &RealProcs);
        let parsed = spira_config::session::parse(&holder).expect("live child has a session");

        let pf = run.join("dwarf-builder-sp-s1.pid");
        std::fs::write(session_file(&pf), format!("{holder}\n")).unwrap();
        std::fs::write(lease_file(&pf), (now_secs() - 10).to_string()).unwrap();
        std::fs::write(&pf, format!("{pid}\n")).unwrap();

        assert!(
            holder_alive(&run, "sp-s1") && !session_gone(&holder, &RealProcs),
            "working session stays alive even with an expired lease"
        );

        std::fs::write(lease_file(&pf), (now_secs() + 100).to_string()).unwrap();
        let mut proc = child.0.take().unwrap();
        drop(proc.stdin.take());
        proc.wait().unwrap();

        assert!(
            !holder_alive(&run, "sp-s1") && session_gone(&holder, &RealProcs),
            "killed session reads dead at once even while its lease is still in the future"
        );

        let recycled = Table([(parsed.pid, parsed.start.wrapping_add(1))].into());
        assert!(
            !dwarf_alive_with(&pf, now_secs(), &recycled) && session_gone(&holder, &recycled),
            "a recycled pid with a different starttime does not resurrect a dead dwarf"
        );

        std::fs::write(run.join("hold-sp-s1.pid"), std::process::id().to_string()).unwrap();
        assert!(
            holder_alive(&run, "sp-s1") && session_gone(&holder, &RealProcs),
            "an external hold record still keeps holder_alive true after the dwarf session ends"
        );
    }

    // ---- reaplog -------------------------------------------------------------------------

    #[test_id(tedyy2k)]
    #[test]
    fn reaplog_appends_one_line_naming_verb_id_and_detail() {
        let run = tempdir();
        let path = run.join("reap.log");
        reaplog(&path, "REFUSED", "sp-x", "some detail");
        let content = std::fs::read_to_string(&path).unwrap();
        assert!(content.contains("REFUSED"), "{content}");
        assert!(content.contains("sp-x"), "{content}");
        assert!(content.contains("some detail"), "{content}");
        assert!(!content.contains("[by unknown]"), "{content}");
        let exe = std::env::current_exe()
            .unwrap()
            .file_name()
            .unwrap()
            .to_string_lossy()
            .into_owned();
        // A script that runs the tests is named ahead of them.
        let by = spira_caller().unwrap_or(exe);
        assert!(
            content.trim_end().ends_with(&format!("[by {by}]")),
            "{content}"
        );
    }

    #[test_id(tlwlvjp)]
    #[test]
    fn a_set_actor_names_the_line() {
        let path = tempdir().join("reap.log");
        with_actor("spira-runtime hel.reap_stale.destroy_worktree", || {
            reaplog(&path, "REMOVING", "sp-x", "d")
        });
        reaplog(&path, "REMOVED", "sp-x", "d");
        let content = std::fs::read_to_string(&path).unwrap();
        let lines: Vec<&str> = content.lines().collect();
        assert!(
            lines[0].ends_with("[by spira-runtime hel.reap_stale.destroy_worktree]"),
            "{content}"
        );
        assert!(!lines[1].contains("spira-runtime"), "{content}");
    }

    // ---- destroy_worktree ----------------------------------------------------------------

    // ---- destroy_branch --------------------------------------------------------------------

    #[test_id(ts2nvej)]
    #[test]
    fn only_certified_and_in_delivery_are_queued_states() {
        assert!(is_queued_state("CERTIFIED") && is_queued_state("IN_DELIVERY"));
        assert!(!is_queued_state("WORKING") && !is_queued_state("LANDED") && !is_queued_state(""));
    }

    impl std::fmt::Debug for DestroyBranchErr {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            match self {
                DestroyBranchErr::Refused(m) => write!(f, "Refused({m})"),
                DestroyBranchErr::CertifiedQueued => write!(f, "CertifiedQueued"),
                DestroyBranchErr::Failed(m) => write!(f, "Failed({m})"),
            }
        }
    }

    fn fixture_repo(run: &Path) -> PathBuf {
        let repo = run.join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        for args in [
            &["init", "-q", "-b", "main"][..],
            &["commit", "-q", "--allow-empty", "-m", "base"],
            &["branch", "spira/sp-gone"],
        ] {
            let o = Command::new("git")
                .arg("-C")
                .arg(&repo)
                .args(args)
                .env("GIT_AUTHOR_NAME", "t")
                .env("GIT_AUTHOR_EMAIL", "t@t")
                .env("GIT_COMMITTER_NAME", "t")
                .env("GIT_COMMITTER_EMAIL", "t@t")
                .output()
                .unwrap();
            assert!(
                o.status.success(),
                "git {args:?}: {}",
                String::from_utf8_lossy(&o.stderr)
            );
        }
        repo
    }

    #[test_id(tlhajc6)]
    #[test]
    fn destroying_a_branch_removes_its_noverdict_counters_and_not_a_longer_names() {
        let run = tempdir();
        let repo = fixture_repo(&run);
        let nv = run.join("noverdict");
        std::fs::create_dir_all(&nv).unwrap();
        for n in [
            "spira-sp-gone-conflict",
            "spira-sp-gone-conflict.asked",
            "spira-sp-gone2-conflict",
        ] {
            std::fs::write(nv.join(n), "3").unwrap();
        }
        let log = run.join("reap.log");
        assert!(destroy_branch(
            &run,
            &log,
            "sp-gone",
            "spira/sp-gone",
            &repo,
            "test",
            "hel",
            None,
            &open()
        )
        .is_ok());
        assert!(
            !nv.join("spira-sp-gone-conflict").exists()
                && !nv.join("spira-sp-gone-conflict.asked").exists()
        );
        assert!(nv.join("spira-sp-gone2-conflict").exists());
        let logged = std::fs::read_to_string(&log).unwrap();
        assert!(logged.contains("spira-sp-gone-conflict.asked"), "{logged}");
    }

    #[cfg(feature = "integration")]
    #[test_id(ttgyz2u)]
    #[test]
    fn destroying_a_branch_publishes_its_beads_noverdict_empty() {
        let run = tempdir();
        let repo = fixture_repo(&run);
        let broker = testkit::broker::Broker::up();
        let map = run.join("repos.map");
        std::fs::write(&map, format!("planted|{}|push|main||\n", repo.display())).unwrap();
        let toml = spira_config::process::fixture_toml(
            &run,
            &[
                ("SPIRA_RUN", run.to_str().unwrap()),
                ("SPIRA_BROKER_SOCKET", broker.socket().to_str().unwrap()),
                ("SPIRA_REPO_MAP", map.to_str().unwrap()),
            ],
        );
        let _env = testkit::env(&[
            ("SPIRA_TOML", toml.to_str()),
            ("SPIRA_REPO_MAP", map.to_str()),
        ]);
        testkit::broker::retain(
            broker.socket(),
            &[
                ("gate/planted/sp-gone/noverdict".into(), "{}".into()),
                ("claim/sp-gone/lapsed".into(), "{}".into()),
                ("claim/sp-other/lapsed".into(), "{}".into()),
            ],
        );
        std::fs::create_dir_all(run.join("lapsed")).unwrap();
        std::fs::write(run.join("lapsed/sp-gone-20261208T000000Z"), "").unwrap();
        std::fs::create_dir_all(run.join("noverdict")).unwrap();
        std::fs::write(run.join("noverdict/spira-sp-gone-conflict"), "3").unwrap();
        assert_eq!(
            broker.retained("gate/+/+/noverdict").len(),
            1,
            "positive control"
        );

        destroy_branch(
            &run,
            &run.join("reap.log"),
            "sp-gone",
            "spira/sp-gone",
            &repo,
            "test",
            "hel",
            None,
            &open(),
        )
        .unwrap();

        assert_eq!(broker.retained("gate/+/+/noverdict"), []);
        assert_eq!(
            broker
                .retained("claim/+/lapsed")
                .into_iter()
                .map(|(t, _)| t)
                .collect::<Vec<_>>(),
            ["claim/sp-other/lapsed"],
            "the destroyed branch's bead is cleared and no other"
        );
    }

    /// A throwaway broker, and a configuration naming it that registers `fixture_repo` as `planted`.
    #[cfg(feature = "integration")]
    fn ref_broker(run: &Path, repo: &Path) -> (testkit::broker::Broker, testkit::EnvGuard) {
        let broker = testkit::broker::Broker::up();
        let map = run.join("repos.map");
        std::fs::write(&map, format!("planted|{}|push|main||\n", repo.display())).unwrap();
        let toml = spira_config::process::fixture_toml(
            run,
            &[
                ("SPIRA_RUN", run.to_str().unwrap()),
                ("SPIRA_BROKER_SOCKET", broker.socket().to_str().unwrap()),
                ("SPIRA_REPO_MAP", map.to_str().unwrap()),
            ],
        );
        let env = testkit::env(&[
            ("SPIRA_TOML", toml.to_str()),
            ("SPIRA_REPO_MAP", map.to_str()),
        ]);
        (broker, env)
    }

    /// Says on `ref/` whatever `act` does to `refname`, as the components that move refs do; the
    /// publisher is gone, and so flushed, when this returns.
    #[cfg(feature = "integration")]
    fn moving(broker: &testkit::broker::Broker, repo: &Path, refname: &str, act: impl FnOnce()) {
        let refs = spira_pub::refs::RefBus::on_socket(broker.socket(), "hel-test-mover");
        refs.around(
            "planted",
            refname,
            || {
                Git(repo)
                    .verify(refname)
                    .map(|_| testkit::git(repo, &["rev-parse", refname]))
            },
            act,
        );
    }

    #[cfg(feature = "integration")]
    #[test_id(tnqw6e1)]
    #[test]
    fn destroying_a_branch_clears_its_retained_ref_topic() {
        let run = tempdir();
        let repo = fixture_repo(&run);
        let (broker, _env) = ref_broker(&run, &repo);
        moving(&broker, &repo, "refs/heads/spira/sp-gone", || {
            testkit::git(&repo, &["checkout", "-q", "spira/sp-gone"]);
            testkit::git(&repo, &["commit", "-q", "--allow-empty", "-m", "work"]);
            testkit::git(&repo, &["checkout", "-q", "main"]);
        });
        let topic = "ref/planted/refs/heads/spira/sp-gone";
        assert_eq!(broker.retained(topic).len(), 1, "positive control");

        destroy_branch(
            &run,
            &run.join("reap.log"),
            "sp-gone",
            "spira/sp-gone",
            &repo,
            "test",
            "hel",
            None,
            &open(),
        )
        .unwrap();

        assert_eq!(broker.retained(topic), []);
    }

    #[cfg(feature = "integration")]
    #[test_id(tt4o6av)]
    #[test]
    fn reaping_a_landed_branch_clears_the_topics_of_its_local_and_forge_refs() {
        let run = tempdir();
        let repo = fixture_repo(&run);
        let (broker, _env) = ref_broker(&run, &repo);
        let origin = run.join("origin.git");
        std::fs::create_dir_all(&origin).unwrap();
        testkit::git(&origin, &["init", "-q", "--bare"]);
        testkit::git(
            &repo,
            &["remote", "add", "origin", origin.to_str().unwrap()],
        );
        moving(&broker, &repo, "refs/remotes/origin/spira/sp-gone", || {
            testkit::git(&repo, &["push", "-q", "origin", "spira/sp-gone"]);
        });
        let tracking = "ref/planted/refs/remotes/origin/spira/sp-gone";
        assert_eq!(broker.retained(tracking).len(), 1, "positive control");

        let out = reap_landed_branch(
            &run,
            &run.join("reap.log"),
            "sp-gone",
            "spira/sp-gone",
            &repo,
            "test",
            "hel",
            None,
            Some("origin"),
            &open(),
            &|_| {},
            &|_, _| {},
        );

        assert!(matches!(out, ReapOutcome::Done));
        assert_eq!(broker.retained(tracking), []);
    }

    #[test_id(twjh0nr)]
    #[test]
    fn a_branch_already_gone_still_has_its_noverdict_counters_removed() {
        let run = tempdir();
        let repo = fixture_repo(&run);
        let nv = run.join("noverdict");
        std::fs::create_dir_all(&nv).unwrap();
        std::fs::write(nv.join("spira-sp-vanished-conflict"), "98").unwrap();
        assert!(destroy_branch(
            &run,
            &run.join("reap.log"),
            "sp-vanished",
            "spira/sp-vanished",
            &repo,
            "test",
            "hel",
            None,
            &open()
        )
        .is_ok());
        assert!(!nv.join("spira-sp-vanished-conflict").exists());
    }

    #[test_id(tiz7mr4)]
    #[test]
    fn destroy_branch_deletes_the_local_ref_and_the_ref_is_gone_after() {
        let run = tempdir();
        let repo = fixture_repo(&run);
        assert!(destroy_branch(
            &run,
            &run.join("reap.log"),
            "sp-gone",
            "spira/sp-gone",
            &repo,
            "test",
            "hel",
            None,
            &open()
        )
        .is_ok());
        assert!(!Git(&repo).branch_exists("spira/sp-gone"));
    }

    #[test_id(tm4x8vn)]
    #[test]
    fn pruning_clears_a_killed_add_of_a_finished_session_and_keeps_a_live_ones() {
        let run = tempdir();
        let repo = fixture_repo(&run);
        let live = run.join(format!("session-tmp-{}", std::process::id()));
        std::fs::create_dir_all(&live).unwrap();
        let trees = [run.join("session-tmp-4294967294/gone"), live.join("busy")];
        for tree in &trees {
            let at = tree.to_str().unwrap();
            testkit::git(&repo, &["worktree", "add", "-q", "--detach", at, "main"]);
            let admin = repo.join(".git/worktrees").join(tree.file_name().unwrap());
            std::fs::write(admin.join("locked"), "initializing").unwrap();
            std::fs::remove_dir_all(tree).unwrap();
        }

        assert!(prune_worktrees(&run.join("reap.log"), &repo));

        assert!(!repo.join(".git/worktrees/gone").exists());
        assert!(repo.join(".git/worktrees/busy").exists());
    }

    // covers: UC-landed-audit-reaping-15
    #[test_id(th9orjy)]
    #[test]
    fn destroy_branch_refuses_queued_held_checked_out_and_unlanded_and_deletes_only_after_the_fences(
    ) {
        let git = |repo: &Path, args: &[&str]| {
            let o = Command::new("git")
                .arg("-C")
                .arg(repo)
                .args(args)
                .env("GIT_AUTHOR_NAME", "t")
                .env("GIT_AUTHOR_EMAIL", "t@t")
                .env("GIT_COMMITTER_NAME", "t")
                .env("GIT_COMMITTER_EMAIL", "t@t")
                .output()
                .unwrap();
            assert!(
                o.status.success(),
                "git {args:?}: {}",
                String::from_utf8_lossy(&o.stderr)
            );
        };
        let run = tempdir();
        let repo = fixture_repo(&run);
        let log = run.join("reap.log");
        let logged = || std::fs::read_to_string(&log).unwrap_or_default();
        let none = |_: &str| None;
        let go = |id: &str, caller: &str, bd: &FakeBd, state: &dyn Fn(&str) -> Option<String>| {
            destroy_branch_with_state(
                &run,
                &log,
                id,
                &format!("spira/{id}"),
                &repo,
                "test",
                caller,
                Some("main"),
                bd,
                state,
            )
        };
        let branch_with_file = |id: &str| {
            git(
                &repo,
                &["checkout", "-q", "-b", &format!("spira/{id}"), "main"],
            );
            std::fs::write(repo.join(format!("{id}.txt")), id).unwrap();
            git(&repo, &["add", "."]);
            git(&repo, &["commit", "-q", "-m", &format!("{id}: work")]);
            git(&repo, &["checkout", "-q", "main"]);
        };

        // Queued: refused even with a caller bypass.
        branch_with_file("sp-q");
        let certified = |_: &str| Some("CERTIFIED".to_string());
        assert!(matches!(
            go("sp-q", "hel", &open(), &certified),
            Err(DestroyBranchErr::CertifiedQueued)
        ));
        assert!(Git(&repo).branch_exists("spira/sp-q"));
        assert!(
            logged().contains("REFUSED") && logged().contains("lifecycle state is CERTIFIED"),
            "{}",
            logged()
        );

        let in_delivery = |_: &str| Some("IN_DELIVERY".to_string());
        assert!(matches!(
            go("sp-q", "slain", &open(), &in_delivery),
            Err(DestroyBranchErr::CertifiedQueued)
        ));

        // A WORKING lifecycle row (an unreleased lease): refused.
        let working = FakeBd {
            state: Some("WORKING".into()),
        };
        assert!(
            matches!(go("sp-q", "hel", &working, &none), Err(DestroyBranchErr::Refused(ref m)) if m.contains("lease has not been released"))
        );
        assert!(Git(&repo).branch_exists("spira/sp-q"));

        // A live holder witness: refused.
        std::fs::write(run.join("hold-sp-q.pid"), std::process::id().to_string()).unwrap();
        assert!(
            matches!(go("sp-q", "hel", &open(), &none), Err(DestroyBranchErr::Refused(ref m)) if m.contains("live process"))
        );
        std::fs::remove_file(run.join("hold-sp-q.pid")).unwrap();
        assert!(Git(&repo).branch_exists("spira/sp-q"));

        // Checked out in a worktree: refused.
        let wt = run.join("wt-sp-q");
        git(
            &repo,
            &["worktree", "add", "-q", wt.to_str().unwrap(), "spira/sp-q"],
        );
        assert!(
            matches!(go("sp-q", "hel", &open(), &none), Err(DestroyBranchErr::Refused(ref m)) if m.contains("checked out at"))
        );
        git(
            &repo,
            &["worktree", "remove", "--force", wt.to_str().unwrap()],
        );

        // Unlanded content, no caller bypass: refused and the work survives; the bypass reaches the delete.
        assert!(
            matches!(go("sp-q", "", &open(), &none), Err(DestroyBranchErr::Refused(ref m)) if m.contains("content not on main"))
        );
        assert!(Git(&repo).branch_exists("spira/sp-q"));
        assert!(go("sp-q", "slain", &open(), &none).is_ok());
        assert!(!Git(&repo).branch_exists("spira/sp-q"));

        // Squash-landed content is not an ancestor of the branch, yet counts as landed.
        branch_with_file("sp-s");
        git(&repo, &["merge", "-q", "--squash", "spira/sp-s"]);
        git(&repo, &["commit", "-q", "-m", "squash sp-s"]);
        assert!(go("sp-s", "", &open(), &none).is_ok());
        assert!(!Git(&repo).branch_exists("spira/sp-s"));
        assert!(logged().contains("REMOVED"), "{}", logged());
    }

    // covers: UC-landed-audit-reaping-15
    #[test_id(tvch3m3)]
    #[test]
    fn destroy_branch_logs_failed_when_the_ref_survives_the_delete() {
        let run = tempdir();
        let repo = fixture_repo(&run);
        testkit::write_exe(
            repo.join(".git/hooks/reference-transaction"),
            "#!/bin/sh\ncat >/dev/null\n[ \"$1\" = prepared ] && exit 1\nexit 0\n",
        );
        let log = run.join("reap.log");
        assert!(matches!(
            destroy_branch(
                &run,
                &log,
                "sp-gone",
                "spira/sp-gone",
                &repo,
                "test",
                "hel",
                None,
                &open()
            ),
            Err(DestroyBranchErr::Failed(_))
        ));
        let text = std::fs::read_to_string(&log).unwrap();
        assert!(text
            .lines()
            .any(|l| l.split_whitespace().nth(1) == Some("FAILED")));
        let counted = cockpit_collect::metrics::reap_metrics(&text.lines().collect::<Vec<_>>(), 0);
        assert_eq!(
            counted["SP_SENT_FAILED"], "1",
            "the cockpit's parser must read the line the chokepoint writes: {text}"
        );
    }

    #[test_id(ti98zmk)]
    #[test]
    fn destroy_branch_on_a_path_that_is_no_repository_fails_rather_than_report_success() {
        let run = tempdir();
        let not_a_repo = run.join("spira");
        std::fs::create_dir_all(&not_a_repo).unwrap();
        let r = destroy_branch(
            &run,
            &run.join("reap.log"),
            "sp-gone",
            "spira/sp-gone",
            &not_a_repo,
            "test",
            "hel",
            None,
            &open(),
        );
        assert!(
            matches!(r, Err(DestroyBranchErr::Failed(ref m)) if m.contains("not a git repository")),
            "{r:?}"
        );
    }

    #[test_id(tpiu1gi)]
    #[test]
    fn destroy_branch_a_hook_refuses_fails_with_the_hooks_reason_and_the_ref_stays() {
        let run = tempdir();
        let repo = fixture_repo(&run);
        let hook = repo.join(".git/hooks/reference-transaction");
        testkit::write_exe(&hook, "#!/bin/sh\ncat >/dev/null\n[ \"$1\" = prepared ] && { echo 'fence: backups are not deletable' >&2; exit 1; }\nexit 0\n");
        let r = destroy_branch(
            &run,
            &run.join("reap.log"),
            "sp-gone",
            "spira/sp-gone",
            &repo,
            "test",
            "hel",
            None,
            &open(),
        );
        assert!(
            matches!(r, Err(DestroyBranchErr::Failed(ref m)) if m.contains("backups are not deletable")),
            "{r:?}"
        );
        assert!(Git(&repo).branch_exists("spira/sp-gone"));
    }

    #[test_id(t5kzd1h)]
    #[test]
    fn resolve_repo_takes_a_directory_as_is_and_a_name_through_the_registry() {
        let t = tempdir();
        let reg = spira_config::repos::Registry::new(
            Some(&format!("spira|{}|push\n", t.display())),
            &Default::default(),
            t.path(),
        );
        let elsewhere = tempdir();
        assert_eq!(
            resolve_repo(&reg, elsewhere.path().to_str().unwrap()).unwrap(),
            elsewhere.path()
        );
        assert_eq!(resolve_repo(&reg, "spira").unwrap(), t.path());
        assert!(resolve_repo(&reg, "nowhere").is_err());
    }

    #[test_id(tbmhn89)]
    #[test]
    fn a_registered_name_wins_over_a_same_named_directory_in_the_cwd_and_the_destroy_acts_on_its_root(
    ) {
        let run = tempdir();
        let repo = fixture_repo(&run);
        assert!(
            Path::new("src").is_dir(),
            "the decoy: a directory in the test's cwd"
        );
        let reg = spira_config::repos::Registry::new(
            Some(&format!("src|{}|push\n", repo.display())),
            &Default::default(),
            run.path(),
        );
        let resolved = resolve_repo(&reg, "src").unwrap();
        assert_eq!(resolved, repo);
        assert!(destroy_branch(
            &run,
            &run.join("reap.log"),
            "sp-gone",
            "spira/sp-gone",
            &resolved,
            "test",
            "hel",
            None,
            &open()
        )
        .is_ok());
        assert!(!Git(&repo).branch_exists("spira/sp-gone"));
    }

    // ---- holder_witnesses ------------------------------------------------------------------

    // covers: UC-ops-detection-remediation-34
    #[test_id(tysx8zm)]
    #[test]
    fn holder_witnesses_reads_the_lifecycle_claim_and_reflects_the_outage() {
        let run = tempdir();
        let working = FakeBd {
            state: Some("WORKING".into()),
        };
        assert_eq!(
            holder_witnesses(&run, "sp-w1", &working).as_deref(),
            Some("WORKING — the lease has not been released")
        );

        let unreachable = FakeBd { state: None };
        assert_eq!(
            holder_witnesses(&run, "sp-w2", &unreachable).as_deref(),
            Some("the lifecycle machine did not answer, so the claim witness proves nothing")
        );

        assert_eq!(holder_witnesses(&run, "sp-w3", &open()), None);
        // Past the builder, the claim is gone whatever bd's status still says.
        assert_eq!(
            holder_witnesses(
                &run,
                "sp-w4",
                &FakeBd {
                    state: Some("SUBMITTED".into())
                }
            ),
            None
        );
        // No row: a bead the machine has no row for can never be claimed (lifecycle_row's
        // doc), so nobody can be home — as a branch with no bead at all never had a claim.
        // The machine answered; only an unanswered probe is the positive control.
        assert_eq!(
            holder_witnesses(
                &run,
                "sp-w5",
                &FakeBd {
                    state: Some(String::new())
                }
            ),
            None
        );
    }

    /// A terminal row admits no event at all, so an Unhold there is refused and a `manual`
    /// hold it still lists can never be lifted: read as somebody home it hoards the branch
    /// and the worktree for ever. Terminal is nobody home, holds or not.
    #[test_id(t1lylt3)]
    #[test]
    fn a_manual_hold_on_a_terminal_row_is_nobody_home() {
        struct Row(&'static str, Vec<String>);
        impl ClaimProbe for Row {
            fn probe(&self, id: &str) -> Result<Option<spira_store::lc_state::Row>, String> {
                Ok(Some(spira_store::lc_state::Row {
                    bead_id: id.into(),
                    state: self.0.into(),
                    holds: self.1.clone(),
                    ..Default::default()
                }))
            }
        }
        let run = tempdir().path().to_path_buf();
        let manual = || vec!["manual".to_string()];
        for state in ["LANDED", "SUPERSEDED", "DROPPED", "DONE"] {
            assert_eq!(
                holder_witnesses(&run, "sp-t1", &Row(state, manual())),
                None,
                "{state} with a manual hold"
            );
        }
        // THE POSITIVE CONTROL: a live state's manual hold is still somebody home.
        for state in ["READY", "REWORK", "SUBMITTED"] {
            assert!(
                holder_witnesses(&run, "sp-t2", &Row(state, manual())).is_some(),
                "{state} with a manual hold"
            );
        }
    }

    #[test_id(tolznws)]
    #[test]
    fn a_manual_hold_is_somebody_home_though_the_bead_is_unclaimed() {
        struct Held(Vec<String>);
        impl ClaimProbe for Held {
            fn probe(&self, id: &str) -> Result<Option<spira_store::lc_state::Row>, String> {
                Ok(Some(spira_store::lc_state::Row {
                    bead_id: id.into(),
                    state: "READY".into(),
                    holds: self.0.clone(),
                    ..Default::default()
                }))
            }
        }
        let run = tempdir().path().to_path_buf();
        assert!(holder_witnesses(&run, "sp-m1", &Held(vec!["manual".into()])).is_some());
        assert_eq!(holder_witnesses(&run, "sp-m2", &Held(vec![])), None);

        struct Dropped;
        impl ClaimProbe for Dropped {
            fn probe(&self, id: &str) -> Result<Option<spira_store::lc_state::Row>, String> {
                Ok(Some(spira_store::lc_state::Row {
                    bead_id: id.into(),
                    state: "DROPPED".into(),
                    holds: vec![],
                    ..Default::default()
                }))
            }
        }
        assert_eq!(holder_witnesses(&run, "sp-m4", &Dropped), None);
    }

    #[test_id(tn4kq7s)]
    #[test]
    fn a_salvage_of_an_open_items_tree_is_noted_on_the_item_and_a_finished_ones_is_not() {
        struct Noted(&'static str, std::cell::RefCell<Vec<(String, String)>>);
        impl ClaimProbe for Noted {
            fn probe(&self, id: &str) -> Result<Option<spira_store::lc_state::Row>, String> {
                Ok(Some(spira_store::lc_state::Row {
                    bead_id: id.into(),
                    state: self.0.into(),
                    ..Default::default()
                }))
            }
            fn note(&self, id: &str, text: &str) -> Result<(), String> {
                self.1.borrow_mut().push((id.into(), text.into()));
                Ok(())
            }
        }
        for (state, notes) in [("READY", 1), ("DROPPED", 0)] {
            let t = tempdir();
            let repo = t.path().join("repo");
            std::fs::create_dir_all(&repo).unwrap();
            Git(&repo).ok(&["init", "-q", "-b", "main"]);
            Git(&repo).ok(&["commit", "-q", "--allow-empty", "-m", "base"]);
            let run = t.path().join("run");
            let w = run.join("worktree/sp-n1");
            std::fs::create_dir_all(run.join("worktree")).unwrap();
            Git(&repo).ok(&[
                "worktree",
                "add",
                "-q",
                "-b",
                "spira/sp-n1",
                w.to_str().unwrap(),
            ]);
            std::fs::write(w.join("new.txt"), "x").unwrap();
            let bd = Noted(state, Default::default());
            let log = run.join("reap.log");
            destroy_worktree(&run, &log, "sp-n1", &w, &repo, "test", &bd).unwrap();
            let written = bd.1.borrow();
            assert_eq!(written.len(), notes, "{state}: {written:?}");
            for (id, text) in written.iter() {
                let patch = run.join("reaped/sp-n1.");
                assert_eq!(id, "sp-n1");
                assert!(text.contains(patch.to_str().unwrap()), "{text}");
            }
        }
    }

    #[test_id(t74m1kb)]
    #[test]
    fn destroy_worktree_refuses_a_manually_held_bead_and_leaves_the_directory() {
        struct Held(bool);
        impl ClaimProbe for Held {
            fn probe(&self, id: &str) -> Result<Option<spira_store::lc_state::Row>, String> {
                let holds = if self.0 {
                    vec!["manual".to_string()]
                } else {
                    vec![]
                };
                Ok(Some(spira_store::lc_state::Row {
                    bead_id: id.into(),
                    state: "READY".into(),
                    holds,
                    ..Default::default()
                }))
            }
        }
        let t = tempdir();
        let run = t.path().to_path_buf();
        let w = run.join("worktree").join("sp-m3");
        std::fs::create_dir_all(&w).unwrap();
        let log = run.join("reap.log");
        let why =
            destroy_worktree(&run, &log, "sp-m3", &w, &run, "stale", &Held(true)).unwrap_err();
        assert!(why.contains("manual hold"), "{why}");
        assert!(w.exists());
        assert!(std::fs::read_to_string(&log)
            .unwrap()
            .contains("manual hold"));
        let _ = destroy_worktree(&run, &log, "sp-m3", &w, &run, "stale", &Held(false));
        assert!(!std::fs::read_to_string(&log)
            .unwrap()
            .lines()
            .last()
            .unwrap()
            .contains("manual hold"));
    }

    const DWARF_UNIT: &str = "spira-dwarf-andvari-sp-a-1.service";

    fn holder_fixture(t: &TempDir, unit: &str) -> (PathBuf, PathBuf) {
        let (proc, run) = (t.join("proc"), t.join("run"));
        let work = run.join("worktree/sp-a");
        std::fs::create_dir_all(&work).unwrap();
        std::fs::write(run.join("dwarf-builder-sp-a.pid"), "100").unwrap();
        std::fs::write(
            run.join("dwarf-builder-sp-a.lease"),
            (i64::MAX / 2).to_string(),
        )
        .unwrap();
        std::fs::create_dir_all(proc.join("100")).unwrap();
        std::fs::write(
            proc.join("100/cgroup"),
            format!("0::/user.slice/user-1000.slice/user@1000.service/app.slice/{unit}\n"),
        )
        .unwrap();
        std::fs::create_dir_all(proc.join("200")).unwrap();
        std::os::unix::fs::symlink(&work, proc.join("200/cwd")).unwrap();
        std::fs::write(
            proc.join("200/cgroup"),
            "0::/user.slice/app.slice/spira-dwarf-other-sp-z-1.service\n",
        )
        .unwrap();
        (proc, run)
    }

    #[test_id(tuzgmb6)]
    #[test]
    fn stop_occupants_stops_the_unit_a_holder_pidfile_names_and_waits_for_it_to_leave() {
        let t = tempdir();
        let (proc, run) = holder_fixture(&t, DWARF_UNIT);
        let up = std::cell::Cell::new(true);
        let mut stopped = Vec::new();
        let r = stop_occupants(
            &proc,
            &run,
            "sp-a",
            &mut |u| {
                stopped.push(u.to_string());
                up.set(false)
            },
            &|_| up.get(),
            3,
            &|| {},
        );
        assert_eq!(r, Ok(()));
        assert_eq!(
            stopped,
            vec![DWARF_UNIT],
            "the cwd-in-worktree process (pid 200) is not read"
        );
    }

    #[test_id(tvj0s1s)]
    #[test]
    fn sp_li4zys_the_unit_of_a_scheduler_started_dwarf_is_found_and_stopped() {
        let t = tempdir();
        let own = "spira-run-sentinel_2dcall-builder_2d1794009721297_2d1.service";
        let (proc, run) = holder_fixture(&t, own);
        let mut stopped = Vec::new();
        let r = stop_occupants(
            &proc,
            &run,
            "sp-a",
            &mut |u| stopped.push(u.to_string()),
            &|_| false,
            3,
            &|| {},
        );
        assert_eq!(r, Ok(()));
        assert_eq!(stopped, vec![own]);
        let (proc, _) = holder_fixture(&tempdir(), "spira-run-landing_2dstart-landing.service");
        assert!(
            dwarf_units(&proc, &[100]).is_empty(),
            "the landing pass is not a dwarf unit"
        );
    }

    #[test_id(tjdnal6)]
    #[test]
    fn stop_occupants_reports_a_unit_that_will_not_leave() {
        let t = tempdir();
        let (proc, run) = holder_fixture(&t, DWARF_UNIT);
        assert_eq!(
            stop_occupants(&proc, &run, "sp-a", &mut |_| {}, &|_| true, 2, &|| {}),
            Err(vec![DWARF_UNIT.to_string()])
        );
    }

    #[test_id(t1pih6x)]
    #[test]
    fn stop_occupants_reads_the_hold_pidfile_and_only_the_live_holders_of_this_bead() {
        let t = tempdir();
        let (proc, run) = holder_fixture(&t, DWARF_UNIT);
        std::fs::remove_file(run.join("dwarf-builder-sp-a.pid")).unwrap();
        std::fs::write(run.join("hold-sp-a.pid"), std::process::id().to_string()).unwrap();
        let held = std::process::id();
        std::fs::create_dir_all(proc.join(held.to_string())).unwrap();
        std::fs::write(
            proc.join(format!("{held}/cgroup")),
            "0::/app.slice/spira-dwarf-held-sp-a-2.service\n",
        )
        .unwrap();
        std::fs::write(run.join("dwarf-builder-sp-a2.pid"), "100").unwrap();
        std::fs::write(run.join("dwarf-builder-sp-a2.lease"), "1").unwrap();
        std::fs::write(run.join("dwarf-builder-sp-b.pid"), "100").unwrap();
        std::fs::write(
            run.join("dwarf-builder-sp-b.lease"),
            (i64::MAX / 2).to_string(),
        )
        .unwrap();
        assert_eq!(holder_pids(&run, "sp-a"), vec![held]);
        let mut stopped = Vec::new();
        let r = stop_occupants(
            &proc,
            &run,
            "sp-a",
            &mut |u| stopped.push(u.to_string()),
            &|_| false,
            1,
            &|| {},
        );
        assert_eq!(r, Ok(()));
        assert_eq!(stopped, vec!["spira-dwarf-held-sp-a-2.service"]);
    }

    #[test_id(tqk3d8m)]
    #[test]
    fn stop_occupants_with_no_holder_pidfile_stops_nothing_and_reads_no_process_directory() {
        let t = tempdir();
        let (proc, run) = holder_fixture(&t, DWARF_UNIT);
        std::fs::remove_file(run.join("dwarf-builder-sp-a.pid")).unwrap();
        for i in 300..340 {
            std::fs::create_dir_all(proc.join(i.to_string())).unwrap();
            std::os::unix::fs::symlink(run.join("worktree/sp-a"), proc.join(format!("{i}/cwd")))
                .unwrap();
        }
        let before = runtime::ports::thread_read_calls().expect("syscr is readable");
        let r = stop_occupants(
            &proc,
            &run,
            "sp-a",
            &mut |_| panic!("nothing to stop"),
            &|_| true,
            3,
            &|| {},
        );
        let n = runtime::ports::read_calls_since(before).expect("syscr is readable");
        assert_eq!(r, Ok(()));
        assert!(
            n <= 4,
            "only the run directory's listing is read, not each pid dir: {n} reads"
        );
    }

    // ---- worktrees outside the sanctioned root ---------------------------------------------

    fn outside_root_repo(run: &Path, scratch: &Path, dirty: bool) -> (PathBuf, PathBuf) {
        let repo = run.join("repo");
        let g = |dir: &Path, args: &[&str]| {
            let o = Command::new("git")
                .arg("-C")
                .arg(dir)
                .args(args)
                .env("GIT_AUTHOR_NAME", "t")
                .env("GIT_AUTHOR_EMAIL", "t@t")
                .env("GIT_COMMITTER_NAME", "t")
                .env("GIT_COMMITTER_EMAIL", "t@t")
                .output()
                .unwrap();
            assert!(
                o.status.success(),
                "git {args:?}: {}",
                String::from_utf8_lossy(&o.stderr)
            );
        };
        std::fs::create_dir_all(&repo).unwrap();
        g(&repo, &["init", "-q", "-b", "main"]);
        g(&repo, &["commit", "-q", "--allow-empty", "-m", "base"]);
        let wt = scratch.join("wt-sp-out");
        g(
            &repo,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "spira/sp-out",
                wt.to_str().unwrap(),
            ],
        );
        if dirty {
            std::fs::write(wt.join("unsaved"), "x").unwrap();
        }
        (repo, wt)
    }

    fn reap_out(run: &Path, repo: &Path, state: &str) -> (ReapOutcome, Vec<String>) {
        let logged = std::cell::RefCell::new(vec![]);
        let out = reap_landed_branch(
            run,
            &run.join("reap.log"),
            "sp-out",
            "spira/sp-out",
            repo,
            "landed",
            "hel",
            None,
            None,
            &FakeBd {
                state: Some(state.into()),
            },
            &|m| logged.borrow_mut().push(m.to_string()),
            &|_, _| {},
        );
        (out, logged.into_inner())
    }

    #[test_id(ty814xa)]
    #[test]
    fn a_terminal_beads_clean_worktree_outside_the_root_is_reported_once_and_its_branch_still_sent()
    {
        let (run, scratch) = (tempdir(), tempdir());
        let (repo, wt) = outside_root_repo(&run, &scratch, false);
        let (out, logged) = reap_out(&run, &repo, "LANDED");
        assert!(matches!(out, ReapOutcome::Done), "the branch is sent");
        assert!(!Git(&repo).branch_exists("spira/sp-out"));
        assert!(
            wt.exists(),
            "a tree outside the root is never removed by the reaper"
        );
        let finding = format!("git worktree remove {}", wt.display());
        assert_eq!(
            logged
                .iter()
                .filter(|l| l.contains(&finding) && l.contains(&wt.display().to_string()))
                .count(),
            1,
            "{logged:?}"
        );
    }

    #[test_id(tlnqtsh)]
    #[test]
    fn a_dirty_worktree_outside_the_root_keeps_its_branch_and_is_reported_once_across_passes() {
        let (run, scratch) = (tempdir(), tempdir());
        let (repo, wt) = outside_root_repo(&run, &scratch, true);
        let (first, logged) = reap_out(&run, &repo, "LANDED");
        assert!(matches!(first, ReapOutcome::Failed(_)));
        assert!(Git(&repo).branch_exists("spira/sp-out"));
        assert_eq!(
            logged
                .iter()
                .filter(|l| l.contains(&wt.display().to_string()))
                .count(),
            1,
            "{logged:?}"
        );
        let (_, again) = reap_out(&run, &repo, "LANDED");
        assert!(
            again.is_empty(),
            "the second pass does not repeat the finding: {again:?}"
        );
    }

    #[test_id(t6fx3hw)]
    #[test]
    fn a_terminal_beads_tree_outside_the_root_that_somebody_holds_is_not_detached() {
        let (run, scratch) = (tempdir(), tempdir());
        let (repo, wt) = outside_root_repo(&run, &scratch, false);
        std::fs::write(run.join("hold-sp-out.pid"), std::process::id().to_string()).unwrap();
        let (out, _) = reap_out(&run, &repo, "LANDED");
        assert!(matches!(out, ReapOutcome::Failed(_)));
        assert!(Git(&repo).branch_exists("spira/sp-out"));
        assert_eq!(
            Git(&wt)
                .out(&["symbolic-ref", "-q", "HEAD"])
                .unwrap()
                .trim(),
            "refs/heads/spira/sp-out"
        );
    }

    #[test_id(t07huhf)]
    #[test]
    fn a_live_beads_worktree_outside_the_root_is_left_alone() {
        let (run, scratch) = (tempdir(), tempdir());
        let (repo, _) = outside_root_repo(&run, &scratch, false);
        let (out, _) = reap_out(&run, &repo, "IN_PROGRESS");
        assert!(matches!(out, ReapOutcome::Failed(_)));
        assert!(Git(&repo).branch_exists("spira/sp-out"));
    }

    // ---- strays: worktrees outside the root on a branch outside spira/* ---------------------

    fn sg(dir: &Path, args: &[&str]) -> String {
        let o = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .env("GIT_AUTHOR_NAME", "t")
            .env("GIT_AUTHOR_EMAIL", "t@t")
            .env("GIT_COMMITTER_NAME", "t")
            .env("GIT_COMMITTER_EMAIL", "t@t")
            .output()
            .unwrap();
        assert!(
            o.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&o.stderr)
        );
        String::from_utf8_lossy(&o.stdout).into_owned()
    }

    fn commit_file(dir: &Path, name: &str) {
        std::fs::write(dir.join(name), name).unwrap();
        sg(dir, &["add", name]);
        sg(dir, &["commit", "-q", "-m", &format!("add {name}")]);
    }

    struct Strays {
        run: TempDir,
        repo: PathBuf,
        agents: PathBuf,
    }

    fn strays_fixture() -> Strays {
        let run = tempdir();
        let repo = run.join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        sg(&repo, &["init", "-q", "-b", "main"]);
        sg(&repo, &["commit", "-q", "--allow-empty", "-m", "base"]);
        let agents = repo.join(".claude").join("worktrees");
        std::fs::create_dir_all(&agents).unwrap();
        std::fs::write(repo.join(".claude").join("settings.local.json"), "{}").unwrap();
        let add = |name: &str, file: &str| -> PathBuf {
            let wt = agents.join(name);
            sg(
                &repo,
                &[
                    "worktree",
                    "add",
                    "-q",
                    "-b",
                    &format!("worktree-{name}"),
                    wt.to_str().unwrap(),
                ],
            );
            commit_file(&wt, file);
            wt
        };
        let landed = add("agent-landed", "landed.txt");
        let _ = landed;
        let sha = sg(&repo, &["rev-parse", "worktree-agent-landed"]);
        sg(&repo, &["cherry-pick", sha.trim()]);
        let locked = add("agent-locked", "locked.txt");
        let _ = locked;
        sg(
            &repo,
            &[
                "cherry-pick",
                sg(&repo, &["rev-parse", "worktree-agent-locked"]).trim(),
            ],
        );
        sg(
            &repo,
            &[
                "worktree",
                "lock",
                agents.join("agent-locked").to_str().unwrap(),
            ],
        );
        add("agent-dirty", "dirty.txt");
        sg(
            &repo,
            &[
                "cherry-pick",
                sg(&repo, &["rev-parse", "worktree-agent-dirty"]).trim(),
            ],
        );
        std::fs::write(agents.join("agent-dirty").join("unsaved"), "x").unwrap();
        add("agent-onspira", "onspira.txt");
        sg(&repo, &["checkout", "-q", "-b", "spira/x", "main"]);
        sg(
            &repo,
            &[
                "cherry-pick",
                sg(&repo, &["rev-parse", "worktree-agent-onspira"]).trim(),
            ],
        );
        sg(&repo, &["checkout", "-q", "main"]);
        sg(
            &repo,
            &[
                "branch",
                "worktree-agent-treelanded",
                "worktree-agent-landed",
            ],
        );
        add("agent-unlanded", "unlanded.txt");
        sg(
            &repo,
            &[
                "branch",
                "worktree-agent-treeless",
                "worktree-agent-unlanded",
            ],
        );
        Strays { run, repo, agents }
    }

    fn stray_log(run: &Path) -> Vec<String> {
        std::fs::read_to_string(run.join("reap.log"))
            .unwrap_or_default()
            .lines()
            .filter(|l| l.contains("OUTSIDE"))
            .map(String::from)
            .collect()
    }

    #[test_id(tmg4dq1)]
    #[test]
    fn a_clean_unlocked_stray_tree_whose_patches_are_landed_is_removed_with_its_branch() {
        let f = strays_fixture();
        reap_strays(
            &f.run,
            &f.run.join("reap.log"),
            &f.repo,
            &["main".to_string()],
        );
        let g = Git(&f.repo);
        assert!(!f.agents.join("agent-landed").exists());
        assert!(!g.branch_exists("worktree-agent-landed"));
        assert!(g.worktree_of("worktree-agent-landed").is_none());
        assert!(
            !f.agents.join("agent-onspira").exists(),
            "a patch on a spira branch is landed"
        );
        assert!(!g.branch_exists("worktree-agent-onspira"));
        assert!(
            !g.branch_exists("worktree-agent-treelanded"),
            "a treeless landed branch goes"
        );
        assert!(f.agents.exists(), "kept trees remain under the directory");
    }

    #[test_id(tn5hr2e)]
    #[test]
    fn a_stray_tree_that_is_locked_dirty_or_unlanded_is_kept_and_logged_once() {
        let f = strays_fixture();
        let log = f.run.join("reap.log");
        let land = ["main".to_string()];
        reap_strays(&f.run, &log, &f.repo, &land);
        reap_strays(&f.run, &log, &f.repo, &land);
        let g = Git(&f.repo);
        for (name, word) in [
            ("agent-locked", "locked"),
            ("agent-dirty", "uncommitted"),
            ("agent-unlanded", "add unlanded.txt"),
        ] {
            assert!(f.agents.join(name).exists(), "{name} kept");
            assert!(g.branch_exists(&format!("worktree-{name}")));
            let lines: Vec<_> = stray_log(&f.run)
                .into_iter()
                .filter(|l| l.contains(&format!("worktrees/{name} on ")))
                .collect();
            assert_eq!(lines.len(), 1, "{name}: {lines:?}");
            assert!(lines[0].contains(word), "{}", lines[0]);
        }
        assert!(g.branch_exists("worktree-agent-treeless"));
        let treeless: Vec<_> = stray_log(&f.run)
            .into_iter()
            .filter(|l| l.contains("stray branch worktree-agent-treeless has no worktree"))
            .collect();
        assert_eq!(treeless.len(), 1, "{treeless:?}");
        assert!(treeless[0].contains("add unlanded.txt"));
    }

    #[test_id(tp6js3f)]
    #[test]
    fn removing_the_last_stray_tree_removes_the_empty_directory_and_spares_its_siblings() {
        let f = strays_fixture();
        let wt = f.agents.join("agent-landed");
        let land = ["main".to_string()];
        for n in ["agent-locked", "agent-dirty", "agent-unlanded"] {
            let w = f.agents.join(n);
            if n == "agent-locked" {
                sg(&f.repo, &["worktree", "unlock", w.to_str().unwrap()]);
            }
            sg(
                &f.repo,
                &["worktree", "remove", "--force", w.to_str().unwrap()],
            );
        }
        sg(
            &f.repo,
            &[
                "branch",
                "-D",
                "worktree-agent-unlanded",
                "worktree-agent-treeless",
            ],
        );
        reap_strays(&f.run, &f.run.join("reap.log"), &f.repo, &land);
        assert!(!wt.exists());
        assert!(!f.agents.exists());
        assert!(f.repo.join(".claude").join("settings.local.json").exists());
    }

    #[test_id(tq7kt4g)]
    #[test]
    fn the_prune_the_runtime_task_calls_reaps_a_landed_stray_tree() {
        use crate::ports::World;
        let f = strays_fixture();
        let real = crate::real::Real::minimal(f.run.join("home"), f.run.to_path_buf(), None)
            .with_reaplog(f.run.join("reap.log"));
        real.prune(&f.repo);
        assert!(!f.agents.join("agent-landed").exists());
        assert!(!Git(&f.repo).branch_exists("worktree-agent-landed"));
        assert!(f.agents.join("agent-dirty").exists());
    }
}
