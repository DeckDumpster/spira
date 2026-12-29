//! The Concierge session's transcript: where it is, which of its rows ack a delivery, and the
//! watch on it, held only while a delivery is unacked.

use std::collections::{BTreeSet, HashSet};
use std::io::{Read, Seek, SeekFrom};
use std::os::fd::{AsRawFd, RawFd};
use std::path::{Path, PathBuf};

use file_watch::{Inotify, WatchDescriptor, WatchMask};
use serde::de::IgnoredAny;
use serde::{Deserialize, Serialize};

/// This server, as the client names it in a channel row: plugin, then the plugin's MCP server.
pub const SERVER: &str = "plugin:spira-sub:spira-sub";

/// The record `session-hook` keeps in the run directory.
pub const RECORD: &str = "concierge-session";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Record {
    pub id: String,
    pub cwd: String,
}

/// Line 1 the session id, line 2 its directory; later lines are not ours.
pub fn read_record(run: &Path) -> Option<Record> {
    let text = std::fs::read_to_string(run.join(RECORD)).ok()?;
    let mut lines = text.lines();
    let id = lines.next()?.trim().to_string();
    (!id.is_empty()).then(|| Record {
        id,
        cwd: lines.next().unwrap_or_default().trim().to_string(),
    })
}

/// The first file called `name` in `dir` or below it.
fn find_file(dir: &Path, name: &str) -> Option<PathBuf> {
    let mut dirs = vec![];
    for e in std::fs::read_dir(dir).ok()?.flatten() {
        let path = e.path();
        if e.file_name() == name {
            return Some(path);
        }
        if e.file_type().is_ok_and(|t| t.is_dir()) {
            dirs.push(path);
        }
    }
    dirs.iter().find_map(|d| find_file(d, name))
}

#[derive(Deserialize)]
struct Row {
    #[serde(rename = "type")]
    kind: Option<String>,
    origin: Option<Origin>,
    message: Option<Message>,
    attachment: Option<Attachment>,
}

#[derive(Deserialize)]
struct Attachment {
    #[serde(rename = "type")]
    kind: Option<String>,
    origin: Option<Origin>,
    prompt: Option<Content>,
}

#[derive(Deserialize)]
struct Origin {
    kind: Option<String>,
    server: Option<String>,
}

#[derive(Deserialize)]
struct Message {
    content: Option<Content>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Content {
    Text(String),
    Blocks(#[allow(dead_code)] IgnoredAny),
}

/// The delivery one row acks: the channel prompt, or the queued-command attachment of a
/// delivery that arrived mid-turn, each only when the client says it came over this channel,
/// and only its opening tag says which. A queue operation is not a read. `Err` is a line that
/// is not a row.
pub fn acked_seq(line: &[u8]) -> Result<Option<u64>, serde_json::Error> {
    let row: Row = serde_json::from_slice(line)?;
    let (origin, content) = match row.kind.as_deref() {
        Some("user") => (row.origin, row.message.and_then(|m| m.content)),
        Some("attachment") => match row.attachment {
            Some(a) if a.kind.as_deref() == Some("queued_command") => (a.origin, a.prompt),
            _ => return Ok(None),
        },
        _ => return Ok(None),
    };
    let ours = origin.is_some_and(|o| {
        o.kind.as_deref() == Some("channel") && o.server.as_deref() == Some(SERVER)
    });
    Ok(match content {
        Some(Content::Text(text)) if ours => tag_seq(&text),
        _ => None,
    })
}

/// The `seq` attribute of the `<channel …>` tag `content` starts with.
fn tag_seq(content: &str) -> Option<u64> {
    let mut rest = content.strip_prefix("<channel")?;
    loop {
        let attribute = rest.trim_start();
        if attribute.len() == rest.len() {
            return None;
        }
        let (name, quoted) = attribute.split_once("=\"")?;
        if name.contains(['>', '"']) {
            return None;
        }
        let (value, after) = quoted.split_once('"')?;
        if name == "seq" {
            return value.parse().ok();
        }
        rest = after;
    }
}

struct Reading {
    path: PathBuf,
    offset: u64,
    /// The bytes at `offset` finish a row begun before the watch did.
    torn: bool,
}

/// Where reading starts in a transcript not read until now.
#[derive(Clone, Copy, PartialEq)]
enum From {
    Start,
    End,
}

/// What is unacked, and the watch that learns when it no longer is.
pub struct Watching {
    run: PathBuf,
    projects: PathBuf,
    inotify: Inotify,
    pending: BTreeSet<u64>,
    reading: Option<Reading>,
    watches: HashSet<WatchDescriptor>,
    /// The run directory's watch: most of what is written there is nothing of ours.
    run_watch: Option<WatchDescriptor>,
    /// The missing record has been said, and has stayed missing.
    unrecorded: bool,
    /// The transcripts already said to hold a line that is not a row.
    noted: HashSet<PathBuf>,
}

impl Watching {
    pub fn new(run: PathBuf, projects: PathBuf) -> Result<Watching, String> {
        let inotify =
            Inotify::init().map_err(|e| format!("cannot watch the transcript: inotify: {e}"))?;
        Ok(Watching {
            run,
            projects,
            inotify,
            pending: BTreeSet::new(),
            reading: None,
            watches: HashSet::new(),
            run_watch: None,
            unrecorded: false,
            noted: HashSet::new(),
        })
    }

    /// Readable when [`Watching::look`] has something to look at; the same for this value's life.
    pub fn fd(&self) -> RawFd {
        self.inotify.as_raw_fd()
    }

    /// Waits for `seq`'s row. Call before the delivery is sent, so that its row can only come
    /// after where reading starts. Returns what is now acked.
    pub fn expect(&mut self, seq: u64, note: &mut impl FnMut(&str)) -> Vec<u64> {
        let from = if self.pending.is_empty() {
            self.reading = None;
            From::End
        } else {
            From::Start
        };
        self.pending.insert(seq);
        self.read_on(from, note)
    }

    /// The deliveries the transcript has acked since last asked.
    pub fn look(&mut self, note: &mut impl FnMut(&str)) -> Vec<u64> {
        if !self.drain() || self.pending.is_empty() {
            return Vec::new();
        }
        self.read_on(From::Start, note)
    }

    /// Consumes every queued event; true when one may have changed what there is to read.
    fn drain(&mut self) -> bool {
        let mut buffer = [0u8; 4096];
        let mut ours = false;
        while let Ok(events) = self.inotify.read_events(&mut buffer) {
            let mut any = false;
            for event in events {
                any = true;
                let elsewhere = Some(&event.wd) == self.run_watch.as_ref()
                    && event.name.is_some_and(|n| n != RECORD);
                ours |= !elsewhere;
            }
            if !any {
                break;
            }
        }
        ours
    }

    /// Nothing is waited for any more.
    pub fn forget(&mut self) {
        self.pending.clear();
        self.reading = None;
        self.keep(&[], &mut |_| {});
    }

    fn read_on(&mut self, from: From, note: &mut impl FnMut(&str)) -> Vec<u64> {
        self.resolve(from, note);
        let acked = self.take_rows(note);
        if self.pending.is_empty() {
            self.forget();
        }
        acked
    }

    /// Holds exactly these watches. One already held stays: removing a watch queues an event,
    /// so removing one only to add it again would wake the looker for ever.
    fn keep(&mut self, wanted: &[(PathBuf, WatchMask)], note: &mut impl FnMut(&str)) {
        let held = self.add(wanted, note);
        for gone in self.watches.difference(&held) {
            // The kernel has already removed the watch of a deleted file.
            let _ = self.inotify.watches().remove(gone.clone());
        }
        self.watches = held;
    }

    /// Starts watching each of these, leaving every other watch alone.
    fn add(
        &mut self,
        wanted: &[(PathBuf, WatchMask)],
        note: &mut impl FnMut(&str),
    ) -> HashSet<WatchDescriptor> {
        let mut added = HashSet::new();
        for (path, mask) in wanted {
            match self.inotify.watches().add(path, *mask) {
                Ok(watch) => {
                    added.insert(watch);
                }
                Err(e) => note(&format!("cannot watch {}: {e}", path.display())),
            }
        }
        self.watches.extend(added.iter().cloned());
        added
    }

    /// Follows the session recorded now, which a `/clear` changes, and watches what will say
    /// that its transcript, or the record, has changed.
    fn resolve(&mut self, from: From, note: &mut impl FnMut(&str)) {
        let record = (
            self.run.clone(),
            WatchMask::CLOSE_WRITE | WatchMask::MOVED_TO,
        );
        // Watched before it is read, so a change made meanwhile is not missed.
        self.run_watch = self
            .add(std::slice::from_ref(&record), note)
            .into_iter()
            .next();
        let Some(session) = read_record(&self.run) else {
            if !std::mem::replace(&mut self.unrecorded, true) {
                note(&format!(
                    "no session recorded in {}; deliveries stay unacked",
                    self.run.join(RECORD).display()
                ));
            }
            self.keep(&[record], note);
            return;
        };
        self.unrecorded = false;
        let name = format!("{}.jsonl", session.id);
        let current = self
            .reading
            .as_ref()
            .map(|r| r.path.clone())
            .filter(|p| p.file_name().is_some_and(|n| *n == *name) && p.exists());
        let Some(path) = current
            .or_else(|| find_file(&self.projects, &name))
            .or_else(|| {
                let appearing = WatchMask::CREATE | WatchMask::MOVED_TO;
                let mut wanted = vec![record.clone(), (self.projects.clone(), appearing)];
                let children = std::fs::read_dir(&self.projects)
                    .into_iter()
                    .flatten()
                    .flatten();
                wanted.extend(
                    children
                        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
                        .map(|e| (e.path(), appearing)),
                );
                self.keep(&wanted, note);
                find_file(&self.projects, &name)
            })
        else {
            return;
        };
        // Added before the read that follows, so no row falls between them.
        self.keep(&[record, (path.clone(), WatchMask::MODIFY)], note);
        if self.reading.as_ref().is_none_or(|r| r.path != path) {
            let (offset, torn) = match from {
                From::Start => (0, false),
                From::End => end_of(&path),
            };
            self.reading = Some(Reading { path, offset, torn });
        }
    }

    /// Reads the whole lines added since the last read.
    fn take_rows(&mut self, note: &mut impl FnMut(&str)) -> Vec<u64> {
        let mut acked = Vec::new();
        let Some(reading) = self.reading.as_mut() else {
            return acked;
        };
        let mut added = Vec::new();
        let read = std::fs::File::open(&reading.path).and_then(|mut file| {
            if file.metadata()?.len() < reading.offset {
                (reading.offset, reading.torn) = (0, false);
            }
            file.seek(SeekFrom::Start(reading.offset))?;
            file.read_to_end(&mut added)
        });
        if let Err(e) = read {
            note(&format!("cannot read {}: {e}", reading.path.display()));
            return acked;
        }
        for line in added.split_inclusive(|b| *b == b'\n') {
            if !line.ends_with(b"\n") {
                break;
            }
            let at = reading.offset;
            reading.offset += line.len() as u64;
            if std::mem::take(&mut reading.torn) {
                continue;
            }
            match acked_seq(line) {
                Ok(Some(seq)) if self.pending.remove(&seq) => acked.push(seq),
                Ok(_) => {}
                Err(_) => {
                    if self.noted.insert(reading.path.clone()) {
                        note(&format!("the line at byte {at} of {} is not a transcript row; only a channel row acks", reading.path.display()));
                    }
                }
            }
        }
        acked
    }
}

/// The length of `path`, and whether it ends inside a row.
fn end_of(path: &Path) -> (u64, bool) {
    let end = std::fs::File::open(path).and_then(|mut file| {
        let len = file.metadata()?.len();
        let mut last = *b"\n";
        if len > 0 {
            file.seek(SeekFrom::Start(len - 1))?;
            file.read_exact(&mut last)?;
        }
        Ok((len, last != *b"\n"))
    });
    end.unwrap_or((0, false))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{json, Value};
    use testkit::TempDir;

    const RECORDED: &str = include_str!("../tests/fixtures/channel-row.json");

    fn recorded(seq: u64) -> Value {
        serde_json::from_str(
            &RECORDED
                .replace("@SEQ@", &seq.to_string())
                .replace("@SESSION@", "a"),
        )
        .unwrap()
    }

    const QUEUED: &str = include_str!("../tests/fixtures/queued-command-row.json");

    fn queued(seq: u64) -> Value {
        serde_json::from_str(
            &QUEUED
                .replace("@SEQ@", &seq.to_string())
                .replace("@SESSION@", "a"),
        )
        .unwrap()
    }

    fn acked(row: &Value) -> Option<u64> {
        acked_seq(row.to_string().as_bytes()).unwrap()
    }

    #[test_id(tjb206z)]
    #[test]
    fn the_recorded_channel_row_acks_its_seq() {
        assert_eq!(acked(&recorded(7)), Some(7));
    }

    #[test_id(t7f7uvc)]
    #[test]
    fn the_recorded_queued_command_row_of_a_mid_turn_delivery_acks_its_seq() {
        assert_eq!(acked(&queued(7)), Some(7));
    }

    #[test_id(tpkzx05)]
    #[test]
    fn only_a_queued_command_attachment_of_this_channel_with_the_tag_first_acks_a_mid_turn_delivery(
    ) {
        type Change = fn(&mut Value);
        let cases: [(&str, Change); 4] = [
            ("typed mid-turn", |r| {
                r["attachment"]["origin"] = json!({"kind": "human"})
            }),
            ("another server", |r| {
                r["attachment"]["origin"]["server"] = json!("plugin:other:other")
            }),
            ("another attachment", |r| {
                r["attachment"]["type"] = json!("task-notification")
            }),
            ("the tag is quoted later", |r| {
                r["attachment"]["prompt"] = json!("see <channel seq=\"7\">")
            }),
        ];
        for (why, change) in cases {
            let mut row = queued(7);
            change(&mut row);
            assert_eq!(acked(&row), None, "{why}");
        }
        // Written for every delivery, before the session takes it.
        let content =
            "<channel source=\"plugin:spira-sub:spira-sub\" seq=\"7\" sub=\"s127\">\nx\n</channel>";
        let enqueue = json!({"type": "queue-operation", "operation": "enqueue", "sessionId": "a", "content": content});
        let remove = json!({"type": "queue-operation", "operation": "remove", "sessionId": "a", "content": content, "reason": "absorbed_mid_turn"});
        assert_eq!(acked(&enqueue), None, "enqueue");
        assert_eq!(acked(&remove), None, "remove");
    }

    #[test_id(tyta5b6)]
    #[test]
    fn a_row_that_differs_in_who_sent_it_or_where_the_seq_is_acks_nothing() {
        type Change = fn(&mut Value);
        let cases: [(&str, Change); 7] = [
            ("typed", |r| r["origin"] = json!({"kind": "human"})),
            ("no origin", |r| r["origin"] = Value::Null),
            ("another server", |r| {
                r["origin"]["server"] = json!("plugin:other:other")
            }),
            ("not a user row", |r| r["type"] = json!("assistant")),
            ("the tag is quoted later", |r| {
                r["message"]["content"] = json!("see <channel seq=\"7\">")
            }),
            ("the seq is in the body", |r| {
                r["message"]["content"] = json!("<channel source=\"s\">\nseq=\"7\"\n</channel>")
            }),
            ("another attribute ends in seq", |r| {
                r["message"]["content"] = json!("<channel subseq=\"7\">\n</channel>")
            }),
        ];
        for (why, change) in cases {
            let mut row = recorded(7);
            change(&mut row);
            assert_eq!(acked(&row), None, "{why}");
        }
        assert_eq!(
            acked(
                &json!({"type": "assistant", "message": {"content": [{"type": "text", "text": "hi"}]}})
            ),
            None
        );
        assert!(acked_seq(b"not JSON\n").is_err());
        assert!(
            acked_seq(br#"{"origin":"channel"}"#).is_err(),
            "a changed shape is not a row"
        );
    }

    #[test_id(taln637)]
    #[test]
    fn only_rows_added_after_a_delivery_is_expected_ack_it_and_an_idle_watching_holds_no_watch() {
        let dir = TempDir::new("sub-transcript");
        let (run, projects) = (dir.join("run"), dir.join("projects"));
        std::fs::create_dir_all(&run).unwrap();
        std::fs::create_dir_all(projects.join("p")).unwrap();
        std::fs::write(run.join(RECORD), "a\n/x\n").unwrap();
        let transcript = projects.join("p/a.jsonl");
        // An earlier row with this seq, and a row still being written.
        std::fs::write(&transcript, format!("{}\n{{\"type\":", recorded(7))).unwrap();
        let mut watching = Watching::new(run, projects).unwrap();
        let mut notes = Vec::new();
        let mut note = |n: &str| notes.push(n.to_string());

        assert!(watching.expect(7, &mut note).is_empty());
        assert!(!watching.watches.is_empty());
        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .open(&transcript)
            .unwrap();
        std::io::Write::write_all(&mut file, format!("\"x\"}}\n{}\n", recorded(7)).as_bytes())
            .unwrap();

        assert_eq!(watching.look(&mut note), [7]);
        assert!(watching.watches.is_empty());
        assert!(notes.is_empty(), "{notes:?}");
    }

    #[test_id(t42enaf)]
    #[test]
    fn looking_while_a_delivery_is_unacked_makes_no_event_to_wake_for() {
        let dir = TempDir::new("sub-transcript-quiet");
        let (run, projects) = (dir.join("run"), dir.join("projects"));
        std::fs::create_dir_all(&run).unwrap();
        std::fs::create_dir_all(projects.join("p")).unwrap();
        std::fs::write(run.join(RECORD), "a\n/x\n").unwrap();
        let mut watching = Watching::new(run, projects.clone()).unwrap();
        let woken = |watching: &Watching| {
            let mut poll = libc::pollfd {
                fd: watching.fd(),
                events: libc::POLLIN,
                revents: 0,
            };
            // SAFETY: one pollfd that lives across the call, not waited on.
            unsafe { libc::poll(&mut poll, 1, 0) == 1 }
        };
        // First with no transcript yet, then with one.
        for exists in [false, true] {
            if exists {
                std::fs::write(projects.join("p/a.jsonl"), "").unwrap();
            }
            watching.expect(7, &mut |_| {});
            watching.look(&mut |_| {});
            watching.look(&mut |_| {});
            assert!(!woken(&watching), "transcript exists: {exists}");
        }
    }

    #[test_id(tk56vqe)]
    #[test]
    fn another_files_write_in_the_run_directory_is_not_looked_at_and_a_missing_record_is_said_once()
    {
        let dir = TempDir::new("sub-transcript-run");
        let run = dir.join("run");
        std::fs::create_dir_all(&run).unwrap();
        let mut watching = Watching::new(run.clone(), dir.join("projects")).unwrap();
        let mut notes = Vec::new();
        let mut note = |n: &str| notes.push(n.to_string());

        watching.expect(7, &mut note);
        watching.expect(8, &mut note);
        for _ in 0..2 {
            std::fs::write(run.join("somebody.log"), "x").unwrap();
            watching.look(&mut note);
        }
        std::fs::write(run.join(RECORD), "\n").unwrap();
        watching.look(&mut note);

        let said = notes
            .iter()
            .filter(|n| n.contains("no session recorded"))
            .count();
        assert_eq!(said, 1, "{notes:?}");
    }
}
