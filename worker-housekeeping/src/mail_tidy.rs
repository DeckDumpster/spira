//! The runners of `mail.tidy`: what the mailbox holds, and the archive of what the decider drops.

use std::path::{Path, PathBuf};

use deciders::mail_tidy::{Archive, Lookup, Msg, Snapshot, MAIL_KEY};

use crate::env::Env;

pub use deciders::mail_tidy::{ARCHIVE, OBSERVE, STATUS};

const KEEP_KEY: &str = "SPIRA_MAIL_ARCHIVE_KEEP";
const INDEX_KEY: &str = "SPIRA_MAIL_INDEX";

fn read(env: &Env, mailbox: &str) -> Result<Vec<Msg>, String> {
    let root = env.pin(MAIL_KEY)?;
    Ok(mail::tidy::scan(Path::new(&root), mailbox)?
        .into_iter()
        .map(|m| {
            let condition_raised = (!m.unread && !m.condition.is_empty())
                .then(|| mail::tidy::condition_raised(&m.condition));
            Msg {
                path: m.path.display().to_string(),
                mtime: m.mtime,
                subject: m.subject,
                bead: Some(m.bead).filter(|b| !b.is_empty()),
                unread: m.unread,
                urgent: m.urgent,
                digest: m.digest,
                condition: Some(m.condition).filter(|c| !c.is_empty()),
                condition_raised,
                bead_closed: None,
            }
        })
        .collect())
}

/// The mailbox `mailbox` newest first; a refusal is the snapshot's error.
pub fn observe(env: &Env, mailbox: &str) -> Result<String, String> {
    let snapshot = match read(env, mailbox) {
        Ok(messages) => Snapshot {
            messages,
            error: None,
        },
        Err(e) => Snapshot {
            error: Some(e),
            ..Snapshot::default()
        },
    };
    serde_json::to_string(&snapshot).map_err(|e| e.to_string())
}

/// The snapshot with `bead_closed` set on each message naming one of the beads asked about, read
/// by `content show` of that bead alone.
pub fn status(env: &Env, input: &str) -> Result<String, String> {
    status_through(&mail::content::ContentBd { lc: &env.lc }, input)
}

fn status_through(bd: &dyn mail::bead::Bd, input: &str) -> Result<String, String> {
    let Lookup {
        mut snapshot,
        beads,
    } = serde_json::from_str(input).map_err(|e| e.to_string())?;
    let closed: std::collections::BTreeMap<&str, bool> = beads
        .iter()
        .map(|b| (b.as_str(), mail::bead::bead_is_closed(bd, b)))
        .collect();
    for m in &mut snapshot.messages {
        m.bead_closed = m.bead.as_deref().and_then(|b| closed.get(b).copied());
    }
    serde_json::to_string(&snapshot).map_err(|e| e.to_string())
}

/// Every path in the batch into `<mail>/archive/cur`, then archived mail past
/// `SPIRA_MAIL_ARCHIVE_KEEP` that nothing open points to is deleted.
pub fn archive(env: &Env, input: &str) -> Result<String, String> {
    let a: Archive = serde_json::from_str(input).map_err(|e| e.to_string())?;
    let paths: Vec<PathBuf> = a.paths.iter().map(Into::into).collect();
    let archived = mail::tidy::archive(Path::new(&a.mail), &paths)?;
    let keep_s: u64 = env
        .pin(KEEP_KEY)?
        .trim()
        .parse()
        .map_err(|_| format!("{KEEP_KEY} is not a number of seconds"))?;
    let index = env.pin(INDEX_KEY)?;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let bd = mail::content::ContentBd { lc: &env.lc };
    Ok(
        match mail::tidy::prune(Path::new(&a.mail), Path::new(&index), keep_s, now, &bd) {
            Ok(0) => format!("archived {archived}"),
            Ok(n) => format!("archived {archived}, pruned {n}"),
            Err(e) => format!("archived {archived}, pruned none: {e}"),
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mailbox(root: &Path) -> PathBuf {
        let operator = root.join("operator");
        for sub in ["new", "cur"] {
            std::fs::create_dir_all(operator.join(sub)).unwrap();
        }
        let message = operator.join("new").join("m1");
        std::fs::write(&message, "Subject: hello\nX-Spira-Bead: sp-1\n\nbody\n").unwrap();
        message
    }

    #[test_id(tfvdx9g)]
    #[test]
    fn a_mailbox_that_was_never_created_is_the_snapshots_error_and_a_message_is_read_with_its_headers(
    ) {
        let root = testkit::TempDir::new("mail-tidy-observe");
        let root_text = root.path().display().to_string();
        let env = Env {
            run_dir: root.path().to_path_buf(),
            lc: spira_store::lc_call::LcClient::socket(root.path().join("s")),
            pins: Box::new(move |k| {
                (k == MAIL_KEY)
                    .then(|| root_text.clone())
                    .ok_or(format!("{k} is not pinned"))
            }),
            vars: Box::new(|_| None),
            proc: std::sync::Arc::new(runtime::ports::SysProc),
            units: None,
            refs: spira_pub::refs::RefBus::off(),
            metrics_endpoint: None,
            reap_world: Box::new(|| Err("no world".into())),
            archive_paths: Box::new(|| Err("no archive".into())),
            repos: Box::new(Vec::new),
        };
        let missing: Snapshot = serde_json::from_str(&observe(&env, "operator").unwrap()).unwrap();
        assert!(
            missing.error.unwrap().contains("mailbox not found") && missing.messages.is_empty()
        );
        mailbox(root.path());
        let seen: Snapshot = serde_json::from_str(&observe(&env, "operator").unwrap()).unwrap();
        assert_eq!(seen.error, None);
        let m = &seen.messages[0];
        assert_eq!(
            (m.subject.as_str(), m.bead.as_deref(), m.unread),
            ("hello", Some("sp-1"), true)
        );
    }

    struct Shown {
        asked: std::sync::Mutex<Vec<String>>,
    }

    impl mail::bead::Bd for Shown {
        fn run(&self, args: &[String], _: Option<&str>) -> mail::bead::BdOut {
            self.asked.lock().unwrap().push(args.join(" "));
            let (code, out) = match args.get(1).map(String::as_str) {
                Some("sp-closed") => (0, r#"[{"id":"sp-closed","status":"closed"}]"#),
                Some("sp-live") => (0, r#"[{"id":"sp-live","status":"open"}]"#),
                _ => (spira_store::lc_call::CANNOT_TELL, ""),
            };
            mail::bead::BdOut {
                code,
                stdout: out.into(),
                stderr: String::new(),
            }
        }
        fn close(&self, _: &str, _: &str) -> Result<(), spira_store::lc_call::LcError> {
            unreachable!()
        }
        fn ensure_ask(&self, _: &str, _: &str, _: &str) -> Result<(), String> {
            unreachable!()
        }
    }

    #[test_id(tq1w8mu)]
    #[test]
    fn the_status_runner_shows_each_named_bead_alone_and_marks_a_closed_one_and_not_an_unreadable_one(
    ) {
        let bead = |b: &str| Msg {
            bead: Some(b.into()),
            ..Msg::default()
        };
        let lookup = Lookup {
            snapshot: Snapshot {
                messages: vec![
                    bead("sp-closed"),
                    bead("sp-live"),
                    bead("sp-gone"),
                    Msg::default(),
                    bead("sp-unasked"),
                ],
                error: None,
            },
            beads: ["sp-closed", "sp-gone", "sp-live"]
                .map(String::from)
                .to_vec(),
        };
        let bd = Shown {
            asked: Default::default(),
        };
        let out: Snapshot = serde_json::from_str(
            &status_through(&bd, &serde_json::to_string(&lookup).unwrap()).unwrap(),
        )
        .unwrap();
        let closed: Vec<_> = out.messages.iter().map(|m| m.bead_closed).collect();
        assert_eq!(closed, [Some(true), Some(false), Some(false), None, None]);
        assert_eq!(
            *bd.asked.lock().unwrap(),
            [
                "show sp-closed --json",
                "show sp-gone --json",
                "show sp-live --json"
            ]
        );
    }
}
