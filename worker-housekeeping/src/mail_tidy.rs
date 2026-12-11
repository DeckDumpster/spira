//! The runners of `mail.tidy`: what the mailbox holds, and the archive of what the decider drops.

use std::path::{Path, PathBuf};

use deciders::mail_tidy::{Archive, Lookup, Msg, Snapshot, MAIL_KEY};

use crate::env::Env;

pub use deciders::mail_tidy::{ARCHIVE, OBSERVE, STATUS};

fn read(env: &Env, mailbox: &str) -> Result<Vec<Msg>, String> {
    let root = env.pin(MAIL_KEY)?;
    let run_dir = env.run_dir();
    Ok(mail::tidy::scan(Path::new(&root), mailbox)?
        .into_iter()
        .map(|m| {
            let condition_raised = (!m.unread && !m.condition.is_empty())
                .then(|| mail::tidy::condition_raised(&m.condition, run_dir));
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
    let Lookup {
        mut snapshot,
        beads,
    } = serde_json::from_str(input).map_err(|e| e.to_string())?;
    let bd = mail::content::ContentBd { lc: &env.lc };
    let closed: std::collections::BTreeMap<&str, bool> = beads
        .iter()
        .map(|b| (b.as_str(), mail::bead::bead_is_closed(&bd, b)))
        .collect();
    for m in &mut snapshot.messages {
        m.bead_closed = m.bead.as_deref().and_then(|b| closed.get(b).copied());
    }
    serde_json::to_string(&snapshot).map_err(|e| e.to_string())
}

/// Every path in the batch into `<mail>/archive/cur`.
pub fn archive(input: &str) -> Result<String, String> {
    let a: Archive = serde_json::from_str(input).map_err(|e| e.to_string())?;
    let paths: Vec<PathBuf> = a.paths.iter().map(Into::into).collect();
    mail::tidy::archive(Path::new(&a.mail), &paths).map(|n| format!("archived {n}"))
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
}
