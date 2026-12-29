//! `tidy`: archive old, answered and closed mail from a mailbox (the operator inbox, in
//! production). A message is kept only if (1) its bead id names an open ask-labelled bead,
//! (2) it is unread and younger than the fresh window, or (3) it carries `X-Spira-Urgent`
//! and is younger than 7 days; rules (2) and (3) never keep mail whose bead is closed.
//! A read digest note is archived; a read alarm (`X-Spira-Condition`) is kept exactly while its
//! condition is raised. Older copies of a repeated subject are always archived.
//! FAIL CLOSED throughout (law-a-control-that-cannot-check-must-refuse): an unreadable bead
//! store, or a mailbox that was never created, moves nothing rather than guessing.

use std::collections::HashSet;
use std::fs;
use std::path::Path;

use crate::bead::{self, Bd};
use crate::maildir;
use crate::message;

/// 7 days — fixed, not configurable (mail.sh's own constant).
pub const URGENT_MAX_S: u64 = 604_800;

/// One message as the keep rule reads it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Seen {
    pub path: std::path::PathBuf,
    pub mtime: u64,
    pub subject: String,
    /// `X-Spira-Bead`; empty when the mail has none.
    pub bead: String,
    pub unread: bool,
    pub urgent: bool,
    /// `X-Spira-Digest`: a routine notice, gone once read.
    pub digest: bool,
    /// `X-Spira-Condition`; empty when the mail is not an alarm.
    pub condition: String,
}

impl Seen {
    /// Whether rule (2) or (3) would keep it, before the closed-bead exception.
    pub fn fresh(&self, now: u64, fresh_s: u64) -> bool {
        let age = now.saturating_sub(self.mtime);
        (self.unread && age < fresh_s) || (self.urgent && age < URGENT_MAX_S)
    }
}

/// `<mail_root>/<mailbox>/{new,cur}`, newest first. Refuses a mailbox that was never created.
pub fn scan(mail_root: &Path, mailbox: &str) -> Result<Vec<Seen>, String> {
    let inbox_dir = mail_root.join(mailbox);
    if !(inbox_dir.join("cur").is_dir() && inbox_dir.join("new").is_dir()) {
        return Err(format!("{mailbox}: mailbox not found"));
    }
    let mut files: Vec<(u64, std::path::PathBuf)> = Vec::new();
    for sub in ["new", "cur"] {
        for p in maildir::sorted_entries(&inbox_dir.join(sub)) {
            files.push((maildir::mtime_secs(&p), p));
        }
    }
    // `sort -rn` on "<mtime>\t<path>" lines: newest first. Rust's sort_by is stable, so
    // same-mtime files keep the new/-then-cur, filename-sorted order collected above.
    files.sort_by_key(|f| std::cmp::Reverse(f.0));
    Ok(files
        .into_iter()
        .map(|(mtime, path)| {
            let text = maildir::read_text(&path).unwrap_or_default();
            // The mail's bead is its header's, never an id scraped from the body's prose.
            let bead = message::header_line_sed(&text, "X-Spira-Bead");
            let urgent = !message::header_line_sed(&text, "X-Spira-Urgent").is_empty();
            let digest = !message::header_line_sed(&text, "X-Spira-Digest").is_empty();
            let condition = message::header_line_sed(&text, "X-Spira-Condition");
            Seen {
                unread: maildir::is_unread(&path),
                subject: message::header_line_sed(&text, "Subject"),
                bead,
                urgent,
                digest,
                condition,
                mtime,
                path,
            }
        })
        .collect())
}

/// The keep rule over `seen` (newest first), one verdict per message: kept iff it is the first
/// copy of its subject AND (its bead is an open ask OR a read alarm whose condition still stands OR
/// (it is neither a read digest note nor a read alarm AND it is fresh AND its bead is not known closed)).
/// `closed` is asked only for a fresh first copy that names a bead; `raised` only for a read
/// alarm, and an answer it cannot give must be `true`.
pub fn keeps(
    seen: &[Seen],
    open_asks: &dyn Fn(&str) -> bool,
    now: u64,
    fresh_s: u64,
    closed: &mut dyn FnMut(&str) -> bool,
    raised: &mut dyn FnMut(&str) -> bool,
) -> Vec<bool> {
    let mut subjects: HashSet<&str> = HashSet::new();
    seen.iter()
        .map(|m| {
            if !subjects.insert(m.subject.as_str()) {
                return false;
            }
            if !m.bead.is_empty() && open_asks(&m.bead) {
                return true;
            }
            if !m.unread {
                if m.digest {
                    return false;
                }
                if !m.condition.is_empty() {
                    return raised(&m.condition);
                }
            }
            m.fresh(now, fresh_s) && !(!m.bead.is_empty() && closed(&m.bead))
        })
        .collect()
}

/// Exit status of a sender's `condition <detail>` verb when the condition has ended. Any other
/// outcome, including a tool that cannot run, reads as still raised (fail closed).
pub const CONDITION_ENDED: i32 = 10;

/// Whether the alarm condition `key` (`<owner>:<detail>`) is still raised, asked of the owner's
/// own binary as `<tool> condition <detail>`.
pub fn condition_raised(key: &str) -> bool {
    let Some((owner, detail)) = key.split_once(':') else {
        return true;
    };
    let tool = match owner {
        "strand" => "strand",
        "watchd" => "watchd",
        _ => return true,
    };
    let Ok(program) = spira_config::release_env::tool(tool) else {
        return true;
    };
    let Ok(envs) = spira_config::release_env::child_path_env_for_process() else {
        return true;
    };
    ask_owner(&program, &envs, detail)
}

fn ask_owner(program: &str, envs: &[(String, String)], detail: &str) -> bool {
    let null = std::process::Stdio::null;
    // FORK-EDGE: the owner's own binary is the only reader of its condition state
    spira_config::bounded::bounded(program)
        .args(["condition", detail])
        .envs(envs.iter().map(|(k, v)| (k, v)))
        .stdin(null())
        .stdout(null())
        .stderr(null())
        .status()
        .map_or(true, |s| s.code() != Some(CONDITION_ENDED))
}

/// The archived replies `reconcile::pending` may still have to apply, linked here so that it never
/// lists the archive.
pub(crate) const RECENT_REPLIES: &str = "replies";

fn recent(path: &Path) -> bool {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    now.saturating_sub(maildir::mtime_secs(path)) <= crate::reconcile::WINDOW_S
}

fn link_if_reply(path: &Path, replies: &Path, name: &std::ffi::OsStr) -> std::io::Result<()> {
    let is_reply = recent(path)
        && maildir::read_text(path)
            .is_ok_and(|t| !message::header_ci_before_blank(&t, "in-reply-to").is_empty());
    if !is_reply {
        return Ok(());
    }
    match fs::hard_link(path, replies.join(name)) {
        Err(e) if e.kind() != std::io::ErrorKind::AlreadyExists => Err(e),
        _ => Ok(()),
    }
}

/// Moves each of `paths` into `<mail_root>/archive/cur`, creating the archive mailbox first. A
/// source already gone is a no-op; a path outside `mail_root` is refused. Returns how many moved.
pub fn archive(mail_root: &Path, paths: &[std::path::PathBuf]) -> Result<usize, String> {
    let archive_dir = mail_root.join("archive");
    let replies = archive_dir.join(RECENT_REPLIES);
    maildir::mail_ensure(&archive_dir)
        .and_then(|()| fs::create_dir_all(&replies))
        .map_err(|e| format!("cannot create archive mailbox: {e}"))?;
    for old in maildir::sorted_entries(&replies) {
        if !recent(&old) {
            let _ = fs::remove_file(old);
        }
    }
    let mut moved = 0;
    let mut failed = vec![];
    for path in paths {
        if !path.starts_with(mail_root) || path.starts_with(&archive_dir) {
            return Err(format!(
                "{} is not a message under {} — refusing",
                path.display(),
                mail_root.display()
            ));
        }
        let Some(name) = path.file_name() else {
            continue;
        };
        if !path.exists() {
            continue;
        }
        let moving = link_if_reply(path, &replies, name)
            .and_then(|()| fs::rename(path, archive_dir.join("cur").join(name)));
        match moving {
            Ok(()) => moved += 1,
            Err(e) => failed.push(format!("{}: {e}", path.display())),
        }
    }
    if failed.is_empty() {
        Ok(moved)
    } else {
        Err(format!(
            "archived {moved}, failed {}: {}",
            failed.len(),
            failed.join("; ")
        ))
    }
}

/// Archived messages one pass examines, so a long backlog is worked off over several passes.
pub const PRUNE_BATCH: usize = 500;

/// Deletes archived mail older than `keep_s`, at most [`PRUNE_BATCH`] per call, except mail
/// whose `X-Spira-Bead`, `X-Spira-Work-Bead` or `index_file` line names a bead not known closed.
/// An unreadable store deletes nothing. Returns how many were deleted.
pub fn prune(
    mail_root: &Path,
    index_file: &Path,
    keep_s: u64,
    now: u64,
    bd: &dyn Bd,
) -> Result<usize, String> {
    if keep_s == 0 {
        return Ok(0);
    }
    if let Err(out) = bead::probe_store(bd) {
        return Err(format!(
            "bead store unreadable {}; pruning nothing",
            bead::bd_failure_detail(&out)
        ));
    }
    let old: Vec<std::path::PathBuf> = [
        ("archive", "cur"),
        ("archive", "new"),
        (crate::thread::MAILBOX, "cur"),
    ]
    .iter()
    .flat_map(|(mbox, sub)| maildir::sorted_entries(&mail_root.join(mbox).join(sub)))
    .filter(|p| now.saturating_sub(maildir::mtime_secs(p)) > keep_s)
    .take(PRUNE_BATCH)
    .collect();
    if old.is_empty() {
        return Ok(0);
    }
    let mut indexed: std::collections::HashMap<String, Vec<String>> = Default::default();
    for line in fs::read_to_string(index_file).unwrap_or_default().lines() {
        let cols: Vec<&str> = line.split('\t').collect();
        if let Some(id) = cols.get(1) {
            indexed.entry(maildir::name_of_id(id)).or_default().extend(
                [cols.get(2), cols.get(5)]
                    .into_iter()
                    .flatten()
                    .map(|c| c.to_string()),
            );
        }
    }
    let mut closed: std::collections::HashMap<String, bool> = Default::default();
    let mut deleted = 0;
    for path in old {
        let text = maildir::read_text(&path).unwrap_or_default();
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned());
        let id = name
            .as_deref()
            .and_then(|n| n.split(':').next())
            .unwrap_or_default();
        let mut named: Vec<String> = ["X-Spira-Bead", "X-Spira-Work-Bead", "X-Spira-Thread"]
            .iter()
            .map(|h| message::header_line_sed(&text, h))
            .collect();
        named.extend(indexed.get(id).into_iter().flatten().cloned());
        named.retain(|b| !b.is_empty());
        let all_closed = named.iter().all(|b| {
            *closed
                .entry(b.clone())
                .or_insert_with(|| bead::bead_is_closed(bd, b))
        });
        if all_closed && fs::remove_file(&path).is_ok() {
            deleted += 1;
        }
    }
    Ok(deleted)
}

/// The open ask ids, with the positive control an empty answer needs: `Err` when the store is
/// not configured, the query fails, or an empty answer fails the control.
pub fn open_asks(
    bd: &dyn Bd,
    db_configured: bool,
    ask_label: &str,
) -> Result<HashSet<String>, String> {
    if !db_configured {
        return Err("bead store not configured — refusing to move any mail".to_string());
    }
    let ask_ids: HashSet<String> = bead::open_ask_ids(bd, ask_label)?.into_iter().collect();
    if ask_ids.is_empty() {
        if let Err(out) = bead::probe_store(bd) {
            return Err(format!(
                "positive control failed {} — bead store unreadable; refusing to move any mail",
                bead::bd_failure_detail(&out)
            ));
        }
    }
    Ok(ask_ids)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bead::fake::FakeBd;
    use crate::bead::BdOut;
    use std::fs;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[derive(Debug)]
    struct Pass {
        archived: usize,
        kept: usize,
    }

    /// A pass as the scheduler's `mail.tidy` composes one: the open asks, the scan, the keep
    /// rule, and one batched archive of what it drops.
    fn pass_asking(
        bd: &dyn Bd,
        db_configured: bool,
        mail_root: &Path,
        fresh_s: u64,
        raised: &mut dyn FnMut(&str) -> bool,
    ) -> Result<Pass, String> {
        let asks = open_asks(bd, db_configured, "asks")?;
        let seen = scan(mail_root, "operator")?;
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs();
        let verdicts = keeps(
            &seen,
            &|id| asks.contains(id),
            now,
            fresh_s,
            &mut |id| bead::bead_is_closed(bd, id),
            raised,
        );
        let dropped: Vec<std::path::PathBuf> = seen
            .iter()
            .zip(&verdicts)
            .filter(|(_, keep)| !**keep)
            .map(|(m, _)| m.path.clone())
            .collect();
        archive(mail_root, &dropped)?;
        Ok(Pass {
            archived: dropped.len(),
            kept: verdicts.iter().filter(|k| **k).count(),
        })
    }

    fn tidy(
        bd: &dyn Bd,
        db_configured: bool,
        mail_root: &Path,
        fresh_s: u64,
    ) -> Result<Pass, String> {
        pass_asking(bd, db_configured, mail_root, fresh_s, &mut |key| {
            condition_raised(key)
        })
    }

    fn seed_message(
        dir: &Path,
        sub: &str,
        name: &str,
        subject: &str,
        bead_hdr: Option<&str>,
        urgent: bool,
        age_s: u64,
    ) {
        let mut text = format!("From: Bot <bot@spira>\nSubject: {subject}\n");
        if let Some(b) = bead_hdr {
            text.push_str(&format!("X-Spira-Bead: {b}\n"));
        }
        if urgent {
            text.push_str("X-Spira-Urgent: yes\n");
        }
        text.push_str("\nbody\n");
        let path = dir.join(sub).join(name);
        fs::write(&path, text).unwrap();
        let t = filetime_secs_ago(age_s);
        let _ = filetime_set(&path, t);
    }

    // Minimal mtime-setting without pulling in a filetime crate: utimensat via libc.
    fn filetime_secs_ago(age_s: u64) -> i64 {
        (SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs() as i64)
            - age_s as i64
    }
    fn filetime_set(path: &Path, secs: i64) -> std::io::Result<()> {
        use std::ffi::CString;
        let c = CString::new(path.as_os_str().to_str().unwrap()).unwrap();
        let times = [
            libc::timespec {
                tv_sec: secs,
                tv_nsec: 0,
            },
            libc::timespec {
                tv_sec: secs,
                tv_nsec: 0,
            },
        ];
        let rc = unsafe { libc::utimensat(libc::AT_FDCWD, c.as_ptr(), times.as_ptr(), 0) };
        if rc == 0 {
            Ok(())
        } else {
            Err(std::io::Error::last_os_error())
        }
    }

    fn setup(root: &Path, mailbox: &str) {
        maildir::mail_ensure(&root.join(mailbox)).unwrap();
    }

    #[test_id(thbwqge)]
    #[test]
    fn refuses_without_a_configured_store() {
        let d = testkit::TempDir::new("mail-tidy");
        let bd = FakeBd::new(vec![]);
        let err = tidy(&bd, false, d.path(), 3600).unwrap_err();
        assert!(err.contains("not configured"), "{err}");
    }

    #[test_id(t4mhfnk)]
    #[test]
    fn refuses_when_the_mailbox_was_never_created() {
        let d = testkit::TempDir::new("mail-tidy");
        let bd = FakeBd::new(vec![BdOut::ok("[]"), BdOut::ok(r#"[{"id":"probe"}]"#)]);
        let err = tidy(&bd, true, d.path(), 3600).unwrap_err();
        assert!(err.contains("mailbox not found"), "{err}");
    }

    #[test_id(tugeui1)]
    #[test]
    fn refuses_when_the_query_fails() {
        let d = testkit::TempDir::new("mail-tidy");
        setup(d.path(), "operator");
        let bd = FakeBd::new(vec![BdOut::fail(1, "boom")]);
        let err = tidy(&bd, true, d.path(), 3600).unwrap_err();
        assert!(err.contains("refusing"), "{err}");
    }

    #[test_id(t98odbd)]
    #[test]
    fn refuses_when_empty_result_fails_the_positive_control() {
        let d = testkit::TempDir::new("mail-tidy");
        setup(d.path(), "operator");
        let bd = FakeBd::new(vec![BdOut::ok("[]"), BdOut::fail(1, "down")]);
        let err = tidy(&bd, true, d.path(), 3600).unwrap_err();
        assert!(err.contains("positive control"), "{err}");
    }

    #[test_id(tio5ehe)]
    #[test]
    fn positive_control_failure_names_bds_exit_code_and_stderr() {
        let d = testkit::TempDir::new("mail-tidy");
        setup(d.path(), "operator");
        let bd = FakeBd::new(vec![
            BdOut::ok("[]"),
            BdOut::fail(3, "Error 1045: Access denied for user 'spira_lc'"),
        ]);
        let err = tidy(&bd, true, d.path(), 3600).unwrap_err();
        assert!(err.contains("bd exit 3"), "{err}");
        assert!(err.contains("Access denied for user 'spira_lc'"), "{err}");
    }

    #[test_id(tla6hjx)]
    #[test]
    fn open_ask_is_kept_closed_ask_is_archived() {
        let d = testkit::TempDir::new("mail-tidy");
        setup(d.path(), "operator");
        seed_message(
            &d.path().join("operator"),
            "new",
            "a",
            "Open question",
            Some("sp-open1"),
            false,
            10,
        );
        seed_message(
            &d.path().join("operator"),
            "new",
            "b",
            "Closed question",
            Some("sp-closed1"),
            false,
            7200,
        );
        let bd = FakeBd::new(vec![BdOut::ok(r#"[{"id":"sp-open1"}]"#)]);
        let report = tidy(&bd, true, d.path(), 3600).unwrap();
        assert_eq!((report.archived, report.kept), (1, 1));
        assert!(d.path().join("operator/new/a").exists());
        assert!(!d.path().join("operator/new/b").exists());
        assert!(d.path().join("archive/cur/b").exists());
    }

    #[test_id(t5bjao2)]
    #[test]
    fn fresh_unread_is_kept_even_without_a_bead() {
        let d = testkit::TempDir::new("mail-tidy");
        setup(d.path(), "operator");
        seed_message(
            &d.path().join("operator"),
            "new",
            "fresh",
            "Fresh note",
            None,
            false,
            5,
        );
        let bd = FakeBd::new(vec![BdOut::ok("[]"), BdOut::ok(r#"[{"id":"probe"}]"#)]);
        let report = tidy(&bd, true, d.path(), 3600).unwrap();
        assert_eq!((report.archived, report.kept), (0, 1));
    }

    #[test_id(tnwa1ng)]
    #[test]
    fn fresh_unread_mail_of_a_closed_bead_is_archived_open_one_is_kept() {
        let d = testkit::TempDir::new("mail-tidy");
        setup(d.path(), "operator");
        seed_message(
            &d.path().join("operator"),
            "new",
            "c",
            "Closed one",
            Some("sp-closed1"),
            false,
            5,
        );
        seed_message(
            &d.path().join("operator"),
            "new",
            "u",
            "Urgent closed",
            Some("sp-closed2"),
            true,
            3,
        );
        seed_message(
            &d.path().join("operator"),
            "new",
            "o",
            "Open one",
            Some("sp-open1"),
            false,
            10,
        );
        let bd = FakeBd::new(vec![
            BdOut::ok(r#"[{"id":"sp-open1"}]"#),
            BdOut::ok(r#"[{"id":"sp-closed2","status":"closed"}]"#),
            BdOut::ok(r#"[{"id":"sp-closed1","status":"closed"}]"#),
        ]);
        let report = tidy(&bd, true, d.path(), 3600).unwrap();
        assert_eq!((report.archived, report.kept), (2, 1));
        assert!(d.path().join("operator/new/o").exists());
        assert!(d.path().join("archive/cur/c").exists());
        assert!(d.path().join("archive/cur/u").exists());
    }

    /// A bead id in the body is prose, not the mail's subject bead: a fresh unread note that
    /// mentions a closed bead is not that bead's mail, and is kept.
    #[test_id(t9eo2n3)]
    #[test]
    fn a_bead_named_only_in_the_body_is_not_the_mails_bead() {
        let d = testkit::TempDir::new("mail-tidy");
        setup(d.path(), "operator");
        let path = d.path().join("operator/new/n");
        fs::write(
            &path,
            "Subject: Disk is filling\n\nUnrelated to sp-closed1, which closed last week.\n",
        )
        .unwrap();
        let bd = FakeBd::new(vec![
            BdOut::ok("[]"),
            BdOut::ok(r#"[{"id":"probe"}]"#),
            BdOut::ok(r#"[{"id":"sp-closed1","status":"closed"}]"#),
        ]);
        let report = tidy(&bd, true, d.path(), 3600).unwrap();
        assert_eq!((report.archived, report.kept), (0, 1), "the note is kept");
        assert!(path.exists());
    }

    #[test_id(tr0lisd)]
    #[test]
    fn fresh_unread_mail_of_an_unresolvable_bead_is_kept() {
        let d = testkit::TempDir::new("mail-tidy");
        setup(d.path(), "operator");
        seed_message(
            &d.path().join("operator"),
            "new",
            "x",
            "Unknown",
            Some("sp-gone1"),
            false,
            5,
        );
        let bd = FakeBd::new(vec![
            BdOut::ok("[]"),
            BdOut::ok(r#"[{"id":"probe"}]"#),
            BdOut::fail(1, "no such bead"),
        ]);
        let report = tidy(&bd, true, d.path(), 3600).unwrap();
        assert_eq!((report.archived, report.kept), (0, 1));
    }

    #[test_id(ts3wyyh)]
    #[test]
    fn urgent_retention_at_both_edges_of_the_seven_day_window() {
        let d = testkit::TempDir::new("mail-tidy");
        setup(d.path(), "operator");
        // Both read (old, so only the urgent rule can save either).
        let inside = URGENT_MAX_S - 60;
        let outside = URGENT_MAX_S + 60;
        seed_message(
            &d.path().join("operator"),
            "cur",
            "in:2,S",
            "Urgent still fresh",
            None,
            true,
            inside,
        );
        seed_message(
            &d.path().join("operator"),
            "cur",
            "out:2,S",
            "Urgent expired",
            None,
            true,
            outside,
        );
        let bd = FakeBd::new(vec![BdOut::ok("[]"), BdOut::ok(r#"[{"id":"probe"}]"#)]);
        let report = tidy(&bd, true, d.path(), 3600).unwrap();
        assert_eq!((report.archived, report.kept), (1, 1));
        assert!(d.path().join("operator/cur/in:2,S").exists());
        assert!(!d.path().join("operator/cur/out:2,S").exists());
    }

    #[test_id(tt5lito)]
    #[test]
    fn only_the_newest_copy_of_a_repeated_subject_is_kept() {
        let d = testkit::TempDir::new("mail-tidy");
        setup(d.path(), "operator");
        seed_message(
            &d.path().join("operator"),
            "new",
            "e1",
            "Daily report",
            None,
            false,
            14400,
        );
        seed_message(
            &d.path().join("operator"),
            "new",
            "e2",
            "Daily report",
            None,
            false,
            7200,
        );
        seed_message(
            &d.path().join("operator"),
            "new",
            "e3",
            "Daily report",
            None,
            false,
            10,
        );
        let bd = FakeBd::new(vec![BdOut::ok("[]"), BdOut::ok(r#"[{"id":"probe"}]"#)]);
        let report = tidy(&bd, true, d.path(), 3600).unwrap();
        assert_eq!((report.archived, report.kept), (2, 1));
        assert!(d.path().join("operator/new/e3").exists());
        assert!(!d.path().join("operator/new/e1").exists());
        assert!(!d.path().join("operator/new/e2").exists());
    }

    fn seed_with(dir: &Path, sub: &str, name: &str, subject: &str, headers: &str, age_s: u64) {
        let path = dir.join(sub).join(name);
        fs::write(
            &path,
            format!("From: Bot <bot@spira>\nSubject: {subject}\n{headers}\nbody\n"),
        )
        .unwrap();
        filetime_set(&path, filetime_secs_ago(age_s)).unwrap();
    }

    fn empty_store() -> FakeBd {
        FakeBd::new(vec![BdOut::ok("[]"), BdOut::ok(r#"[{"id":"probe"}]"#)])
    }

    #[test_id(ttsvipe)]
    #[test]
    fn a_read_digest_note_is_archived_inside_the_fresh_window_and_an_unread_one_is_kept() {
        let d = testkit::TempDir::new("mail-tidy");
        setup(d.path(), "operator");
        seed_with(
            &d.path().join("operator"),
            "cur",
            "m1:2,S",
            "MERGED #1 [repo]",
            "X-Spira-Digest: yes\n",
            60,
        );
        seed_with(
            &d.path().join("operator"),
            "new",
            "m2",
            "MERGED #2 [repo]",
            "X-Spira-Digest: yes\n",
            60,
        );
        let report = tidy(&empty_store(), true, d.path(), 86_400).unwrap();
        assert_eq!((report.archived, report.kept), (1, 1));
        assert!(d.path().join("archive/cur/m1:2,S").exists());
        assert!(d.path().join("operator/new/m2").exists());
    }

    #[test_id(t1w7jhn)]
    #[test]
    fn a_read_alarm_is_kept_while_its_condition_is_raised_and_archived_once_it_ended() {
        let d = testkit::TempDir::new("mail-tidy");
        setup(d.path(), "operator");
        let hdr = |c: &str| format!("X-Spira-Condition: {c}\n");
        seed_with(
            &d.path().join("operator"),
            "cur",
            "ended:2,S",
            "concierge is not reading its mail",
            &hdr("mail-health:concierge"),
            60,
        );
        seed_with(
            &d.path().join("operator"),
            "cur",
            "raised:2,S",
            "the queue is stranded",
            &hdr("strand:p:starved:-"),
            60,
        );
        let mut asked = vec![];
        let report = pass_asking(&empty_store(), true, d.path(), 86_400, &mut |c| {
            asked.push(c.to_string());
            c != "mail-health:concierge"
        })
        .unwrap();
        assert_eq!((report.archived, report.kept), (1, 1));
        assert!(d.path().join("archive/cur/ended:2,S").exists());
        assert!(d.path().join("operator/cur/raised:2,S").exists());
        asked.sort();
        assert_eq!(asked, ["mail-health:concierge", "strand:p:starved:-"]);
    }

    #[test_id(tllfvzt)]
    #[test]
    fn an_unread_alarm_inside_the_fresh_window_stays_even_when_its_condition_ended() {
        let d = testkit::TempDir::new("mail-tidy");
        setup(d.path(), "operator");
        seed_with(
            &d.path().join("operator"),
            "new",
            "a",
            "concierge is not reading its mail",
            "X-Spira-Condition: mail-health:concierge\n",
            60,
        );
        let report = pass_asking(&empty_store(), true, d.path(), 86_400, &mut |_| {
            panic!("an unread alarm is not asked about")
        })
        .unwrap();
        assert_eq!((report.archived, report.kept), (0, 1));
    }

    #[test_id(tonjwk1)]
    #[test]
    fn the_owners_exit_status_decides_ended_only_for_the_ended_code() {
        let d = testkit::TempDir::new("mail-tidy-owner");
        let owner = |name: &str, code: i32| {
            let p = d.path().join(name);
            testkit::write_exe(&p, &format!("#!/bin/sh\n[ \"$1\" = condition ] && [ \"$2\" = the-detail ] && exit {code}\nexit 99\n"));
            p.to_string_lossy().into_owned()
        };
        assert!(
            !ask_owner(&owner("ended", CONDITION_ENDED), &[], "the-detail"),
            "exit 10 is ended"
        );
        assert!(
            ask_owner(&owner("standing", 0), &[], "the-detail"),
            "exit 0 is raised"
        );
        assert!(
            ask_owner(&owner("unsure", 1), &[], "the-detail"),
            "any other exit is raised"
        );
        assert!(
            ask_owner(
                &d.path().join("missing").to_string_lossy(),
                &[],
                "the-detail"
            ),
            "a tool that cannot run is raised"
        );
    }

    #[test_id(t56mjrh)]
    #[test]
    fn a_condition_whose_owner_cannot_be_asked_reads_as_raised() {
        let d = testkit::TempDir::new("raised-no-owner");
        let _run = d.path();
        assert!(condition_raised("no-colon"));
        assert!(condition_raised("nobody:x"));
        assert!(
            condition_raised("strand:p:k:i"),
            "no release is named in the test environment"
        );
    }

    #[test_id(tp4r9n3)]
    #[test]
    fn prune_drops_old_archive_mail_unless_it_points_to_a_bead_not_closed_and_a_dead_store_drops_nothing(
    ) {
        let d = testkit::TempDir::new("mail-prune");
        setup(d.path(), "archive");
        let cur = d.path().join("archive/cur");
        let old = 100 * 86_400;
        for (name, header, age) in [
            ("a:2,S", "", old),
            ("b:2,S", "X-Spira-Bead: sp-open\n", old),
            ("c:2,S", "", old),
            ("d:2,S", "", 60),
            ("e:2,S", "X-Spira-Work-Bead: sp-gone\n", old),
        ] {
            fs::write(cur.join(name), format!("Subject: s\n{header}\nbody\n")).unwrap();
            filetime_set(&cur.join(name), filetime_secs_ago(age)).unwrap();
        }
        let index = d.path().join("index");
        crate::cmds::index_record(&index, "operator", "c@spira", "sp-open", "question", "", "")
            .unwrap();
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs();
        let dead = FakeBd::new(vec![BdOut::fail(1, "down")]);
        assert!(prune(d.path(), &index, 86_400, now, &dead).is_err());
        assert_eq!(maildir::sorted_entries(&cur).len(), 5);

        let bd = FakeBd::new(vec![
            BdOut::ok("[]"),
            BdOut::ok(r#"[{"id":"sp-open","status":"open"}]"#),
            BdOut::fail(1, "no such bead"),
        ]);
        assert_eq!(prune(d.path(), &index, 86_400, now, &bd), Ok(1));
        let left: Vec<String> = maildir::sorted_entries(&cur)
            .iter()
            .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        assert_eq!(left, ["b:2,S", "c:2,S", "d:2,S", "e:2,S"]);
    }
}
