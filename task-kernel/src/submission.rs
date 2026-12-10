//! The event shapes of the `submission` source: the operator's mail client submitted a message
//! over SMTP. The listener is the host's (`spira-runtime`'s `sources::submission`).

use std::time::Duration;

use runtime::event::{EventKind, EventKindTag};
use serde::{Deserialize, Serialize};

/// The source's registered name.
pub const NAME: &str = "submission";
/// The stream every submission event lands on.
pub const STREAM: &str = "submission";
pub const ACCEPTED: EventKindTag = "submission.accepted";
pub const REFUSED: EventKindTag = "submission.refused";
/// What the real source reads.
pub const BACKEND: &str = "smtp-submission";

pub const KEYS: &[&str] = &[
    "SPIRA_SUBMISSION_ADDR",
    "SPIRA_SUBMISSION_PORT",
    "SPIRA_SUBMISSION_CERT",
    "SPIRA_SUBMISSION_KEY",
    "SPIRA_SUBMISSION_PASSWORD_FILE",
    "SPIRA_SUBMISSION_USER",
    "SPIRA_SUBMISSION_FROM",
    "SPIRA_SUBMISSION_RCPT_DOMAIN",
    "SPIRA_METRICS_ENDPOINT",
];

/// The body of [`ACCEPTED`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Accepted {
    pub peer: String,
    pub user: String,
    pub from: String,
    pub to: Vec<String>,
    pub message_id: String,
    pub in_reply_to: Option<String>,
}

/// The body of [`REFUSED`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Refused {
    pub peer: String,
    pub user: String,
    pub from: String,
    pub reason: String,
}

/// `submission/<message_id>`, or `submission/<peer>+<ts>` for a session with no message id.
pub fn submit_id(message_id: Option<&str>, peer: &str, ts: u64) -> String {
    match message_id {
        Some(m) if !m.is_empty() => format!("submission/{m}"),
        _ => format!("submission/{peer}+{ts}"),
    }
}

impl Accepted {
    pub fn event_kind(&self) -> EventKind {
        EventKind::new(ACCEPTED, &serde_json::to_string(self).unwrap_or_default())
    }
}

impl Refused {
    pub fn event_kind(&self) -> EventKind {
        EventKind::new(REFUSED, &serde_json::to_string(self).unwrap_or_default())
    }
}

/// How often a dormant source reads its config anew on its own, so a first configuration
/// written from outside the scheduler is picked up too.
pub const DORMANT_RECHECK: Duration = Duration::from_secs(60);

/// The directory under the run directory the source watches: a file made in it is a reload asked.
pub fn reload_dir(run_dir: &std::path::Path) -> std::path::PathBuf {
    run_dir.join("submission-reload")
}

/// Asks the running `source` to reload by leaving a stamp in [`reload_dir`]; the stamps before it
/// are removed. Only the `submission` source reloads; any other name is refused.
pub fn request_reload(run_dir: &std::path::Path, source: &str, at_ms: u64) -> Result<String, String> {
    if source != NAME {
        return Err(format!(
            "no source {source:?} reloads here (only {NAME:?}) — refused"
        ));
    }
    let dir = reload_dir(run_dir);
    std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let stamp = dir.join(at_ms.to_string());
    for old in std::fs::read_dir(&dir).map_err(|e| format!("{}: {e}", dir.display()))?.flatten() {
        if old.path() != stamp {
            let _ = std::fs::remove_file(old.path());
        }
    }
    std::fs::write(&stamp, b"").map_err(|e| format!("{}: {e}", stamp.display()))?;
    Ok(format!("asked source {NAME} to reload"))
}

#[cfg(test)]
mod reload_tests {
    use super::*;

    #[test_id(tfqivw6)]
    #[test]
    fn a_reload_is_a_stamp_in_the_watched_directory_replacing_the_last_and_another_source_is_refused() {
        let run = testkit::TempDir::new("submission-reload");
        request_reload(run.path(), NAME, 100).unwrap();
        request_reload(run.path(), NAME, 200).unwrap();
        let stamps: Vec<String> = std::fs::read_dir(reload_dir(run.path()))
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(stamps, ["200"]);
        let refused = request_reload(run.path(), "mail.arrived", 300).unwrap_err();
        assert!(refused.contains("mail.arrived") && refused.contains("refused"), "{refused}");
    }
}
