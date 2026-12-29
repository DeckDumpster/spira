//! What the Concierge's mail says about the beads held on an ask, for both sweeps' observes: each
//! question delivered about one, read, unread or archived, and when it was answered.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use deciders::hold_sweep::delivered::{Looked, Question, CONCIERGE, PLACED_WITHIN_SECS};
use mail::message::{ask_about, header_ci_before_blank};
use runtime::ports::Clock;
use serde_json::Value;

const ARCHIVE: &str = "archive";

struct Letter {
    mailbox: String,
    at: u64,
    text: String,
}

impl Letter {
    fn header(&self, name: &str) -> String {
        header_ci_before_blank(&self.text, name)
    }

    fn id(&self, name: &str) -> String {
        self.header(name).trim_matches(['<', '>']).to_string()
    }
}

/// The ask holds are read first, so a question delivered before any of them is in the mail read
/// after.
pub fn looked(lc_socket: &Path, mail_root: &Path) -> Looked {
    let at = crate::ProgramClock.now_ms() / 1000;
    let rows = task_kernel::world::lc_call(lc_socket, &["list", "--hold", "ask", "--live"]);
    looked_in(at, rows.map_err(|e| e.to_string()), mail_root)
}

fn looked_in(at: u64, rows: Result<String, String>, mail_root: &Path) -> Looked {
    let read = rows
        .and_then(|rows| ask_holds(&rows))
        .and_then(|holds| questions(mail_root, &holds));
    let (questions, unreadable) = match read {
        Ok(q) => (q, None),
        Err(e) => (vec![], Some(e)),
    };
    Looked {
        questions,
        unreadable,
        at: Some(at),
    }
}

/// Each ask-held bead and when its hold was placed, `None` when the store records no time.
fn ask_holds(rows: &str) -> Result<BTreeMap<String, Option<u64>>, String> {
    let rows: Vec<Value> =
        serde_json::from_str(rows.trim()).map_err(|e| format!("spira-lc list --hold ask: {e}"))?;
    Ok(rows
        .iter()
        .filter_map(|r| {
            let since = r["ask_since"]
                .as_u64()
                .or_else(|| r["ask_since"].as_str()?.parse().ok())
                .filter(|t| *t != 0);
            Some((r["bead_id"].as_str()?.to_string(), since))
        })
        .collect())
}

/// The files of one maildir folder no older than `floor`. A folder that does not exist is empty; a
/// message that moved while it was listed is found in the folder it moved to, read after.
fn folder(dir: &Path, floor: u64) -> Result<Vec<(PathBuf, u64, String)>, String> {
    let fail = |p: &Path, e: std::io::Error| format!("{}: {e}", p.display());
    let entries = match fs::read_dir(dir) {
        Ok(e) => e,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(vec![]),
        Err(e) => return Err(fail(dir, e)),
    };
    let mut out = vec![];
    for entry in entries {
        let path = entry.map_err(|e| fail(dir, e))?.path();
        let mtime = mail::maildir::mtime_secs(&path);
        if mtime != 0 && mtime < floor {
            continue;
        }
        match fs::read(&path) {
            Ok(bytes) => out.push((path, mtime, String::from_utf8_lossy(&bytes).into_owned())),
            Err(e) if e.kind() == ErrorKind::NotFound => {}
            Err(e) => return Err(fail(&path, e)),
        }
    }
    Ok(out)
}

/// Every message of every mailbox under `root`, archive included, no older than `floor`; `new`
/// before `cur` before the archive, the way a message moves.
fn letters(root: &Path, floor: u64) -> Result<Vec<Letter>, String> {
    let mut boxes = vec![];
    for entry in fs::read_dir(root).map_err(|e| format!("{}: {e}", root.display()))? {
        let entry = entry.map_err(|e| format!("{}: {e}", root.display()))?;
        if entry.path().is_dir() {
            boxes.push(entry.file_name().to_string_lossy().into_owned());
        }
    }
    boxes.sort_by_key(|b| (b == ARCHIVE, b.clone()));
    let mut out = vec![];
    for sub in ["new", "cur"] {
        for mailbox in &boxes {
            for (_, mtime, text) in folder(&root.join(mailbox).join(sub), floor)? {
                let mut letter = Letter {
                    mailbox: mailbox.clone(),
                    at: mtime,
                    text,
                };
                // The message id opens with the second it was delivered; a later note moves mtime.
                if let Some(at) = letter
                    .id("message-id")
                    .split('.')
                    .next()
                    .and_then(|s| s.parse().ok())
                {
                    letter.at = at;
                }
                out.push(letter);
            }
        }
    }
    Ok(out)
}

/// The questions the Concierge was asked about `holds`' beads. An archived question naming an ask
/// bead was the operator's, whose open ask record says what became of it.
pub fn questions(
    root: &Path,
    holds: &BTreeMap<String, Option<u64>>,
) -> Result<Vec<Question>, String> {
    if holds.is_empty() {
        return Ok(vec![]);
    }
    let floor = holds
        .values()
        .map(|since| since.map_or(0, |s| s.saturating_sub(PLACED_WITHIN_SECS)))
        .min()
        .unwrap_or(0);
    let letters = letters(root, floor)?;
    let mut answered: BTreeMap<String, u64> = BTreeMap::new();
    for l in letters
        .iter()
        .filter(|l| !mail::thread::answers_nothing(&l.text))
    {
        let to = l.id("in-reply-to");
        if !to.is_empty() {
            let at = answered.entry(to).or_insert(l.at);
            *at = (*at).min(l.at);
        }
    }
    let mut seen = BTreeSet::new();
    Ok(letters
        .iter()
        .filter(|l| {
            l.mailbox == CONCIERGE || l.mailbox == ARCHIVE && l.header("x-spira-bead").is_empty()
        })
        .filter_map(|l| {
            let (bead, id) = ask_about(&l.text)?;
            (holds.contains_key(&bead) && seen.insert(id.clone())).then(|| Question {
                bead,
                at: l.at,
                answered_at: answered.get(&id).copied(),
            })
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn put(root: &Path, at: &str, headers: &str) {
        let path = root.join(at);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, format!("{headers}\nbody\n")).unwrap();
    }

    fn asked(bead: &str, id: &str) -> String {
        format!("X-Spira-Kind: question\nX-Spira-Work-Bead: {bead}\nMessage-ID: <{id}@spira>\n")
    }

    fn held(bead: &str, since: u64) -> BTreeMap<String, Option<u64>> {
        BTreeMap::from([(bead.to_string(), Some(since))])
    }

    fn found(root: &Path, holds: &BTreeMap<String, Option<u64>>) -> Vec<(u64, Option<u64>)> {
        let mut q: Vec<_> = questions(root, holds)
            .unwrap()
            .into_iter()
            .map(|q| (q.at, q.answered_at))
            .collect();
        q.sort();
        q
    }

    #[test_id(tie74sr)]
    #[test]
    fn a_question_is_found_unread_read_or_archived_with_the_time_its_id_carries() {
        let d = testkit::TempDir::new("concierge-mail");
        put(d.path(), "concierge/new/a", &asked("sp-a", "100.0.1"));
        put(d.path(), "concierge/cur/b:2,S", &asked("sp-a", "200.0.1"));
        put(d.path(), "archive/cur/c", &asked("sp-a", "300.0.1"));
        put(
            d.path(),
            "archive/cur/d",
            &format!("X-Spira-Bead: sp-ask1\n{}", asked("sp-a", "400.0.1")),
        );
        put(d.path(), "operator/new/e", &asked("sp-a", "500.0.1"));
        put(d.path(), "concierge/new/f", &asked("sp-other", "600.0.1"));
        put(
            d.path(),
            "concierge/new/g",
            "X-Spira-Kind: note\nX-Spira-Work-Bead: sp-a\nMessage-ID: <700.0.1@spira>\n",
        );
        assert_eq!(
            found(d.path(), &held("sp-a", 100)),
            [(100, None), (200, None), (300, None)]
        );
    }

    #[test_id(tiw1phq)]
    #[test]
    fn a_reply_in_any_mailbox_dates_the_answer_and_a_revision_copy_answers_nothing() {
        let d = testkit::TempDir::new("concierge-mail");
        put(d.path(), "concierge/new/a", &asked("sp-a", "100.0.1"));
        put(d.path(), "concierge/new/b", &asked("sp-a", "200.0.1"));
        put(
            d.path(),
            "archive/cur/r",
            "In-Reply-To: <100.0.1@spira>\nMessage-ID: <150.0.1@spira>\n",
        );
        put(
            d.path(),
            "operator/new/v",
            "X-Spira-Kind: revision\nIn-Reply-To: <200.0.1@spira>\nMessage-ID: <250.0.1@spira>\n",
        );
        assert_eq!(
            found(d.path(), &held("sp-a", 100)),
            [(100, Some(150)), (200, None)]
        );
    }

    #[test_id(tnt6yax)]
    #[test]
    fn a_mail_root_that_cannot_be_listed_is_an_error_and_never_an_empty_answer() {
        let d = testkit::TempDir::new("concierge-mail");
        assert!(questions(&d.path().join("missing"), &held("sp-a", 1)).is_err());
        put(
            d.path(),
            "concierge/new",
            "a file where the folder should be\n",
        );
        assert!(questions(d.path(), &held("sp-a", 1)).is_err());
    }

    #[test_id(t5metcw)]
    #[test]
    fn the_ask_holds_are_read_with_the_time_each_was_placed() {
        let rows = r#"[{"bead_id":"sp-a","ask_since":"7"},{"bead_id":"sp-b","ask_since":"0"},{"bead_id":"sp-c","ask_since":9}]"#;
        let holds = ask_holds(rows).unwrap();
        assert_eq!(holds["sp-a"], Some(7));
        assert_eq!(holds["sp-b"], None);
        assert_eq!(holds["sp-c"], Some(9));
        assert!(ask_holds("cannot tell").is_err());
    }

    #[test_id(tkhj309)]
    #[test]
    fn a_read_carries_the_questions_and_a_failed_list_is_unreadable() {
        let d = testkit::TempDir::new("concierge-mail");
        put(d.path(), "concierge/new/a", &asked("sp-a", "100.0.1"));
        let rows = r#"[{"bead_id":"sp-a","ask_since":"100"}]"#;
        let read = looked_in(7, Ok(rows.into()), d.path());
        assert_eq!(
            (read.questions.len(), read.unreadable, read.at),
            (1, None, Some(7))
        );
        let failed = looked_in(7, Err("socket gone".into()), d.path());
        assert_eq!(failed.unreadable.as_deref(), Some("socket gone"));
    }
}
