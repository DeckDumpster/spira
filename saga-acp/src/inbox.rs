//! What Spira has to tell a live session: mail and amendments. Each goes to the agent's next
//! `work` command, which prints what waits in the hand-over directory and marks it read, or else
//! with the next message.

use std::collections::{BTreeMap, BTreeSet};
use std::io::Write;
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
    /// Takes back what no `work` command printed, to go with the next message; what was
    /// printed is left for `carry`.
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
    /// Handed to `work` and not yet seen printed, by file name.
    sent: BTreeMap<String, Message>,
    next: usize,
}

impl SpiraInbox {
    pub fn new(mail: &Path, item: &str, hand_over: &Path) -> SpiraInbox {
        SpiraInbox {
            mailbox: mail.join(format!("dwarf-{item}")),
            hand_over: hand_over.to_path_buf(),
            told: BTreeSet::new(),
            sent: BTreeMap::new(),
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

    /// The box writes `hand_over`, so nothing in it is opened or followed: what was said is
    /// remembered here, and only whether a name exists is asked of the directory.
    fn hand(&mut self, message: Message) {
        self.next += 1;
        let name = format!("{:06}", self.next);
        let file = self.hand_over.join(&name);
        let tmp = file.with_extension("tmp");
        let _ = std::fs::remove_file(&tmp);
        let written = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp)
            .and_then(|mut f| {
                // `work` may run as another user than this one.
                f.set_permissions(std::fs::Permissions::from_mode(0o644))?;
                f.write_all(message.text.as_bytes())
            });
        // Renamed into place so `work` never reads half a message. One that cannot be handed
        // over stays unread, and goes with the next message.
        if written.is_ok() {
            let _ = std::fs::rename(&tmp, file.with_extension(WAITING));
        }
        self.sent.insert(name, message);
    }

    fn printed(&self, name: &str) -> bool {
        let file = self.hand_over.join(name).with_extension(READ);
        std::fs::symlink_metadata(file).is_ok()
    }
}

impl Inbox for SpiraInbox {
    fn carry(&mut self) -> Vec<Message> {
        let read: Vec<String> = self
            .sent
            .keys()
            .filter(|n| self.printed(n))
            .cloned()
            .collect();
        for message in self.arrived() {
            self.hand(message);
        }
        read.iter()
            .filter_map(|name| {
                let _ = std::fs::remove_file(self.hand_over.join(name).with_extension(READ));
                self.sent.remove(name)
            })
            .collect()
    }

    fn waiting(&mut self) -> Vec<Message> {
        for message in self.arrived() {
            self.hand(message);
        }
        let unread: Vec<String> = self
            .sent
            .keys()
            .filter(|name| {
                let file = self.hand_over.join(name).with_extension(WAITING);
                // Gone because `work` took it in the meantime is not unread.
                std::fs::remove_file(file).is_ok() || !self.printed(name)
            })
            .cloned()
            .collect();
        unread.iter().filter_map(|n| self.sent.remove(n)).collect()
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
    #[test_id(tacpi04)]
    #[test]
    fn what_work_printed_is_not_sent_again_as_a_message() {
        let (_d, mut inbox, hand) = world();
        inbox.carry();
        let file = hand.join("000001.msg");
        std::fs::rename(&file, file.with_extension(READ)).unwrap();
        assert_eq!(inbox.waiting(), []);
        assert_eq!(inbox.carry().len(), 1);
    }

    // covers: UC-operator-channel-12
    #[test_id(tacpi03)]
    #[test]
    fn what_is_planted_in_the_hand_over_directory_is_neither_followed_nor_believed() {
        let (d, mut inbox, hand) = world();
        let secret = d.join("secret");
        std::fs::write(&secret, "not for the tool").unwrap();
        for name in ["000001.tmp", "000007.msg", "000007.read"] {
            std::os::unix::fs::symlink(&secret, hand.join(name)).unwrap();
        }
        assert_eq!(inbox.carry(), []);
        std::fs::remove_file(hand.join("000001.msg")).unwrap();
        std::os::unix::fs::symlink(&secret, hand.join("000001.read")).unwrap();
        let read = inbox.carry();
        assert_eq!(read.len(), 1);
        assert!(read[0].text.contains("Also the empty case."), "{read:?}");
        assert_eq!(inbox.waiting(), []);
        assert_eq!(
            std::fs::read_to_string(&secret).unwrap(),
            "not for the tool"
        );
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
