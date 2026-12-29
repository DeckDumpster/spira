//! What is said on a question after it is put, and asking back without answering it.
//!
//! Every reply in a question's thread is copied into `<mail_root>/thread/<ask>/`, which no reader
//! owns: a teardown or a tidy of the box it was delivered to takes nothing from the thread.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use crate::maildir;
use crate::message;
use crate::sendmail::{find_message_by_id, from_localpart, sendmail_to};

pub const MAILBOX: &str = "thread";
/// The operator's question back.
pub const ASK_BACK: &str = "ask-back";
/// The header a reply carries when no pass may apply it to the store.
const NO_ANSWER: &str = "X-Spira-Answers: no\n";
/// Ends an ask-back's words; what follows tells its reader how to reply.
const SIGNATURE: &str = "\n-- \n";
/// The actor `reply` answers under.
const REPLY_ACTOR: &str = "claude";

fn head(text: &str, name: &str) -> String {
    message::header_ci_before_blank(text, name)
}

fn bare(id: &str) -> &str {
    id.trim().trim_matches(['<', '>'])
}

/// A reply no pass applies to the store: a revision copy, or one that says it answers nothing.
pub fn answers_nothing(text: &str) -> bool {
    crate::reconcile::is_revision(text) || head(text, "x-spira-answers") == "no"
}

/// The words of a message, without an ask-back's instructions.
pub fn words(text: &str) -> String {
    let body = crate::sendmail::whole_body(text);
    match head(text, "x-spira-kind") == ASK_BACK {
        true => body
            .rsplit_once(SIGNATURE)
            .map_or(body.clone(), |(said, _)| said.to_string()),
        false => body,
    }
}

/// `ask`'s thread directory; `None` for an id that would not name one.
fn dir_of(mail_root: &Path, ask: &str) -> Option<PathBuf> {
    let plain = !ask.is_empty() && !ask.starts_with('.') && !ask.contains('/');
    plain.then(|| mail_root.join(MAILBOX).join(ask))
}

/// One message of a question's thread.
pub struct Message {
    pub text: String,
    pub at: SystemTime,
}

impl Message {
    fn is_ask_back(&self) -> bool {
        head(&self.text, "x-spira-kind") == ASK_BACK
    }
}

/// `ask`'s thread, oldest first.
pub fn messages(mail_root: &Path, ask: &str) -> Vec<Message> {
    let Some(dir) = dir_of(mail_root, ask) else {
        return Vec::new();
    };
    let mut out: Vec<Message> = maildir::sorted_entries(&dir)
        .iter()
        .filter_map(|f| {
            let text = maildir::read_text(f).ok()?;
            let at = fs::metadata(f).and_then(|m| m.modified()).ok()?;
            Some(Message { text, at })
        })
        .collect();
    out.sort_by_key(|m| m.at);
    out
}

/// Whether the last word on `ask` is the operator's question back: it waits on the other side.
pub fn asked_back(mail_root: &Path, ask: &str) -> bool {
    messages(mail_root, ask)
        .last()
        .is_some_and(Message::is_ask_back)
}

/// The ask whose thread a reply to `original` belongs to.
pub(crate) fn of(original: &str) -> Option<String> {
    let question = matches!(
        head(original, "x-spira-kind").as_str(),
        "question" | "decision"
    );
    let ask = head(
        original,
        if question {
            "x-spira-bead"
        } else {
            "x-spira-thread"
        },
    );
    (!ask.is_empty()).then_some(ask)
}

/// `raw` as it is delivered into `ask`'s thread. An agent speaking on a question that was asked
/// back on answers nothing; the operator's own reply to the question is still his answer.
pub(crate) fn marked(
    mail_root: &Path,
    home: &Path,
    ask: &str,
    original: &str,
    raw: &str,
) -> String {
    let actor = from_localpart(&head(raw, "from"));
    let agent = actor == REPLY_ACTOR
        || (!actor.is_empty() && home.join("runes").join(format!("{actor}.md")).is_file());
    let said = !answers_nothing(raw)
        && (head(original, "x-spira-kind") == ASK_BACK
            || agent && messages(mail_root, ask).iter().any(Message::is_ask_back));
    let mark = if said { NO_ANSWER } else { "" };
    format!("X-Spira-Thread: {ask}\n{mark}{raw}")
}

fn pending_dir(mail_root: &Path) -> PathBuf {
    mail_root.join(MAILBOX).join("pending")
}

fn write_whole(mail_root: &Path, dir: &Path, name: &str, text: &str) -> std::io::Result<()> {
    let tmp = mail_root.join(MAILBOX).join("tmp");
    fs::create_dir_all(&tmp)?;
    fs::create_dir_all(dir)?;
    fs::write(tmp.join(name), text)?;
    fs::rename(tmp.join(name), dir.join(name))
}

/// Copies a delivered reply into `ask`'s thread.
pub(crate) fn keep(mail_root: &Path, ask: &str, raw: &str) -> Result<(), String> {
    let Some(dir) = dir_of(mail_root, ask) else {
        return Ok(());
    };
    let id = head(raw, "message-id");
    let name = match id.is_empty() {
        true => maildir::mint_msgid(),
        false => maildir::name_of_id(&id),
    };
    let date = match head(raw, "date").is_empty() {
        true => format!("Date: {}\n", crate::rfc822::now()),
        false => String::new(),
    };
    write_whole(mail_root, &dir, &name, &format!("{date}{raw}"))
        .map_err(|e| format!("delivered, but not kept on the question: {e}"))
}

/// Whether the session of the persona that asked, on the item it asked about, is still running.
fn session_alive(run_dir: &Path, persona: &str, bead: &str) -> bool {
    let pidfile = run_dir.join(format!("dwarf-{persona}-{bead}.pid"));
    pidfile.is_file() && ::bead::claimdesc::dwarf_alive(&pidfile.to_string_lossy())
}

/// Where an ask-back goes: the asker's live session, else the Concierge, so that it is never in a
/// mailbox nothing reads.
fn asker(mail_root: &Path, run_dir: &Path, question: &str) -> String {
    let persona = from_localpart(&head(question, "from"));
    let bead = head(question, "x-spira-work-bead");
    let session = mail_root.join(format!("dwarf-{bead}"));
    match !bead.is_empty()
        && session.join("new").is_dir()
        && session_alive(run_dir, &persona, &bead)
    {
        true => format!("dwarf-{bead}"),
        false => "concierge".to_string(),
    }
}

/// The operator's `said` back on the question mailed as `question_id`: delivered to whoever asked,
/// or to the Concierge, and kept on the thread. The same words before anyone else has spoken are
/// one message.
pub fn ask_back(
    mail_root: &Path,
    run_dir: &Path,
    home: &Path,
    actor: &str,
    channel: &str,
    question_id: &str,
    said: &str,
) -> Result<(), String> {
    let question = find_message_by_id(mail_root, question_id)
        .and_then(|p| maildir::read_text(&p).ok())
        .ok_or_else(|| format!("the question's mail <{question_id}> cannot be read"))?;
    let ask = head(&question, "x-spira-bead");
    let dir = dir_of(mail_root, &ask)
        .ok_or_else(|| format!("the question's mail <{question_id}> names no ask"))?;
    let heard = messages(mail_root, &ask)
        .iter()
        .filter(|m| !m.is_ask_back())
        .count();
    let id = format!(
        "back-{ask}-{}@spira",
        maildir::name_of_id(&format!("{heard}:{said}"))
    );
    let name = maildir::name_of_id(&id);
    if dir.join(&name).is_file() {
        return Ok(());
    }
    let header = message::header("From", &format!("{actor} <{actor}@spira>"))?
        + &message::header(
            "Subject",
            &format!("Asked back: {}", head(&question, "subject")),
        )?
        + &message::header("X-Spira-Kind", ASK_BACK)?
        + &message::header("X-Spira-Channel", channel)?
        + NO_ANSWER;
    let send = |to: &str| {
        let raw = format!(
            "{header}X-Spira-To: {to}\nDate: {}\nMessage-ID: <{id}>\nIn-Reply-To: <{}>\n\n{said}{SIGNATURE}{actor} asks back on {ask}. The question stays open; this is not an answer to act on.\nReply with `mail sendmail --from \"<Name> <name@spira>\" --in-reply-to \"<{id}>\"`, your reply on stdin.\nTo change the recommendation, start stdin with `X-Spira-Default: <new default>` and a blank line.\n",
            crate::rfc822::now(),
            bare(question_id),
        );
        sendmail_to(home, mail_root, false, &raw, Some(to)).map(|_| ())
    };
    let to = asker(mail_root, run_dir, &question);
    if to != "concierge" {
        // Recorded before delivery: a session that ends at any point after is followed up.
        write_whole(mail_root, &pending_dir(mail_root), &name, &ask)
            .map_err(|e| format!("cannot record who the message went to: {e}"))?;
        if send(&to).is_ok() {
            return Ok(());
        }
    }
    send("concierge")
}

/// Sends the Concierge every unreplied ask-back whose dwarf session no longer holds it. `open` says
/// whether an ask still waits for an answer; `None` leaves it for the next pass. Returns how many
/// were sent.
pub fn carry(
    mail_root: &Path,
    run_dir: &Path,
    open: &dyn Fn(&str) -> Option<bool>,
) -> Result<usize, String> {
    let fail = |e: std::io::Error| format!("cannot carry an ask-back to the Concierge: {e}");
    let mut carried = 0;
    for record in maildir::sorted_entries(&pending_dir(mail_root)) {
        let ask = fs::read_to_string(&record).map_err(fail)?;
        let name = record.file_name().unwrap_or_default().to_string_lossy();
        let Some(text) = dir_of(mail_root, &ask)
            .and_then(|dir| maildir::read_text(&dir.join(name.as_ref())).ok())
        else {
            continue;
        };
        let thread = messages(mail_root, &ask);
        let after = thread
            .iter()
            .skip_while(|m| head(&m.text, "message-id") != head(&text, "message-id"));
        let replied = after.into_iter().any(|m| !m.is_ask_back());
        let to = head(&text, "x-spira-to");
        let bead = to.strip_prefix("dwarf-").unwrap_or_default();
        let persona = find_message_by_id(mail_root, &head(&text, "in-reply-to"))
            .and_then(|p| maildir::read_text(&p).ok())
            .map(|q| from_localpart(&head(&q, "from")))
            .unwrap_or_default();
        let held = ["new", "cur"]
            .iter()
            .any(|sub| maildir::find_named(&mail_root.join(&to), sub, &name).is_some())
            && session_alive(run_dir, &persona, bead);
        let over = replied
            || match held {
                true => false,
                false => match open(&ask) {
                    None => false,
                    Some(false) => true,
                    Some(true) => {
                        let dir = mail_root.join("concierge");
                        maildir::mail_ensure(&dir).map_err(fail)?;
                        fs::write(dir.join("tmp").join(name.as_ref()), &text).map_err(fail)?;
                        maildir::mail_deliver(&dir, &name, false).map_err(fail)?;
                        carried += 1;
                        true
                    }
                },
            };
        if over {
            fs::remove_file(&record).map_err(fail)?;
        }
    }
    Ok(carried)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::reconcile;
    use crate::sendmail::sendmail;

    struct Fx(testkit::TempDir);

    impl Fx {
        /// A question `asker` put about `sp-work`, in the operator's box.
        fn new(asker: &str) -> Fx {
            let fx = Fx(testkit::TempDir::new("mail-thread"));
            fs::create_dir_all(fx.home().join("runes")).unwrap();
            for persona in ["builder", "concierge"] {
                fs::write(fx.home().join("runes").join(format!("{persona}.md")), "").unwrap();
            }
            for mbox in ["operator", "concierge"] {
                maildir::mail_ensure(&fx.root().join(mbox)).unwrap();
            }
            fs::create_dir_all(fx.run()).unwrap();
            fs::write(
                fx.root().join("operator/new/q1"),
                format!("From: {asker} <{asker}@spira>\nSubject: May I? [sp-ask]\nX-Spira-Kind: question\nX-Spira-Bead: sp-ask\nX-Spira-Work-Bead: sp-work\nMessage-ID: <q1@spira>\n\nq\n"),
            )
            .unwrap();
            fx
        }
        fn root(&self) -> PathBuf {
            self.0.path().join("mail")
        }
        fn run(&self) -> PathBuf {
            self.0.path().join("run")
        }
        fn home(&self) -> PathBuf {
            self.0.path().join("home")
        }
        fn session(&self) -> PathBuf {
            let pid = self.run().join("dwarf-builder-sp-work.pid");
            fs::write(&pid, std::process::id().to_string()).unwrap();
            fs::write(pid.with_extension("lease"), "99999999999").unwrap();
            maildir::mail_ensure(&self.root().join("dwarf-sp-work")).unwrap();
            pid
        }
        fn back(&self, said: &str) {
            ask_back(
                &self.root(),
                &self.run(),
                &self.home(),
                "boss",
                "loom",
                "q1@spira",
                said,
            )
            .unwrap();
        }
        fn reply(&self, from: &str, to: &str, extra: &str) {
            let raw = format!(
                "From: {from}\n{extra}Message-ID: <{}@spira>\nIn-Reply-To: <{to}>\n\nbecause\n",
                maildir::mint_msgid()
            );
            sendmail(&self.home(), &self.root(), false, &raw).unwrap();
        }
        fn carry(&self) -> usize {
            carry(&self.root(), &self.run(), &|_| Some(true)).unwrap()
        }
        fn count(&self, mbox: &str) -> usize {
            ["new", "cur"]
                .iter()
                .map(|s| maildir::sorted_entries(&self.root().join(mbox).join(s)).len())
                .sum()
        }
        fn answers(&self) -> Vec<String> {
            let now = SystemTime::now()
                .duration_since(SystemTime::UNIX_EPOCH)
                .unwrap()
                .as_secs();
            reconcile::pending(&self.root(), &self.0.path().join("ledger"), now)
                .into_iter()
                .map(|p| p.actor)
                .collect()
        }
        fn last_back(&self) -> String {
            let back = messages(&self.root(), "sp-ask")
                .into_iter()
                .rfind(Message::is_ask_back)
                .unwrap();
            bare(&head(&back.text, "message-id")).to_string()
        }
    }

    // covers: UC-operator-channel-15
    #[test_id(t3kq7wd)]
    #[test]
    fn asking_back_answers_nothing_and_agents_reply_without_closing_until_he_answers() {
        let fx = Fx::new("concierge");
        fx.back("why?");
        fx.back("why?");
        assert_eq!(fx.count("concierge"), 1, "one message sent twice is one");
        assert!(asked_back(&fx.root(), "sp-ask"));
        fx.reply("Concierge <concierge@spira>", &fx.last_back(), "");
        fx.reply("claude <claude@spira>", "q1@spira", "");
        assert_eq!(fx.answers(), Vec::<String>::new());
        assert!(!asked_back(&fx.root(), "sp-ask"));
        fx.back("why?");
        assert!(
            asked_back(&fx.root(), "sp-ask"),
            "after a reply it is asked again"
        );
        fx.reply("boss <boss@spira>", "q1@spira", "");
        assert_eq!(fx.answers(), ["boss"], "his mail reply is still his answer");
    }

    // covers: UC-operator-channel-15
    #[test_id(t8mz2ch)]
    #[test]
    fn an_agents_reply_to_a_question_nobody_asked_back_on_answers_it_as_before() {
        let fx = Fx::new("concierge");
        fx.reply("claude <claude@spira>", "q1@spira", "");
        assert_eq!(fx.answers(), ["claude"]);
    }

    // covers: UC-operator-channel-12
    #[test_id(tq4n9xe)]
    #[test]
    fn a_live_asker_gets_the_ask_back_and_the_concierge_gets_it_if_the_session_ends_unreplied() {
        let fx = Fx::new("builder");
        let pid = fx.session();
        fx.back("why?");
        assert_eq!((fx.count("dwarf-sp-work"), fx.count("concierge")), (1, 0));
        assert_eq!(fx.carry(), 0);
        fs::remove_file(pid).unwrap();
        fs::remove_dir_all(fx.root().join("dwarf-sp-work")).unwrap();
        assert_eq!((fx.carry(), fx.carry()), (1, 0));
        assert_eq!(fx.count("concierge"), 1);

        let ended = Fx::new("builder");
        ended.back("why?");
        assert_eq!(ended.count("concierge"), 1, "no session: the Concierge");

        let another = Fx::new("skuld");
        another.session();
        another.back("why?");
        assert_eq!(another.count("concierge"), 1, "another persona's session");

        let replied = Fx::new("builder");
        let pid = replied.session();
        replied.back("why?");
        replied.reply("Builder <builder@spira>", &replied.last_back(), "");
        fs::remove_file(pid).unwrap();
        assert_eq!(replied.carry(), 0);

        let closed = Fx::new("builder");
        let pid = closed.session();
        closed.back("why?");
        fs::remove_file(pid).unwrap();
        let unknown = carry(&closed.root(), &closed.run(), &|_| None);
        let shut = carry(&closed.root(), &closed.run(), &|_| Some(false));
        assert_eq!((unknown, shut, closed.carry()), (Ok(0), Ok(0), 0));
        assert_eq!(closed.count("concierge"), 0);
    }
}
