//! What Spira has to tell a live session: mail and amendments. Each goes to the agent's next
//! `work` command, which prints what waits in the hand-over directory and marks it read, or else
//! with the next message.

use std::collections::BTreeSet;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use saga::Told2Agent;
use serde_json::Value;

/// A file waiting for `work`, and one `work` has printed.
const WAITING: &str = "msg";
const READ: &str = "read";

#[derive(Debug, Clone, PartialEq)]
pub struct Message {
    pub kind: Told2Agent,
    pub text: String,
}

pub trait Inbox {
    /// Puts what has arrived where the next `work` command finds it; what `work` has printed
    /// since the last call.
    fn carry(&mut self) -> Vec<Message>;
    /// Takes back what no `work` command printed, to go with the next message.
    fn waiting(&mut self) -> Vec<Message>;
    /// The agent has heard this some other way.
    fn heard(&mut self, _text: &str) {}
}

pub struct NoInbox;

impl Inbox for NoInbox {
    fn carry(&mut self) -> Vec<Message> {
        Vec::new()
    }
    fn waiting(&mut self) -> Vec<Message> {
        Vec::new()
    }
}

/// The item's mailbox `<mail>/dwarf-<item>` and the directory handed to `work`.
pub struct SpiraInbox {
    mailbox: PathBuf,
    hand_over: PathBuf,
    told: BTreeSet<String>,
    next: usize,
}

impl SpiraInbox {
    pub fn new(mail: &Path, item: &str, hand_over: &Path) -> SpiraInbox {
        SpiraInbox {
            mailbox: mail.join(format!("dwarf-{item}")),
            hand_over: hand_over.to_path_buf(),
            told: BTreeSet::new(),
            next: 0,
        }
    }

    fn arrived(&mut self) -> Vec<Message> {
        let mut out = Vec::new();
        for file in files(&self.mailbox.join("new")) {
            let Ok(mail) = std::fs::read_to_string(&file) else {
                continue;
            };
            let name = file.file_name().unwrap_or_default().to_string_lossy();
            let cur = self.mailbox.join("cur").join(format!("{name}:2,S"));
            if std::fs::rename(&file, cur).is_ok() {
                out.push(Message {
                    kind: Told2Agent::Mail,
                    text: letter(&mail),
                });
            }
        }
        for file in files(&self.mailbox.join("amend")) {
            let Some(a) = std::fs::read_to_string(&file)
                .ok()
                .and_then(|t| serde_json::from_str::<Value>(&t).ok())
            else {
                continue;
            };
            let field = |k: &str| a[k].as_str().unwrap_or_default();
            let id = field("id");
            if field("state") != "pending" || id.is_empty() || !self.told.insert(id.to_string()) {
                continue;
            }
            out.push(Message {
                kind: Told2Agent::Amendment,
                text: format!(
                    "Amendment {id} from {} must be answered before you do anything else.\n\n{}\n\nRun `work ack {id} --accept` to take it on, or `work ack {id} --decline \"<why>\"`.",
                    field("amender"),
                    field("text").trim(),
                ),
            });
        }
        out
    }

    fn taken(&self, extension: &str) -> Vec<Message> {
        let mut out = Vec::new();
        for file in files(&self.hand_over) {
            if file.extension().is_none_or(|e| e != extension) {
                continue;
            }
            let Ok(text) = std::fs::read_to_string(&file) else {
                continue;
            };
            if std::fs::remove_file(&file).is_ok() {
                let kind = if text.starts_with("Amendment ") {
                    Told2Agent::Amendment
                } else {
                    Told2Agent::Mail
                };
                out.push(Message { kind, text });
            }
        }
        out
    }
}

impl Inbox for SpiraInbox {
    fn carry(&mut self) -> Vec<Message> {
        let read = self.taken(READ);
        for m in self.arrived() {
            self.next += 1;
            let file = self.hand_over.join(format!("{:06}", self.next));
            // Renamed into place so `work` never reads half a message.
            if std::fs::write(file.with_extension("tmp"), &m.text).is_ok() {
                // `work` may run as another user than this one.
                let mode = std::fs::Permissions::from_mode(0o644);
                let _ = std::fs::set_permissions(file.with_extension("tmp"), mode);
                let _ = std::fs::rename(file.with_extension("tmp"), file.with_extension(WAITING));
            }
        }
        read
    }

    fn waiting(&mut self) -> Vec<Message> {
        let mut out = self.carry();
        out.extend(self.taken(WAITING));
        out
    }

    fn heard(&mut self, text: &str) {
        let words = text.split(|c: char| !(c.is_ascii_alphanumeric() || c == '-'));
        for id in words.filter(|w| w.starts_with("am-")) {
            self.told.insert(id.to_string());
        }
    }
}

fn files(dir: &Path) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_file())
        .collect();
    out.sort();
    out
}

fn letter(mail: &str) -> String {
    let sender = mail
        .lines()
        .find_map(|l| l.strip_prefix("From:"))
        .map_or("the harness", str::trim);
    let body = mail.split_once("\n\n").map_or("", |(_, body)| body);
    format!(
        "Message from {sender} while you were working — re-read the bead if it changes scope\n\n{body}"
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use spira_test_id::test_id;

    fn put(dir: &Path, name: &str, text: &str) {
        std::fs::create_dir_all(dir).unwrap();
        std::fs::write(dir.join(name), text).unwrap();
    }

    fn world() -> (testkit::TempDir, SpiraInbox, PathBuf) {
        let d = testkit::TempDir::new("acp-inbox");
        let hand = d.join("hand");
        std::fs::create_dir_all(&hand).unwrap();
        std::fs::create_dir_all(d.join("mail/dwarf-sp-x/cur")).unwrap();
        put(
            &d.join("mail/dwarf-sp-x/new"),
            "1",
            "From: Operator\nSubject: s\n\nAlso the empty case.",
        );
        let inbox = SpiraInbox::new(&d.join("mail"), "sp-x", &hand);
        (d, inbox, hand)
    }

    // covers: UC-operator-channel-12
    #[test_id(tacpi01)]
    #[test]
    fn mail_waits_for_work_and_is_reported_once_work_has_printed_it() {
        let (_d, mut inbox, hand) = world();
        assert_eq!(inbox.carry(), []);
        let file = hand.join("000001.msg");
        assert!(std::fs::read_to_string(&file)
            .unwrap()
            .contains("Also the empty case."));
        // What `work` does.
        std::fs::rename(&file, file.with_extension(READ)).unwrap();
        let read = inbox.carry();
        assert_eq!(read.len(), 1);
        assert_eq!(read[0].kind, Told2Agent::Mail);
        assert_eq!(inbox.waiting(), []);
    }

    // covers: UC-operator-channel-12
    #[test_id(tacpi02)]
    #[test]
    fn what_no_work_command_read_is_taken_back_and_an_amendment_is_told_once() {
        let (d, mut inbox, hand) = world();
        put(
            &d.join("mail/dwarf-sp-x/amend"),
            "am-1f.json",
            r#"{"id":"am-1f","state":"pending","amender":"concierge","text":"Name it saga."}"#,
        );
        let waiting = inbox.waiting();
        let kinds: Vec<_> = waiting.iter().map(|m| m.kind).collect();
        assert_eq!(kinds, [Told2Agent::Mail, Told2Agent::Amendment]);
        assert_eq!(files(&hand), Vec::<PathBuf>::new());
        assert_eq!(inbox.waiting(), []);
    }
}
