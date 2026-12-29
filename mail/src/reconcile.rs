//! `reconcile`: what the scheduler's `mail.answers` task reads and writes to bring the bead
//! store in line with the replies already delivered. `sendmail` only delivers; [`pending`]
//! reads each recent reply (a message with `In-Reply-To`) against the mail it answers, and
//! the task decides the corrective steps that reply implies. Every step is recorded per
//! Message-ID under the state dir, so a repeated pass converges instead of double-applying,
//! a client's retry (same Message-ID, a second delivery) applies once, and a store that was
//! down is simply repaired by the next pass. An answer is never dropped.

use std::collections::HashSet;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use crate::lc;
use crate::maildir;
use crate::message;
use crate::sendmail::{find_message_by_id, first_paragraph, whole_body};

pub const WINDOW_S: u64 = 3 * 86_400;

struct Done {
    path: PathBuf,
    lines: HashSet<String>,
    failures: Vec<String>,
}

impl Done {
    fn load(dir: &Path, key: &str) -> Done {
        let safe: String = key
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || "@._-".contains(c) {
                    c
                } else {
                    '_'
                }
            })
            .collect();
        let path = dir.join(safe);
        let text = fs::read_to_string(&path).unwrap_or_default();
        Done {
            path,
            lines: text.lines().map(str::to_string).collect(),
            failures: text
                .lines()
                .filter(|l| l.starts_with("fail:"))
                .map(str::to_string)
                .collect(),
        }
    }
    fn has(&self, s: &str) -> bool {
        self.lines.contains(s)
    }
    fn mark(&mut self, s: &str) {
        if let Some(dir) = self.path.parent() {
            let _ = fs::create_dir_all(dir);
        }
        if let Ok(mut f) = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)
        {
            let _ = writeln!(f, "{s}");
        }
        if s.starts_with("fail:") {
            self.failures.push(s.to_string());
        }
        self.lines.insert(s.to_string());
    }
}

/// One alert row in the Concierge's mailbox under `mail_root`.
pub fn inbox_row(mail_root: &Path, subject: &str, body: &str) -> Result<(), String> {
    let dir = mail_root.join("concierge");
    maildir::mail_ensure(&dir).map_err(|e| format!("cannot ensure concierge mailbox: {e}"))?;
    let msgid = maildir::mint_msgid();
    let raw = format!("From: mail-reconcile <mail@spira>\nSubject: {subject}\nX-Spira-Kind: alert\nMessage-ID: <{msgid}@spira>\n\n{body}\n");
    fs::write(dir.join("tmp").join(&msgid), raw)
        .map_err(|e| format!("cannot write inbox row: {e}"))?;
    maildir::mail_deliver(&dir, &msgid, false)
        .map_err(|e| format!("cannot deliver inbox row: {e}"))?;
    Ok(())
}

#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct Orig {
    pub bead: String,
    pub kind: String,
    pub work_bead: String,
    pub subject: String,
}

impl Orig {
    pub fn read(text: &str) -> Orig {
        let h = |name| message::header_ci_before_blank(text, name);
        Orig {
            bead: h("x-spira-bead"),
            kind: h("x-spira-kind"),
            work_bead: h("x-spira-work-bead"),
            subject: h("subject"),
        }
    }
}

/// A kind whose tracking bead a reply closes.
pub fn tracked(kind: &str) -> bool {
    matches!(kind, "question" | "decision" | "suit")
}

/// A copy revising the recommendation.
pub fn is_revision(text: &str) -> bool {
    message::header_ci_before_blank(text, "x-spira-kind") == "revision"
}

/// One reply still to be applied, read from the maildir and its ledger alone: what a
/// scheduler's observe hands its decision (the steps are the decision's, not this read's).
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct Pending {
    pub key: String,
    pub in_reply_to: String,
    pub actor: String,
    pub para: String,
    /// The whole reply body; `para` when the body is empty.
    pub body: String,
    pub orig: Option<Orig>,
    /// `X-Spira-Channel`; empty for a reply that names none.
    pub channel: String,
    /// The ledger's lines other than `fail:*`.
    pub done: std::collections::BTreeSet<String>,
    /// How often each step has failed.
    pub fails: std::collections::BTreeMap<String, u32>,
}

/// Every reply in `mail_root`'s mailboxes younger than [`WINDOW_S`] whose ledger under
/// `state_dir` is not `complete`: `new/` before `cur/`, one per Message-ID. Of the archive it
/// reads only the replies `tidy::archive` set aside.
pub fn pending(mail_root: &Path, state_dir: &Path, now_s: u64) -> Vec<Pending> {
    pending_with(mail_root, state_dir, now_s, &mut |p| {
        maildir::read_text(p).ok()
    })
}

fn strip_angle_brackets(s: &str) -> String {
    s.chars().filter(|c| *c != '<' && *c != '>').collect()
}

type TextCache = std::collections::HashMap<PathBuf, Option<String>>;

fn text_of(
    f: &Path,
    in_window: bool,
    cache: &mut TextCache,
    read: &mut dyn FnMut(&Path) -> Option<String>,
) -> Option<String> {
    if let Some(t) = cache.get(f) {
        return t.clone();
    }
    let t = read(f);
    if in_window {
        cache.insert(f.to_path_buf(), t.clone());
    }
    t
}

fn pending_with(
    mail_root: &Path,
    state_dir: &Path,
    now_s: u64,
    read: &mut dyn FnMut(&Path) -> Option<String>,
) -> Vec<Pending> {
    let mut out = vec![];
    let mut mailboxes: Vec<String> = fs::read_dir(mail_root)
        .into_iter()
        .flatten()
        .filter_map(|e| e.ok())
        .filter(|e| e.path().is_dir())
        .filter_map(|e| e.file_name().into_string().ok())
        .collect();
    mailboxes.sort();
    let mut files = vec![];
    for sub in ["new", "cur"] {
        for mbox in &mailboxes {
            let folder = match (mbox.as_str(), sub) {
                ("archive", "new") | (crate::thread::MAILBOX, _) => continue,
                ("archive", _) => crate::tidy::RECENT_REPLIES,
                _ => sub,
            };
            files.extend(maildir::sorted_entries(&mail_root.join(mbox).join(folder)));
        }
    }
    let mut cache = TextCache::new();
    for f in &files {
        if now_s.saturating_sub(maildir::mtime_secs(f)) > WINDOW_S {
            continue;
        }
        let Some(text) = text_of(f, true, &mut cache, read) else {
            continue;
        };
        if message::header_ci_before_blank(&text, "in-reply-to").is_empty()
            || crate::thread::answers_nothing(&text)
        {
            continue;
        }
        let own = strip_angle_brackets(&message::header_ci_before_blank(&text, "message-id"));
        let key = if own.is_empty() {
            f.file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("")
                .split(':')
                .next()
                .unwrap_or("")
                .to_string()
        } else {
            own
        };
        if key.is_empty() || out.iter().any(|p: &Pending| p.key == key) {
            continue;
        }
        let done = Done::load(state_dir, &key);
        if done.has("complete") {
            continue;
        }
        let in_reply_to =
            strip_angle_brackets(&message::header_ci_before_blank(&text, "in-reply-to"));
        let orig = if in_reply_to.is_empty() {
            None
        } else {
            find_message_by_id(mail_root, &in_reply_to).and_then(|path| {
                let in_window = now_s.saturating_sub(maildir::mtime_secs(&path)) <= WINDOW_S;
                text_of(&path, in_window, &mut cache, read).map(|t| Orig::read(&t))
            })
        };
        let mut para = first_paragraph(&text);
        let mut body = whole_body(&text);
        if para.is_empty() {
            para = format!(
                "answered by mail <{in_reply_to}> \"{}\" (reply body empty)",
                orig.as_ref()
                    .map(|o| o.subject.as_str())
                    .unwrap_or_default()
            );
            body = para.clone();
        }
        let mut fails = std::collections::BTreeMap::new();
        for l in &done.failures {
            *fails
                .entry(l.trim_start_matches("fail:").to_string())
                .or_insert(0u32) += 1;
        }
        let lines = done
            .lines
            .iter()
            .filter(|l| !l.starts_with("fail:"))
            .cloned()
            .collect();
        out.push(Pending {
            key,
            in_reply_to,
            actor: lc::actor_of(&message::header_ci_before_blank(&text, "from"), "operator"),
            para,
            body,
            orig,
            channel: message::header_ci_before_blank(&text, "x-spira-channel"),
            done: lines,
            fails,
        });
    }
    out
}

/// The reply ledger: one line per step taken, which a reply resumes from.
pub fn ledger_under(run_dir: &Path) -> PathBuf {
    run_dir.join("mail-reconcile")
}

/// What `key`'s ledger says: whether nothing more will be done for the reply, and each failed step.
pub fn progress(state_dir: &Path, key: &str) -> (bool, Vec<String>) {
    let done = Done::load(state_dir, key);
    let failed = done
        .failures
        .iter()
        .map(|l| l.trim_start_matches("fail:").to_string())
        .collect();
    (done.has("complete"), failed)
}

/// Appends `line` (a step, `fail:<step>` or `complete`) to `key`'s ledger under `state_dir`.
pub fn mark(state_dir: &Path, key: &str, line: &str) {
    Done::load(state_dir, key).mark(line);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bead::fake::FakeBd;
    use crate::bead::BdOut;
    use crate::sendmail::sendmail;

    struct Fx {
        d: testkit::TempDir,
    }

    impl Fx {
        fn new() -> Fx {
            let d = testkit::TempDir::new("mail-reconcile");
            fs::create_dir_all(d.path().join("home/runes")).unwrap();
            Fx { d }
        }
        fn home(&self) -> PathBuf {
            self.d.path().join("home")
        }
        fn root(&self) -> PathBuf {
            self.d.path().join("mail")
        }
        fn state(&self) -> PathBuf {
            self.d.path().join("state")
        }
        fn question(&self, mailbox: &str, headers: &str) -> String {
            let root = self.root();
            maildir::mail_ensure(&root.join(mailbox)).unwrap();
            let msgid = maildir::mint_msgid();
            let orig = format!("From: Builder <builder@spira>\nSubject: May I?\nX-Spira-Kind: question\n{headers}Message-ID: <{msgid}@spira>\n\n## Question\nq\n");
            fs::write(root.join(mailbox).join("tmp").join(&msgid), &orig).unwrap();
            maildir::mail_deliver(&root.join(mailbox), &msgid, false).unwrap();
            msgid
        }
        fn reply(&self, q: &str, id: &str, body: &str) {
            let raw = format!("From: Operator <operator@spira>\nSubject: Re: May I?\nMessage-ID: <{id}@spira>\nIn-Reply-To: <{q}@spira>\n\n{body}\n");
            sendmail(&self.home(), &self.root(), false, &raw).unwrap();
        }
        fn pending(&self) -> Vec<Pending> {
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_secs();
            pending(&self.root(), &self.state(), now)
        }
    }

    // covers: UC-operator-channel-15
    #[test_id(tqrzez6)]
    #[test]
    fn a_reply_is_pending_once_with_the_beads_of_the_mail_it_answers_however_often_it_was_delivered(
    ) {
        let fx = Fx::new();
        let q = fx.question(
            "operator",
            "X-Spira-Bead: sp-ask1\nX-Spira-Work-Bead: sp-work1\n",
        );
        fx.reply(&q, "ans-1", "Yes.");
        fx.reply(&q, "ans-1", "Yes.");
        let got = fx.pending();
        assert_eq!(got.len(), 1, "{got:?}");
        let orig = got[0].orig.as_ref().expect("the answered mail is found");
        assert_eq!(
            (
                got[0].key.as_str(),
                got[0].actor.as_str(),
                got[0].para.as_str()
            ),
            ("ans-1@spira", "operator", "Yes.")
        );
        assert_eq!(
            (
                orig.bead.as_str(),
                orig.work_bead.as_str(),
                orig.kind.as_str()
            ),
            ("sp-ask1", "sp-work1", "question")
        );
    }

    // covers: UC-operator-channel-19
    #[test_id(tp7brm0)]
    #[test]
    fn the_ledger_keeps_a_failed_step_for_the_next_pass_and_silences_a_completed_reply() {
        let fx = Fx::new();
        let q = fx.question("operator", "X-Spira-Bead: sp-ask1\n");
        fx.reply(&q, "ans-1", "Yes.");
        mark(&fx.state(), "ans-1@spira", "fail:close");
        mark(&fx.state(), "ans-1@spira", "answer");
        let got = fx.pending();
        assert_eq!(got[0].fails.get("close"), Some(&1), "{got:?}");
        assert_eq!(got[0].done.iter().collect::<Vec<_>>(), ["answer"]);
        mark(&fx.state(), "ans-1@spira", "complete");
        assert!(fx.pending().is_empty());
    }

    #[test_id(tu4pjxs)]
    #[test]
    fn taking_the_messages_own_default_as_the_reply_closes_the_decision_with_that_default_as_the_verdict(
    ) {
        let fx = Fx::new();
        let q = fx.question(
            "operator",
            "X-Spira-Default: take the accept-test default\nX-Spira-Bead: sp-dec1\n",
        );
        let orig =
            fs::read_to_string(find_message_by_id(&fx.root(), &format!("{q}@spira")).unwrap())
                .unwrap();
        fx.reply(
            &q,
            "accept-1",
            &message::header_ci_before_blank(&orig, "x-spira-default"),
        );
        let got = fx.pending().remove(0);
        let bd = FakeBd::new(vec![BdOut::ok(""), BdOut::ok("[]")]);
        crate::bead::sendmail_close_bead(&bd, true, "sp-dec1", "decision", &got.para, &got.body)
            .unwrap();
        let reason = bd
            .calls()
            .into_iter()
            .find(|c| c.0[0] == "close")
            .and_then(|c| c.1)
            .expect("a close with a reason");
        assert_eq!(reason, "take the accept-test default");
    }

    // covers: UC-operator-channel-19
    #[test_id(tkgla1e)]
    #[test]
    fn a_reply_about_a_bead_the_store_may_not_hold_is_delivered_and_marks_the_original_answered() {
        let fx = Fx::new();
        let q = fx.question("operator", "X-Spira-Bead: sp-missing\n");
        fx.reply(&q, "ans-1", "the answer");
        let names: Vec<String> = maildir::sorted_entries(&fx.root().join("operator").join("cur"))
            .iter()
            .filter_map(|f| f.file_name().map(|n| n.to_string_lossy().into_owned()))
            .collect();
        assert!(
            names
                .iter()
                .any(|n| n.starts_with(&q) && n.ends_with(":2,RS")),
            "{names:?}"
        );
        assert_eq!(
            maildir::sorted_entries(&fx.root().join("concierge").join("new")).len(),
            1,
            "the reply reached the concierge"
        );
    }

    #[test_id(t3pfxpa)]
    #[test]
    fn a_decisions_verdict_note_carries_the_whole_reply_and_its_close_reason_the_first_paragraph() {
        let fx = Fx::new();
        let q = fx.question("operator", "X-Spira-Bead: sp-dec1\n");
        fx.reply(
            &q,
            "ans-1",
            "Approve it.\n\nSecond paragraph.\n\nThird paragraph.",
        );
        let got = fx.pending().remove(0);
        let bd = FakeBd::new(vec![
            BdOut::ok(""),
            BdOut::ok(r#"[{"id":"sp-work1"}]"#),
            BdOut::ok(""),
        ]);
        crate::bead::sendmail_close_bead(&bd, true, "sp-dec1", "decision", &got.para, &got.body)
            .unwrap();
        let calls = bd.calls();
        assert_eq!(calls[0].1.as_deref(), Some("Approve it."));
        assert_eq!(calls[2].0, vec!["note", "sp-work1", "Operator verdict on decision bead sp-dec1: Approve it.\n\nSecond paragraph.\n\nThird paragraph.", "--writer", "mail"]);
    }

    #[test_id(t0m3e8n)]
    #[test]
    fn an_empty_reply_body_carries_a_paragraph_naming_the_mail_it_answered() {
        let fx = Fx::new();
        let q = fx.question("operator", "X-Spira-Bead: sp-dec1\n");
        fx.reply(&q, "ans-1", "");
        let para = fx.pending().remove(0).para;
        assert!(para.contains(&q) && para.contains("May I?"), "{para}");
    }

    #[test_id(t509m9g)]
    #[test]
    fn a_pass_reads_each_mail_file_once_and_no_aged_file_once_every_reply_is_complete() {
        let fx = Fx::new();
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs();
        for _ in 0..300 {
            fx.question("archive", "");
        }
        let aged = std::time::SystemTime::now() - std::time::Duration::from_secs(WINDOW_S + 3600);
        let mut aged_paths = vec![];
        for sub in ["new", "cur"] {
            for f in maildir::sorted_entries(&fx.root().join("archive").join(sub)) {
                fs::File::open(&f).unwrap().set_modified(aged).unwrap();
                aged_paths.push(f);
            }
        }
        assert_eq!(aged_paths.len(), 300);
        let qs: Vec<String> = (0..5).map(|_| fx.question("operator", "")).collect();
        for (i, q) in qs.iter().enumerate() {
            fx.reply(q, &format!("r{i}"), "yes");
        }
        let counts = |reads: &std::collections::HashMap<PathBuf, u32>| {
            reads.values().copied().max().unwrap_or(0)
        };
        let mut reads = std::collections::HashMap::new();
        let got = pending_with(&fx.root(), &fx.state(), now, &mut |p| {
            *reads.entry(p.to_path_buf()).or_insert(0u32) += 1;
            fs::read_to_string(p).ok()
        });
        assert_eq!(got.len(), 5);
        assert!(got
            .iter()
            .all(|p| p.orig.as_ref().is_some_and(|o| o.kind == "question")));
        assert_eq!(counts(&reads), 1, "a path was read more than once");

        for p in &got {
            mark(&fx.state(), &p.key, "complete");
        }
        let mut reads = std::collections::HashMap::new();
        let got = pending_with(&fx.root(), &fx.state(), now, &mut |p| {
            *reads.entry(p.to_path_buf()).or_insert(0u32) += 1;
            fs::read_to_string(p).ok()
        });
        assert!(got.is_empty());
        assert!(aged_paths.iter().all(|p| !reads.contains_key(p)));
    }

    #[test_id(t74c2y9)]
    #[test]
    fn the_original_of_a_reply_is_the_new_copy_before_the_cur_copy_of_its_message_id() {
        let fx = Fx::new();
        let root = fx.root();
        let msg = |subject: &str| {
            format!("From: B <b@spira>\nSubject: {subject}\nX-Spira-Kind: question\nMessage-ID: <dup@spira>\n\nq\n")
        };
        for (mbox, sub, subject) in [("a", "cur", "from-a-cur"), ("b", "new", "from-b-new")] {
            fs::create_dir_all(root.join(mbox).join(sub)).unwrap();
            fs::write(root.join(mbox).join(sub).join("dup"), msg(subject)).unwrap();
        }
        fx.reply("dup", "r1", "yes");
        let got = fx.pending();
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].orig.as_ref().unwrap().subject, "from-b-new");
        let first = find_message_by_id(&root, "dup@spira").unwrap();
        assert!(first.starts_with(root.join("b")));
    }

    #[test_id(tq7m3xd)]
    #[test]
    fn a_reply_archived_before_it_was_applied_is_still_pending() {
        let fx = Fx::new();
        let q = fx.question("concierge", "");
        fx.reply(&q, "r1", "yes");
        let inbox = fx.root().join("concierge");
        let replies: Vec<PathBuf> = ["new", "cur"]
            .iter()
            .flat_map(|sub| maildir::sorted_entries(&inbox.join(sub)))
            .collect();
        assert_eq!(crate::tidy::archive(&fx.root(), &replies), Ok(2));
        let got = fx.pending();
        assert_eq!(got.len(), 1, "{got:?}");
        assert_eq!(got[0].key, "r1@spira");
    }

    #[test_id(tv7u2ih)]
    #[test]
    fn an_original_older_than_the_window_is_found_by_its_name_and_read_once() {
        let fx = Fx::new();
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs();
        let q = fx.question("archive", "");
        fx.reply(&q, "r1", "yes");
        let aged = std::time::SystemTime::now() - std::time::Duration::from_secs(WINDOW_S + 3600);
        let old = ["new", "cur"]
            .iter()
            .flat_map(|sub| maildir::sorted_entries(&fx.root().join("archive").join(sub)))
            .next()
            .unwrap();
        fs::File::open(&old).unwrap().set_modified(aged).unwrap();
        let mut reads = std::collections::HashMap::new();
        let got = pending_with(&fx.root(), &fx.state(), now, &mut |p| {
            *reads.entry(p.to_path_buf()).or_insert(0u32) += 1;
            fs::read_to_string(p).ok()
        });
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].orig.as_ref().unwrap().kind, "question");
        assert_eq!(reads[&old], 1);
    }
}
